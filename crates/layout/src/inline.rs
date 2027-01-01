//! Inline formatting contexts: line breaking, bidi reordering, alignment
//! and baselines.
//!
//! An IFC is a taffy node whose layout is computed here. Its taffy children
//! are the atomic inlines (`<img>`, inline-block, …), floats and absolutely
//! positioned boxes that occur in its inline content; everything else (text,
//! inline boxes, `<br>`) lives in [`InlineContent`].

use std::sync::Arc;

use lumen_common::dom::NodeId as DomId;
use lumen_common::layout::layout_unit_ceil;
use lumen_common::style::{
    BorderStyle, Clear, ComputedStyle, Direction, LengthPercentage, LengthPercentageAuto, Overflow,
    TextAlign, TextEdgeOver, TextEdgeUnder, TextOverflow, TextWrapStyle, VerticalAlign, WhiteSpace,
};
use lumen_common::text::{FontMetrics, ShapedGlyph, ShapedText};
use taffy::{
    AvailableSpace, AxisStaticEdge, AxisStaticPosition, Baselines, BlockContext,
    BlockFormattingContext, CollapsibleMarginSet, ContainingBlockClaims, FloatInsets, Layout,
    LayoutOutput, LayoutPartialTree, MaybeMath, MaybeResolve, NodeId, OofCandidate, OofCandidates,
    OofPositioningArea, RequestedAxis, ResolveOrZero, RunMode, ScrollableOverflow, SizingMode,
};

use crate::bidi;
use crate::keep::Outside;
use crate::tree::{BoxKind, BoxTree, TaffyInput, relative_offset};

/// Tolerance for "fits on the line" comparisons.
const EPS: f32 = 0.01;

/// Vertical font data used for line-box construction.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FontInfo {
    pub ascent: f32,
    pub descent: f32,
    pub x_height: f32,
    pub cap_height: f32,
    pub font_size: f32,
    pub line_height: f32,
}

impl FontInfo {
    pub fn new(m: &FontMetrics, style: &ComputedStyle) -> FontInfo {
        FontInfo {
            ascent: m.ascent,
            descent: m.descent,
            x_height: m.x_height,
            cap_height: m.cap_height,
            font_size: style.font_size,
            line_height: style.line_height_with(m),
        }
    }

    /// The leading above the text: half of it in whole pixels, rounded down
    /// (Blink's `FontHeight::AddLeading`); the rest goes below.
    /// Without leading.
    pub fn tight(self) -> FontInfo {
        FontInfo {
            line_height: self.ascent + self.descent,
            ..self
        }
    }

    fn half_leading(&self) -> f32 {
        ((self.line_height - (self.ascent + self.descent)) / 2.0).floor()
    }

    /// Extent above the baseline of this font's inline box (incl. half-leading).
    pub fn above(&self) -> f32 {
        self.ascent + self.half_leading()
    }

    /// Extent below the baseline (incl. half-leading).
    pub fn below(&self) -> f32 {
        self.line_height - self.above()
    }
}

/// A non-atomic inline box (`<span>`, `<a>`, `::before`, …).
#[derive(Debug)]
pub(crate) struct InlineBox {
    pub dom: DomId,
    pub style: Arc<ComputedStyle>,
    pub parent: Option<u32>,
    /// Has its logical start edges in this IFC (false for a continuation after a block split).
    pub start_edge: bool,
    /// Has its logical end edges in this IFC.
    pub end_edge: bool,
    pub font: FontInfo,
    /// Static baseline shift (y up) relative to the root inline box baseline
    /// (line-box-aligned boxes add a per-line delta).
    pub shift: f32,
    /// Outermost `vertical-align: top/bottom` ancestor-or-self: such a
    /// subtree is aligned to the line box, not to the baseline.
    pub edge_root: Option<u32>,
    /// `direction: rtl` (its start edges are on the right).
    pub rtl: bool,
    /// `position` is not static: offsets apply, and it is the containing
    /// block of absolutely positioned descendants.
    pub positioned: bool,
}

impl InlineBox {
    /// Whether the box has its physical left/right edges in this IFC.
    pub fn left_edge_present(&self) -> bool {
        if self.rtl {
            self.end_edge
        } else {
            self.start_edge
        }
    }

    pub fn right_edge_present(&self) -> bool {
        if self.rtl {
            self.start_edge
        } else {
            self.end_edge
        }
    }
}

/// An `overflow-wrap` break opportunity: taken only when the line has no
/// other one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Wrap {
    #[default]
    None,
    /// `overflow-wrap: break-word`: ignored for min-content.
    Emergency,
    /// `overflow-wrap: anywhere`: also a min-content break.
    Anywhere,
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
    pub wrap_after: Wrap,
}

/// White-space-processed, shaped text of one DOM text node (or generated
/// text) at one bidi level. Its arrays are boxed slices: exact size, and
/// 8 bytes less per field than a `Vec` (one run per text node and level
/// stays alive until emission).
#[derive(Debug)]
pub(crate) struct TextRun {
    /// The text node (or the originating element for generated content).
    pub dom: DomId,
    pub generated: bool,
    pub parent: Option<u32>,
    pub shift: f32,
    pub style: Arc<ComputedStyle>,
    pub text: Box<str>,
    /// `(processed offset, source offset)` checkpoints.
    pub map: Box<[(u32, u32)]>,
    /// Glyphs in **logical** order (ascending clusters; RTL runs are
    /// reversed back to visual order when emitted).
    pub glyphs: Box<[ShapedGlyph]>,
    /// Prefix sums of spaced glyph advances (`len = glyphs + 1`).
    pub prefix: Box<[f32]>,
    pub metrics: FontMetrics,
    /// Processed bytes in fallback fonts, with the extents of those fonts
    /// around the baseline: they widen lines of `line-height: normal`.
    pub fallbacks: Option<Box<Fallbacks>>,
    pub segs: Box<[Seg]>,
    /// UAX #9 embedding level (odd = right-to-left).
    pub level: u8,
}

/// (A box of its own: one pointer for the many runs without any.)
#[derive(Debug)]
pub(crate) struct Fallbacks(pub Vec<Fallback>);

/// See [`TextRun::fallbacks`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct Fallback {
    pub start: u32,
    pub end: u32,
    pub above: f32,
    pub below: f32,
}

impl TextRun {
    /// Index of the first glyph whose cluster starts at or after `byte`.
    pub fn glyph_at(&self, byte: usize) -> usize {
        // (Mostly one glyph per byte.)
        let before = byte.checked_sub(1).and_then(|i| self.glyphs.get(i));
        if before.is_none_or(|g| (g.cluster as usize) < byte)
            && match self.glyphs.get(byte) {
                Some(g) => g.cluster as usize >= byte,
                None => self.glyphs.len() == byte,
            }
        {
            return byte;
        }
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

    pub fn rtl(&self) -> bool {
        self.level % 2 == 1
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
    Atomic {
        node: NodeId,
        parent: Option<u32>,
    },
    Float {
        node: NodeId,
        parent: Option<u32>,
    },
    Abs {
        node: NodeId,
        parent: Option<u32>,
    },
    /// `clear`: the next line starts below floats.
    Break {
        parent: Option<u32>,
        clear: Clear,
    },
}

/// `::first-line` restyling of the IFC's first line: the same runs shaped
/// with the first-line style (identical segment structure).
#[derive(Debug)]
pub(crate) struct FirstLine {
    pub texts: Vec<TextRun>,
    pub strut: FontInfo,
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
    /// `text-wrap-style` of the container.
    pub wrap_style: TextWrapStyle,
    /// The container's `direction` (paragraph base direction).
    pub direction: Direction,
    /// Whether this IFC holds the container's first formatted line.
    pub indent_applies: bool,
    /// Bidi level per item; empty when everything is level 0.
    pub levels: Vec<u8>,
    pub first_line: Option<Box<FirstLine>>,
    /// Some inline box is `vertical-align: top/bottom`.
    pub has_edge_boxes: bool,
    /// Some inline box is positioned (relative offsets / containing block).
    pub has_rel_boxes: bool,
    /// `text-overflow: ellipsis` applies: a shaped "…" in the container's
    /// font, appended at the clipping edge of an overflowing single line.
    pub ellipsis: Option<ShapedText>,
    /// `-webkit-line-clamp` of the container (0 = none).
    pub line_clamp: u16,
    /// The document is in quirks or limited quirks mode: the line height
    /// calculation quirk (Quirks Mode §3.3) applies, so `<td><img height=5></td>` is 5px tall.
    pub quirks: bool,
    /// The block is a list item, whose own line height always counts.
    pub list_item: bool,
    /// Whether the first line's over and the last line's under side are
    /// trimmed (`text-box-trim` of the container or of an ancestor whose
    /// first or last formatted line this is, see `Builder::trim_text_box`),
    /// and the container's `text-box-edge`.
    pub trim: (bool, bool),
    pub text_box_edge: Option<(TextEdgeOver, TextEdgeUnder)>,
    /// A ruby base: the lines are as high as the fonts, whatever
    /// `line-height` says.
    pub tight: bool,
    pub result: Option<InlineResult>,
}

/// Whether the container is a single-line clipping box with
/// `text-overflow: ellipsis` (CSS Overflow §3).
pub(crate) fn ellipsis_enabled(style: &ComputedStyle) -> bool {
    style.text_overflow == TextOverflow::Ellipsis
        && style.overflow_x != Overflow::Visible
        && matches!(
            style.white_space,
            WhiteSpace::Nowrap | WhiteSpace::Pre | WhiteSpace::PreLine
        )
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
            wrap_style: container.text_wrap_style,
            direction: container.direction,
            indent_applies: true,
            levels: Vec::new(),
            first_line: None,
            has_edge_boxes: false,
            has_rel_boxes: false,
            ellipsis: None,
            line_clamp: 0,
            quirks: false,
            list_item: false,
            trim: (false, false),
            text_box_edge: container.text_box_edge,
            tight: false,
            result: None,
        }
    }

    /// The text runs used on line `line` (`::first-line` runs on line 0).
    pub fn texts_for(&self, line: usize) -> &[TextRun] {
        match &self.first_line {
            Some(fl) if line == 0 => &fl.texts,
            _ => &self.texts,
        }
    }

    fn strut_for(&self, line: usize) -> FontInfo {
        match &self.first_line {
            Some(fl) if line == 0 => fl.strut,
            _ => self.strut,
        }
    }

    fn parent_font(&self, parent: Option<u32>, strut: FontInfo) -> (FontInfo, f32) {
        match parent {
            Some(b) => (self.boxes[b as usize].font, self.boxes[b as usize].shift),
            None => (strut, 0.0),
        }
    }

    fn edge_root(&self, parent: Option<u32>) -> Option<u32> {
        parent.and_then(|b| self.boxes[b as usize].edge_root)
    }

    /// Whether `b` is `parent` or one of its ancestors.
    fn is_ancestor(&self, b: u32, mut parent: Option<u32>) -> bool {
        while let Some(p) = parent {
            if p == b {
                return true;
            }
            parent = self.boxes[p as usize].parent;
        }
        false
    }

    /// The box of float or absolutely positioned item `i`.
    pub fn item_node(&self, i: u32) -> NodeId {
        match self.items[i as usize] {
            Item::Float { node, .. } | Item::Abs { node, .. } | Item::Atomic { node, .. } => node,
            other => unreachable!("{other:?} has no box"),
        }
    }

    /// The inline box containing float, absolutely positioned or break item `i`.
    pub fn item_parent(&self, i: u32) -> Option<u32> {
        match self.items[i as usize] {
            Item::Float { parent, .. }
            | Item::Abs { parent, .. }
            | Item::Atomic { parent, .. }
            | Item::Break { parent, .. } => parent,
            other => unreachable!("{other:?} has no recorded parent"),
        }
    }
}

/// What a piece is. Kept to 12 bytes (out-of-flow boxes and breaks refer
/// to their [`Item`] by index): every IFC's last layout keeps one piece
/// per segment until emission.
#[derive(Clone, Copy, Debug)]
pub(crate) enum PieceKind {
    Text {
        run: u32,
        seg: u32,
    },
    Start(u32),
    End(u32),
    Atomic(u32),
    /// `Item::Float` at this index of [`InlineContent::items`].
    Float(u32),
    /// `Item::Abs` at this index of [`InlineContent::items`].
    Abs(u32),
    /// `Item::Break` at this index of [`InlineContent::items`].
    Break(u32),
}

impl PieceKind {
    /// The inline box the piece belongs to (its own box for edges).
    pub fn owner(self, ic: &InlineContent, atoms: &[Atom]) -> Option<u32> {
        match self {
            PieceKind::Text { run, .. } => ic.texts[run as usize].parent,
            PieceKind::Start(b) | PieceKind::End(b) => Some(b),
            PieceKind::Atomic(a) => atoms[a as usize].parent,
            PieceKind::Float(i) | PieceKind::Abs(i) | PieceKind::Break(i) => ic.item_parent(i),
        }
    }
}

/// A line-breaking unit.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Piece {
    pub kind: PieceKind,
    pub width: f32,
    pub trail: f32,
    pub break_before: bool,
    pub break_after: bool,
    pub wrap_after: Wrap,
    /// Placed x (content-box coordinates).
    pub x: f32,
    /// Trailing spaces hang at the end of the line (excluded from the fragment).
    pub trim: bool,
    /// Bidi level.
    pub level: u8,
    placed: bool,
}

impl Piece {
    fn new(kind: PieceKind, width: f32, level: u8) -> Piece {
        Piece {
            kind,
            width,
            trail: 0.0,
            break_before: false,
            break_after: false,
            wrap_after: Wrap::None,
            x: 0.0,
            trim: false,
            level,
            placed: false,
        }
    }

    /// Width of the spaces hanging at the end of a line that ends with this
    /// piece after one with `before` of them: closing an inline box, a float
    /// and an out-of-flow box leave them at the end.
    fn hang(&self, before: f32) -> f32 {
        match self.kind {
            PieceKind::End(_) | PieceKind::Float(_) | PieceKind::Abs(_) => before,
            _ => self.trail,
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
    /// Height of the ruby annotation above the base.
    annotation: f32,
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
    /// Nothing on it makes a line: its inline boxes have a place, no height.
    pub phantom: bool,
}

/// Result of the last full layout of an IFC.
#[derive(Debug, Default)]
pub(crate) struct InlineResult {
    pub pieces: Vec<Piece>,
    pub atoms: Vec<Atom>,
    pub lines: Vec<LineOut>,
    /// Visual order: for line `l`, `visual[l.start..l.end]` are piece
    /// indices left to right. Empty = logical order (no bidi).
    pub visual: Vec<u32>,
    /// Per line: baseline-shift deltas of line-box-aligned boxes
    /// (`vertical-align: top/bottom`); empty when there are none.
    pub edge_deltas: Vec<Vec<(u32, f32)>>,
    /// Cumulative relative offset per inline box; empty when none is positioned.
    pub box_rel: Vec<(f32, f32)>,
    /// Absolutely positioned boxes laid out against inline containing blocks.
    pub inline_hoisted: Vec<NodeId>,
    /// Lines stopped at `-webkit-line-clamp` with content left over: the
    /// last line ends in an ellipsis.
    pub clamped: bool,
    /// `text-box-trim` removed this much above the first line: the lines
    /// (laid out from 0) are drawn this much higher.
    pub trim_start: f32,
}

impl InlineResult {
    /// The piece index at visual position `k`.
    pub fn visual_at(&self, k: usize) -> usize {
        if self.visual.is_empty() {
            k
        } else {
            self.visual[k] as usize
        }
    }

    /// Baseline-shift delta for content whose innermost box is `parent` on `line`.
    pub fn delta(&self, ic: &InlineContent, line: usize, parent: Option<u32>) -> f32 {
        if self.edge_deltas.is_empty() {
            return 0.0;
        }
        delta_of(&self.edge_deltas[line], ic.edge_root(parent))
    }

    /// Relative offset of content whose innermost box is `parent`.
    pub fn rel(&self, parent: Option<u32>) -> (f32, f32) {
        match parent {
            Some(b) if !self.box_rel.is_empty() => self.box_rel[b as usize],
            _ => (0.0, 0.0),
        }
    }
}

fn delta_of(deltas: &[(u32, f32)], root: Option<u32>) -> f32 {
    match root {
        Some(r) => deltas
            .iter()
            .find(|(b, _)| *b == r)
            .map_or(0.0, |(_, d)| *d),
        None => 0.0,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Sizing {
    /// With the content height when definite: percentage heights of atomic
    /// inlines resolve against it, and with them the widths of images.
    Min(Option<f32>),
    Max(Option<f32>),
    /// Content width and height.
    Definite(f32, Option<f32>),
}

impl Sizing {
    fn basis(self) -> Option<f32> {
        match self {
            Sizing::Definite(w, _) => Some(w),
            _ => None,
        }
    }

    fn height(self) -> Option<f32> {
        let (Sizing::Min(h) | Sizing::Max(h) | Sizing::Definite(_, h)) = self;
        h
    }
}

fn lp(v: LengthPercentage, basis: Option<f32>) -> f32 {
    v.resolve(basis.unwrap_or(0.0))
}

fn lpa(v: LengthPercentageAuto, basis: Option<f32>) -> f32 {
    v.resolve(basis.unwrap_or(0.0)).unwrap_or(0.0)
}

pub(crate) fn input(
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
    let calc = |v, b| tree.resolve_calc_value(v, b);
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
        Sizing::Definite(w, _) => (
            AvailableSpace::Definite((w - margin.left - margin.right).max(0.0)),
            RunMode::PerformLayout,
        ),
        Sizing::Min(_) => (AvailableSpace::MinContent, RunMode::ComputeSize),
        Sizing::Max(_) => (AvailableSpace::MaxContent, RunMode::ComputeSize),
    };
    let out = tree.compute_node(
        node,
        input(
            taffy::Size::NONE,
            taffy::Size {
                width: basis,
                height: sizing.height(),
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
    // An inline block that clips sits on its bottom edge; other atoms and
    // buttons keep their baseline. (Not `taffy.overflow`, which also stands
    // for other independent formatting contexts.)
    let scrolls = |o: Overflow| !matches!(o, Overflow::Visible | Overflow::Clip);
    let button = n.center_content || matches!(&n.kind, BoxKind::Kept(k) if k.button);
    let clips = n.style.display == lumen_common::style::Display::InlineBlock
        && !button
        && (scrolls(n.style.overflow_x) || scrolls(n.style.overflow_y));
    let annotation = match n.ruby {
        Some(r) if !r.under => n
            .children
            .first()
            .map_or(0.0, |&c| tree.node(c).layout.size.height),
        _ => 0.0,
    };
    let baseline = match &n.kind {
        _ if n.ruby.is_some_and(|r| r.under) => out.baselines.first,
        BoxKind::Replaced(_) => None,
        BoxKind::Control(_) => out.baselines.first,
        _ if clips => None,
        _ if button => out.baselines.last.or(out.baselines.first),
        BoxKind::Inline(_) | BoxKind::Block => out.baselines.last,
        BoxKind::Kept(k) if k.outside == Outside::Block => out.baselines.last,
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
        annotation,
        valign: n.style.vertical_align,
        candidates: out.oof_candidates,
    }
}

/// Physical left/right widths (margin + border + padding) of an inline box.
fn side_widths(b: &InlineBox, basis: Option<f32>) -> (f32, f32) {
    let s = &b.style;
    (
        lpa(s.margin.left, basis) + s.border_width.left + lp(s.padding.left, basis),
        lpa(s.margin.right, basis) + s.border_width.right + lp(s.padding.right, basis),
    )
}

/// Inline-axis start/end widths of an inline box (by its own direction).
fn box_edges(b: &InlineBox, basis: Option<f32>) -> (f32, f32) {
    let (left, right) = side_widths(b, basis);
    let (start, end) = if b.rtl { (right, left) } else { (left, right) };
    (
        if b.start_edge { start } else { 0.0 },
        if b.end_edge { end } else { 0.0 },
    )
}

/// Turn the content into line-breaking pieces, measuring atomics/floats for `sizing`.
fn build_pieces(
    tree: &mut BoxTree,
    ic: &InlineContent,
    sizing: Sizing,
    atoms: &mut Vec<Atom>,
) -> Vec<Piece> {
    let basis = sizing.basis();
    // Exact: one piece per non-text item and per text segment.
    let count = ic
        .items
        .iter()
        .map(|item| match *item {
            Item::Text(r) => ic.texts[r as usize].segs.len(),
            _ => 1,
        })
        .sum();
    let mut pieces: Vec<Piece> = Vec::with_capacity(count);
    // Moves the preceding break opportunity after a "transparent" piece.
    fn transparent(pieces: &mut [Piece], mut p: Piece) -> Piece {
        if let Some(last) = pieces.last_mut() {
            p.break_after = last.break_after;
            p.wrap_after = last.wrap_after;
            last.break_after = false;
            last.wrap_after = Wrap::None;
        }
        p
    }
    for (idx, item) in ic.items.iter().enumerate() {
        let level = ic.levels.get(idx).copied().unwrap_or(0);
        let item_index = idx as u32;
        match *item {
            Item::Text(r) => {
                for (si, seg) in ic.texts[r as usize].segs.iter().enumerate() {
                    let mut p = Piece::new(
                        PieceKind::Text {
                            run: r,
                            seg: si as u32,
                        },
                        seg.width,
                        level,
                    );
                    p.trail = seg.trail;
                    p.break_after = seg.break_after;
                    p.wrap_after = seg.wrap_after;
                    pieces.push(p);
                }
            }
            Item::Start(b) => {
                let (start, _) = box_edges(&ic.boxes[b as usize], basis);
                pieces.push(Piece::new(PieceKind::Start(b), start, level));
            }
            Item::End(b) => {
                let (_, end) = box_edges(&ic.boxes[b as usize], basis);
                let p = transparent(&mut pieces, Piece::new(PieceKind::End(b), end, level));
                pieces.push(p);
            }
            Item::Atomic { node, parent } => {
                let atom = measure_atom(tree, node, parent, sizing);
                let wraps = parent
                    .map_or(ic.white_space, |b| ic.boxes[b as usize].style.white_space)
                    .wraps();
                let ruby = tree.node(node).ruby;
                let mut p = Piece::new(
                    PieceKind::Atomic(atoms.len() as u32),
                    atom.size.width + atom.margin.left + atom.margin.right,
                    level,
                );
                // The opportunity before an atomic precedes the opening
                // edges of the inline boxes it starts (their padding moves
                // to the next line with it, as in Chrome).
                if wraps && ruby.is_none_or(|r| r.break_before) {
                    let opening = pieces
                        .iter()
                        .rev()
                        .take_while(|q| matches!(q.kind, PieceKind::Start(_)))
                        .count();
                    match pieces.len().checked_sub(opening) {
                        Some(k) if opening > 0 => pieces[k].break_before = true,
                        _ => p.break_before = true,
                    }
                }
                p.break_after = wraps && ruby.is_none_or(|r| r.break_after);
                atoms.push(atom);
                pieces.push(p);
            }
            Item::Float { node, parent } => {
                // Floats take no inline space; intrinsic sizing needs their width.
                let width = match sizing {
                    Sizing::Definite(..) => 0.0,
                    _ => {
                        let a = measure_atom(tree, node, parent, sizing);
                        a.size.width + a.margin.left + a.margin.right
                    }
                };
                let p = transparent(
                    &mut pieces,
                    Piece::new(PieceKind::Float(item_index), width, level),
                );
                pieces.push(p);
            }
            Item::Abs { .. } => {
                let p = transparent(
                    &mut pieces,
                    Piece::new(PieceKind::Abs(item_index), 0.0, level),
                );
                pieces.push(p);
            }
            Item::Break { .. } => pieces.push(Piece::new(PieceKind::Break(item_index), 0.0, level)),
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
fn min_content(tree: &mut BoxTree, ic: &InlineContent, height: Option<f32>) -> f32 {
    let mut atoms = Vec::new();
    let pieces = build_pieces(tree, ic, Sizing::Min(height), &mut atoms);
    let mut best = 0.0f32;
    let mut cur = indent(ic, None).max(0.0);
    let mut trail = 0.0f32;
    for (i, p) in pieces.iter().enumerate() {
        if i > 0
            && (pieces[i - 1].break_after
                || p.break_before
                || pieces[i - 1].wrap_after == Wrap::Anywhere)
        {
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
            _ => {
                cur += p.width;
                trail = p.hang(trail);
            }
        }
    }
    layout_unit_ceil(best.max(cur - trail))
}

/// Max-content inline size: the widest forced line.
fn max_content(tree: &mut BoxTree, ic: &InlineContent, height: Option<f32>) -> f32 {
    let mut atoms = Vec::new();
    let pieces = build_pieces(tree, ic, Sizing::Max(height), &mut atoms);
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
            _ => {
                cur += p.width;
                trail = p.hang(trail);
            }
        }
    }
    layout_unit_ceil(best.max(cur - trail))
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
    let t: &BoxTree = tree;
    let style = &t.node(id).taffy;
    let calc = |v, b| t.resolve_calc_value(v, b);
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
    // The percentage basis for atomic heights. An anonymous box is skipped
    // (CSS 2 §9.2.1.1): its parent's basis applies (w3schools' consent
    // iframe, `height: 100%` beside a fixed backdrop sibling).
    let content_h = match known.height {
        Some(h) => Some((h - pb.height).max(0.0)),
        None if t.node(id).dom.is_none() => inputs.parent_size.height,
        None => None,
    };

    let border_w = match known.width {
        Some(w) => w,
        None => {
            let content = match inputs.available_space.width {
                AvailableSpace::Definite(a) => {
                    let a = (a - pb.width).max(0.0);
                    let max = max_content(tree, ic, content_h);
                    if max <= a {
                        max
                    } else {
                        a.max(min_content(tree, ic, content_h))
                    }
                }
                AvailableSpace::MinContent => min_content(tree, ic, content_h),
                AvailableSpace::MaxContent => max_content(tree, ic, content_h),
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
    // (Margins may collapse through a box without height.)
    if inputs.run_mode == RunMode::ComputeSize
        && let Some(height) = known.height.map(|h| h.max(pb.height))
        && height > 0.0
    {
        return LayoutOutput::from_outer_size(taffy::Size {
            width: border_w,
            height,
        });
    }

    let perform = inputs.run_mode == RunMode::PerformLayout;
    let mut candidates = OofCandidates::new();
    let lines = match ctx {
        Some(ctx) if !is_scroll => {
            let mut lines = layout_lines(
                tree,
                id,
                ic,
                content_w,
                content_h,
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
                content_h,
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
    // (Floats that end above make no difference at all: the lines are the same
    // to the last bit wherever the box is, see `crate::keep`.)
    if !ctx.has_active_floats(y + inset.top) {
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

/// Most lines `text-wrap: balance` evens out (Chrome's limit); longer
/// paragraphs wrap normally.
const BALANCE_MAX_LINES: usize = 6;

/// The last lines of a paragraph `text-wrap: pretty` looks at.
const PRETTY_LINES: usize = 4;

/// The pieces `text-wrap: balance` and `pretty` begin lines at, other than
/// where the width asks for it (ascending; empty: lines break normally).
/// Neither applies with floats beside the lines, `::first-line` and
/// `line-clamp`.
///
/// Both keep the number of lines and take the breaks with the least sum of
/// the squares of what the lines leave free, as Chrome does (measured):
/// `balance` over all lines of the first paragraph (up to a `<br>`), `pretty`
/// over the last lines of each that would end in a short single word, the
/// last one not counted but of two words at least.
fn planned_breaks(
    ic: &InlineContent,
    pieces: &[Piece],
    content_w: f32,
    first_indent: f32,
    floats: bool,
) -> Vec<usize> {
    let mut plan = Vec::new();
    let balance = match ic.wrap_style {
        TextWrapStyle::Balance => true,
        TextWrapStyle::Pretty => false,
        TextWrapStyle::Auto | TextWrapStyle::Stable => return plan,
    };
    if !ic.white_space.wraps()
        || floats
        || ic.first_line.is_some()
        || ic.line_clamp > 0
        || pieces.iter().any(|p| matches!(p.kind, PieceKind::Float(_)))
    {
        return plan;
    }
    let mut from = 0;
    while from < pieces.len() {
        let end = pieces[from..]
            .iter()
            .position(|p| matches!(p.kind, PieceKind::Break(_)))
            .map_or(pieces.len(), |i| from + i + 1);
        let indent = if from == 0 { first_indent } else { 0.0 };
        plan_paragraph(pieces, (from, end), (content_w, indent), balance, &mut plan);
        if balance {
            break;
        }
        from = end;
    }
    plan
}

/// [`planned_breaks`] of the paragraph `from..end`.
fn plan_paragraph(
    pieces: &[Piece],
    (from, end): (usize, usize),
    (content_w, indent): (f32, f32),
    balance: bool,
    plan: &mut Vec<usize>,
) {
    let opportunity =
        |j: usize| j > from && j < end && (pieces[j - 1].break_after || pieces[j].break_before);
    // The width of a line of these pieces, without the spaces at its end.
    let width = |a: usize, b: usize| {
        let (mut w, mut hang) = (0.0f32, 0.0f32);
        for p in &pieces[a..b] {
            hang = p.hang(hang);
            w += p.width;
        }
        w - hang
    };
    let room = |a: usize| content_w - if a == from { indent } else { 0.0 };
    // Where a line from `a` ends normally.
    let greedy = |a: usize| {
        let (mut w, mut hang, mut last) = (0.0f32, 0.0f32, None);
        for (j, p) in pieces.iter().enumerate().take(end).skip(a) {
            if j > a && opportunity(j) {
                last = Some(j);
            }
            hang = p.hang(hang);
            if p.width - p.trail > 0.0 && w + p.width - hang > room(a) + EPS {
                // (`None`: a word wider than the line.)
                return last;
            }
            w += p.width;
        }
        Some(end)
    };
    let mut starts = vec![from];
    while let Some(next) = greedy(starts[starts.len() - 1])
        && next < end
    {
        starts.push(next);
        if balance && starts.len() > BALANCE_MAX_LINES {
            return;
        }
    }
    let last = starts[starts.len() - 1];
    if starts.len() < 2 || greedy(last).is_none() {
        return;
    }
    let words = |a: usize| 1 + (a + 1..end).filter(|&j| opportunity(j)).count();
    let lines = if balance {
        starts.len()
    } else if words(last) == 1 && width(last, end) < content_w / 3.0 {
        starts.len().min(PRETTY_LINES)
    } else {
        return;
    };
    let first = starts[starts.len() - lines];
    let places: Vec<usize> = std::iter::once(first)
        .chain((first + 1..end).filter(|&j| opportunity(j)))
        .collect();
    // From the last line up: the least cost of the lines from each place on,
    // and where the first of them ends. Of equal ones that is the furthest.
    let mut best: Vec<(f32, usize)> = places
        .iter()
        .map(|&a| {
            let free = room(a) - width(a, end);
            let cost = if free < -EPS || !balance && words(a) < 2 {
                f32::INFINITY
            } else if balance {
                free * free
            } else {
                0.0
            };
            (cost, end)
        })
        .collect();
    let mut ends: Vec<Vec<usize>> = Vec::with_capacity(lines);
    for _ in 1..lines {
        ends.push(best.iter().map(|b| b.1).collect());
        let below = best;
        best = (0..places.len())
            .map(|i| {
                let mut found = (f32::INFINITY, end);
                for (k, &b) in places.iter().enumerate().skip(i + 1) {
                    let free = room(places[i]) - width(places[i], b);
                    if free < -EPS {
                        break;
                    }
                    let cost = free * free + below[k].0;
                    // (Rounding: widths are sums.)
                    if cost.is_finite() && cost <= found.0 * (1.0 + 1e-5) {
                        found = (cost, b);
                    }
                }
                found
            })
            .collect();
    }
    if !best[0].0.is_finite() {
        return;
    }
    ends.push(best.iter().map(|b| b.1).collect());
    let mut at = 0;
    for ends in ends.iter().rev() {
        let next = ends[at];
        let Some(k) = places.iter().position(|&p| p == next) else {
            break;
        };
        plan.push(next);
        at = k;
    }
}

/// Everything `place_float` needs besides the float itself.
struct FloatEnv<'a, 'b> {
    id: NodeId,
    content_w: f32,
    /// The definite content height (percentage basis), if there is one.
    content_h: Option<f32>,
    inset: taffy::Rect<f32>,
    run_mode: RunMode,
    ctx: &'a mut BlockContext<'b>,
    candidates: &'a mut OofCandidates,
}

/// Place a float that occurs in inline content at content-box y `y`.
/// With `max_width`, a float whose margin box is wider is not placed
/// (returns `false`): it does not fit beside the line's content.
fn place_float(
    tree: &mut BoxTree,
    env: &mut FloatEnv<'_, '_>,
    node: NodeId,
    y: f32,
    max_width: Option<f32>,
) -> bool {
    let content_w = env.content_w;
    let (margin, border, padding) = edges(tree, node, Some(content_w));
    let avail = (content_w - margin.left - margin.right).max(0.0);
    let mut out = tree.compute_node(
        node,
        input(
            taffy::Size::NONE,
            taffy::Size {
                width: Some(content_w),
                height: env.content_h,
            },
            taffy::Size {
                width: AvailableSpace::Definite(avail),
                height: AvailableSpace::MaxContent,
            },
            env.run_mode,
        ),
        None,
    );
    let margin_box = taffy::Size {
        width: out.size.width + margin.left + margin.right,
        height: out.size.height + margin.top + margin.bottom,
    };
    if max_width.is_some_and(|m| margin_box.width > m + EPS) {
        return false;
    }
    let style = &tree.node(node).taffy;
    let direction = match style.float {
        taffy::Float::Right => taffy::FloatDirection::Right,
        _ => taffy::FloatDirection::Left,
    };
    let pos = env.ctx.place_floated_box(
        u64::from(node),
        margin_box,
        y + env.inset.top,
        direction,
        style.clear,
        false,
    );
    let rel = relative_offset(tree, node, content_w, env.content_h);
    let location = taffy::Point {
        x: pos.x + margin.left + rel.x,
        y: pos.y + margin.top + rel.y,
    };
    if env.run_mode == RunMode::PerformLayout {
        let order = child_order(tree, env.id, node);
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
        env.candidates.append(&mut out.oof_candidates);
    }
    true
}

fn child_order(tree: &BoxTree, parent: NodeId, child: NodeId) -> u32 {
    tree.node(parent)
        .children
        .iter()
        .position(|&c| c == child)
        .unwrap_or(0) as u32
}

/// Vertical extent of one line relative to its root baseline (y down).
/// Records each atom's final baseline shift and the deltas of
/// line-box-aligned (`top`/`bottom`) inline boxes. Ruby annotations may
/// stick out by `room` above the line. Returns `(top, bottom)`.
#[allow(clippy::too_many_arguments)]
fn line_extent(
    ic: &InlineContent,
    texts: &[TextRun],
    strut: FontInfo,
    pieces: &[Piece],
    atoms: &mut [Atom],
    shifts: &mut [f32],
    stamp: &mut [u32],
    line_no: u32,
    room: f32,
    deltas: &mut Vec<(u32, f32)>,
) -> (f32, f32) {
    // The line height quirk: inline boxes (the root one included) holding
    // no text or line break on this line, without vertical borders or
    // padding, do not contribute to the line height. A break directly in
    // the root box only counts on a line of its own, spaces that collapse
    // at the end of a line do not count either.
    let solid = |p: &Piece| match p.kind {
        PieceKind::Text { run, seg } => {
            let run = &texts[run as usize];
            let seg = run.segs[seg as usize];
            seg.ws_start > seg.start || !run.style.white_space.collapses_spaces()
        }
        PieceKind::Atomic(_) => true,
        _ => false,
    };
    let counted = match ic.quirks {
        true => pieces
            .iter()
            .rposition(solid)
            .map_or(pieces.len(), |i| i + 1),
        false => pieces.len(),
    };
    let text_like = |p: &Piece| matches!(p.kind, PieceKind::Text { .. } | PieceKind::Break(_));
    let root_counts = !ic.quirks
        || ic.list_item
        || pieces[..counted]
            .iter()
            .any(|p| text_like(p) && p.kind.owner(ic, atoms).is_none());
    let (mut top, mut bottom) = if root_counts {
        (-strut.above(), strut.below())
    } else {
        (0.0, 0.0)
    };
    // Subtrees aligned to the line box: (root, above, below) relative to the root's baseline.
    let mut subs: Vec<(u32, f32, f32)> = Vec::new();
    let mut include = |root: Option<u32>, shift: f32, above: f32, below: f32| match root {
        None => {
            top = top.min(-shift - above);
            bottom = bottom.max(-shift + below);
        }
        Some(r) => {
            let rel = shift - ic.boxes[r as usize].shift;
            match subs.iter_mut().find(|s| s.0 == r) {
                Some(s) => {
                    s.1 = s.1.max(rel + above);
                    s.2 = s.2.max(below - rel);
                }
                None => subs.push((r, rel + above, below - rel)),
            }
        }
    };
    let mut edge_aligned: Vec<u32> = Vec::new();
    for (i, p) in pieces.iter().enumerate() {
        // (With the quirk what a box holds counts for it, not for those around it.)
        let mut counts = !ic.quirks || text_like(p);
        let mut b = p.kind.owner(ic, atoms);
        while let Some(x) = b {
            if stamp[x as usize] == line_no {
                break;
            }
            let bx = &ic.boxes[x as usize];
            b = bx.parent;
            let holds = std::mem::replace(&mut counts, !ic.quirks);
            if !holds && !has_vertical_edges(&bx.style) {
                continue;
            }
            stamp[x as usize] = line_no;
            include(bx.edge_root, bx.shift, bx.font.above(), bx.font.below());
        }
        match p.kind {
            PieceKind::Text { run, seg } if i < counted => {
                let r = &texts[run as usize];
                let f = if ic.tight { r.font().tight() } else { r.font() };
                include(ic.edge_root(r.parent), r.shift, f.above(), f.below());
                if let Some(fallbacks) = &r.fallbacks {
                    let seg = r.segs[seg as usize];
                    for f in &fallbacks.0 {
                        if f.start < seg.end && f.end > seg.start {
                            include(ic.edge_root(r.parent), r.shift, f.above, f.below);
                        }
                    }
                }
            }
            PieceKind::Atomic(a) => {
                let atom = &atoms[a as usize];
                let (above, below) = atom.above_below();
                let (pf, ps) = ic.parent_font(atom.parent, strut);
                let root = ic.edge_root(atom.parent);
                let shift = match atom.valign {
                    VerticalAlign::Top | VerticalAlign::Bottom if root.is_none() => {
                        edge_aligned.push(a);
                        continue;
                    }
                    VerticalAlign::Baseline | VerticalAlign::Top | VerticalAlign::Bottom => ps,
                    VerticalAlign::Sub => ps - (pf.font_size / 5.0 + 1.0),
                    VerticalAlign::Super => ps + pf.font_size / 3.0 + 1.0,
                    VerticalAlign::Px(v) => ps + v,
                    VerticalAlign::Middle => ps + pf.x_height / 2.0 - (above - below) / 2.0,
                    VerticalAlign::BaselineMiddle => ps - (above - below) / 2.0,
                    VerticalAlign::TextTop => ps + pf.ascent - above,
                    VerticalAlign::TextBottom => ps - pf.descent + below,
                };
                shifts[a as usize] = shift;
                include(root, shift, above - atom.annotation.min(room), below);
            }
            _ => {}
        }
    }
    deltas.clear();
    for (r, above, below) in subs {
        let h = above + below;
        let at_top = ic.boxes[r as usize].style.vertical_align == VerticalAlign::Top;
        if bottom - top < h {
            if at_top {
                bottom = top + h;
            } else {
                top = bottom - h;
            }
        }
        let baseline_y = if at_top { top + above } else { bottom - below };
        deltas.push((r, -baseline_y - ic.boxes[r as usize].shift));
    }
    if !deltas.is_empty() {
        for p in pieces {
            if let PieceKind::Atomic(a) = p.kind
                && let Some(root) = ic.edge_root(atoms[a as usize].parent)
            {
                shifts[a as usize] += delta_of(deltas, Some(root));
            }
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

/// Whether an inline box has top or bottom borders or padding (such boxes
/// keep their line height in quirks mode).
fn has_vertical_edges(style: &ComputedStyle) -> bool {
    let border =
        |w: f32, s: BorderStyle| w > 0.0 && !matches!(s, BorderStyle::None | BorderStyle::Hidden);
    let padded = |p: &LengthPercentage| !matches!(p, LengthPercentage::Px(v) if *v == 0.0);
    border(style.border_width.top, style.border_style.top)
        || border(style.border_width.bottom, style.border_style.bottom)
        || padded(&style.padding.top)
        || padded(&style.padding.bottom)
}

fn is_content(p: &Piece) -> bool {
    match p.kind {
        PieceKind::Text { .. } | PieceKind::Atomic(_) | PieceKind::Break { .. } => true,
        PieceKind::Start(_) | PieceKind::End(_) => p.width != 0.0,
        PieceKind::Float { .. } | PieceKind::Abs { .. } => false,
    }
}

/// Cumulative `position: relative` offsets of the inline boxes.
fn box_offsets(ic: &InlineContent, content_w: f32, content_h: Option<f32>) -> Vec<(f32, f32)> {
    let mut out: Vec<(f32, f32)> = Vec::with_capacity(ic.boxes.len());
    for b in &ic.boxes {
        let (px, py) = b.parent.map_or((0.0, 0.0), |p| out[p as usize]);
        let s = &b.style;
        let (dx, dy) = if s.position == lumen_common::style::Position::Relative
            || s.position == lumen_common::style::Position::Sticky
        {
            let left = s.inset.left.resolve(content_w);
            let right = s.inset.right.resolve(content_w);
            // Percentages of an auto-height containing block behave as `auto`.
            let vertical = |v: LengthPercentageAuto| match v {
                LengthPercentageAuto::Percent(_) if content_h.is_none() => None,
                v => v.resolve(content_h.unwrap_or(0.0)),
            };
            let top = vertical(s.inset.top);
            let bottom = vertical(s.inset.bottom);
            (
                left.or(right.map(|r| -r)).unwrap_or(0.0),
                top.or(bottom.map(|b| -b)).unwrap_or(0.0),
            )
        } else {
            (0.0, 0.0)
        };
        out.push((px + dx, py + dy));
    }
    out
}

/// What `text-box-trim: trim-start` removes above `line`.
pub(crate) fn over_trim(ic: &InlineContent, line: &LineOut) -> f32 {
    let strut = ic.strut;
    let over = match ic.text_box_edge.unwrap_or_default().0 {
        TextEdgeOver::Text => strut.ascent,
        TextEdgeOver::Cap => strut.cap_height,
        TextEdgeOver::Ex => strut.x_height,
    };
    line.baseline - over - line.top
}

/// The `text-box-trim` amounts above the first and below the last line of
/// these lines: from the line box edge to the root inline
/// font's `text-box-edge` (`cap`: its cap height; `alphabetic`: the
/// baseline; `text`/`auto`: its ascent/descent).
fn text_box_trims(ic: &InlineContent, lines: &[LineOut]) -> (f32, f32) {
    let (Some(first), Some(last), true) = (lines.first(), lines.last(), ic.trim != (false, false))
    else {
        return (0.0, 0.0);
    };
    let (_, under) = ic.text_box_edge.unwrap_or_default();
    let strut = ic.strut;
    let start = if ic.trim.0 { over_trim(ic, first) } else { 0.0 };
    let end = if ic.trim.1 {
        let u = match under {
            TextEdgeUnder::Text => strut.descent,
            TextEdgeUnder::Alphabetic => 0.0,
        };
        last.top + last.height - (last.baseline + u)
    } else {
        0.0
    };
    (start, end)
}

/// The nearest positioned inline box at or above `parent`.
fn positioned_ancestor(ic: &InlineContent, mut parent: Option<u32>) -> Option<u32> {
    while let Some(p) = parent {
        if ic.boxes[p as usize].positioned {
            return Some(p);
        }
        parent = ic.boxes[p as usize].parent;
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn layout_lines(
    tree: &mut BoxTree,
    id: NodeId,
    ic: &mut InlineContent,
    content_w: f32,
    content_h: Option<f32>,
    inset: taffy::Rect<f32>,
    run_mode: RunMode,
    ctx: &mut BlockContext<'_>,
    candidates: &mut OofCandidates,
) -> Lines {
    let perform = run_mode == RunMode::PerformLayout;
    ctx.apply_content_box_inset(FloatInsets::new(inset.left, inset.right));
    let mut atoms = Vec::new();
    let mut pieces = build_pieces(tree, ic, Sizing::Definite(content_w, content_h), &mut atoms);
    let n = pieces.len();
    // `::first-line`: line 0 is broken with the first-line runs' widths.
    let normal_widths: Option<Vec<(f32, f32)>> = ic.first_line.as_ref().map(|fl| {
        let normal = pieces.iter().map(|p| (p.width, p.trail)).collect();
        for p in &mut pieces {
            if let PieceKind::Text { run, seg } = p.kind {
                let s = fl.texts[run as usize].segs[seg as usize];
                p.width = s.width;
                p.trail = s.trail;
            }
        }
        normal
    });
    let rtl = ic.direction == Direction::Rtl;
    let bidi = !ic.levels.is_empty();
    let first_indent = indent(ic, Some(content_w));
    let planned = planned_breaks(
        ic,
        &pieces,
        content_w,
        first_indent,
        ctx.has_active_floats(inset.top),
    );
    let mut shifts = vec![0.0f32; atoms.len()];
    let mut stamp = vec![u32::MAX; ic.boxes.len()];
    let box_rel = if ic.has_rel_boxes {
        box_offsets(ic, content_w, content_h)
    } else {
        Vec::new()
    };
    let rel_of = |parent: Option<u32>| match parent {
        Some(b) if !box_rel.is_empty() => box_rel[b as usize],
        _ => (0.0, 0.0),
    };
    let mut lines: Vec<LineOut> = Vec::new();
    let mut visual: Vec<u32> = Vec::new();
    let mut edge_deltas: Vec<Vec<(u32, f32)>> = Vec::new();
    let mut deltas: Vec<(u32, f32)> = Vec::new();
    let mut deferred: Vec<NodeId> = Vec::new();
    // Abspos boxes whose containing block is an inline box: (box, candidate).
    let mut inline_cb: Vec<(u32, OofCandidate)> = Vec::new();
    let mut first_baseline = None;
    let mut last_baseline = None;
    let mut y = 0.0f32;
    let mut first_line = true;
    let mut i = 0usize;
    let mut env = FloatEnv {
        id,
        content_w,
        content_h,
        inset,
        run_mode,
        ctx,
        candidates,
    };

    let mut clamped = false;
    while i < n {
        let line_no = lines.len();
        if ic.line_clamp > 0 && line_no == ic.line_clamp as usize {
            clamped = pieces[i..].iter().any(|p| {
                matches!(p.kind, PieceKind::Text { .. } | PieceKind::Atomic(_))
                    && p.width - p.trail > 0.0
            });
            break;
        }
        let strut = ic.strut_for(line_no);
        let strut_h = strut.line_height.max(strut.ascent + strut.descent);
        let mut after = None;
        let mut attempts = 0;
        let (end, slot, avail, forced) = loop {
            let (mut slot, slot_y) = find_slot(env.ctx, y, strut_h, inset, content_w, after);
            y = slot_y;
            let ind = if first_line { first_indent } else { 0.0 };
            let mut avail = slot.width - ind;
            let mut w = 0.0f32;
            let mut hang = 0.0f32;
            let mut last_bp: Option<usize> = None;
            // `overflow-wrap` opportunity, used when the line has no other.
            let mut last_wrap: Option<usize> = None;
            let mut j = i;
            let mut forced = false;
            let end = loop {
                if j == n {
                    break n;
                }
                if j > i && !planned.is_empty() && planned.contains(&j) {
                    break j;
                }
                if j > i && (pieces[j - 1].break_after || pieces[j].break_before) {
                    last_bp = Some(j);
                } else if j > i && pieces[j - 1].wrap_after != Wrap::None {
                    last_wrap = Some(j);
                }
                let p = pieces[j];
                hang = p.hang(hang);
                // A piece of only hanging spaces never moves to the next
                // line: after an atomic inline wider than the line, the
                // space before the next one hangs instead of making an
                // empty line (Steam's cookie buttons sat 14 px apart).
                if let Some(bp) = last_bp.or(last_wrap)
                    && p.width - p.trail > 0.0
                    && w + p.width - hang > avail + EPS
                {
                    break bp;
                }
                match p.kind {
                    PieceKind::Break { .. } => {
                        forced = true;
                        // Inline boxes that end right after it end on its line.
                        let ends = |p: &&Piece| matches!(p.kind, PieceKind::End(_));
                        break j + 1 + pieces[j + 1..].iter().take_while(ends).count();
                    }
                    PieceKind::Float(item) if !pieces[j].placed => {
                        let node = ic.item_node(item);
                        // The unbreakable content continuing after the float decides
                        // whether its anchor stays on this line (the spaces
                        // before it hang when nothing does).
                        let mut follow = 0.0f32;
                        let mut follow_trail = hang;
                        let mut k = j + 1;
                        while k < n && !(pieces[k - 1].break_after || pieces[k].break_before) {
                            follow += pieces[k].width;
                            follow_trail = pieces[k].hang(follow_trail);
                            k += 1;
                        }
                        let anchor_moves =
                            last_bp.is_some() && w + follow - follow_trail > avail + EPS;
                        if !anchor_moves {
                            pieces[j].placed = true;
                            let room = (w > 0.0).then_some((avail - w).max(0.0));
                            if place_float(tree, &mut env, node, y, room) {
                                slot = find_slot(env.ctx, y, strut_h, inset, content_w, None).0;
                                avail = slot.width - ind;
                            } else {
                                // Does not fit beside the line's content: below it.
                                deferred.push(node);
                            }
                        }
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
        if let Some(normal) = &normal_widths
            && line_no == 0
        {
            for (p, &(w, t)) in pieces[end..].iter_mut().zip(&normal[end..]) {
                p.width = w;
                p.trail = t;
            }
        }
        let texts = ic.texts_for(line_no);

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
                    let s = texts[run as usize].segs[seg as usize];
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
            deltas.clear();
            (0.0, 0.0)
        } else {
            line_extent(
                ic,
                texts,
                strut,
                &pieces[i..end],
                &mut atoms,
                &mut shifts,
                &mut stamp,
                line_no as u32,
                if first_line { inset.top } else { 0.0 },
                &mut deltas,
            )
        };
        let height = bottom - top;
        let baseline = y - top;
        // A line taller than its strut (a tall inline-block) avoids every
        // float beside its whole height (CSS 2 §9.5, as Chrome): take the
        // slot for that height when it is narrower and the content still
        // fits there.
        let (slot, avail) = if height > strut_h + EPS && env.ctx.has_active_floats(y + inset.top) {
            let (tall, tall_y) = find_slot(env.ctx, y, height, inset, content_w, None);
            let tall_avail = tall.width - ind;
            let narrower = (tall.x - slot.x).abs() > EPS || tall.width < slot.width - EPS;
            if tall_y <= y + EPS && narrower && used <= tall_avail + EPS {
                (tall, tall_avail)
            } else {
                (slot, avail)
            }
        } else {
            (slot, avail)
        };

        // Horizontal alignment (`start`/`end` follow `direction`).
        let free = (avail - used).max(0.0);
        let mut extra = 0.0;
        let start_offset = if rtl { free } else { 0.0 };
        let offset = match ic.text_align {
            // Content that does not fit sticks out at the end of the line.
            _ if rtl && used > avail => avail - used,
            TextAlign::Left | TextAlign::WebkitLeft => 0.0,
            TextAlign::Right | TextAlign::WebkitRight => free,
            TextAlign::Start => start_offset,
            TextAlign::End => free - start_offset,
            TextAlign::Center | TextAlign::WebkitCenter => free / 2.0,
            TextAlign::Justify => {
                let mut justified = false;
                if !forced && end < n && !phantom {
                    let opportunities: u32 = pieces[i..end]
                        .iter()
                        .filter_map(|p| match p.kind {
                            PieceKind::Text { run, seg } => {
                                Some(texts[run as usize].segs[seg as usize].spaces)
                            }
                            _ => None,
                        })
                        .sum::<u32>()
                        - hang_spaces;
                    if opportunities > 0 {
                        extra = free / opportunities as f32;
                        justified = true;
                    }
                }
                if justified { 0.0 } else { start_offset }
            }
        };
        let order: Vec<usize> = if bidi {
            let lv: Vec<u8> = pieces[i..end].iter().map(|p| p.level).collect();
            let o: Vec<usize> = bidi::visual_order(&lv).into_iter().map(|k| i + k).collect();
            visual.extend(o.iter().map(|&k| k as u32));
            o
        } else {
            Vec::new()
        };
        let mut x = slot.x + offset + if rtl { 0.0 } else { ind };
        for k in i..end {
            let pi = if bidi { order[k - i] } else { k };
            let p = &mut pieces[pi];
            p.x = x;
            let mut adv = p.width;
            if extra != 0.0
                && let PieceKind::Text { run, seg } = p.kind
            {
                let s = texts[run as usize].segs[seg as usize];
                let spaces = if p.trim {
                    s.spaces - s.trail_spaces
                } else {
                    s.spaces
                };
                adv += extra * spaces as f32;
            }
            if p.trim {
                adv -= hang;
            }
            x += adv;
        }

        // Place atomics, record out-of-flow static positions.
        for (k, p) in pieces[i..end].iter().enumerate() {
            match p.kind {
                PieceKind::Atomic(a) if perform => {
                    let atom = &mut atoms[a as usize];
                    let (above, _) = atom.above_below();
                    let margin_top_y = match atom.valign {
                        VerticalAlign::Top if ic.edge_root(atom.parent).is_none() => y,
                        VerticalAlign::Bottom if ic.edge_root(atom.parent).is_none() => {
                            y + height - atom.margin_height()
                        }
                        _ => baseline - shifts[a as usize] - above,
                    };
                    let rel = relative_offset(tree, atom.node, content_w, content_h);
                    let (bx, by) = rel_of(atom.parent);
                    let location = taffy::Point {
                        x: inset.left + p.x + atom.margin.left + rel.x + bx,
                        y: inset.top + margin_top_y + atom.margin.top + rel.y + by,
                    };
                    let order = child_order(tree, id, atom.node);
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
                    env.candidates.append(&mut c);
                }
                PieceKind::Abs(item) if perform => {
                    let (node, parent) = (ic.item_node(item), ic.item_parent(item));
                    let order = child_order(tree, id, node);
                    let (bx, by) = rel_of(parent);
                    // A box that was block-level before blockification
                    // starts a block of its own: at the container's start
                    // edge, below this line if content precedes it on it
                    // (Chrome; an inline one stays where it was written).
                    let (sx, sy) = if tree.node(node).style.block_origin {
                        let after = pieces[i..i + k].iter().any(|q| q.width > 0.0);
                        (inset.left, inset.top + if after { y + height } else { y })
                    } else {
                        (inset.left + p.x + bx, inset.top + y + by)
                    };
                    let candidate = OofCandidate {
                        node,
                        order,
                        position: tree.node(node).taffy.position,
                        static_position: taffy::Point {
                            x: AxisStaticPosition::from_edge(sx, AxisStaticEdge::Start),
                            y: AxisStaticPosition::from_edge(sy, AxisStaticEdge::Start),
                        },
                    };
                    match positioned_ancestor(ic, parent) {
                        Some(cb) if candidate.position == taffy::Position::Absolute => {
                            inline_cb.push((cb, candidate))
                        }
                        _ => env.candidates.push(candidate),
                    }
                }
                _ => {}
            }
        }

        if !phantom {
            first_baseline.get_or_insert(baseline);
            last_baseline = Some(baseline);
            first_line = false;
        }
        if ic.has_edge_boxes {
            edge_deltas.push(deltas.clone());
        }
        lines.push(LineOut {
            start: i as u32,
            end: end as u32,
            top: y,
            height,
            baseline,
            extra,
            phantom,
        });
        y += height;
        let last = pieces[i..end]
            .iter()
            .rfind(|p| !matches!(p.kind, PieceKind::End(_)));
        if let Some(PieceKind::Break(at)) = last.map(|p| p.kind)
            && let Item::Break { clear, .. } = ic.items[at as usize]
            && clear != Clear::None
            && let Some(below) = env.ctx.cleared_threshold(crate::convert::clear(clear))
        {
            y = y.max(below - inset.top);
        }
        i = end;
        for node in deferred.drain(..) {
            place_float(tree, &mut env, node, y, None);
        }
    }

    // `text-box-trim`: the content box loses the space above the first
    // line's over edge and below the last line's under edge.
    let (trim_start, trim_end) = text_box_trims(ic, &lines);
    let first_baseline = first_baseline.map(|b| b - trim_start);
    let last_baseline = last_baseline.map(|b| b - trim_start);
    let y = y - trim_start - trim_end;
    let floats = env.ctx.floated_content_height_contribution();
    if perform {
        let mut res = InlineResult {
            pieces,
            atoms,
            lines,
            visual,
            edge_deltas,
            box_rel,
            inline_hoisted: Vec::new(),
            clamped,
            trim_start,
        };
        let mut boxes: Vec<u32> = inline_cb.iter().map(|(b, _)| *b).collect();
        boxes.sort_unstable();
        boxes.dedup();
        for b in boxes {
            let cands: Vec<OofCandidate> = inline_cb
                .iter()
                .filter(|(cb, _)| *cb == b)
                .map(|(_, c)| *c)
                .collect();
            let area = inline_cb_area(ic, &res, b, content_w, inset);
            let r = taffy::compute_oof_layout_for_area(
                tree,
                id,
                &cands,
                area,
                taffy::Direction::Ltr,
                ContainingBlockClaims {
                    absolute: true,
                    fixed: false,
                },
            );
            res.inline_hoisted.extend(r.hoisted);
            let mut unclaimed = r.unclaimed;
            env.candidates.append(&mut unclaimed);
        }
        ic.result = Some(res);
    }
    Lines {
        height: y,
        first_baseline,
        last_baseline,
        floats_bottom: (floats > f32::NEG_INFINITY).then_some(floats),
    }
}

/// The end of `line`'s pieces that show: an inline box opening at its end
/// with just the spaces that hang there (`a<b> word</b>`) starts on the next
/// line.
pub(crate) fn shown_end(res: &InlineResult, line: &LineOut) -> u32 {
    let mut end = line.end;
    for k in (line.start..line.end).rev() {
        let p = &res.pieces[k as usize];
        match p.kind {
            PieceKind::Start(_) if p.width == 0.0 => end = k,
            PieceKind::Text { .. } if p.trim && p.width <= p.trail => {}
            _ => break,
        }
    }
    end
}

/// Horizontal extent `(x0, x1, left_edge, right_edge)` of inline box `b`'s
/// border box on `line` (content-box x), from the pieces it contains.
pub(crate) fn box_span(
    ic: &InlineContent,
    res: &InlineResult,
    line: &LineOut,
    b: u32,
    basis: f32,
) -> Option<(f32, f32, bool, bool)> {
    let bx = &ic.boxes[b as usize];
    let (ml, mr) = (
        lpa(bx.style.margin.left, Some(basis)),
        lpa(bx.style.margin.right, Some(basis)),
    );
    let mut span: Option<(f32, f32, bool, bool)> = None;
    for k in line.start..shown_end(res, line) {
        let p = &res.pieces[k as usize];
        let owner = p.kind.owner(ic, &res.atoms);
        if !ic.is_ancestor(b, owner) {
            continue;
        }
        let (mut x0, mut x1) = (p.x, p.x + p.width);
        let (mut l, mut r) = (false, false);
        let left_piece = matches!(
            (p.kind, bx.rtl),
            (PieceKind::Start(o), false) | (PieceKind::End(o), true) if o == b
        );
        let right_piece = matches!(
            (p.kind, bx.rtl),
            (PieceKind::End(o), false) | (PieceKind::Start(o), true) if o == b
        );
        if left_piece && bx.left_edge_present() {
            x0 += ml;
            l = true;
        }
        if right_piece && bx.right_edge_present() {
            x1 -= mr;
            r = true;
        }
        if p.trim {
            x1 = x0.max(x1 - p.trail);
        }
        span = Some(match span {
            None => (x0, x1, l, r),
            Some((a, c, sl, sr)) => (a.min(x0), c.max(x1), sl || l, sr || r),
        });
    }
    span
}

/// The containing block formed by positioned inline box `b` (CSS 2.2
/// §10.1): from the first fragment's padding-box top-left to the last
/// fragment's padding-box bottom-right, relative to the IFC border box.
pub(crate) fn inline_cb_area(
    ic: &InlineContent,
    res: &InlineResult,
    b: u32,
    content_w: f32,
    inset: taffy::Rect<f32>,
) -> OofPositioningArea {
    let bx = &ic.boxes[b as usize];
    let s = &bx.style;
    let pt = s.padding.top.resolve(content_w);
    let pbm = s.padding.bottom.resolve(content_w);
    let frag = |li: usize| -> Option<(f32, f32, f32, f32)> {
        let line = &res.lines[li];
        let (x0, x1, l, r) = box_span(ic, res, line, b, content_w)?;
        let shift = bx.shift + res.delta(ic, li, Some(b));
        let top = line.baseline - shift - bx.font.ascent - pt;
        let bottom = line.baseline - shift + bx.font.descent + pbm;
        let left = x0 + if l { s.border_width.left } else { 0.0 };
        let right = x1 - if r { s.border_width.right } else { 0.0 };
        Some((left, top, right, bottom))
    };
    let first = (0..res.lines.len()).find_map(frag);
    let last = (0..res.lines.len()).rev().find_map(frag);
    let (rx, ry) = res.rel(Some(b));
    match (first, last) {
        (Some(f), Some(l)) => OofPositioningArea {
            size: taffy::Size {
                width: (l.2 - f.0).max(0.0),
                height: (l.3 - f.1).max(0.0),
            },
            offset: taffy::Point {
                x: inset.left + f.0 + rx,
                y: inset.top + f.1 + ry,
            },
        },
        _ => OofPositioningArea {
            size: taffy::Size::ZERO,
            offset: taffy::Point {
                x: inset.left + rx,
                y: inset.top + ry,
            },
        },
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
