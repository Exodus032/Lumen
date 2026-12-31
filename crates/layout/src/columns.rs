//! CSS multi-column layout for block containers (CSS Multi-column §3–§7).
//!
//! The container's in-flow children are split at `column-span: all` boxes
//! into *groups*. Every group is laid out once at the used column width in
//! one tall column (a plain block/inline formatting context), then
//! fragmented at line/box boundaries into the column boxes: the fragmentation
//! only moves fragments (emit) and stores per-column start offsets, so the
//! layout of the text itself is the ordinary single-column layout.
//!
//! Used column width/count come from `column-count`/`column-width`/`gap`;
//! `column-fill: balance` with an auto height picks the smallest breakable
//! height ≥ content height / count (Chrome's balancing), `column-fill: auto`
//! with a definite height fills each column to that height.

use lumen_common::style::{
    BorderStyle, Color, ComputedStyle, Direction, LengthPercentage, LengthPercentageAuto,
};
use taffy::{
    AvailableSpace, BlockContext, Dimension, LayoutOutput, LayoutPartialTree, MaybeMath,
    MaybeResolve, NodeId, ResolveOrZero, RunMode, SizingMode,
};

use lumen_common::layout::layout_unit;

use crate::emit::absolute_positions;
use crate::tree::{BoxKind, BoxTree, TaffyInput, is_out_of_flow};

const EPS: f32 = 0.01;

/// A painted column rule.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ColumnRule {
    pub width: f32,
    pub color: Color,
    pub style: BorderStyle,
}

/// One column group: an anonymous wrapper laid out at the column width, the
/// column break offsets (content-box y, `[0]` first) and its used height.
#[derive(Clone, Debug)]
pub(crate) struct ColumnGroup {
    pub wrapper: NodeId,
    pub breaks: Vec<f32>,
    /// Per column, what `text-box-trim` removes above its first line.
    pub lifts: Vec<f32>,
    pub height: f32,
}

/// Layout state of a multi-column container (stored in
/// [`BoxKind::Columns`]).
#[derive(Clone, Debug)]
pub(crate) struct ColumnData {
    pub groups: Vec<ColumnGroup>,
    /// Used column width (content box).
    pub width: f32,
    /// Used gap.
    pub gap: f32,
    /// Used column count (for width computation and rules).
    pub count: u32,
    /// Used content height of the container.
    pub height: f32,
    pub rule: Option<ColumnRule>,
    pub rtl: bool,
}

impl ColumnData {
    pub fn new(style: &ComputedStyle) -> ColumnData {
        let rule = (style.column_rule_width > 0.0
            && !matches!(
                style.column_rule_style,
                BorderStyle::None | BorderStyle::Hidden
            )
            && !style.column_rule_color.is_transparent())
        .then_some(ColumnRule {
            width: style.column_rule_width,
            color: style.column_rule_color,
            style: style.column_rule_style,
        });
        ColumnData {
            groups: Vec::new(),
            width: 0.0,
            gap: 0.0,
            count: 1,
            height: 0.0,
            rule,
            rtl: style.direction == Direction::Rtl,
        }
    }
}

/// Whether the element's box establishes a multi-column container.
pub(crate) fn is_multicol(style: &ComputedStyle) -> bool {
    style.column_count >= 2 || !matches!(style.column_width, LengthPercentageAuto::Auto)
}

/// A content-box y range that cannot be fragmented (a line box, an atomic
/// box, or a `break-inside: avoid` block).
#[derive(Clone, Copy, Debug)]
struct Item {
    top: f32,
    bottom: f32,
    /// What a column that starts with it leaves out above it
    /// (`text-box-trim` of the container).
    lift: f32,
}

fn lp(v: LengthPercentage, basis: f32) -> f32 {
    match v {
        LengthPercentage::Px(p) => p,
        LengthPercentage::Percent(p) => p * basis,
        LengthPercentage::Calc(c) => c.resolve(basis),
    }
}

fn lpa(v: LengthPercentageAuto, basis: f32) -> Option<f32> {
    match v {
        LengthPercentageAuto::Auto => None,
        LengthPercentageAuto::Px(p) => Some(p),
        LengthPercentageAuto::Percent(p) => Some(p * basis),
        LengthPercentageAuto::Calc(c) => Some(c.resolve(basis)),
        LengthPercentageAuto::MinContent | LengthPercentageAuto::MaxContent => Some(0.0),
        LengthPercentageAuto::FitContent => Some(basis),
        LengthPercentageAuto::Size(_, c) => Some(c.resolve(0.0)),
    }
}

/// The collection of unbreakable y ranges under `id`, in wrapper border-box
/// coordinates.
fn collect_items(
    tree: &BoxTree,
    pos: &[taffy::Point<f32>],
    id: NodeId,
    trim: bool,
    out: &mut Vec<Item>,
) {
    let node = tree.node(id);
    // As the emitter has it ([`crate::emit::unit_layout`]): the breaks are
    // where its boxes and lines are.
    let layout = crate::emit::unit_layout(&node.layout);
    let top = pos[usize::from(id)].y;
    // `break-inside: avoid` (and all atomic boxes) cannot be fragmented.
    let atomic = node.style.break_inside_avoid
        || matches!(
            node.kind,
            BoxKind::Replaced(_)
                | BoxKind::Control(_)
                | BoxKind::Math(_)
                | BoxKind::TableWrapper
                | BoxKind::Table(_)
                | BoxKind::TablePart
                | BoxKind::Flex
                | BoxKind::Grid
                | BoxKind::Columns(_)
        );
    if atomic {
        let h = layout.size.height;
        if h > 0.0 {
            out.push(Item {
                top,
                bottom: top + h,
                lift: 0.0,
            });
        }
        return;
    }
    match &node.kind {
        BoxKind::Inline(ic) => {
            if let Some(res) = &ic.result {
                let base =
                    top + layout.border.top + layout.padding.top - layout_unit(res.trim_start);
                let end = top + layout.size.height;
                for line in &res.lines {
                    let t = base + layout_unit(line.top);
                    out.push(Item {
                        top: t,
                        bottom: (t + layout_unit(line.height)).min(end.max(t)),
                        lift: if trim {
                            layout_unit(crate::inline::over_trim(ic, line))
                        } else {
                            0.0
                        },
                    });
                }
            }
        }
        BoxKind::Block => {
            let before = out.len();
            for &c in &node.children {
                let child = tree.node(c);
                // Floats and absolutely positioned boxes are out of flow.
                if is_out_of_flow(&child.taffy) {
                    continue;
                }
                collect_items(tree, pos, c, trim, out);
            }
            if out.len() == before {
                let h = layout.size.height;
                if h > 0.0 {
                    out.push(Item {
                        top,
                        bottom: top + h,
                        lift: 0.0,
                    });
                }
            }
        }
        _ => {}
    }
}

/// Fill `h`-tall columns greedily; returns the column start offsets, each
/// with its lift ([`Item::lift`]).
fn greedy(items: &[Item], h: f32) -> Vec<(f32, f32)> {
    let mut starts = vec![(0.0f32, 0.0f32)];
    let (mut start, mut lift) = (0.0f32, 0.0f32);
    let h = h.max(EPS);
    let mut i = 0;
    while i < items.len() {
        if items[i].bottom <= start + lift + h + EPS {
            i += 1;
            continue;
        }
        if items[i].top > start + EPS {
            (start, lift) = (items[i].top, items[i].lift);
            starts.push((start, lift));
            continue;
        }
        // Taller than a whole column: it must overflow this one.
        i += 1;
        if i < items.len() {
            (start, lift) = (items[i].top.max(start), items[i].lift);
            starts.push((start, lift));
        }
    }
    starts
}

/// The smallest breakable height ≥ `total / count` that fits in `count`
/// columns, Chrome's balancing; returns the break offsets and used height.
fn balance(items: &[Item], total: f32, count: u32) -> (Vec<(f32, f32)>, f32) {
    if count <= 1 || total <= EPS {
        return (vec![(0.0, 0.0)], total.max(0.0));
    }
    let mut h = total / count as f32;
    let mut result = None;
    for _ in 0..4096 {
        let breaks = greedy(items, h);
        if breaks.len() <= count as usize {
            result = Some(breaks);
            break;
        }
        let mut next = f32::INFINITY;
        for it in items {
            for v in [it.top, it.bottom] {
                if v > h + EPS && v < next {
                    next = v;
                }
            }
        }
        if !next.is_finite() {
            result = Some(greedy(items, h));
            break;
        }
        h = next;
    }
    let breaks = result.unwrap_or_else(|| vec![(0.0, 0.0)]);
    // The last column ends at the last unbreakable item, not at the trailing
    // margin (Chrome's balanced column height excludes it).
    let ink_end = items
        .iter()
        .map(|i| i.bottom)
        .fold(0.0f32, f32::max)
        .min(total);
    let mut used = 0.0f32;
    for (i, &(start, lift)) in breaks.iter().enumerate() {
        // (Margins at a column break are cut off.)
        let end = breaks.get(i + 1).map_or(ink_end, |b| {
            let inside = items.iter().filter(|it| it.top < b.0 - EPS);
            inside.map(|it| it.bottom).fold(start, f32::max).min(b.0)
        });
        used = used.max(end - start - lift);
    }
    // A single unbreakable item taller than the balanced height overflows it
    // (a one-line block in three columns is one line tall, not 1/3 line).
    (breaks, h.max(used).max(0.0))
}

fn used_columns(style: &ComputedStyle, content_w: f32) -> (u32, f32) {
    let gap = if style.column_gap_normal {
        style.font_size
    } else {
        lp(style.column_gap, content_w)
    }
    .max(0.0);
    let count = style.column_count as u32;
    let min_w = lpa(style.column_width, content_w).unwrap_or(0.0).max(0.0);
    let width = content_w.max(0.0);
    let mut n = if count > 0 {
        count
    } else if min_w > 0.0 {
        (((width + gap) / (min_w + gap)).floor() as u32).max(1)
    } else {
        1
    };
    if count > 0 && min_w > 0.0 {
        let fit = (((width + gap) / (min_w + gap)).floor() as u32).max(1);
        n = n.min(fit);
    }
    let n = n.clamp(1, 1000);
    let mut cw = (width - (n.saturating_sub(1)) as f32 * gap) / n as f32;
    if cw <= 0.0 {
        cw = width;
    }
    (n, cw)
}

/// Layout of a multi-column container: lay each group out at the column
/// width, balance it, then place the groups and the spanning boxes.
pub(crate) fn compute_columns(
    tree: &mut BoxTree,
    id: NodeId,
    inputs: TaffyInput,
    ctx: Option<&mut BlockContext<'_>>,
) -> LayoutOutput {
    let idx = usize::from(id);
    let kind = std::mem::replace(&mut tree.nodes[idx].kind, BoxKind::Block);
    let BoxKind::Columns(mut data) = kind else {
        unreachable!("compute_columns on a non-multicol box")
    };
    let output = layout(tree, id, &mut data, inputs, ctx);
    tree.nodes[idx].kind = BoxKind::Columns(data);
    output
}

fn layout(
    tree: &mut BoxTree,
    id: NodeId,
    data: &mut ColumnData,
    inputs: TaffyInput,
    ctx: Option<&mut BlockContext<'_>>,
) -> LayoutOutput {
    let idx = usize::from(id);
    let style = &tree.nodes[idx].taffy;
    let calc = |v, b| tree.resolve_calc_value(v, b);
    let parent = inputs.parent_size;
    let padding = style.padding.resolve_or_zero(parent.width, calc);
    let border = style.border.resolve_or_zero(parent.width, calc);
    let pb = (padding + border).sum_axes();
    let available_w = match inputs.available_space.width {
        AvailableSpace::Definite(w) => Some(w),
        _ => None,
    };
    let style_size = (inputs.sizing_mode == SizingMode::InherentSize)
        .then(|| style.size.maybe_resolve(parent, calc));
    let width = inputs
        .known_dimensions
        .width
        .or_else(|| style_size.and_then(|s| s.width))
        .or(available_w);
    let Some(border_w) = width else {
        // Intrinsic sizing before a definite width is known: plain layout.
        return taffy::compute_block_layout(tree, id, inputs, ctx);
    };
    let content_w = (border_w - pb.width).max(0.0);
    let cs = &*tree.nodes[idx].style;
    let (count, col_w) = used_columns(cs, content_w);
    data.count = count;
    data.width = col_w;
    data.gap = if cs.column_gap_normal {
        cs.font_size
    } else {
        lp(cs.column_gap, content_w)
    }
    .max(0.0);
    data.rtl = cs.direction == Direction::Rtl;
    let fixed_h = inputs
        .known_dimensions
        .height
        .or_else(|| style_size.and_then(|s| s.height))
        .map(|h| (h - pb.height).max(0.0));
    // Lay the groups out at the column width. (Results for the same width
    // stay: a flex or grid container measures its items first, and clearing
    // them for every pass would double the work with each container around.)
    let width = Dimension::length(col_w);
    for g in &data.groups {
        let node = tree.node_mut(g.wrapper);
        if node.taffy.size.width == width {
            continue;
        }
        node.taffy.size.width = width;
        node.taffy.min_size.width = taffy::LengthPercentageAuto::auto();
        node.taffy.max_size.width = taffy::LengthPercentageAuto::auto();
        // A column box establishes an independent formatting context: the
        // wrapper's content margins must not collapse out of the column.
        node.taffy.overflow = taffy::Point {
            x: taffy::Overflow::Hidden,
            y: taffy::Overflow::Hidden,
        };
        clear_caches(tree, g.wrapper);
    }
    // Where the columns break depends on where the boxes in them stand, also
    // when only the height is asked for (as flex and grid containers do).
    let inputs = TaffyInput {
        run_mode: RunMode::PerformLayout,
        ..inputs
    };
    // The limits of the height are those of the columns, not of the one tall
    // column before it is broken.
    let (min_h, max_h) = {
        let style = &tree.nodes[idx].taffy;
        let calc = |v, b| tree.resolve_calc_value(v, b);
        let around = match style.box_sizing {
            taffy::BoxSizing::ContentBox => 0.0,
            taffy::BoxSizing::BorderBox => pb.height,
        };
        let of = |limits: taffy::Size<taffy::LengthPercentageAuto>| {
            let limit = limits.height.maybe_resolve(parent.height, calc)?;
            Some((limit - around).max(0.0))
        };
        (of(style.min_size), of(style.max_size))
    };
    let auto = taffy::LengthPercentageAuto::auto();
    let limited = fixed_h.is_none() && (min_h.is_some() || max_h.is_some());
    let limits = {
        let style = &tree.nodes[idx].taffy;
        (style.min_size.height, style.max_size.height)
    };
    if limited {
        let style = &mut tree.nodes[idx].taffy;
        (style.min_size.height, style.max_size.height) = (auto, auto);
    }
    let mut output = taffy::compute_block_layout(tree, id, inputs, ctx);
    if limited {
        let style = &mut tree.nodes[idx].taffy;
        (style.min_size.height, style.max_size.height) = limits;
    }
    // Fragment each group and reposition the container's children: a group's
    // wrapper is shortened from its tall single-column height to the used
    // column height, and every following child moves up by the difference.
    let mut total_delta = 0.0f32;
    let single_group = data.groups.len() == 1;
    let trim = tree.nodes[idx].style.text_box_trim.start();
    let fills = tree.nodes[idx].style.column_fill_auto;
    let container_children: Vec<NodeId> = tree.nodes[idx].children.clone();
    for g in &mut data.groups {
        let wrapper = g.wrapper;
        let tall_h = tree.node(wrapper).layout.size.height.max(0.0);
        let pos = absolute_positions(tree, wrapper, taffy::Point::ZERO);
        let mut items = Vec::new();
        collect_items(tree, &pos, wrapper, trim, &mut items);
        items.sort_by(|a, b| a.top.total_cmp(&b.top).then(a.bottom.total_cmp(&b.bottom)));
        let total = tall_h;
        let (breaks, height) = match fixed_h {
            Some(h) if single_group && fills => (greedy(&items, h), h),
            _ => {
                let (breaks, height) = balance(&items, total, count);
                // `column-fill: balance`: even columns, if they fit.
                match fixed_h.or(max_h).filter(|_| single_group) {
                    Some(h) if fills || height > h + EPS => (greedy(&items, h), h.min(total)),
                    _ => (breaks, fixed_h.filter(|_| single_group).unwrap_or(height)),
                }
            }
        };
        let delta = height - tall_h;
        total_delta += delta;
        let mut later = false;
        for &child in &container_children {
            if child == wrapper {
                later = true;
                continue;
            }
            if later {
                tree.nodes[usize::from(child)].layout.location.y += delta;
            }
        }
        let wnode = tree.node_mut(wrapper);
        wnode.layout.size.height = height;
        (g.breaks, g.lifts) = breaks.into_iter().unzip();
        g.height = height;
    }
    if fixed_h.is_none() || data.groups.len() != 1 {
        let content = output.size.height + total_delta - pb.height;
        let content = content.maybe_clamp(min_h.filter(|_| limited), max_h.filter(|_| limited));
        output.size.height = content.max(0.0) + pb.height;
    }
    data.height = (output.size.height - pb.height).max(0.0);
    if let Some(area) = &mut output.oof_positioning_area {
        area.size.height = data.height;
    }
    output
}

/// Clear cached layout results in the subtree rooted at `root` (its taffy
/// style width changed between measuring passes).
fn clear_caches(tree: &mut BoxTree, root: NodeId) {
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        tree.clear_layout_cache(id);
        stack.extend(tree.node(id).children.iter().copied());
    }
}

/// Column box geometry used when emitting fragments of one group.
#[derive(Clone, Debug)]
pub(crate) struct ColumnMap {
    pub base_y: f32,
    pub width: f32,
    pub gap: f32,
    /// Column start offsets in content-box coordinates (ascending, `[0] == 0`).
    pub breaks: Vec<f32>,
    /// [`ColumnGroup::lifts`].
    pub lifts: Vec<f32>,
    /// `direction: rtl`: the group wrapper sits at the inline-start (right)
    /// edge and further columns progress leftwards.
    pub rtl: bool,
}

impl ColumnMap {
    pub fn column_of(&self, y: f32) -> usize {
        let rel = y - self.base_y;
        self.breaks
            .partition_point(|&b| b <= rel + EPS)
            .saturating_sub(1)
            .min(self.breaks.len().saturating_sub(1))
    }

    pub fn x_shift(&self, c: usize) -> f32 {
        let step = layout_unit(c as f32 * (self.width + self.gap));
        if self.rtl { -step } else { step }
    }

    pub fn y_shift(&self, c: usize) -> f32 {
        -self.breaks.get(c).copied().unwrap_or(0.0) - self.lift(c)
    }

    fn lift(&self, c: usize) -> f32 {
        self.lifts.get(c).copied().unwrap_or(0.0)
    }

    /// `[top, bottom]` of a box in column `c`, moved there: it starts below
    /// the space the column leaves out above its first line.
    pub fn place(&self, c: usize, top: f32, bottom: f32) -> (f32, f32) {
        let dy = self.y_shift(c);
        let top = if self.lift(c) > 0.0 {
            (top + dy).max(self.base_y)
        } else {
            top + dy
        };
        (top, (bottom + dy).max(top))
    }

    /// Absolute content-box start/end y of column `c`.
    pub fn column_range(&self, c: usize) -> (f32, f32) {
        let start = self.base_y + self.breaks.get(c).copied().unwrap_or(0.0);
        let end = self
            .breaks
            .get(c + 1)
            .map_or(f32::INFINITY, |&b| self.base_y + b);
        (start, end)
    }
}
