//! `subgrid` (CSS Grid 2 §9): a grid item whose own tracks are the ones it
//! spans in its parent.
//!
//! taffy knows no subgrids. The tracks of a grid with subgridded items are
//! sized beforehand by laying out a stand-in, in which the subgrids'
//! items take the places of the subgrids; then the grid and its subgrids get
//! those tracks as fixed ones and lay out normally. Grids without subgrids pay
//! one look at each item's kind.

use std::sync::Arc;

use lumen_common::style::ComputedStyle;
use taffy::{
    AvailableSpace, DetailedLayoutInfo, GridTemplateComponent, LayoutOutput, Line, MaybeResolve,
    NodeId, ResolveOrZero, RunMode, compute_grid_layout, style_helpers,
};

use crate::tree::{BoxKind, BoxNode, BoxTree, Sizing, TaffyInput, fit_content, is_out_of_flow};

/// Which axes of a grid box are subgridded.
#[derive(Clone, Copy, PartialEq)]
struct Subgridded {
    columns: bool,
    rows: bool,
}

/// Whether the grid around `node` has a say in its tracks.
pub(crate) fn is_subgrid(node: &BoxNode) -> bool {
    let s = subgridded_node(node);
    s.columns || s.rows
}

fn subgridded(tree: &BoxTree, id: NodeId) -> Subgridded {
    subgridded_node(tree.node(id))
}

fn subgridded_node(node: &BoxNode) -> Subgridded {
    let is = |style: &ComputedStyle, name| {
        style
            .property_text(name)
            .is_some_and(|t| t.starts_with("subgrid"))
    };
    // (An independent formatting context has no subgridded axes.)
    let can = matches!(node.kind, BoxKind::Grid)
        && !is_out_of_flow(&node.taffy)
        && !node.style.containment.layout;
    Subgridded {
        columns: can && is(&node.style, "grid-template-columns"),
        rows: can && is(&node.style, "grid-template-rows"),
    }
}

/// The items of a grid are its in-flow children.
fn items_of(tree: &BoxTree, id: NodeId) -> Vec<NodeId> {
    let shown = |&c: &NodeId| {
        let s = &tree.node(c).taffy;
        !is_out_of_flow(s) && s.display != taffy::Display::None
    };
    tree.node(id)
        .children
        .iter()
        .copied()
        .filter(shown)
        .collect()
}

/// An item's place: the first and last grid line in both axes, from 0.
#[derive(Clone, Copy)]
struct Area {
    columns: (usize, usize),
    rows: (usize, usize),
}

/// Where the items of grid `id` go. Their contents do not matter for that, so
/// empty boxes stand in for them: subgrids nest, and laying out everything
/// inside once more per level doubled the layout time of github.com. `None` as
/// for [`measure`].
fn place(tree: &mut BoxTree, id: NodeId, mut inputs: TaffyInput) -> Option<Vec<Area>> {
    inputs.run_mode = RunMode::PerformLayout;
    let items = items_of(tree, id);
    let first = tree.nodes.len();
    let plain = Arc::new(ComputedStyle::default());
    let children = items
        .into_iter()
        .map(|item| {
            let own = &tree.node(item).taffy;
            let empty = taffy::Style {
                display: taffy::Display::Block,
                grid_column: own.grid_column.clone(),
                grid_row: own.grid_row.clone(),
                ..Default::default()
            };
            tree.push(BoxNode::new(BoxKind::Block, None, plain.clone(), empty))
        })
        .collect();
    let grid = tree.node(id);
    let mut stand_in = BoxNode::new(BoxKind::Grid, None, grid.style.clone(), grid.taffy.clone());
    stand_in.children = children;
    let stand_in = tree.push(stand_in);
    compute_grid_layout(tree, stand_in, inputs);
    let areas = tracks_of(tree, stand_in).map(|m| m.areas);
    tree.grids.remove(&stand_in);
    tree.nodes.truncate(first);
    areas
}

/// Lay out grid `id` as it is and read where its items went and how large
/// its tracks are. `None` with implicit tracks before the first line, which
/// subgrids here do not support.
fn measure(tree: &mut BoxTree, id: NodeId, mut inputs: TaffyInput) -> Option<(f32, Measured)> {
    inputs.run_mode = RunMode::PerformLayout;
    let out = fit_content(tree, id, inputs, compute_grid_layout);
    Some((out.size.width, tracks_of(tree, id)?))
}

/// What the layout of grid `id` noted.
fn tracks_of(tree: &BoxTree, id: NodeId) -> Option<Measured> {
    let Some(DetailedLayoutInfo::Grid(info)) = tree.grids.get(&id) else {
        return None;
    };
    if info.columns.negative_implicit_tracks > 0 || info.rows.negative_implicit_tracks > 0 {
        return None;
    }
    let sizes = |lines: &[Line<f32>]| lines.iter().map(|t| (t.end - t.start).abs()).collect();
    let line = |n: u16| usize::from(n.saturating_sub(1));
    Some(Measured {
        columns: sizes(&info.columns.positions),
        rows: sizes(&info.rows.positions),
        areas: info
            .items
            .iter()
            .map(|i| Area {
                columns: (line(i.column_start), line(i.column_end)),
                rows: (line(i.row_start), line(i.row_end)),
            })
            .collect(),
    })
}

struct Measured {
    columns: Vec<f32>,
    rows: Vec<f32>,
    areas: Vec<Area>,
}

/// Margin, border and padding of a subgrid.
fn edges(tree: &BoxTree, id: NodeId, width: Option<f32>) -> taffy::Rect<f32> {
    let s = &tree.node(id).taffy;
    let calc = |v, b| taffy::LayoutPartialTree::resolve_calc_value(tree, v, b);
    let margin = s
        .margin
        .map(|m| m.maybe_resolve(width, calc).unwrap_or(0.0));
    margin + s.padding.resolve_or_zero(width, calc) + s.border.resolve_or_zero(width, calc)
}

/// The space around an item of the stand-in for the subgrids it came out of.
type Around = taffy::Rect<f32>;

/// The stand-in's items: a box, its place and the space around it.
type Items = Vec<(NodeId, Area, Around)>;

fn fixed(sizes: &[f32]) -> Vec<GridTemplateComponent<String>> {
    let track = |&s: &f32| GridTemplateComponent::Single(style_helpers::length(s.max(0.0)));
    sizes.iter().map(track).collect()
}

fn auto_tracks(n: usize) -> Vec<GridTemplateComponent<String>> {
    vec![GridTemplateComponent::Single(style_helpers::auto()); n]
}

/// Replace subgrid `id` at `area` by its items for sizing the parent's
/// columns (or rows), and by empty boxes at its ends where no item has its
/// edges around it. `grid`: the parent whose tracks are sized. Only the subgridded axis of the items' places counts,
/// in the other one they fill the subgrid's.
#[allow(clippy::too_many_arguments)]
fn expand(
    tree: &mut BoxTree,
    grid: NodeId,
    id: NodeId,
    area: Area,
    around: Around,
    rows: bool,
    inputs: TaffyInput,
    out: &mut Items,
) {
    let own = subgridded(tree, id);
    let (nc, nr) = (area.columns.1 - area.columns.0, area.rows.1 - area.rows.0);
    // (Its own template for an axis that is not subgridded. The other one may
    // have its tracks already.)
    let template = {
        let s = &tree.node(id).taffy;
        (
            s.grid_template_columns.clone(),
            s.grid_template_rows.clone(),
        )
    };
    if own.columns {
        tree.node_mut(id).taffy.grid_template_columns = auto_tracks(nc);
    }
    if own.rows {
        tree.node_mut(id).taffy.grid_template_rows = auto_tracks(nr);
    }
    let mut free = inputs;
    free.known_dimensions = taffy::Size::NONE;
    free.available_space = taffy::Size {
        width: AvailableSpace::MaxContent,
        height: AvailableSpace::MaxContent,
    };
    let placed = place(tree, id, free);
    let s = &mut tree.node_mut(id).taffy;
    (s.grid_template_columns, s.grid_template_rows) = template;
    let Some(areas) = placed else {
        return;
    };
    let e = edges(tree, id, inputs.parent_size.width);
    let (_, across) = gutters(tree, grid, id, false);
    let (_, down) = gutters(tree, grid, id, true);
    let items = items_of(tree, id);
    let (n, own_axis, before, after) = if rows {
        let ends = (around.top + e.top, around.bottom + e.bottom);
        (nr, own.rows, ends.0, ends.1)
    } else {
        let ends = (around.left + e.left, around.right + e.right);
        (nc, own.columns, ends.0, ends.1)
    };
    for (first, edge) in [(true, before), (false, after)] {
        let span = |a: &Area| if rows { a.rows } else { a.columns };
        let held = |a: &Area| {
            if first {
                span(a).0 == 0
            } else {
                span(a).1 >= n
            }
        };
        if !own_axis || n == 0 || edge == 0.0 || areas.iter().any(held) {
            continue;
        }
        let empty = taffy::Style {
            display: taffy::Display::Block,
            ..Default::default()
        };
        let plain = Arc::new(ComputedStyle::default());
        let node = tree.push(BoxNode::new(BoxKind::Block, None, plain, empty));
        let (mut at, mut space) = (area, Around::zero());
        let track = if first { 0 } else { n - 1 };
        if rows {
            at.rows = (area.rows.0 + track, area.rows.0 + track + 1);
            *(if first {
                &mut space.top
            } else {
                &mut space.bottom
            }) = edge;
        } else {
            at.columns = (area.columns.0 + track, area.columns.0 + track + 1);
            *(if first {
                &mut space.left
            } else {
                &mut space.right
            }) = edge;
        }
        out.push((node, at, space));
    }
    for (item, a) in items.into_iter().zip(areas) {
        let mut at = area;
        let mut space = around;
        if own.columns {
            let (s, t) = (a.columns.0.min(nc), a.columns.1.min(nc));
            at.columns = (area.columns.0 + s, area.columns.0 + t);
            space.left = if s == 0 { around.left + e.left } else { across };
            space.right = if t == nc {
                around.right + e.right
            } else {
                across
            };
        } else {
            space.left += e.left;
            space.right += e.right;
        }
        if own.rows {
            let (s, t) = (a.rows.0.min(nr), a.rows.1.min(nr));
            at.rows = (area.rows.0 + s, area.rows.0 + t);
            space.top = if s == 0 { around.top + e.top } else { down };
            space.bottom = if t == nr {
                around.bottom + e.bottom
            } else {
                down
            };
        } else {
            space.top += e.top;
            space.bottom += e.bottom;
        }
        let nested = subgridded(tree, item);
        if at.columns.0 >= at.columns.1 || at.rows.0 >= at.rows.1 {
            continue;
        }
        let deeper = if rows {
            own.rows && nested.rows
        } else {
            own.columns && nested.columns
        };
        if deeper {
            expand(tree, grid, item, at, space, rows, inputs, out);
        } else {
            out.push((item, at, space));
        }
    }
}

/// Size the columns (or rows) of grid `id` with `items` in it.
fn size_tracks(
    tree: &mut BoxTree,
    id: NodeId,
    items: &Items,
    rows: bool,
    inputs: TaffyInput,
) -> Option<(f32, Measured)> {
    let grid = tree.node(id);
    let aligned = grid.taffy.align_items;
    let mut style = grid.taffy.clone();
    if !rows {
        style.grid_template_rows = Vec::new();
        style.grid_auto_rows = Vec::new();
    }
    let mut stand_in = BoxNode::new(BoxKind::Grid, None, grid.style.clone(), style);
    stand_in.children = items.iter().map(|i| i.0).collect();
    let stand_in = tree.push(stand_in);
    let mut saved = Vec::with_capacity(items.len());
    for (k, (item, area, around)) in items.iter().enumerate() {
        let width = inputs.parent_size.width;
        let calc = |v, b| taffy::LayoutPartialTree::resolve_calc_value(tree, v, b);
        let margin = tree.node(*item).taffy.margin;
        let own = margin.map(|m| m.maybe_resolve(width, calc));
        let add = |own: Option<f32>, more: f32, was| match own {
            _ if more == 0.0 => was,
            m => style_helpers::length(m.unwrap_or(0.0) + more),
        };
        let line = |(a, b): (usize, usize)| Line {
            start: style_helpers::line(a as i16 + 1),
            end: style_helpers::line(b as i16 + 1),
        };
        let s = &mut tree.node_mut(*item).taffy;
        saved.push((s.grid_column.clone(), s.grid_row.clone(), margin));
        // (Baselines come from a layout.)
        let baseline = rows && s.align_self.unwrap_or(aligned) == taffy::AlignItems::BASELINE;
        s.grid_column = line(area.columns);
        // For the columns every item gets a row to itself.
        s.grid_row = line(if rows { area.rows } else { (k, k + 1) });
        s.margin = taffy::Rect {
            left: add(own.left, around.left, margin.left),
            right: add(own.right, around.right, margin.right),
            top: add(own.top, around.top, margin.top),
            bottom: add(own.bottom, around.bottom, margin.bottom),
        };
        // Laying the items out as well would double the work with every grid in
        // a subgrid in a grid, and so would their heights for the columns.
        tree.node_mut(*item).sizing = match (rows, baseline) {
            (false, _) => Some(Sizing::Columns),
            (true, false) => Some(Sizing::Rows),
            (true, true) => None,
        };
    }
    let measured = measure(tree, stand_in, inputs);
    for ((item, ..), (column, row, margin)) in items.iter().zip(saved) {
        let s = &mut tree.node_mut(*item).taffy;
        (s.grid_column, s.grid_row, s.margin) = (column, row, margin);
        tree.node_mut(*item).sizing = None;
    }
    tree.grids.remove(&stand_in);
    tree.nodes.pop();
    measured
}

/// The gutters of subgrid `id` (its parent's when `normal`), and how much of
/// each side of a gutter the items next to it lose against the parent's.
fn gutters(tree: &BoxTree, parent: NodeId, id: NodeId, rows: bool) -> (f32, f32) {
    let gap = |id: NodeId| {
        let g = tree.node(id).taffy.gap;
        let calc = |v, b| taffy::LayoutPartialTree::resolve_calc_value(tree, v, b);
        (if rows { g.height } else { g.width }).resolve_or_zero(None, calc)
    };
    let style = &tree.node(id).style;
    let normal = if rows {
        style.row_gap == lumen_common::style::LengthPercentage::ZERO
            && style.property_text("row-gap").is_none()
    } else {
        style.column_gap_normal
    };
    let theirs = gap(parent);
    let own = if normal { theirs } else { gap(id) };
    (own, (own - theirs) / 2.0)
}

/// The tracks of subgrid `id` between the parent's lines `span`: the parent's
/// less its own edges, and with the gutters it wants.
fn own_tracks(tree: &mut BoxTree, parent: NodeId, id: NodeId, sizes: &[f32], rows: bool) {
    let e = edges(tree, id, None);
    let (before, after) = if rows {
        (e.top, e.bottom)
    } else {
        (e.left, e.right)
    };
    let (own, less) = gutters(tree, parent, id, rows);
    let last = sizes.len().saturating_sub(1);
    let tracks: Vec<f32> = sizes
        .iter()
        .enumerate()
        .map(|(i, s)| s - if i == 0 { before } else { less } - if i == last { after } else { less })
        .collect();
    let s = &mut tree.node_mut(id).taffy;
    if rows {
        s.grid_template_rows = fixed(&tracks);
        s.gap.height = style_helpers::length(own);
    } else {
        s.grid_template_columns = fixed(&tracks);
        s.gap.width = style_helpers::length(own);
    }
    tree.clear_layout_cache(id);
}

/// Lay out grid `id` if some of its items are subgrids.
pub(crate) fn compute(
    tree: &mut BoxTree,
    id: NodeId,
    mut inputs: TaffyInput,
) -> Option<LayoutOutput> {
    let none = Subgridded {
        columns: false,
        rows: false,
    };
    let items = items_of(tree, id);
    let kinds: Vec<Subgridded> = items.iter().map(|&i| subgridded(tree, i)).collect();
    if kinds.iter().all(|&k| k == none) {
        return None;
    }
    // A change inside must size the parent's tracks again.
    for (&item, _) in items.iter().zip(&kinds).filter(|(_, k)| **k != none) {
        tree.node_mut(item).escapes = true;
    }
    let areas = place(tree, id, inputs)?;
    let template = {
        let s = &tree.node(id).taffy;
        (
            s.grid_template_columns.clone(),
            s.grid_template_rows.clone(),
        )
    };
    for rows in [false, true] {
        let sub = |k: &Subgridded| if rows { k.rows } else { k.columns };
        if !kinds.iter().any(sub) {
            continue;
        }
        let mut all: Items = Vec::new();
        let boxes = tree.nodes.len();
        for ((&item, kind), &area) in items.iter().zip(&kinds).zip(&areas) {
            if sub(kind) {
                expand(tree, id, item, area, Around::zero(), rows, inputs, &mut all);
            } else {
                all.push((item, area, Around::zero()));
            }
        }
        let sized = size_tracks(tree, id, &all, rows, inputs);
        tree.nodes.truncate(boxes);
        let Some((width, sized)) = sized else {
            break;
        };
        let tracks = if rows { &sized.rows } else { &sized.columns };
        if !rows {
            inputs.known_dimensions.width.get_or_insert(width);
        }
        for ((&item, kind), area) in items.iter().zip(&kinds).zip(&areas) {
            let span = if rows { area.rows } else { area.columns };
            if sub(kind)
                && let Some(sizes) = tracks.get(span.0..span.1)
            {
                own_tracks(tree, id, item, sizes, rows);
            }
        }
        let s = &mut tree.node_mut(id).taffy;
        if rows {
            s.grid_template_rows = fixed(tracks);
        } else {
            s.grid_template_columns = fixed(tracks);
        }
    }
    let out = fit_content(tree, id, inputs, compute_grid_layout);
    let s = &mut tree.node_mut(id).taffy;
    (s.grid_template_columns, s.grid_template_rows) = template;
    Some(out)
}
