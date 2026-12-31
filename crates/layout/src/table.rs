//! Table layout (CSS 2.2 §17 / CSS Tables 3, simplified but real):
//!
//! * The **wrapper** box (anonymous, carries the table's margins, position
//!   and width) holds the captions (by `caption-side`) and the **grid** box
//!   (the table element: borders, padding, background).
//! * The grid box lays out row groups → rows → cells on a column grid built
//!   by the box builder (`colspan`/`rowspan` from attributes, anonymous
//!   table objects). Column widths use the fixed algorithm
//!   (`table-layout: fixed` with a non-auto width: first row + `<col>`
//!   widths) or the auto algorithm (cell min/max-content widths, specified
//!   and percentage widths, spanning cells distributed over their columns).
//! * Row heights fit their cells (incl. baseline alignment); rowspanning
//!   cells grow their last row; cell content is aligned by
//!   `vertical-align` (top/middle/bottom/baseline) through extra top
//!   padding ("intrinsic padding").
//! * `border-spacing` separates cells; `border-collapse: collapse` resolves
//!   shared borders (CSS 2.2 §17.6.2.1) at build time.
//!
//! All scratch data lives only during `layout()`.

use std::collections::HashMap;
use std::sync::Arc;

use lumen_common::style::{
    BorderStyle, Color, ComputedStyle, LengthPercentageAuto, StyleMap, VerticalAlign,
};
use taffy::{
    AvailableSpace, Baselines, CollapsibleMarginSet, Layout, LayoutOutput, LayoutPartialTree,
    MaybeMath, MaybeResolve, NodeId, OofCandidates, OofPositioningArea, RequestedAxis,
    ResolveOrZero, RunMode, ScrollableOverflow, SizingMode,
};

use crate::keep::{Keeper, flags};
use crate::tree::{BoxKind, BoxTree, TaffyInput};

/// One cell placed on the grid.
#[derive(Debug)]
pub(crate) struct CellInfo {
    pub node: NodeId,
    pub row: u32,
    pub col: u32,
    pub rowspan: u32,
    pub colspan: u32,
    /// Specified `width`/`height` (the cell's taffy size is left `auto`).
    pub width: LengthPercentageAuto,
    pub height: LengthPercentageAuto,
    /// The cell's own `padding-top` (restored before every table layout;
    /// alignment adds intrinsic padding on top of it).
    pub padding_top: taffy::LengthPercentage,
    pub padded: bool,
}

#[derive(Debug)]
pub(crate) struct RowInfo {
    pub node: NodeId,
    /// Index into [`TableData::groups`].
    pub group: u32,
    pub height: LengthPercentageAuto,
}

/// The table grid built by the box builder.
#[derive(Debug, Default)]
pub(crate) struct TableData {
    pub cols: u32,
    /// Specified widths from `<col>`/`<colgroup>` (`Auto` = none), per column.
    pub col_widths: Vec<LengthPercentageAuto>,
    /// The boxes of `<col>` and `<colgroup>` elements: first column, number
    /// of columns and the box.
    pub columns: Vec<(u32, u32, NodeId)>,
    pub groups: Vec<NodeId>,
    pub rows: Vec<RowInfo>,
    /// Sorted by start row, then column.
    pub cells: Vec<CellInfo>,
    pub hspacing: f32,
    pub vspacing: f32,
    /// `table-layout: fixed` with a non-auto width.
    pub fixed: bool,
    /// That width is a percentage: its max-content width is as wide as it
    /// gets, so whatever shrinks to fit around it takes the space there is
    /// (Booking's calendar, in the browsers since Netscape).
    pub fills: bool,
    /// The document is in quirks mode: the height of a cell counts its
    /// borders and padding.
    pub quirks: bool,
    pub rtl: bool,
}

fn size_input(
    known: taffy::Size<Option<f32>>,
    parent: taffy::Size<Option<f32>>,
    avail: taffy::Size<AvailableSpace>,
    run_mode: RunMode,
    axis: RequestedAxis,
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
        axis,
        run_mode,
        vertical_margins_are_collapsible: taffy::Line::FALSE,
    }
}

/// Border-box width of `node` under an intrinsic constraint.
fn intrinsic_width(tree: &mut BoxTree, node: NodeId, avail: AvailableSpace) -> f32 {
    tree.compute_node(
        node,
        size_input(
            taffy::Size::NONE,
            taffy::Size::NONE,
            taffy::Size {
                width: avail,
                height: AvailableSpace::MaxContent,
            },
            RunMode::ComputeSize,
            RequestedAxis::Horizontal,
        ),
        None,
    )
    .size
    .width
}

fn resolved_edges(
    tree: &BoxTree,
    node: NodeId,
    basis: Option<f32>,
) -> (taffy::Rect<f32>, taffy::Rect<f32>, taffy::Rect<f32>) {
    let s = &tree.node(node).taffy;
    let calc = |v, b| tree.resolve_calc_value(v, b);
    (
        s.margin.resolve_or_zero(basis, calc),
        s.border.resolve_or_zero(basis, calc),
        s.padding.resolve_or_zero(basis, calc),
    )
}

// --- wrapper -------------------------------------------------------------------

/// Layout of the table wrapper: width from the grid's intrinsic widths (or
/// the specified width), captions stacked above/below the grid.
pub(crate) fn compute_wrapper(tree: &mut BoxTree, id: NodeId, inputs: TaffyInput) -> LayoutOutput {
    let children = tree.node(id).children.clone();
    let Some(&grid) = children
        .iter()
        .find(|&&c| matches!(tree.node(c).kind, BoxKind::Table(_)))
    else {
        return LayoutOutput::HIDDEN;
    };
    let t: &BoxTree = tree;
    let calc = |v, b| t.resolve_calc_value(v, b);
    let style = &t.node(id).taffy;
    let parent = inputs.parent_size;
    let (spec, min, max) = if inputs.sizing_mode == SizingMode::InherentSize {
        (
            style.size.width.maybe_resolve(parent.width, calc),
            style.min_size.width.maybe_resolve(parent.width, calc),
            style.max_size.width.maybe_resolve(parent.width, calc),
        )
    } else {
        (None, None, None)
    };
    let mut tmin = intrinsic_width(tree, grid, AvailableSpace::MinContent);
    // A caption widens the table to its min-content width.
    for &c in children.iter().filter(|&&c| c != grid) {
        let (margin, ..) = resolved_edges(tree, c, None);
        let w = intrinsic_width(tree, c, AvailableSpace::MinContent);
        tmin = tmin.max(w + margin.left + margin.right);
    }
    let width = match inputs.known_dimensions.width {
        Some(w) => w,
        None => {
            let w = match spec {
                Some(w) => w,
                None => match inputs.available_space.width {
                    AvailableSpace::Definite(a) => {
                        let tmax = intrinsic_width(tree, grid, AvailableSpace::MaxContent);
                        a.min(tmax)
                    }
                    AvailableSpace::MinContent => tmin,
                    AvailableSpace::MaxContent => {
                        intrinsic_width(tree, grid, AvailableSpace::MaxContent)
                    }
                },
            };
            w.maybe_clamp(min, max).max(tmin)
        }
    };
    if inputs.run_mode == RunMode::ComputeSize && inputs.axis == RequestedAxis::Horizontal {
        return LayoutOutput::from_outer_size(taffy::Size { width, height: 0.0 });
    }
    let perform = inputs.run_mode == RunMode::PerformLayout;
    let run_mode = if perform {
        RunMode::PerformLayout
    } else {
        RunMode::ComputeSize
    };
    let mut candidates = OofCandidates::new();
    let mut y = 0.0f32;
    let mut first_baseline = None;
    let mut place = |tree: &mut BoxTree, node: NodeId, y: &mut f32, is_grid: bool| {
        let (margin, border, padding) = if is_grid {
            (taffy::Rect::ZERO, taffy::Rect::ZERO, taffy::Rect::ZERO)
        } else {
            resolved_edges(tree, node, Some(width))
        };
        let w = (width - margin.left - margin.right).max(0.0);
        let mut out = tree.compute_node(
            node,
            size_input(
                taffy::Size {
                    width: Some(w),
                    height: None,
                },
                taffy::Size {
                    width: Some(width),
                    height: parent.height,
                },
                taffy::Size {
                    width: AvailableSpace::Definite(w),
                    height: AvailableSpace::MaxContent,
                },
                run_mode,
                RequestedAxis::Both,
            ),
            None,
        );
        let location = taffy::Point {
            x: margin.left,
            y: *y + margin.top,
        };
        if is_grid {
            first_baseline = out.baselines.first.map(|b| b + location.y);
        }
        if perform {
            let (_, border, padding) = if is_grid {
                resolved_edges(tree, node, Some(width))
            } else {
                (margin, border, padding)
            };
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
        *y += margin.top + out.size.height + margin.bottom;
    };
    for &c in &children {
        if c != grid && tree.node(c).style.caption_side == lumen_common::style::CaptionSide::Top {
            place(tree, c, &mut y, false);
        }
    }
    place(tree, grid, &mut y, true);
    for &c in &children {
        if c != grid && tree.node(c).style.caption_side == lumen_common::style::CaptionSide::Bottom
        {
            place(tree, c, &mut y, false);
        }
    }
    let height = inputs.known_dimensions.height.unwrap_or(y);
    LayoutOutput {
        size: taffy::Size { width, height },
        scrollable_overflow_rect: ScrollableOverflow::ZERO,
        baselines: Baselines {
            first: first_baseline,
            last: first_baseline,
        },
        top_margin: CollapsibleMarginSet::ZERO,
        bottom_margin: CollapsibleMarginSet::ZERO,
        margins_can_collapse_through: false,
        oof_candidates: if perform {
            candidates
        } else {
            OofCandidates::NONE
        },
        oof_positioning_area: perform.then_some(OofPositioningArea {
            size: taffy::Size { width, height },
            offset: taffy::Point::ZERO,
        }),
    }
}

// --- grid ----------------------------------------------------------------------

/// Column metrics for the auto algorithm.
struct Columns {
    min: Vec<f32>,
    max: Vec<f32>,
    pct: Vec<Option<f32>>,
    /// Has a specified (px) width.
    fixed: Vec<bool>,
}

impl Columns {
    /// Max-content width of the columns (spacing excluded). Percentage
    /// columns widen the table so they can get their share next to the
    /// other columns' max-content widths (CSS 2.1 §17.5.2.2 as Chrome and
    /// Gecko implement it): a `p` column of max-content `m` needs `m / p`,
    /// and the non-percentage columns need their sum over the remaining
    /// percentage.
    fn max_content(&self) -> f32 {
        /// Chrome's cap when percentages leave no room for other content.
        const HUGE: f32 = 1_000_000.0;
        let mut sum = 0.0;
        let mut by_pct = 0.0f32;
        let mut non_pct = 0.0;
        let mut left = 1.0f32;
        for (c, &max) in self.max.iter().enumerate() {
            sum += max;
            match self.pct[c] {
                Some(p) if p > 0.0 => {
                    let p = p.min(left);
                    left -= p;
                    if p > 0.0 {
                        by_pct = by_pct.max(max / p);
                    }
                }
                _ => non_pct += max,
            }
        }
        let non_pct = if left > 0.0 {
            non_pct / left
        } else if non_pct > 0.0 {
            HUGE
        } else {
            0.0
        };
        sum.max(by_pct).max(non_pct.min(HUGE))
    }
}

/// Distribute `extra` over `cols` proportionally to `weights` (equally when
/// they are all zero).
fn spread(widths: &mut [f32], cols: &[usize], weights: &[f32], extra: f32) {
    if cols.is_empty() || extra <= 0.0 {
        return;
    }
    let total: f32 = cols.iter().map(|&c| weights[c]).sum();
    for &c in cols {
        widths[c] += if total > 0.0 {
            extra * weights[c] / total
        } else {
            extra / cols.len() as f32
        };
    }
}

/// Border-box width of a cell with the `width` `px`.
fn outer_width(tree: &BoxTree, cell: NodeId, px: f32, basis: Option<f32>) -> f32 {
    let (_, b, p) = resolved_edges(tree, cell, basis);
    let around = b.left + b.right + p.left + p.right;
    match tree.node(cell).taffy.box_sizing {
        taffy::BoxSizing::BorderBox => px.max(around),
        taffy::BoxSizing::ContentBox => px + around,
    }
}

fn auto_columns(tree: &mut BoxTree, data: &TableData) -> Columns {
    let n = data.cols as usize;
    let mut cols = Columns {
        min: vec![0.0; n],
        max: vec![0.0; n],
        pct: vec![None; n],
        fixed: vec![false; n],
    };
    for (c, w) in data.col_widths.iter().enumerate().take(n) {
        match *w {
            LengthPercentageAuto::Px(px) => {
                cols.max[c] = cols.max[c].max(px);
                cols.fixed[c] = true;
            }
            LengthPercentageAuto::Percent(p) => cols.pct[c] = Some(p),
            _ => {}
        }
    }
    let mut spanning: Vec<(usize, f32, f32, Option<f32>)> = Vec::new();
    for (i, cell) in data.cells.iter().enumerate() {
        let mut min = intrinsic_width(tree, cell.node, AvailableSpace::MinContent);
        if let LengthPercentageAuto::Px(px) = tree.node(cell.node).style.min_width {
            min = min.max(outer_width(tree, cell.node, px, None));
        }
        let mut max = intrinsic_width(tree, cell.node, AvailableSpace::MaxContent).max(min);
        let mut fixed = false;
        let mut pct = None;
        match cell.width {
            LengthPercentageAuto::Px(px) => {
                // (The column may get less, down to what the content needs.)
                max = min.max(outer_width(tree, cell.node, px, None));
                fixed = true;
            }
            LengthPercentageAuto::Percent(p) => pct = Some(p),
            _ => {}
        }
        let c = cell.col as usize;
        if cell.colspan == 1 {
            cols.min[c] = cols.min[c].max(min);
            cols.max[c] = cols.max[c].max(max);
            cols.fixed[c] |= fixed;
            if let Some(p) = pct {
                cols.pct[c] = Some(cols.pct[c].map_or(p, |q| q.max(p)));
            }
        } else {
            spanning.push((i, min, max, pct));
        }
    }
    for c in 0..n {
        cols.max[c] = cols.max[c].max(cols.min[c]);
    }
    spanning.sort_by_key(|&(i, ..)| data.cells[i].colspan);
    for (i, min, max, pct) in spanning {
        let cell = &data.cells[i];
        let range: Vec<usize> = (cell.col as usize..(cell.col + cell.colspan) as usize)
            .filter(|&c| c < n)
            .collect();
        let gaps = data.hspacing * (range.len().saturating_sub(1)) as f32;
        // The rest of its percentage goes to the columns without one.
        let free = |cols: &Columns| -> Vec<usize> {
            let none = |c: &usize| cols.pct[*c].is_none();
            range.iter().copied().filter(none).collect()
        };
        if let Some(p) = pct {
            let had: f32 = range.iter().filter_map(|&c| cols.pct[c]).sum();
            let (to, mut shares) = (free(&cols), vec![0.0; n]);
            if p > had && !to.is_empty() {
                spread(&mut shares, &to, &cols.max, p - had);
                for &c in &to {
                    cols.pct[c] = Some(shares[c]);
                }
            }
        }
        let widths = distribute(&cols, &range, min - gaps, true);
        for (&c, w) in range.iter().zip(widths) {
            cols.min[c] = cols.min[c].max(w);
        }
        let own = matches!(cell.width, LengthPercentageAuto::Px(_));
        let widths = distribute(&cols, &range, max - gaps, own);
        for (&c, w) in range.iter().zip(widths) {
            cols.max[c] = cols.max[c].max(w);
        }
        for &c in &range {
            cols.max[c] = cols.max[c].max(cols.min[c]);
        }
    }
    cols
}

/// Auto-layout widths of the columns `range` for `avail` px of column space
/// (CSS Tables 3 §3.9.3.1): their minima, then what percentages ask, then
/// specified widths, then max-content widths, each as far as the space goes;
/// the rest to the columns without a specified width, or the others if
/// `grow_fixed`.
fn distribute(cols: &Columns, range: &[usize], avail: f32, grow_fixed: bool) -> Vec<f32> {
    let mut w: Vec<f32> = range.iter().map(|&c| cols.min[c]).collect();
    let mut remaining = avail - w.iter().sum::<f32>();
    let wants: [&dyn Fn(usize) -> Option<f32>; 3] = [
        &|c| cols.pct[c].map(|p| p * avail),
        &|c| (cols.pct[c].is_none() && cols.fixed[c]).then_some(cols.max[c]),
        &|c| (cols.pct[c].is_none() && !cols.fixed[c]).then_some(cols.max[c]),
    ];
    for want in wants {
        if remaining <= 0.0 {
            return w;
        }
        let more: Vec<f32> = (range.iter().zip(&w))
            .map(|(&c, w)| want(c).map_or(0.0, |x| (x - w).max(0.0)))
            .collect();
        let grow: f32 = more.iter().sum();
        let part = if grow > remaining {
            remaining / grow
        } else {
            1.0
        };
        for (w, more) in w.iter_mut().zip(&more) {
            *w += more * part;
        }
        remaining -= grow;
    }
    if remaining <= 0.0 {
        return w;
    }
    let all = |f: &dyn Fn(usize) -> bool| -> Vec<usize> {
        (0..range.len()).filter(|&i| f(range[i])).collect()
    };
    let auto = all(&|c| cols.pct[c].is_none() && !cols.fixed[c]);
    let fixed = all(&|c| cols.pct[c].is_none());
    let weights =
        |of: &dyn Fn(usize) -> f32| -> Vec<f32> { range.iter().map(|&c| of(c)).collect() };
    if !auto.is_empty() {
        spread(&mut w, &auto, &weights(&|c| cols.max[c]), remaining);
    } else if !grow_fixed {
        // (A cell across columns of specified widths does not widen them.)
    } else if !fixed.is_empty() {
        spread(&mut w, &fixed, &weights(&|c| cols.max[c]), remaining);
    } else {
        let share = weights(&|c| cols.pct[c].unwrap_or(0.0));
        spread(&mut w, &all(&|_| true), &share, remaining);
    }
    w
}

/// Fixed-layout column widths (`content`: column space incl. spacing).
fn fixed_columns(tree: &BoxTree, data: &TableData, content: f32) -> (Vec<f32>, f32) {
    let n = data.cols as usize;
    let space = (content - data.hspacing * (n + 1) as f32).max(0.0);
    // (A width, and whether it is a share of the table.)
    let share = |v: &LengthPercentageAuto| matches!(v, LengthPercentageAuto::Percent(_));
    let given = data.col_widths.iter().take(n);
    let mut w: Vec<(Option<f32>, bool)> = given.map(|v| (v.resolve(space), share(v))).collect();
    w.resize(n, (None, false));
    for cell in data.cells.iter().filter(|c| c.row == 0) {
        let Some(cw) = cell.width.resolve(space) else {
            continue;
        };
        let bb = outer_width(tree, cell.node, cw, Some(space));
        let span = cell.colspan as usize;
        let per = (bb - data.hspacing * (span - 1) as f32).max(0.0) / span as f32;
        for slot in w.iter_mut().skip(cell.col as usize).take(span) {
            if slot.0.is_none() {
                *slot = (Some(per), share(&cell.width));
            }
        }
    }
    let specified: f32 = w.iter().filter_map(|v| v.0).sum();
    let unset = w.iter().filter(|v| v.0.is_none()).count();
    let mut out: Vec<f32> = w.iter().map(|v| v.0.unwrap_or(0.0)).collect();
    let extra = space - specified;
    if extra > 0.0 {
        if unset > 0 {
            for (o, v) in out.iter_mut().zip(&w) {
                if v.0.is_none() {
                    *o = extra / unset as f32;
                }
            }
        } else {
            // Lengths grow before shares do.
            let mut wide: Vec<usize> = (0..n).filter(|&c| !w[c].1).collect();
            if wide.is_empty() {
                wide = (0..n).collect();
            }
            let weights = out.clone();
            spread(&mut out, &wide, &weights, extra);
        }
    }
    let min = specified + data.hspacing * (n + 1) as f32;
    (out, min)
}

/// Max-content width of a table that [`TableData::fills`], as in Chromium.
const FILLING: f32 = 1_000_000.0;

/// Layout of the table grid box.
pub(crate) fn compute_table(tree: &mut BoxTree, id: NodeId, inputs: TaffyInput) -> LayoutOutput {
    let idx = usize::from(id);
    let kind = std::mem::replace(&mut tree.nodes[idx].kind, BoxKind::TablePart);
    let BoxKind::Table(mut data) = kind else {
        unreachable!("compute_table on a non-table box")
    };
    let out = table_inner(tree, id, &mut data, inputs);
    tree.nodes[idx].kind = BoxKind::Table(data);
    out
}

fn table_inner(
    tree: &mut BoxTree,
    id: NodeId,
    data: &mut TableData,
    inputs: TaffyInput,
) -> LayoutOutput {
    // Undo intrinsic padding of a previous pass.
    for cell in &mut data.cells {
        if cell.padded {
            tree.node_mut(cell.node).taffy.padding.top = cell.padding_top;
            clear_cache(tree, cell.node);
            cell.padded = false;
        }
    }
    let parent = inputs.parent_size;
    let (_, border, padding) = resolved_edges(tree, id, parent.width);
    let pb = (border + padding).sum_axes();
    let n = data.cols as usize;
    let hs = data.hspacing;
    let vs = data.vspacing;
    let spacing_w = if n > 0 { hs * (n + 1) as f32 } else { 0.0 };

    // Intrinsic widths.
    let auto = (!data.fixed).then(|| auto_columns(tree, data));
    let (tmin, tmax) = match &auto {
        Some(c) => (
            c.min.iter().sum::<f32>() + spacing_w + pb.width,
            c.max_content() + spacing_w + pb.width,
        ),
        None => {
            let (_, min) = fixed_columns(tree, data, 0.0);
            let max = if data.fills { FILLING } else { min };
            (min + pb.width, max + pb.width)
        }
    };
    let width = match inputs.known_dimensions.width {
        Some(w) => w,
        None => match inputs.available_space.width {
            AvailableSpace::Definite(a) => a.min(tmax).max(tmin),
            AvailableSpace::MinContent => tmin,
            AvailableSpace::MaxContent => tmax,
        },
    }
    .max(tmin);
    if inputs.run_mode == RunMode::ComputeSize && inputs.axis == RequestedAxis::Horizontal {
        return LayoutOutput::from_outer_size(taffy::Size { width, height: 0.0 });
    }
    let content = (width - pb.width).max(0.0);
    let col_w = match &auto {
        Some(c) => {
            let all: Vec<usize> = (0..n).collect();
            distribute(c, &all, (content - spacing_w).max(0.0), true)
        }
        None => fixed_columns(tree, data, content).0,
    };
    let perform = inputs.run_mode == RunMode::PerformLayout;
    let run_mode = if perform {
        RunMode::PerformLayout
    } else {
        RunMode::ComputeSize
    };

    // Column x offsets (border-box coordinates of the grid).
    let mut col_x = Vec::with_capacity(n);
    let mut x = border.left + padding.left + hs;
    for &w in &col_w {
        col_x.push(x);
        x += w + hs;
    }
    let grid_x0 = border.left + padding.left + if n > 0 { hs } else { 0.0 };
    let grid_w = (x - hs - grid_x0).max(0.0);
    if data.rtl {
        let right = width - border.right - padding.right;
        let left = border.left + padding.left;
        for (c, cx) in col_x.iter_mut().enumerate() {
            *cx = left + right - *cx - col_w[c];
        }
    }
    let span_w = |cell: &CellInfo| -> f32 {
        let (a, b) = (
            cell.col as usize,
            ((cell.col + cell.colspan) as usize).min(n),
        );
        col_w[a..b].iter().sum::<f32>() + hs * (b - a).saturating_sub(1) as f32
    };

    // First pass: natural heights and baselines.
    let nrows = data.rows.len();
    let mut natural = vec![0.0f32; data.cells.len()];
    // (Without the cell's own `height`.)
    let mut inner = vec![0.0f32; data.cells.len()];
    let mut base = vec![0.0f32; data.cells.len()];
    let mut row_h = vec![0.0f32; nrows];
    let mut row_base = vec![None::<f32>; nrows];
    let mut row_any_base = vec![0.0f32; nrows];
    for (r, row) in data.rows.iter().enumerate() {
        if let LengthPercentageAuto::Px(h) = row.height {
            row_h[r] = h;
        }
    }
    for (i, cell) in data.cells.iter().enumerate() {
        let cw = span_w(cell);
        let out = tree.compute_node(
            cell.node,
            size_input(
                taffy::Size {
                    width: Some(cw),
                    height: None,
                },
                taffy::Size {
                    width: Some(content),
                    height: None,
                },
                taffy::Size {
                    width: AvailableSpace::Definite(cw),
                    height: AvailableSpace::MaxContent,
                },
                run_mode,
                RequestedAxis::Both,
            ),
            None,
        );
        let (_, b, p) = resolved_edges(tree, cell.node, Some(content));
        let mut h = out.size.height;
        inner[i] = h;
        if let LengthPercentageAuto::Px(spec) = cell.height {
            let s = &tree.node(cell.node).style;
            let bb = if data.quirks || s.box_sizing == lumen_common::style::BoxSizing::BorderBox {
                spec
            } else {
                spec + b.top + b.bottom + p.top + p.bottom
            };
            h = h.max(bb);
        }
        natural[i] = h;
        base[i] = out
            .baselines
            .first
            .unwrap_or(out.size.height - b.bottom - p.bottom);
        let r = cell.row as usize;
        row_any_base[r] = row_any_base[r].max(base[i]);
        if valign(tree, cell.node) == Align::Baseline {
            row_base[r] = Some(row_base[r].map_or(base[i], |v: f32| v.max(base[i])));
        }
    }
    for (i, cell) in data.cells.iter().enumerate() {
        if cell.rowspan != 1 {
            continue;
        }
        let r = cell.row as usize;
        let need = match (valign(tree, cell.node), row_base[r]) {
            (Align::Baseline, Some(rb)) => rb - base[i] + natural[i],
            _ => natural[i],
        };
        row_h[r] = row_h[r].max(need);
    }
    for (i, cell) in data.cells.iter().enumerate() {
        if cell.rowspan <= 1 {
            continue;
        }
        let r0 = cell.row as usize;
        let r1 = (r0 + cell.rowspan as usize).min(nrows);
        let have: f32 = row_h[r0..r1].iter().sum::<f32>() + vs * (r1 - r0 - 1) as f32;
        if natural[i] > have {
            row_h[r1 - 1] += natural[i] - have;
        }
    }
    // Minimum table height (`height` on the table).
    let t: &BoxTree = tree;
    let min_h = t
        .node(id)
        .taffy
        .min_size
        .height
        .maybe_resolve(parent.height, |v, b| t.resolve_calc_value(v, b));
    let spacing_h = if nrows > 0 {
        vs * (nrows + 1) as f32
    } else {
        0.0
    };
    let rows_sum: f32 = row_h.iter().sum();
    if let Some(mh) = min_h {
        let extra = mh - (rows_sum + spacing_h + pb.height);
        if extra > 0.0 && nrows > 0 {
            // Rows without a height of their own share it, by their heights.
            let mut own: Vec<bool> = (data.rows.iter())
                .map(|r| matches!(r.height, LengthPercentageAuto::Px(_)))
                .collect();
            for cell in data.cells.iter().filter(|c| c.rowspan == 1) {
                own[cell.row as usize] |= matches!(cell.height, LengthPercentageAuto::Px(_));
            }
            let filled = |r: &usize| row_h[*r] > 0.0;
            let mut grow: Vec<usize> = (0..nrows).filter(|&r| !own[r]).filter(filled).collect();
            if grow.is_empty() {
                grow = (0..nrows).filter(filled).collect();
            }
            if grow.is_empty() {
                grow = (0..nrows).collect();
            }
            let weights = row_h.clone();
            spread(&mut row_h, &grow, &weights, extra);
        }
    }
    let mut row_y = Vec::with_capacity(nrows);
    let mut y = border.top + padding.top + if nrows > 0 { vs } else { 0.0 };
    for &h in &row_h {
        row_y.push(y);
        y += h + vs;
    }
    let content_bottom = if nrows > 0 {
        y
    } else {
        border.top + padding.top
    };
    let mut height = content_bottom + padding.bottom + border.bottom;
    if let Some(mh) = min_h {
        height = height.max(mh);
    }
    if let Some(h) = inputs.known_dimensions.height {
        height = height.max(h);
    }
    let first_baseline = row_y
        .first()
        .map(|&y0| y0 + row_base[0].unwrap_or(row_any_base[0]));

    let mut candidates = OofCandidates::new();
    if perform {
        // Row groups and rows.
        let mut group_y = vec![None::<(f32, f32)>; data.groups.len()];
        for (r, row) in data.rows.iter().enumerate() {
            let g = &mut group_y[row.group as usize];
            let (y0, y1) = (row_y[r], row_y[r] + row_h[r]);
            *g = Some(match *g {
                None => (y0, y1),
                Some((a, b)) => (a.min(y0), b.max(y1)),
            });
        }
        let mut cursor = border.top + padding.top;
        for (gi, &g) in data.groups.iter().enumerate() {
            let (y0, y1) = group_y[gi].unwrap_or((cursor, cursor));
            cursor = y1;
            set_part(tree, g, gi as u32, grid_x0, y0, grid_w, y1 - y0);
        }
        let (top, height) = match (row_y.first(), row_y.last(), row_h.last()) {
            (Some(&a), Some(&b), Some(&h)) => (a, b + h - a),
            _ => (0.0, 0.0),
        };
        for &(first, span, node) in &data.columns {
            let last = ((first + span) as usize).min(n);
            let Some(columns) = (first as usize..last)
                .map(|c| (col_x[c], col_x[c] + col_w[c]))
                .reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
            else {
                continue;
            };
            set_part(tree, node, 0, columns.0, top, columns.1 - columns.0, height);
        }
        let mut in_group = vec![0u32; data.groups.len()];
        for (r, row) in data.rows.iter().enumerate() {
            let gy = group_y[row.group as usize].map_or(0.0, |(a, _)| a);
            let order = in_group[row.group as usize];
            in_group[row.group as usize] += 1;
            set_part(tree, row.node, order, 0.0, row_y[r] - gy, grid_w, row_h[r]);
        }
        // Cells: final size, alignment, position (relative to their row).
        for (i, cell) in data.cells.iter_mut().enumerate() {
            let r0 = cell.row as usize;
            let r1 = (r0 + cell.rowspan as usize).min(nrows);
            let h = row_h[r0..r1].iter().sum::<f32>() + vs * (r1 - r0 - 1) as f32;
            let cw = span_w(cell);
            let offset = match valign(tree, cell.node) {
                Align::Top => 0.0,
                Align::Middle => (h - inner[i]) / 2.0,
                Align::Bottom => h - inner[i],
                Align::Baseline => row_base[r0].map_or(0.0, |rb| rb - base[i]),
            }
            .max(0.0);
            let cell_input = size_input(
                taffy::Size {
                    width: Some(cw),
                    height: Some(h),
                },
                taffy::Size {
                    width: Some(content),
                    height: None,
                },
                taffy::Size {
                    width: AvailableSpace::Definite(cw),
                    height: AvailableSpace::Definite(h),
                },
                RunMode::PerformLayout,
                RequestedAxis::Both,
            );
            let mut out = if offset > 0.01 {
                let t: &BoxTree = tree;
                let pt = cell
                    .padding_top
                    .resolve_or_zero(Some(content), |v, b| t.resolve_calc_value(v, b));
                tree.node_mut(cell.node).taffy.padding.top =
                    taffy::LengthPercentage::length(pt + offset);
                cell.padded = true;
                clear_cache(tree, cell.node);
                tree.compute_node(cell.node, cell_input, None)
            } else if (h - inner[i]).abs() > 0.01 {
                tree.compute_node(cell.node, cell_input, None)
            } else {
                // The first pass already laid the cell out at this size.
                let first = size_input(
                    taffy::Size {
                        width: Some(cw),
                        height: None,
                    },
                    taffy::Size {
                        width: Some(content),
                        height: None,
                    },
                    taffy::Size {
                        width: AvailableSpace::Definite(cw),
                        height: AvailableSpace::MaxContent,
                    },
                    RunMode::PerformLayout,
                    RequestedAxis::Both,
                );
                tree.compute_node(cell.node, first, None)
            };
            let (_, b, p) = resolved_edges(tree, cell.node, Some(content));
            let row_node = data.rows[r0].node;
            // (Its left edge: that of its last column from right to left.)
            let first = if data.rtl {
                (cell.col + cell.colspan).min(data.cols) - 1
            } else {
                cell.col
            };
            let cell_x = col_x[first as usize];
            let location = taffy::Point {
                x: cell_x - grid_x0,
                y: 0.0,
            };
            let order = tree
                .node(row_node)
                .children
                .iter()
                .position(|&c| c == cell.node)
                .unwrap_or(0) as u32;
            tree.set_unrounded_layout(
                cell.node,
                &Layout {
                    order,
                    location,
                    size: taffy::Size {
                        width: cw,
                        height: h,
                    },
                    border: b,
                    padding: p,
                    ..Layout::with_order(order)
                },
            );
            let abs = taffy::Point {
                x: cell_x,
                y: row_y[r0],
            };
            out.oof_candidates.translate(abs);
            candidates.append(&mut out.oof_candidates);
        }
    }

    LayoutOutput {
        size: taffy::Size { width, height },
        scrollable_overflow_rect: ScrollableOverflow::ZERO,
        baselines: Baselines {
            first: first_baseline,
            last: first_baseline,
        },
        top_margin: CollapsibleMarginSet::ZERO,
        bottom_margin: CollapsibleMarginSet::ZERO,
        margins_can_collapse_through: false,
        oof_candidates: if perform {
            candidates
        } else {
            OofCandidates::NONE
        },
        oof_positioning_area: perform.then_some(OofPositioningArea {
            size: taffy::Size {
                width: (width - border.left - border.right).max(0.0),
                height: (height - border.top - border.bottom).max(0.0),
            },
            offset: taffy::Point {
                x: border.left,
                y: border.top,
            },
        }),
    }
}

fn clear_cache(tree: &mut BoxTree, node: NodeId) {
    use taffy::CacheTree;
    tree.cache_clear(node);
}

/// Position a row group or row (no borders/padding of their own in our model).
fn set_part(tree: &mut BoxTree, node: NodeId, order: u32, x: f32, y: f32, w: f32, h: f32) {
    tree.set_unrounded_layout(
        node,
        &Layout {
            order,
            location: taffy::Point { x, y },
            size: taffy::Size {
                width: w,
                height: h,
            },
            ..Layout::with_order(order)
        },
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Align {
    Top,
    Middle,
    Bottom,
    Baseline,
}

fn valign(tree: &BoxTree, node: NodeId) -> Align {
    match tree.node(node).style.vertical_align {
        VerticalAlign::Top | VerticalAlign::TextTop => Align::Top,
        VerticalAlign::Middle => Align::Middle,
        VerticalAlign::Bottom | VerticalAlign::TextBottom => Align::Bottom,
        _ => Align::Baseline,
    }
}

// --- collapsed borders -------------------------------------------------------------

/// Dedup key of a derived collapsed-border cell style: original style
/// pointer, half widths, style ranks and colors per side.
type BorderKey = (usize, [u32; 4], [u8; 4], [Color; 4]);

/// One border candidate in the collapsing model.
#[derive(Clone, Copy)]
struct Candidate {
    width: f32,
    style: BorderStyle,
    color: Color,
    /// cell 4 > row 3 > row group 2 > table 1.
    origin: u8,
}

fn style_rank(s: BorderStyle) -> u8 {
    match s {
        BorderStyle::Double => 8,
        BorderStyle::Solid => 7,
        BorderStyle::Dashed => 6,
        BorderStyle::Dotted => 5,
        BorderStyle::Ridge => 4,
        BorderStyle::Outset => 3,
        BorderStyle::Groove => 2,
        BorderStyle::Inset => 1,
        BorderStyle::None | BorderStyle::Hidden => 0,
    }
}

/// CSS 2.2 §17.6.2.1 conflict resolution.
fn resolve_conflict(cands: &[Candidate]) -> Candidate {
    let none = Candidate {
        width: 0.0,
        style: BorderStyle::None,
        color: Color::TRANSPARENT,
        origin: 0,
    };
    if cands.iter().any(|c| c.style == BorderStyle::Hidden) {
        return none;
    }
    cands
        .iter()
        .copied()
        .filter(|c| c.style != BorderStyle::None && c.width > 0.0)
        .max_by(|a, b| {
            a.width
                .total_cmp(&b.width)
                .then(style_rank(a.style).cmp(&style_rank(b.style)))
                .then(a.origin.cmp(&b.origin))
        })
        .unwrap_or(none)
}

fn side(style: &ComputedStyle, s: usize, origin: u8) -> Candidate {
    let (width, st, color) = match s {
        0 => (
            style.border_width.top,
            style.border_style.top,
            style.border_color.top,
        ),
        1 => (
            style.border_width.right,
            style.border_style.right,
            style.border_color.right,
        ),
        2 => (
            style.border_width.bottom,
            style.border_style.bottom,
            style.border_color.bottom,
        ),
        _ => (
            style.border_width.left,
            style.border_style.left,
            style.border_color.left,
        ),
    };
    Candidate {
        width,
        style: st,
        color,
        origin,
    }
}

impl BoxTree {
    /// The cells of `grid` have borders of their own: those of the layout
    /// before that shared theirs are built after all.
    pub(crate) fn uncollapsed(&mut self, grid: NodeId) {
        let BoxKind::Table(data) = &self.nodes[usize::from(grid)].kind else {
            return;
        };
        for cell in &data.cells {
            if let BoxKind::Kept(k) = &self.nodes[usize::from(cell.node)].kind
                && k.flags & flags::COLLAPSED != 0
            {
                self.faults.push(k.el);
            }
        }
    }
}

/// Resolve collapsed borders: every cell gets half of each resolved shared
/// border (with the winning style and color); the grid box gets half of the
/// widest resolved outer border per side; rows and groups paint none.
pub(crate) fn collapse_borders(
    tree: &mut BoxTree,
    grid: NodeId,
    styles: &StyleMap,
    keeper: Option<&Keeper<'_>>,
) {
    let BoxKind::Table(data) = &tree.node(grid).kind else {
        return;
    };
    let nrows = data.rows.len();
    let ncols = data.cols as usize;
    if nrows == 0 || ncols == 0 {
        return;
    }
    // Slot → cell index.
    let mut slots = vec![usize::MAX; nrows * ncols];
    for (i, c) in data.cells.iter().enumerate() {
        for r in c.row as usize..((c.row + c.rowspan) as usize).min(nrows) {
            for col in c.col as usize..((c.col + c.colspan) as usize).min(ncols) {
                slots[r * ncols + col] = i;
            }
        }
    }
    let table_style = tree.node(grid).style.clone();
    let cell_styles: Vec<Arc<ComputedStyle>> = data
        .cells
        .iter()
        .map(|c| tree.node(c.node).style.clone())
        .collect();
    let row_styles: Vec<Arc<ComputedStyle>> = data
        .rows
        .iter()
        .map(|r| tree.node(r.node).style.clone())
        .collect();
    let group_styles: Vec<Arc<ComputedStyle>> = data
        .groups
        .iter()
        .map(|&g| tree.node(g).style.clone())
        .collect();
    let row_group: Vec<usize> = data.rows.iter().map(|r| r.group as usize).collect();
    let cells: Vec<(usize, usize, usize, usize)> = data
        .cells
        .iter()
        .map(|c| {
            (
                c.row as usize,
                c.col as usize,
                ((c.row + c.rowspan) as usize).min(nrows),
                ((c.col + c.colspan) as usize).min(ncols),
            )
        })
        .collect();
    let mut outer = [0.0f32; 4];
    let mut resolved: Vec<[Candidate; 4]> = Vec::with_capacity(cells.len());
    let mut cands = Vec::new();
    for (i, &(r0, c0, r1, c1)) in cells.iter().enumerate() {
        let mut sides = [resolve_conflict(&[]); 4];
        for (s, slot) in sides.iter_mut().enumerate() {
            cands.clear();
            cands.push(side(&cell_styles[i], s, 4));
            let (opp, neighbour, row_edge, at_edge) = match s {
                0 => (
                    2,
                    (r0 > 0).then(|| slots[(r0 - 1) * ncols + c0]),
                    Some((r0, r0.checked_sub(1))),
                    r0 == 0,
                ),
                1 => (
                    3,
                    (c1 < ncols).then(|| slots[r0 * ncols + c1]),
                    None,
                    c1 == ncols,
                ),
                2 => (
                    0,
                    (r1 < nrows).then(|| slots[r1 * ncols + c0]),
                    Some((r1 - 1, (r1 < nrows).then_some(r1))),
                    r1 == nrows,
                ),
                _ => (
                    1,
                    (c0 > 0).then(|| slots[r0 * ncols + c0 - 1]),
                    None,
                    c0 == 0,
                ),
            };
            if let Some(nb) = neighbour.filter(|&n| n != usize::MAX) {
                cands.push(side(&cell_styles[nb], opp, 4));
            }
            match row_edge {
                Some((own, other)) => {
                    // Horizontal edge: rows (and groups at group boundaries).
                    cands.push(side(&row_styles[own], s, 3));
                    let own_group = row_group[own];
                    match other {
                        Some(o) => {
                            cands.push(side(&row_styles[o], opp, 3));
                            if row_group[o] != own_group {
                                cands.push(side(&group_styles[own_group], s, 2));
                                cands.push(side(&group_styles[row_group[o]], opp, 2));
                            }
                        }
                        None => cands.push(side(&group_styles[own_group], s, 2)),
                    }
                }
                None => {
                    // Vertical edge: every spanned row and its group.
                    for r in r0..r1 {
                        if at_edge {
                            cands.push(side(&row_styles[r], s, 3));
                            cands.push(side(&group_styles[row_group[r]], s, 2));
                        }
                    }
                }
            }
            if at_edge {
                cands.push(side(&table_style, s, 1));
            }
            let win = resolve_conflict(&cands);
            if at_edge {
                outer[s] = outer[s].max(win.width);
            }
            *slot = win;
        }
        resolved.push(sides);
    }
    // Derived cell styles (deduplicated: identical originals + borders share one Arc).
    let mut dedup: HashMap<BorderKey, Arc<ComputedStyle>> = HashMap::new();
    let cell_nodes: Vec<NodeId> = data.cells.iter().map(|c| c.node).collect();
    for (i, node) in cell_nodes.into_iter().enumerate() {
        let mut sides = resolved[i];
        for side in &mut sides {
            // (Chrome draws thin 3D ones as plain lines.)
            if side.style.is_3d() && side.width <= 2.0 {
                side.style = BorderStyle::Solid;
            }
        }
        let half = |s: usize| sides[s].width / 2.0;
        let n = tree.node_mut(node);
        n.taffy.border = taffy::Rect {
            top: taffy::LengthPercentage::length(half(0)),
            right: taffy::LengthPercentage::length(half(1)),
            bottom: taffy::LengthPercentage::length(half(2)),
            left: taffy::LengthPercentage::length(half(3)),
        };
        // (A cell of the layout before stays if its borders came out the same.)
        if let BoxKind::Kept(kept) = &n.kind {
            let same = |old: &&Arc<ComputedStyle>| {
                let (w, l, c) = (&old.border_width, &old.border_style, &old.border_color);
                kept.flags & flags::COLLAPSED != 0
                    && [w.top, w.right, w.bottom, w.left] == [half(0), half(1), half(2), half(3)]
                    && [l.top, l.right, l.bottom, l.left] == sides.map(|s| s.style)
                    && [c.top, c.right, c.bottom, c.left] == sides.map(|s| s.color)
            };
            match keeper.and_then(|k| k.style(kept.el)).filter(same) {
                Some(old) => n.style = old.clone(),
                None => {
                    let el = kept.el;
                    tree.faults.push(el);
                }
            }
            continue;
        }
        let own = n.dom.and_then(|el| styles.get(el));
        if own.is_some_and(|s| Arc::ptr_eq(s, &n.style)) {
            n.flags |= flags::COLLAPSED;
        }
        let key = (
            Arc::as_ptr(&cell_styles[i]) as usize,
            [
                half(0).to_bits(),
                half(1).to_bits(),
                half(2).to_bits(),
                half(3).to_bits(),
            ],
            [
                style_rank(sides[0].style),
                style_rank(sides[1].style),
                style_rank(sides[2].style),
                style_rank(sides[3].style),
            ],
            [
                sides[0].color,
                sides[1].color,
                sides[2].color,
                sides[3].color,
            ],
        );
        let style = dedup
            .entry(key)
            .or_insert_with(|| {
                let mut s = (*cell_styles[i]).clone();
                s.border_width.top = half(0);
                s.border_width.right = half(1);
                s.border_width.bottom = half(2);
                s.border_width.left = half(3);
                s.border_style.top = sides[0].style;
                s.border_style.right = sides[1].style;
                s.border_style.bottom = sides[2].style;
                s.border_style.left = sides[3].style;
                s.border_color.top = sides[0].color;
                s.border_color.right = sides[1].color;
                s.border_color.bottom = sides[2].color;
                s.border_color.left = sides[3].color;
                Arc::new(s)
            })
            .clone();
        tree.node_mut(node).style = style;
    }
    // The grid: half the outer borders, no padding (CSS 2.2 §17.6.2).
    let mut ts = (*table_style).clone();
    ts.border_width.top = outer[0] / 2.0;
    ts.border_width.right = outer[1] / 2.0;
    ts.border_width.bottom = outer[2] / 2.0;
    ts.border_width.left = outer[3] / 2.0;
    ts.padding = lumen_common::geom::Edges::all(lumen_common::style::LengthPercentage::ZERO);
    // (The cells draw it.)
    ts.border_style = lumen_common::geom::Edges::all(BorderStyle::Hidden);
    let g = tree.node_mut(grid);
    g.taffy.border = taffy::Rect {
        top: taffy::LengthPercentage::length(outer[0] / 2.0),
        right: taffy::LengthPercentage::length(outer[1] / 2.0),
        bottom: taffy::LengthPercentage::length(outer[2] / 2.0),
        left: taffy::LengthPercentage::length(outer[3] / 2.0),
    };
    g.taffy.padding = taffy::Rect::zero();
    g.style = Arc::new(ts);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distribute_between_min_and_max() {
        let cols = Columns {
            min: vec![10.0, 20.0],
            max: vec![30.0, 60.0],
            pct: vec![None, None],
            fixed: vec![false, false],
        };
        // 30 px above the minimum, 60 px of growth: half of each range.
        assert_eq!(distribute(&cols, &[0, 1], 60.0, true), vec![20.0, 40.0]);
        // Beyond the maximum: extra proportional to max widths.
        assert_eq!(distribute(&cols, &[0, 1], 120.0, true), vec![40.0, 80.0]);
    }

    #[test]
    fn widest_border_wins() {
        let thin = Candidate {
            width: 1.0,
            style: BorderStyle::Solid,
            color: Color::BLACK,
            origin: 4,
        };
        let thick = Candidate {
            width: 3.0,
            style: BorderStyle::Dotted,
            color: Color::WHITE,
            origin: 1,
        };
        assert_eq!(resolve_conflict(&[thin, thick]).width, 3.0);
        let hidden = Candidate {
            style: BorderStyle::Hidden,
            ..thin
        };
        assert_eq!(resolve_conflict(&[thick, hidden]).width, 0.0);
    }
}
