//! Converting the laid-out box tree into the absolute-coordinate `LayoutTree`,
//! including visual-order line emission and pixel snapping.

use std::collections::HashMap;
use std::sync::Arc;

use lumen_common::dom::NodeId as DomId;
use lumen_common::geom::{EdgeSizes, Edges, Point, Rect, Size, round};
use lumen_common::layout::{
    Backdrop, Fragment, FragmentId, FragmentKind, GridTracks, LayoutTree, PositionedGlyph,
    TextControlGeometry, TextFragment, VideoFragment, Widget, each_overflow_area, layout_unit,
    overflow_scope,
};
use lumen_common::style::{
    BorderStyle, Color, ColorScheme, ComputedStyle, ContainerSize, ContainerType, CornerRadius,
    Direction, Display, FlexDirection, GapRule, ListStyleType, Overflow, Position,
};
use taffy::NodeId;

use crate::columns::{ColumnData, ColumnMap};
use crate::control::{self, CARET_WIDTH, ControlBox, ListBox};
use crate::frags::Frags;
use crate::inline::{InlineContent, InlineResult, PieceKind};
use crate::keep::{Keeper, Source, Sources};
use crate::subtree::{self, Boundaries, Frame};
use crate::tree::{BoxKind, BoxTree, Marker, is_out_of_flow};

/// The box style of a symbol list marker drawn in `marker`'s color: a
/// filled circle (`disc`), a 1 px ring (`circle`) or a filled square,
/// `size` px across. Only inherited properties come from `marker`, so the
/// list item's own effects (opacity, transforms, …) don't apply twice.
fn symbol_box_style(marker: &ComputedStyle, symbol: ListStyleType, size: f32) -> ComputedStyle {
    let mut s = ComputedStyle::inherit_from(marker);
    s.display = Display::Block;
    match symbol {
        ListStyleType::Circle => {
            s.border_width = Edges::all(1.0);
            s.border_style = Edges::all(BorderStyle::Solid);
            s.border_color = Edges::all(marker.color);
            s.border_radius = [CornerRadius::px(size / 2.0 + 0.5); 4];
        }
        ListStyleType::Square => s.background_color = marker.color,
        _ => {
            s.background_color = marker.color;
            s.border_radius = [CornerRadius::px(size / 2.0); 4];
        }
    }
    s
}

pub(crate) fn edges(r: taffy::Rect<f32>) -> EdgeSizes {
    EdgeSizes {
        top: r.top,
        right: r.right,
        bottom: r.bottom,
        left: r.left,
    }
}

/// `l` on the 1/64 px grid (Chrome's `LayoutUnit`). Every position is a sum
/// of whole 1/64 px, which `f32` adds exactly: a box that is laid out
/// elsewhere has the same geometry, moved ([`crate::keep`]).
pub(crate) fn unit_layout(l: &taffy::Layout) -> taffy::Layout {
    let edges = |r: taffy::Rect<f32>| taffy::Rect {
        left: layout_unit(r.left),
        right: layout_unit(r.right),
        top: layout_unit(r.top),
        bottom: layout_unit(r.bottom),
    };
    taffy::Layout {
        location: l.location.map(layout_unit),
        size: l.size.map(layout_unit),
        border: edges(l.border),
        padding: edges(l.padding),
        margin: edges(l.margin),
        ..*l
    }
}

/// Glyph positions are on a grid of their own, finer than any raster.
fn glyph_unit(v: f32) -> f32 {
    round(v * 256.0) / 256.0
}

/// Move `f`, whose geometry is relative to `at`, there: onto the 1/64 px
/// grid like the boxes.
fn place(f: &mut Fragment, at: Point) {
    f.rect = Rect::new(
        at.x + layout_unit(f.rect.x),
        at.y + layout_unit(f.rect.y),
        layout_unit(f.rect.width),
        layout_unit(f.rect.height),
    );
    if let FragmentKind::Text(t) = &mut f.kind {
        let from = t.baseline;
        t.baseline = at.y + layout_unit(from);
        for g in &mut t.glyphs {
            g.x = at.x + glyph_unit(g.x);
            g.y = t.baseline + glyph_unit(g.y - from);
        }
    } else {
        let edges = |e: EdgeSizes| EdgeSizes {
            top: layout_unit(e.top),
            right: layout_unit(e.right),
            bottom: layout_unit(e.bottom),
            left: layout_unit(e.left),
        };
        f.border = edges(f.border);
        f.padding = edges(f.padding);
    }
}

/// Absolute border-box origins of every box below `root`, which is placed
/// at `origin` (out-of-flow boxes are placed relative to the containing
/// block that hoisted them).
pub(crate) fn absolute_positions(
    tree: &BoxTree,
    root: NodeId,
    origin: taffy::Point<f32>,
) -> Vec<taffy::Point<f32>> {
    let mut pos = vec![taffy::Point::ZERO; tree.nodes.len()];
    pos[usize::from(root)] = origin;
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let origin = pos[usize::from(id)];
        let node = tree.node(id);
        let shift = content_shift(tree, id);
        // (Out-of-flow children only as hoisted ones: a box visited twice
        // visits what is in it twice, and so on down.)
        let children = node.children.iter().copied();
        let in_flow = children.filter(|&c| !is_out_of_flow(&tree.node(c).taffy));
        let hoisted = node.hoisted.iter().map(|&c| (c, 0.0));
        for (c, shift) in in_flow.map(|c| (c, shift)).chain(hoisted) {
            let loc = tree.node(c).layout.location;
            pos[usize::from(c)] = taffy::Point {
                x: origin.x + layout_unit(loc.x),
                y: origin.y + layout_unit(loc.y) + shift,
            };
            stack.push(c);
        }
    }
    pos
}

/// How far a `<button>`'s in-flow content moves down to sit centered in
/// its content box (0 for other boxes and content that fills it).
pub(crate) fn content_shift(tree: &BoxTree, id: NodeId) -> f32 {
    let node = tree.node(id);
    // `text-box-trim` lifts the lines into the trimmed space.
    let trim = match &node.kind {
        BoxKind::Inline(ic) => ic.result.as_ref().map_or(0.0, |r| r.trim_start),
        _ => 0.0,
    };
    if !node.center_content {
        return layout_unit(-trim);
    }
    let l = &node.layout;
    layout_unit(centering(tree, id, l.size.height, l.border, l.padding) - trim)
}

/// [`content_shift`] of a `<button>` of `height` with its border and padding,
/// whose content is laid out.
pub(crate) fn centering(
    tree: &BoxTree,
    id: NodeId,
    height: f32,
    border: taffy::Rect<f32>,
    padding: taffy::Rect<f32>,
) -> f32 {
    let node = tree.node(id);
    let top = border.top + padding.top;
    let avail = height - top - border.bottom - padding.bottom;
    let used = match &node.kind {
        BoxKind::Inline(ic) => ic
            .result
            .as_ref()
            .and_then(|r| r.lines.last())
            .map_or(0.0, |line| line.top + line.height),
        _ => node
            .children
            .iter()
            .map(|&c| tree.node(c))
            .filter(|c| !is_out_of_flow(&c.taffy))
            .map(|c| c.layout.location.y + c.layout.size.height + c.layout.margin.bottom - top)
            .fold(0.0, f32::max),
    };
    ((avail - used) / 2.0).max(0.0)
}

/// What a box tree becomes.
pub(crate) struct Emitted {
    pub frags: Frags,
    pub text_control: Option<Box<TextControlGeometry>>,
    pub top_layer: Vec<FragmentId>,
    pub backdrops: Vec<Backdrop>,
    pub grid_tracks: HashMap<DomId, GridTracks>,
    /// The records of layout boundaries in it, laid out on their own.
    pub records: crate::memo::Records,
}

impl Emitted {
    /// The root fragment covers the viewport.
    pub fn cover(&mut self, root: FragmentId, viewport: Size) {
        for b in &self.backdrops {
            self.frags.get_mut(b.fragment).rect =
                Rect::new(0.0, 0.0, viewport.width, viewport.height);
        }
        let f = self.frags.get_mut(root);
        f.rect.width = f.rect.width.max(viewport.width - f.rect.x);
        f.rect.height = f.rect.height.max(viewport.height - f.rect.y);
    }
}

/// Measure what `tree`'s fragments scroll: `document_size` covers the
/// viewport and all fragments except control content (clipped to its
/// control). And their transforms and the query containers.
pub(crate) fn measure(tree: &mut LayoutTree, viewport: Size) {
    let fixed = tree.viewport_fixed();
    (tree.document_size, tree.scroll_overflow) =
        scroll_overflow(&tree.fragments, fixed.as_deref(), tree.root, viewport);
    tree.resolve_transforms();
    tree.container_sizes = container_sizes(&tree.fragments);
}

/// Turns the laid-out box tree into fragments. It owns the box tree and
/// frees each box's content (inline runs, shaped glyphs, line pieces,
/// children lists) as soon as its fragments exist, so the box tree shrinks
/// while the fragment tree grows instead of both peaking together.
pub(crate) struct Emitter<'a> {
    tree: BoxTree,
    pos: Vec<taffy::Point<f32>>,
    frags: Frags,
    text_control: Option<Box<TextControlGeometry>>,
    /// Glyphs of the text fragment being extended (see [`Self::end_text`]).
    glyphs: Vec<PositionedGlyph>,
    /// The text and inline box fragments of the line being emitted, still
    /// relative to their inline formatting context.
    line_frags: Vec<FragmentId>,
    /// Full layout: layout boundaries are emitted from their own subtree
    /// layout ([`subtree::layout_boundary`]) instead of the main tree.
    boundaries: Option<&'a Boundaries<'a>>,
    /// The last symbol marker's box style, shared by list items with the
    /// same marker style (`(marker style, symbol, box style)`).
    symbol_style: Option<(Arc<ComputedStyle>, ListStyleType, Arc<ComputedStyle>)>,
    /// Fragments rooting the top layer (open popovers/dialogs).
    top_layer: Vec<FragmentId>,
    /// `::backdrop` fragments (also top-layer roots) and their elements.
    backdrops: Vec<Backdrop>,
    /// Active column fragmentation of the multi-column group being emitted.
    colmap: Option<ColumnMap>,
    /// Records of boxes in boundary subtrees laid out on their own.
    records: crate::memo::Records,
    /// Track lists of grid containers in boundary subtrees laid out on
    /// their own (they win over the main tree's).
    grid_tracks: HashMap<DomId, GridTracks>,
    /// Where the fragments of kept boxes come from, by box.
    sources: Sources,
    keeper: Option<&'a Keeper<'a>>,
    /// The fragments of the layout before.
    old: &'a [Fragment],
}

/// One open inline box fragment on the current line.
struct OpenBox {
    index: u32,
    frag: FragmentId,
    left_edge: bool,
    /// Relative offset applied to the fragment.
    dx: f32,
}

/// Per-IFC state while emitting line fragments.
struct LineEmit<'c> {
    ic: &'c InlineContent,
    res: &'c InlineResult,
    /// The IFC container's fragment.
    ifc: FragmentId,
    /// Percentage basis (the container's content width).
    basis: f32,
    /// Root baseline of the current line (document px).
    baseline: f32,
    line: usize,
    stack: Vec<OpenBox>,
}

/// A rule in a gap: where its middle is across, and from where to where it
/// goes along.
type GapLine = (f32, f32, f32);

/// The lines between the tracks `own`, along the tracks `other`, but where
/// an item (`[own start, own end, other start, other end]`, lines counted
/// from 1) spans the gap.
fn track_gaps(
    own: &[taffy::Line<f32>],
    other: &[taffy::Line<f32>],
    items: &[[u16; 4]],
) -> Vec<GapLine> {
    let mut out = Vec::new();
    for (i, pair) in own.windows(2).enumerate() {
        let at = (pair[0].end + pair[1].start) / 2.0;
        // The grid line in this gap, from 1.
        let line = i as u16 + 2;
        let mut open: Option<(f32, f32)> = None;
        for (k, t) in other.iter().enumerate() {
            let track = k as u16 + 1;
            let spanned = items
                .iter()
                .any(|s| s[0] < line && line < s[1] && s[2] <= track && track < s[3]);
            open = match (spanned, open) {
                (false, None) => Some((t.start, t.end)),
                (false, Some((from, _))) => Some((from, t.end)),
                (true, done) => {
                    out.extend(done.map(|(from, to)| (at, from, to)));
                    None
                }
            };
        }
        out.extend(open.map(|(from, to)| (at, from, to)));
    }
    out
}

/// The lines between the items of a flex container (`[main start, main end,
/// cross start, cross end]`), and between its lines.
fn flex_gaps(
    boxes: Vec<[f32; 4]>,
    main: (f32, f32),
    cross: (f32, f32),
) -> (Vec<GapLine>, Vec<GapLine>) {
    let mut lines: Vec<Vec<[f32; 4]>> = Vec::new();
    for b in boxes {
        // Along the line either way (`row-reverse`).
        let joins = lines.last().is_some_and(|l| {
            let last = l[l.len() - 1];
            let on = b[2] < last[3] && b[3] > last[2] || b[2] == last[2];
            on && (b[0] >= last[1] - 0.01 || b[1] <= last[0] + 0.01)
        });
        match lines.last_mut().filter(|_| joins) {
            Some(l) => l.push(b),
            None => lines.push(vec![b]),
        }
    }
    for l in &mut lines {
        l.sort_by(|a, b| a[0].total_cmp(&b[0]));
    }
    let extent = |l: &[[f32; 4]]| {
        let from = l.iter().map(|b| b[2]).fold(f32::MAX, f32::min);
        let to = l.iter().map(|b| b[3]).fold(f32::MIN, f32::max);
        (from, to)
    };
    lines.sort_by(|a, b| extent(a).0.total_cmp(&extent(b).0));
    let single = lines.len() == 1;
    let mut between = Vec::new();
    for l in &lines {
        let (from, to) = if single {
            (cross.0, cross.0 + cross.1)
        } else {
            extent(l)
        };
        between.extend(l.windows(2).map(|p| ((p[0][1] + p[1][0]) / 2.0, from, to)));
    }
    let across = lines.windows(2).map(|p| {
        let at = (extent(&p[0]).1 + extent(&p[1]).0) / 2.0;
        (at, main.0, main.0 + main.1)
    });
    (between, across.collect())
}

impl<'a> Emitter<'a> {
    /// `pos`: absolute border-box origins ([`absolute_positions`]).
    pub fn new(
        tree: BoxTree,
        pos: Vec<taffy::Point<f32>>,
        boundaries: Option<&'a Boundaries<'a>>,
    ) -> Emitter<'a> {
        Emitter {
            tree,
            pos,
            frags: Frags::default(),
            text_control: None,
            glyphs: Vec::new(),
            line_frags: Vec::new(),
            boundaries,
            symbol_style: None,
            top_layer: Vec::new(),
            backdrops: Vec::new(),
            colmap: None,
            records: crate::memo::Records::default(),
            grid_tracks: HashMap::new(),
            sources: Sources::default(),
            keeper: None,
            old: &[],
        }
    }

    /// The tree has kept boxes: their fragments come from `sources`, out of
    /// `old`.
    pub fn keep(&mut self, sources: Sources, keeper: Option<&'a Keeper<'a>>, old: &'a [Fragment]) {
        self.sources = sources;
        self.keeper = keeper;
        self.old = old;
    }

    /// Emit the kept box `id`.
    fn emit_kept(&mut self, id: NodeId, parent: Option<FragmentId>) -> FragmentId {
        let source = self.sources.take(usize::from(id));
        let margin = edges(unit_layout(&self.tree.node(id).layout).margin);
        match source.expect("kept boxes have a source") {
            Source::Fresh(laid) => {
                let out = laid.emit(self.boundaries, self.keeper, self.old);
                let at = self.append(parent, out);
                self.frags.get_mut(at).margin = margin;
                at
            }
            Source::Move { from, by } => {
                let at = self.frags.push_moved(from, by, margin);
                if let Some(p) = parent {
                    self.frags.get_mut(p).children.push(at);
                }
                at
            }
        }
    }

    /// Add a fragment of the line being emitted, relative to its inline
    /// formatting context until the line is complete.
    fn push_inline(&mut self, parent: FragmentId, fragment: Fragment) -> FragmentId {
        let id = self.push(Some(parent), fragment);
        self.line_frags.push(id);
        id
    }

    /// Add a fragment whose geometry is relative to `at`.
    pub(crate) fn push_at(
        &mut self,
        parent: FragmentId,
        at: Point,
        mut fragment: Fragment,
    ) -> FragmentId {
        place(&mut fragment, at);
        self.push(Some(parent), fragment)
    }

    pub(crate) fn push(&mut self, parent: Option<FragmentId>, fragment: Fragment) -> FragmentId {
        let id = self.frags.push(fragment);
        if let Some(p) = parent {
            self.frags.get_mut(p).children.push(id);
        }
        id
    }

    /// Give the open text fragment `current` its collected glyphs (exact
    /// capacity) and close it.
    fn end_text(&mut self, current: &mut Option<(u32, FragmentId)>) {
        if let Some((_, f)) = current.take()
            && let FragmentKind::Text(t) = &mut self.frags.get_mut(f).kind
        {
            t.glyphs = self.glyphs.as_slice().to_vec();
        }
        self.glyphs.clear();
    }

    /// Emit box `id` and its subtree; returns its fragment. Every box is
    /// emitted once; its content is dropped afterwards.
    pub fn emit_box(&mut self, id: NodeId, parent: Option<FragmentId>) -> FragmentId {
        let idx = usize::from(id);
        if matches!(self.tree.nodes[idx].kind, BoxKind::Kept(_)) {
            return self.emit_kept(id, parent);
        }
        let layout = unit_layout(&self.tree.nodes[idx].layout);
        let mut origin = self.pos[idx];
        let mut rect = Rect::new(origin.x, origin.y, layout.size.width, layout.size.height);
        if let Some(map) = &self.colmap {
            let top = rect.y;
            let bottom = rect.y + rect.height;
            let c0 = map.column_of(top);
            let c1 = map.column_of((bottom - 0.01).max(top));
            if c0 != c1 && rect.height > 0.0 {
                return self.emit_box_split(id, parent, c0, c1);
            }
            let dx = map.x_shift(c0);
            let dy = map.y_shift(c0);
            origin.x += dx;
            origin.y += dy;
            rect.x += dx;
            let (top, bottom) = map.place(c0, top, bottom);
            (rect.y, rect.height) = (top, bottom - top);
        }
        if matches!(self.tree.nodes[idx].kind, BoxKind::Turned(_)) {
            return self.emit_turned(id, parent, rect);
        }
        let node = &self.tree.nodes[idx];
        let kind = match &node.kind {
            BoxKind::Replaced(r) => match (&r.video, &r.image) {
                (Some(surface), poster) => FragmentKind::Video(VideoFragment {
                    surface: surface.clone(),
                    poster: poster.clone(),
                    controls: r.controls,
                    cues: None,
                }),
                (None, Some(img)) => FragmentKind::Image(img.clone()),
                (None, None) => FragmentKind::Box,
            },
            BoxKind::Control(cb) => FragmentKind::Control(cb.widget, cb.state),
            _ => FragmentKind::Box,
        };
        let fragment = Fragment {
            node: node.dom,
            style: node.style.clone(),
            rect,
            border: edges(layout.border),
            padding: edges(layout.padding),
            kind,
            margin: edges(layout.margin),
            sub: [0; 4],
            children: Vec::new(),
        };
        // A top-layer root is emitted here, never from a boundary subtree:
        // its backdrop goes right before it under the same parent.
        if let Some(bx) = self.boundaries
            && !node.top_layer
            && let Some(el) = node.dom
            && !node.counters_cross
            && subtree::is_boundary_kind(&node.kind)
            && let Some(fixed_height) = bx.boundary(el)
        {
            // Content-independent geometry: the box full layout would
            // emit, and its height only if that is fixed too.
            let frame = Frame::new(&fragment, &node.style, fixed_height);
            if let Some(out) =
                subtree::layout_boundary(bx.input(), el, &frame, self.keeper, self.old)
            {
                self.records.boundaries.push(el);
                return self.append(parent, out);
            }
        }
        let has_marker = node.marker.is_some();
        let is_top_layer = node.top_layer;
        if is_top_layer
            && let Some((style, modal)) = node.backdrop.clone()
            && let Some(owner) = node.dom
        {
            // The backdrop paints right below its element in the top layer;
            // `finish` sizes it to the viewport (it is `position: fixed`).
            let backdrop = self.push(
                parent,
                Fragment {
                    node: None,
                    style,
                    rect: Rect::ZERO,
                    border: EdgeSizes::default(),
                    padding: EdgeSizes::default(),
                    kind: FragmentKind::Box,
                    margin: EdgeSizes::default(),
                    sub: [0; 4],
                    children: Vec::new(),
                },
            );
            self.top_layer.push(backdrop);
            self.backdrops.push(Backdrop {
                fragment: backdrop,
                owner,
                modal,
            });
        }
        let frag = self.push(parent, fragment);
        if is_top_layer {
            self.top_layer.push(frag);
        }
        let cx = origin.x + layout.border.left + layout.padding.left;
        let cy = origin.y + layout.border.top + layout.padding.top + content_shift(&self.tree, id);
        let content_w = layout.content_box_width();
        if has_marker {
            self.emit_marker(id, frag, cx, cy, cy - origin.y, content_w);
        }
        let node = &mut self.tree.nodes[idx];
        let kind = std::mem::replace(&mut node.kind, BoxKind::Block);
        let children = std::mem::take(&mut node.children);
        match &kind {
            BoxKind::Inline(ic) => self.emit_lines(ic, frag, cx, cy, content_w),
            BoxKind::Control(cb) => self.emit_control(cb, frag, origin, &layout),
            BoxKind::Math(math) => {
                // (On its own line it is in the middle.)
                let block = self.tree.nodes[idx].style.display == Display::Block;
                let room = if block { content_w - math.width } else { 0.0 };
                let at = Point::new(cx, cy);
                self.emit_math(math, frag, at, (room / 2.0).max(0.0), math.ascent);
            }
            BoxKind::Columns(cd) if self.colmap.is_none() => {
                self.emit_columns(cd, frag, origin, &layout, &children);
            }
            _ => {
                if matches!(kind, BoxKind::Grid | BoxKind::Flex) {
                    self.emit_gap_rules(id, frag, origin, &layout, &children);
                }
                for &c in &children {
                    self.emit_box(c, Some(frag));
                }
            }
        }
        frag
    }

    /// The `column-rule` and `row-rule` lines of a grid or flex container:
    /// in the middle of each gap, interrupted by what spans it.
    fn emit_gap_rules(
        &mut self,
        id: NodeId,
        frag: FragmentId,
        origin: taffy::Point<f32>,
        layout: &taffy::Layout,
        children: &[NodeId],
    ) {
        let style = self.tree.node(id).style.clone();
        let columns = GapRule {
            width: style.column_rule_width,
            style: style.column_rule_style,
            color: style.column_rule_color,
        };
        let shown = |r: &GapRule| {
            r.width > 0.0
                && !matches!(r.style, BorderStyle::None | BorderStyle::Hidden)
                && !r.color.is_transparent()
        };
        let columns = Some(columns).filter(shown);
        let rows = style.row_rule.as_deref().copied().filter(shown);
        if columns.is_none() && rows.is_none() {
            return;
        }
        // Lines across: `(center, from, to)`, in the box.
        let (upright, level): (Vec<GapLine>, Vec<GapLine>);
        let content = (
            (
                layout.border.left + layout.padding.left,
                layout.border.top + layout.padding.top,
            ),
            (layout.content_box_width(), layout.content_box_height()),
        );
        if let Some(taffy::DetailedLayoutInfo::Grid(g)) = self.tree.grids.get(&id) {
            let spans = |at: fn(&taffy::DetailedGridItemsInfo) -> [u16; 4]| -> Vec<[u16; 4]> {
                g.items.iter().map(at).collect()
            };
            let across = spans(|i| [i.column_start, i.column_end, i.row_start, i.row_end]);
            upright = track_gaps(&g.columns.positions, &g.rows.positions, &across);
            let along = spans(|i| [i.row_start, i.row_end, i.column_start, i.column_end]);
            level = track_gaps(&g.rows.positions, &g.columns.positions, &along);
        } else {
            let row = matches!(
                style.flex_direction,
                FlexDirection::Row | FlexDirection::RowReverse
            );
            let boxes: Vec<[f32; 4]> = children
                .iter()
                .map(|&c| self.tree.node(c))
                .filter(|n| !matches!(n.style.position, Position::Absolute | Position::Fixed))
                .map(|n| {
                    let (l, m) = (&n.layout, &n.layout.margin);
                    let x = (l.location.x - m.left, l.location.x + l.size.width + m.right);
                    let y = (
                        l.location.y - m.top,
                        l.location.y + l.size.height + m.bottom,
                    );
                    let (main, cross) = if row { (x, y) } else { (y, x) };
                    [main.0, main.1, cross.0, cross.1]
                })
                .collect();
            let (from, size) = content;
            let (main, cross) = if row {
                ((from.0, size.0), (from.1, size.1))
            } else {
                ((from.1, size.1), (from.0, size.0))
            };
            let (between, lines) = flex_gaps(boxes, main, cross);
            (upright, level) = if row {
                (between, lines)
            } else {
                (lines, between)
            };
        }
        for (rule, lines, vertical) in [(columns, upright, true), (rows, level, false)] {
            let Some(rule) = rule else { continue };
            for (at, from, to) in lines {
                let mut style = ComputedStyle {
                    display: Display::Block,
                    ..Default::default()
                };
                let start = at - rule.width / 2.0;
                let (rect, border) = if vertical {
                    style.border_width.left = rule.width;
                    style.border_style.left = rule.style;
                    style.border_color.left = rule.color;
                    (
                        Rect::new(start, from, rule.width, to - from),
                        EdgeSizes::new(0.0, 0.0, 0.0, rule.width),
                    )
                } else {
                    style.border_width.top = rule.width;
                    style.border_style.top = rule.style;
                    style.border_color.top = rule.color;
                    (
                        Rect::new(from, start, to - from, rule.width),
                        EdgeSizes::new(rule.width, 0.0, 0.0, 0.0),
                    )
                };
                self.push_at(
                    frag,
                    Point::new(origin.x, origin.y),
                    Fragment {
                        node: None,
                        style: Arc::new(style),
                        rect,
                        border,
                        padding: EdgeSizes::ZERO,
                        kind: FragmentKind::Box,
                        margin: EdgeSizes::ZERO,
                        sub: [0; 4],
                        children: Vec::new(),
                    },
                );
            }
        }
    }

    /// Emit the box `id` of another writing mode, whose border box is
    /// `rect`, and what is in it.
    fn emit_turned(&mut self, id: NodeId, parent: Option<FragmentId>, rect: Rect) -> FragmentId {
        let node = self.tree.node_mut(id);
        let top_layer = node.top_layer;
        let BoxKind::Turned(mut turned) = std::mem::replace(&mut node.kind, BoxKind::Block) else {
            unreachable!("only for turned boxes")
        };
        let mut tree = std::mem::take(&mut turned.tree);
        let pos = absolute_positions(&tree, turned.root, taffy::Point::ZERO);
        crate::control::layout_inner(&mut tree, &pos);
        let mut inner = Emitter::new(tree, pos, None);
        inner.emit_box(turned.root, None);
        let mut out = inner.done();
        // Carets are only placed in horizontal fields.
        out.text_control = None;
        turned.place(out.frags.iter_mut(), &rect);
        out.frags.get_mut(FragmentId(0)).margin = edges(self.tree.node(id).layout.margin);
        let at = self.append(parent, out);
        if top_layer {
            self.top_layer.push(at);
        }
        at
    }

    /// Emit a multi-column container's children: each group's content is
    /// fragmented (with its rules) and `column-span: all` boxes are emitted
    /// at full width.
    fn emit_columns(
        &mut self,
        cd: &ColumnData,
        frag: FragmentId,
        origin: taffy::Point<f32>,
        layout: &taffy::Layout,
        children: &[NodeId],
    ) {
        let content_left = origin.x + layout.border.left + layout.padding.left;
        let content_width = layout.content_box_width();
        for &child in children {
            let Some(g) = cd.groups.iter().find(|g| g.wrapper == child) else {
                self.emit_box(child, Some(frag));
                continue;
            };
            let wpos = self.pos[usize::from(child)];
            let wlayout = unit_layout(&self.tree.nodes[usize::from(child)].layout);
            let gx = wpos.x + wlayout.border.left + wlayout.padding.left;
            let gy = wpos.y + wlayout.border.top + wlayout.padding.top;
            let gw = wlayout.content_box_width();
            if let Some(rule) = &cd.rule {
                let (cw, gap) = (cd.width, cd.gap);
                // Rules exist between the columns actually established (an
                // overflow column past a fixed height has its rule too).
                for i in 1..g.breaks.len() {
                    let step = i as f32 * (cw + gap);
                    let x = if cd.rtl {
                        content_width - step + gap / 2.0 - rule.width / 2.0
                    } else {
                        step - gap / 2.0 - rule.width / 2.0
                    };
                    // A box whose left border is the rule: paint draws its
                    // style (dashed, dotted, double, …) like a border.
                    let mut style = ComputedStyle {
                        display: Display::Block,
                        ..Default::default()
                    };
                    style.border_width.left = rule.width;
                    style.border_style.left = rule.style;
                    style.border_color.left = rule.color;
                    self.push_at(
                        frag,
                        Point::new(content_left, gy),
                        Fragment {
                            node: None,
                            style: Arc::new(style),
                            rect: Rect::new(x, 0.0, rule.width, g.height),
                            border: EdgeSizes::new(0.0, 0.0, 0.0, rule.width),
                            padding: EdgeSizes::ZERO,
                            kind: FragmentKind::Box,
                            margin: EdgeSizes::ZERO,
                            sub: [0; 4],
                            children: Vec::new(),
                        },
                    );
                }
            }
            self.colmap = Some(ColumnMap {
                base_y: gy,
                width: cd.width,
                gap: cd.gap,
                breaks: g.breaks.clone(),
                lifts: g.lifts.clone(),
                rtl: cd.rtl,
            });
            self.emit_group_wrapper(child, frag, gx, gy, gw);
            self.colmap = None;
        }
    }

    /// Emit a group wrapper's content into `frag` (the wrapper itself is
    /// anonymous and generates no fragment of its own).
    fn emit_group_wrapper(
        &mut self,
        wrapper: NodeId,
        frag: FragmentId,
        cx: f32,
        cy: f32,
        content_w: f32,
    ) {
        let idx = usize::from(wrapper);
        let node = &mut self.tree.nodes[idx];
        let kind = std::mem::replace(&mut node.kind, BoxKind::Block);
        let children = std::mem::take(&mut node.children);
        match kind {
            BoxKind::Inline(ic) => {
                let trim = ic
                    .result
                    .as_ref()
                    .map_or(0.0, |r| layout_unit(r.trim_start));
                self.emit_lines_mapped(&ic, frag, cx, cy - trim, content_w);
            }
            _ => {
                for c in children {
                    self.emit_box(c, Some(frag));
                }
            }
        }
    }

    /// Emit a box that spans several column boxes: one fragment per column
    /// segment (background/borders clipped at the break), with inline lines
    /// distributed to the column they start in.
    fn emit_box_split(
        &mut self,
        id: NodeId,
        parent: Option<FragmentId>,
        c0: usize,
        c1: usize,
    ) -> FragmentId {
        let map = self
            .colmap
            .clone()
            .expect("split emission needs a column map");
        let idx = usize::from(id);
        let layout = unit_layout(&self.tree.nodes[idx].layout);
        let origin = self.pos[idx];
        let rect = Rect::new(origin.x, origin.y, layout.size.width, layout.size.height);
        let node = &mut self.tree.nodes[idx];
        let mut kind = std::mem::replace(&mut node.kind, BoxKind::Block);
        let children = std::mem::take(&mut node.children);
        let has_marker = node.marker.is_some();
        let style = node.style.clone();
        let dom = node.dom;
        let content_kind = match &kind {
            BoxKind::Replaced(r) => match (&r.video, &r.image) {
                (Some(surface), poster) => FragmentKind::Video(VideoFragment {
                    surface: surface.clone(),
                    poster: poster.clone(),
                    controls: r.controls,
                    cues: None,
                }),
                (None, Some(img)) => FragmentKind::Image(img.clone()),
                (None, None) => FragmentKind::Box,
            },
            BoxKind::Control(cb) => FragmentKind::Control(cb.widget, cb.state),
            _ => FragmentKind::Box,
        };
        let bottom = rect.y + layout.size.height;
        let mut segs: Vec<(usize, f32, f32, FragmentId)> = Vec::new();
        for c in c0..=c1 {
            let start = rect.y.max(map.column_range(c).0);
            let end = bottom.min(map.column_range(c).1);
            if end <= start {
                continue;
            }
            let mut border = edges(layout.border);
            let mut padding = edges(layout.padding);
            if start > rect.y + 0.01 {
                border.top = 0.0;
                padding.top = 0.0;
            }
            if end < bottom - 0.01 {
                border.bottom = 0.0;
                padding.bottom = 0.0;
            }
            let fkind = if segs.is_empty() {
                content_kind.clone()
            } else {
                FragmentKind::Box
            };
            let frag = self.push(
                parent,
                Fragment {
                    node: dom,
                    style: style.clone(),
                    rect: {
                        let (top, bottom) = map.place(c, start, end);
                        Rect::new(
                            rect.x + map.x_shift(c),
                            top,
                            layout.size.width,
                            bottom - top,
                        )
                    },
                    border,
                    padding,
                    kind: fkind,
                    sub: [0; 4],
                    margin: EdgeSizes {
                        top: if start > rect.y + 0.01 {
                            0.0
                        } else {
                            layout.margin.top
                        },
                        bottom: if end < bottom - 0.01 {
                            0.0
                        } else {
                            layout.margin.bottom
                        },
                        left: layout.margin.left,
                        right: layout.margin.right,
                    },
                    children: Vec::new(),
                },
            );
            segs.push((c, start, end, frag));
        }
        if segs.is_empty() {
            let frag = self.push(
                parent,
                Fragment {
                    node: dom,
                    style,
                    rect: Rect::new(rect.x, rect.y, layout.size.width, layout.size.height),
                    border: edges(layout.border),
                    padding: edges(layout.padding),
                    kind: content_kind,
                    margin: edges(layout.margin),
                    sub: [0; 4],
                    children: Vec::new(),
                },
            );
            return frag;
        }
        let first = segs[0].3;
        if has_marker {
            let cx = origin.x + layout.border.left + layout.padding.left + map.x_shift(c0);
            let top = layout.border.top + layout.padding.top;
            let cy = origin.y + top + map.y_shift(c0);
            let content_w = layout.content_box_width();
            self.emit_marker(id, first, cx, cy, top, content_w);
        }
        match &mut kind {
            BoxKind::Inline(ic) => {
                let trim = ic
                    .result
                    .as_ref()
                    .map_or(0.0, |r| layout_unit(r.trim_start));
                let base_y = origin.y + layout.border.top + layout.padding.top - trim;
                let base_x = origin.x + layout.border.left + layout.padding.left;
                let content_w = layout.content_box_width();
                let mut ranges: Vec<(usize, usize, usize)> = Vec::new();
                if let Some(res) = ic.result.as_ref() {
                    for &(c, start, end, _) in &segs {
                        let sel: Vec<usize> = res
                            .lines
                            .iter()
                            .enumerate()
                            .filter(|(_, l)| {
                                let top = base_y + layout_unit(l.top);
                                top >= start - 0.01 - trim && top < end - 0.01
                            })
                            .map(|(i, _)| i)
                            .collect();
                        if let Some(&lo) = sel.first() {
                            ranges.push((c, lo, sel[sel.len() - 1] + 1));
                        }
                    }
                }
                for (c, lo, hi) in ranges {
                    if let Some(&(_, _, _, frag)) = segs.iter().find(|s| s.0 == c) {
                        let cx = base_x + map.x_shift(c);
                        self.emit_lines_part(
                            ic,
                            frag,
                            cx,
                            base_y,
                            content_w,
                            lo,
                            hi,
                            map.y_shift(c),
                        );
                    }
                }
            }
            BoxKind::Block | BoxKind::Columns(_) => {
                for &c in &children {
                    let child_top = self.pos[usize::from(c)].y;
                    let col = map.column_of(child_top);
                    let p = segs.iter().find(|s| s.0 == col).map_or(first, |s| s.3);
                    self.emit_box(c, Some(p));
                }
            }
            _ => {}
        }
        first
    }

    /// Append a separately laid-out subtree (fragment 0 is its root,
    /// local ids) as a child of `parent`.
    fn append(&mut self, parent: Option<FragmentId>, out: Emitted) -> FragmentId {
        self.records.absorb(out.records);
        self.grid_tracks.extend(out.grid_tracks);
        let offset = self.frags.len() as u32;
        self.frags.append(out.frags);
        if let Some(p) = parent {
            self.frags.get_mut(p).children.push(FragmentId(offset));
        }
        if out.text_control.is_some() {
            self.text_control = out.text_control;
        }
        // Top-layer roots (and backdrops) inside the boundary keep their
        // place in the top layer.
        self.top_layer
            .extend(out.top_layer.iter().map(|t| FragmentId(t.0 + offset)));
        self.backdrops
            .extend(out.backdrops.iter().map(|b| Backdrop {
                fragment: FragmentId(b.fragment.0 + offset),
                ..*b
            }));
        FragmentId(offset)
    }

    /// Children of a control fragment: list-box rows, or selection
    /// highlight boxes and the inner text (scrolled); the focused text
    /// control's [`TextControlGeometry`].
    fn emit_control(
        &mut self,
        cb: &ControlBox,
        frag: FragmentId,
        origin: taffy::Point<f32>,
        layout: &taffy::Layout,
    ) {
        let (pad, content) = snapped_boxes(origin, layout);
        let (cx, cy) = (content.x, content.y);
        let (content_w, content_h) = (content.width, content.height);
        if let Some(list) = cb.list.as_deref() {
            self.emit_rows(list, cb.scroll.y, frag, cx, cy, content_w, content_h);
            return;
        }
        if !cb.ticks.is_empty() {
            let mut style = ComputedStyle::inherit_from(&self.frags.get_mut(frag).style);
            style.background_color = match style.color_scheme {
                ColorScheme::Light => Color::rgb(0x10, 0x10, 0x10),
                ColorScheme::Dark => Color::WHITE,
            };
            let style = Arc::new(style);
            // (Chrome's places: a little before the middle of the thumb.)
            let zoom = style.zoom();
            let thumb = control::SLIDER_THUMB * zoom;
            for &at in &cb.ticks {
                let at = if cb.rtl { 1.0 - at } else { at };
                let x = cx + thumb / 2.0 - 3.0 * zoom + (content_w - thumb).max(0.0) * at;
                self.push(
                    Some(frag),
                    Fragment {
                        node: None,
                        style: style.clone(),
                        rect: Rect::new(
                            x.floor(),
                            (cy + content_h / 2.0).floor() + 7.0 * zoom,
                            zoom,
                            4.0 * zoom,
                        ),
                        border: EdgeSizes::ZERO,
                        padding: EdgeSizes::ZERO,
                        kind: FragmentKind::Box,
                        margin: EdgeSizes::ZERO,
                        sub: [0; 4],
                        children: Vec::new(),
                    },
                );
            }
            return;
        }
        let text_h = cb.inner.map_or(cb.strut.line_height, |i| {
            self.tree.node(i).layout.size.height
        });
        let inner = cb
            .inner
            .map(|i| std::mem::replace(&mut self.tree.node_mut(i).kind, BoxKind::Block));
        let ic = match &inner {
            Some(BoxKind::Inline(ic)) => Some(&**ic),
            _ => None,
        };
        let w = (content_w - cb.start_reserve - cb.end_reserve).max(0.0);
        let ox = cx
            + if cb.rtl {
                cb.end_reserve
            } else {
                cb.start_reserve
            };
        let oy = cy
            + if cb.center {
                (content_h - text_h) / 2.0
            } else {
                0.0
            };
        let Some(edit) = cb.text.as_deref() else {
            if let Some(ic) = ic {
                self.emit_lines(ic, frag, layout_unit(ox), layout_unit(oy), w);
            }
            return;
        };
        let (mut sx, mut sy) = (0.0f32, 0.0f32);
        let mut lines = Vec::new();
        // (An empty line at the end is none of the inline layout's.)
        let mut height = text_h;
        if edit
            .newlines
            .last()
            .is_some_and(|n| n + 1 == edit.value_len)
        {
            height += cb.strut.line_height;
        }
        if edit.focus.is_some() || cb.scroll != Point::ZERO {
            lines = control::caret_lines(ic, edit, cb, w);
            let (lo, hi) = control::extent_x(&lines);
            sx = cb
                .scroll
                .x
                .clamp(lo.min(0.0), (hi + CARET_WIDTH - w).max(0.0));
            if edit.multiline {
                let bottom = lines.last().map_or(0.0, |l| l.top + l.height);
                height = bottom.max(text_h);
                sy = cb.scroll.y.clamp(0.0, (height - content_h).max(0.0));
            }
            if let Some(focus) = edit.focus.as_ref().filter(|_| !edit.scrolled) {
                let offset = focus.selection.focus();
                let line = &lines[control::caret_line(&lines, offset)];
                let x = control::caret_x(line, offset);
                let visible = (w - CARET_WIDTH).max(0.0);
                if x - sx < 0.0 {
                    sx = x;
                } else if x - sx > visible {
                    sx = x - visible;
                }
                if edit.multiline {
                    if line.top - sy < 0.0 {
                        sy = line.top;
                    } else if line.top + line.height - sy > content_h {
                        sy = line.top + line.height - content_h;
                    }
                    sy = sy.max(0.0);
                }
            }
        }
        if edit.multiline {
            self.frags.get_mut(frag).kind =
                FragmentKind::Control(Widget::Lines { height, scroll: sy }, cb.state);
        }
        // Whole-px text origin keeps glyphs and caret stops aligned after snapping.
        let fx = (ox - sx).round();
        let fy = (oy - sy).round();
        if let Some(focus) = &edit.focus {
            for line in &mut lines {
                line.top += fy;
                for s in &mut line.stops {
                    s.1 += fx;
                }
            }
            if let Some(hs) = &focus.highlight {
                let (a, b) = (focus.selection.start, focus.selection.end);
                for line in &lines {
                    let (lo, hi) = line
                        .stops
                        .iter()
                        .filter(|s| s.0 >= a && s.0 <= b)
                        .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), s| {
                            (lo.min(s.1), hi.max(s.1))
                        });
                    if hi > lo {
                        self.push(
                            Some(frag),
                            Fragment {
                                node: None,
                                style: hs.clone(),
                                rect: Rect::new(lo, line.top, hi - lo, line.height),
                                border: EdgeSizes::ZERO,
                                padding: EdgeSizes::ZERO,
                                kind: FragmentKind::Box,
                                margin: EdgeSizes::ZERO,
                                sub: [0; 4],
                                children: Vec::new(),
                            },
                        );
                    }
                }
            }
        }
        if let Some(ic) = ic {
            self.emit_lines(ic, frag, fx, fy, w);
        }
        if edit.focus.is_some() {
            self.text_control = Some(Box::new(TextControlGeometry {
                element: edit.element,
                clip: pad,
                scroll: Point::new(sx, sy),
                lines,
            }));
        }
    }

    /// The visible option rows of a list box, scrolled by `scroll_y`.
    #[allow(clippy::too_many_arguments)]
    fn emit_rows(
        &mut self,
        list: &ListBox,
        scroll_y: f32,
        parent: FragmentId,
        cx: f32,
        cy: f32,
        w: f32,
        h: f32,
    ) {
        let rh = list.row_height;
        if rh <= 0.0 {
            return;
        }
        let total = list.rows.len() as f32 * rh;
        let sy = scroll_y.clamp(0.0, (total - h).max(0.0)).round();
        let first = (sy / rh).floor() as usize;
        for (i, row) in list.rows.iter().enumerate().skip(first) {
            let top = i as f32 * rh - sy;
            if top >= h {
                break;
            }
            let at = Point::new(cx, cy);
            let f = self.push_at(
                parent,
                at,
                Fragment {
                    node: Some(row.dom),
                    style: row.style.clone(),
                    rect: Rect::new(0.0, top, w, rh),
                    border: EdgeSizes::ZERO,
                    padding: EdgeSizes::ZERO,
                    kind: FragmentKind::Box,
                    margin: EdgeSizes::ZERO,
                    sub: [0; 4],
                    children: Vec::new(),
                },
            );
            if row.shaped.glyphs.is_empty() {
                continue;
            }
            let m = row.shaped.metrics;
            let baseline = top + (rh - (m.ascent + m.descent)) / 2.0 + m.ascent;
            let rtl = row.style.direction == Direction::Rtl;
            let x0 = if rtl {
                w - row.indent - row.shaped.width
            } else {
                row.indent
            };
            let mut pen = x0;
            let glyphs = row
                .shaped
                .glyphs
                .iter()
                .map(|g| {
                    let pg = PositionedGlyph {
                        font: g.font,
                        glyph_id: g.glyph_id,
                        cluster: 0,
                        x: pen + g.x_offset,
                        y: baseline + g.y_offset,
                    };
                    pen += g.x_advance;
                    pg
                })
                .collect();
            self.push_at(
                f,
                at,
                Fragment {
                    node: Some(row.dom),
                    style: row.style.clone(),
                    rect: Rect::new(x0, top, row.shaped.width, rh),
                    border: EdgeSizes::ZERO,
                    padding: EdgeSizes::ZERO,
                    kind: FragmentKind::Text(TextFragment {
                        font_size: row.style.font_size,
                        metrics: m,
                        baseline,
                        glyphs,
                        text_range: 0..0,
                        bidi_level: u8::from(rtl),
                        turn: 0,
                        sub: 0,
                    }),
                    margin: EdgeSizes::ZERO,
                    sub: [0; 4],
                    children: Vec::new(),
                },
            );
        }
    }

    /// The marker of list item `id`, whose content box is at `(cx, cy)`,
    /// `top` below its border box.
    fn emit_marker(
        &mut self,
        id: NodeId,
        parent: FragmentId,
        cx: f32,
        cy: f32,
        top: f32,
        content_w: f32,
    ) {
        let Some(marker) = self.tree.node_mut(id).marker.take() else {
            return;
        };
        let node = self.tree.node(id);
        let m = marker.shaped.metrics;
        let half = ((marker.line_height - (m.ascent + m.descent)) / 2.0).floor();
        // (All relative to the content box.)
        let baseline = match &node.kind {
            BoxKind::Inline(ic) => ic
                .result
                .as_ref()
                .and_then(|r| r.lines.iter().find(|l| l.height > 0.0))
                .map(|l| l.baseline),
            _ => node.first_baseline.map(|b| b - top),
        }
        .unwrap_or(half + m.ascent);
        let dom = node.dom;
        let at = Point::new(cx, cy);
        if let Some(symbol) = marker.symbol {
            self.emit_symbol_marker(&marker, symbol, parent, dom, baseline, at, content_w);
            return;
        }
        // Outside markers sit before the start edge of the content box.
        let x0 = if marker.style.direction == Direction::Rtl {
            content_w
        } else {
            -marker.shaped.width
        };
        let mut pen = x0;
        let glyphs = marker
            .shaped
            .glyphs
            .iter()
            .map(|g| {
                let pg = PositionedGlyph {
                    font: g.font,
                    glyph_id: g.glyph_id,
                    cluster: 0,
                    x: pen + g.x_offset,
                    y: baseline + g.y_offset,
                };
                pen += g.x_advance;
                pg
            })
            .collect();
        self.push_at(
            parent,
            at,
            Fragment {
                node: dom,
                style: marker.style.clone(),
                rect: Rect::new(
                    x0,
                    baseline - m.ascent - half,
                    marker.shaped.width,
                    marker.line_height,
                ),
                border: EdgeSizes::ZERO,
                padding: EdgeSizes::ZERO,
                kind: FragmentKind::Text(TextFragment {
                    font_size: marker.style.font_size,
                    metrics: m,
                    baseline,
                    glyphs,
                    text_range: 0..0,
                    bidi_level: u8::from(marker.style.direction == Direction::Rtl),
                    turn: 0,
                    sub: 0,
                }),
                margin: EdgeSizes::ZERO,
                sub: [0; 4],
                children: Vec::new(),
            },
        );
    }

    /// A `disc`/`circle`/`square` outside marker as a box (Chromium's
    /// `ListMarker` geometry with the integer font ascent `a`: a square of
    /// `(a*2/3 + 1) / 2` px, `a*2/3 + 7` px before the content edge, its top
    /// `3*(a - a*2/3)/2` px below the marker's ascent line). Discs are round
    /// filled boxes, circles 1 px rings centred on that square.
    #[allow(clippy::too_many_arguments)]
    fn emit_symbol_marker(
        &mut self,
        marker: &Marker,
        symbol: ListStyleType,
        parent: FragmentId,
        dom: Option<DomId>,
        baseline: f32,
        at: Point,
        content_w: f32,
    ) {
        let a = marker.shaped.metrics.ascent.round().min(1e7) as i32;
        let offset = a * 2 / 3;
        let size = ((offset + 1) / 2) as f32;
        let gap = (offset + 7) as f32;
        let x = if marker.style.direction == Direction::Rtl {
            content_w + gap - size
        } else {
            -gap
        };
        // (Half a pixel up, rounding to whole pixels cuts off the fraction.)
        let y = baseline - a as f32 - 0.5 + (3 * (a - offset) / 2) as f32;
        let style = match &self.symbol_style {
            Some((src, kind, out)) if *kind == symbol && Arc::ptr_eq(src, &marker.style) => {
                out.clone()
            }
            _ => {
                let out = Arc::new(symbol_box_style(&marker.style, symbol, size));
                self.symbol_style = Some((marker.style.clone(), symbol, out.clone()));
                out
            }
        };
        let (rect, border) = if symbol == ListStyleType::Circle {
            (
                Rect::new(x - 0.5, y, size + 1.0, size + 1.0),
                EdgeSizes::all(1.0),
            )
        } else {
            (Rect::new(x, y, size, size), EdgeSizes::ZERO)
        };
        self.push_at(
            parent,
            at,
            Fragment {
                node: dom,
                style,
                rect,
                border,
                padding: EdgeSizes::ZERO,
                kind: FragmentKind::Box,
                margin: EdgeSizes::ZERO,
                sub: [0; 4],
                children: Vec::new(),
            },
        );
    }

    fn open_box(&mut self, line: &mut LineEmit<'_>, b: u32, left_edge: bool, x: f32) {
        let ic = line.ic;
        let bx = &ic.boxes[b as usize];
        let s = &bx.style;
        let parent = line.stack.last().map_or(line.ifc, |o| o.frag);
        let shift = bx.shift + line.res.delta(ic, line.line, Some(b));
        let (dx, dy) = line.res.rel(Some(b));
        let (top, height) = if line.res.lines[line.line].phantom {
            (line.baseline, 0.0)
        } else {
            let top = line.baseline - shift - bx.font.ascent;
            (top, bx.font.ascent + bx.font.descent)
        };
        let pt = s.padding.top.resolve(line.basis);
        let pb = s.padding.bottom.resolve(line.basis);
        let rect = Rect::new(
            x + dx,
            top - pt - s.border_width.top + dy,
            0.0,
            height + pt + pb + s.border_width.top + s.border_width.bottom,
        );
        let frag = self.push_inline(
            parent,
            Fragment {
                node: Some(bx.dom),
                style: s.clone(),
                rect,
                border: EdgeSizes {
                    top: s.border_width.top,
                    right: 0.0,
                    bottom: s.border_width.bottom,
                    left: 0.0,
                },
                padding: EdgeSizes {
                    top: pt,
                    right: 0.0,
                    bottom: pb,
                    left: 0.0,
                },
                kind: FragmentKind::Box,
                margin: EdgeSizes::ZERO,
                sub: [0; 4],
                children: Vec::new(),
            },
        );
        line.stack.push(OpenBox {
            index: b,
            frag,
            left_edge,
            dx,
        });
    }

    /// Close the innermost open inline box at `x_end` (border-box right edge,
    /// before relative offsets).
    fn close_box(&mut self, line: &mut LineEmit<'_>, x_end: f32, right_edge: bool) {
        let Some(open) = line.stack.pop() else { return };
        let s = &line.ic.boxes[open.index as usize].style;
        let f = self.frags.get_mut(open.frag);
        f.rect.width = (x_end + open.dx - f.rect.x).max(0.0);
        if open.left_edge {
            f.border.left = s.border_width.left;
            f.padding.left = s.padding.left.resolve(line.basis);
        }
        if right_edge {
            f.border.right = s.border_width.right;
            f.padding.right = s.padding.right.resolve(line.basis);
        }
    }

    fn emit_lines(
        &mut self,
        ic: &InlineContent,
        ifc: FragmentId,
        cx: f32,
        cy: f32,
        content_w: f32,
    ) {
        let n = ic.result.as_ref().map_or(0, |r| r.lines.len());
        self.emit_lines_impl(ic, ifc, cx, cy, content_w, 0, n, 0.0, false);
    }

    /// Emit lines `start..end` shifted by `y_shift` (one column segment of a
    /// fragmented inline formatting context).
    #[allow(clippy::too_many_arguments)]
    fn emit_lines_part(
        &mut self,
        ic: &InlineContent,
        ifc: FragmentId,
        cx: f32,
        cy: f32,
        content_w: f32,
        start: usize,
        end: usize,
        y_shift: f32,
    ) {
        self.emit_lines_impl(ic, ifc, cx, cy, content_w, start, end, y_shift, false);
    }

    /// Emit all lines, each moved to its column box by the active column map.
    fn emit_lines_mapped(
        &mut self,
        ic: &InlineContent,
        ifc: FragmentId,
        cx: f32,
        cy: f32,
        content_w: f32,
    ) {
        let n = ic.result.as_ref().map_or(0, |r| r.lines.len());
        self.emit_lines_impl(ic, ifc, cx, cy, content_w, 0, n, 0.0, true);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_lines_impl(
        &mut self,
        ic: &InlineContent,
        ifc: FragmentId,
        base_x: f32,
        base_y: f32,
        content_w: f32,
        start: usize,
        end: usize,
        y_shift: f32,
        mapped: bool,
    ) {
        let Some(res) = ic.result.as_ref() else {
            return;
        };
        let mut le = LineEmit {
            ic,
            res,
            ifc,
            basis: content_w,
            baseline: 0.0,
            line: 0,
            stack: Vec::new(),
        };
        let mut chain: Vec<u32> = Vec::new();
        let at = Point::new(base_x, base_y);
        // (Lines around an inline block are open while its own are emitted.)
        let open_line = self.line_frags.len();
        for (li, line) in res.lines.iter().enumerate().take(end).skip(start) {
            let texts = ic.texts_for(li);
            // Relative to `at` until the line is complete.
            let mut cx = 0.0;
            let mut yshift = y_shift;
            if mapped && let Some(map) = &self.colmap {
                let c = map.column_of(base_y + layout_unit(line.top) + yshift);
                cx += map.x_shift(c);
                yshift += map.y_shift(c);
            }
            let line_top = layout_unit(line.top) + yshift;
            let baseline = layout_unit(line.baseline) + yshift;
            le.baseline = baseline;
            le.line = li;
            let mut last_x = cx;
            // (run index, fragment) of the text fragment that may be extended.
            let mut current_text: Option<(u32, FragmentId)> = None;
            // Text fragments of this line and the last one's data, for
            // `text-overflow: ellipsis`.
            let mut line_text: Vec<FragmentId> = Vec::new();
            let mut line_right = 0.0f32;
            let mut last_text: Option<(u32, f32)> = None;
            let mut last_text_parent = ifc;
            for k in line.start..crate::inline::shown_end(res, line) {
                let p = res.pieces[res.visual_at(k as usize)];
                let px = cx + p.x;
                // Hanging trailing spaces never overflow (CSS Text §4.1.3).
                let hang = if p.trim { p.trail } else { 0.0 };
                line_right = line_right.max(px + p.width - hang);
                if k == line.start {
                    last_x = px;
                }
                let own = p.kind.owner(ic, &res.atoms);
                // Sync the open-box stack with the piece's ancestry.
                chain.clear();
                let mut b = own;
                while let Some(x) = b {
                    chain.push(x);
                    b = ic.boxes[x as usize].parent;
                }
                chain.reverse();
                let common = le
                    .stack
                    .iter()
                    .zip(chain.iter())
                    .take_while(|(o, c)| o.index == **c)
                    .count();
                if common < le.stack.len() || common < chain.len() {
                    self.end_text(&mut current_text);
                }
                while le.stack.len() > common {
                    self.close_box(&mut le, last_x, false);
                }
                // Which physical side of its own box an edge piece carries.
                let (left_piece, right_piece) = match p.kind {
                    PieceKind::Start(b) => {
                        let rtl = ic.boxes[b as usize].rtl;
                        (!rtl, rtl)
                    }
                    PieceKind::End(b) => {
                        let rtl = ic.boxes[b as usize].rtl;
                        (rtl, !rtl)
                    }
                    _ => (false, false),
                };
                for &c in &chain[common..] {
                    let bx = &ic.boxes[c as usize];
                    let left = left_piece && Some(c) == own && bx.left_edge_present();
                    let ml = if left {
                        bx.style.margin.left.resolve(content_w).unwrap_or(0.0)
                    } else {
                        0.0
                    };
                    self.open_box(&mut le, c, left, px + ml);
                }
                let parent = le.stack.last().map_or(ifc, |o| o.frag);
                match p.kind {
                    PieceKind::Start(b) | PieceKind::End(b) => {
                        self.end_text(&mut current_text);
                        if right_piece {
                            let bx = &ic.boxes[b as usize];
                            let edge = bx.right_edge_present();
                            let mr = if edge {
                                bx.style.margin.right.resolve(content_w).unwrap_or(0.0)
                            } else {
                                0.0
                            };
                            self.close_box(&mut le, px + p.width - mr, edge);
                        }
                        last_x = px + p.width;
                    }
                    PieceKind::Text { run, seg } => {
                        let r = &texts[run as usize];
                        let s = r.segs[seg as usize];
                        let end = if p.trim { s.ws_start } else { s.end };
                        let shift = r.shift + res.delta(ic, li, r.parent);
                        let (dx, dy) = res.rel(r.parent);
                        let text_baseline = baseline - shift + dy;
                        last_text = Some((run, text_baseline));
                        last_text_parent = parent;
                        let bytes = r.text.as_bytes();
                        let (g0, g1) = (r.glyph_at(s.start as usize), r.glyph_at(end as usize));
                        if g0 >= g1 {
                            // Only hanging spaces: nothing to paint.
                            continue;
                        }
                        if let Some(o) = crate::turn::orientation(&r.style)
                            && r.text.chars().any(|c| o.is_upright(c))
                        {
                            self.end_text(&mut current_text);
                            let slot = Rect::new(px + dx, line_top + dy, 0.0, line.height);
                            let glyphs = g0..g1;
                            let end = self.emit_standing(r, glyphs, o, slot, text_baseline, parent);
                            last_x = end - dx;
                            continue;
                        }
                        let extend = matches!(current_text, Some((cr, _)) if cr == run);
                        if !extend {
                            self.end_text(&mut current_text);
                        }
                        let x0 = px + dx;
                        let mut pen = x0;
                        let range =
                            r.source_offset(s.start as usize)..r.source_offset(end as usize);
                        // Glyph clusters are stored relative to the
                        // fragment's source range start.
                        let base = match current_text {
                            Some((_, f)) if extend => match &self.frags.get_mut(f).kind {
                                FragmentKind::Text(t) => t.text_range.start.min(range.start),
                                _ => range.start,
                            },
                            _ => range.start,
                        };
                        {
                            let buf = &mut self.glyphs;
                            let mut place = |gi: usize| {
                                let g = &r.glyphs[gi];
                                let cluster =
                                    r.source_offset(g.cluster as usize).saturating_sub(base);
                                buf.push(PositionedGlyph {
                                    font: g.font,
                                    glyph_id: g.glyph_id,
                                    cluster: cluster.min(usize::from(u16::MAX)) as u16,
                                    x: pen + g.x_offset,
                                    y: text_baseline + g.y_offset,
                                });
                                pen += r.prefix[gi + 1] - r.prefix[gi];
                                if line.extra != 0.0 && bytes.get(g.cluster as usize) == Some(&b' ')
                                {
                                    pen += line.extra;
                                }
                            };
                            if r.rtl() {
                                (g0..g1).rev().for_each(&mut place);
                            } else {
                                (g0..g1).for_each(&mut place);
                            }
                        }
                        match current_text {
                            Some((_, f)) if extend => {
                                let frag = self.frags.get_mut(f);
                                frag.rect.width = pen - frag.rect.x;
                                if let FragmentKind::Text(t) = &mut frag.kind {
                                    t.text_range.start = t.text_range.start.min(range.start);
                                    t.text_range.end = t.text_range.end.max(range.end);
                                }
                            }
                            _ => {
                                // Glyphs are set by `end_text`.
                                let f = self.push_inline(
                                    parent,
                                    Fragment {
                                        node: Some(r.dom),
                                        style: r.style.clone(),
                                        rect: Rect::new(x0, line_top + dy, pen - x0, line.height),
                                        border: EdgeSizes::ZERO,
                                        padding: EdgeSizes::ZERO,
                                        kind: FragmentKind::Text(TextFragment {
                                            font_size: r.style.font_size,
                                            metrics: r.metrics,
                                            baseline: text_baseline,
                                            glyphs: Vec::new(),
                                            text_range: range,
                                            bidi_level: r.level,
                                            turn: 0,
                                            sub: 0,
                                        }),
                                        margin: EdgeSizes::ZERO,
                                        sub: [0; 4],
                                        children: Vec::new(),
                                    },
                                );
                                current_text = Some((run, f));
                                line_text.push(f);
                            }
                        }
                        last_x = pen - dx;
                    }
                    PieceKind::Atomic(a) => {
                        self.end_text(&mut current_text);
                        self.emit_box(res.atoms[a as usize].node, Some(parent));
                        last_x = px + p.width;
                    }
                    PieceKind::Float(item) | PieceKind::Abs(item) => {
                        self.end_text(&mut current_text);
                        self.emit_box(ic.item_node(item), Some(parent));
                    }
                    PieceKind::Break { .. } => {}
                }
            }
            self.end_text(&mut current_text);
            while !le.stack.is_empty() {
                self.close_box(&mut le, last_x, false);
            }
            // `-webkit-line-clamp` cut the content after this line.
            let clamp_end = res.clamped && li + 1 == res.lines.len();
            if let Some(e) = &ic.ellipsis
                && !line_text.is_empty()
                && (clamp_end || line_right > cx + content_w + 0.5)
                && let Some((run, text_baseline)) = last_text
            {
                let last = &texts[run as usize];
                let (node, style, metrics) = (Some(last.dom), last.style.clone(), last.metrics);
                let edge = cx + content_w;
                // It follows the last character that fits beside it.
                let limit = edge - e.width + 0.01;
                let mut start = cx;
                for &f in &line_text {
                    let frag = self.frags.get_mut(f);
                    let mut end = frag.rect.max_x();
                    let FragmentKind::Text(t) = &mut frag.kind else {
                        continue;
                    };
                    if end > limit {
                        let mut starts: Vec<f32> = t.glyphs.iter().map(|g| g.x).collect();
                        starts.sort_by(f32::total_cmp);
                        // Where a glyph ends: at the next one.
                        let end_of = |x: f32| {
                            let next = starts.partition_point(|&s| s <= x + 0.01);
                            starts.get(next).copied().unwrap_or(end)
                        };
                        let fits = starts.iter().map(|&x| end_of(x)).filter(|&e| e <= limit);
                        let cut = fits.fold(frag.rect.x, f32::max);
                        t.glyphs.retain(|g| g.x + 0.01 < cut);
                        end = cut;
                    }
                    frag.rect.width = (end - frag.rect.x).max(0.0);
                    start = start.max(end.min(limit));
                }
                let mut glyphs = Vec::with_capacity(e.glyphs.len());
                let mut x = start;
                for g in &e.glyphs {
                    glyphs.push(PositionedGlyph {
                        font: g.font,
                        glyph_id: g.glyph_id,
                        cluster: 0,
                        x: x + g.x_offset,
                        y: text_baseline + g.y_offset,
                    });
                    x += g.x_advance;
                }
                let font_size = style.font_size;
                self.push_inline(
                    last_text_parent,
                    Fragment {
                        node,
                        style,
                        rect: Rect::new(start, line_top, e.width, line.height),
                        border: EdgeSizes::ZERO,
                        padding: EdgeSizes::ZERO,
                        kind: FragmentKind::Text(TextFragment {
                            font_size,
                            metrics,
                            baseline: text_baseline,
                            glyphs,
                            text_range: 0..0,
                            bidi_level: 0,
                            turn: 0,
                            sub: 0,
                        }),
                        margin: EdgeSizes::ZERO,
                        sub: [0; 4],
                        children: Vec::new(),
                    },
                );
            }
            for f in self.line_frags.drain(open_line..) {
                place(self.frags.get_mut(f), at);
            }
        }
    }

    /// Emit `glyphs` of `r`, some of which stand upright in the vertical
    /// line `slot` (from its `x` on): these as fragments of their own,
    /// turned back. Returns where they end.
    fn emit_standing(
        &mut self,
        r: &crate::inline::TextRun,
        glyphs: std::ops::Range<usize>,
        orientation: crate::turn::Orientation,
        slot: Rect,
        baseline: f32,
        parent: FragmentId,
    ) -> f32 {
        let upright = |gi: usize| {
            let at = r.glyphs[gi].cluster as usize;
            let c = r.text.get(at..).and_then(|t| t.chars().next());
            c.is_some_and(|c| orientation.is_upright(c))
        };
        let mut order: Vec<usize> = glyphs.collect();
        if r.rtl() {
            order.reverse();
        }
        let (ascent, descent) = (r.metrics.ascent, r.metrics.descent);
        let mut pen = slot.x;
        let mut k = 0;
        while k < order.len() {
            let up = upright(order[k]);
            let same = |&&gi: &&usize| {
                let one = r.glyphs[gi].cluster == r.glyphs[order[k]].cluster;
                if up { one } else { !upright(gi) }
            };
            let n = order[k..].iter().take_while(same).count().max(1);
            let part = &order[k..k + n];
            k += n;
            let advance = |gi: usize| r.prefix[gi + 1] - r.prefix[gi];
            let long: f32 = part.iter().map(|&gi| advance(gi)).sum();
            // Lying: along the line. Standing: the character's own box about
            // the middle of its place in the line.
            let wide: f32 = part.iter().map(|&gi| r.glyphs[gi].x_advance).sum();
            let middle = baseline - (ascent - descent) / 2.0;
            let (rect, y) = if up {
                let x = pen + (long - wide) / 2.0;
                let high = ascent + descent;
                let rect = Rect::new(x, middle - high / 2.0, wide, high);
                (rect, middle - high / 2.0 + ascent)
            } else {
                (Rect::new(pen, slot.y, long, slot.height), baseline)
            };
            let sources = part
                .iter()
                .map(|&gi| r.source_offset(r.glyphs[gi].cluster as usize));
            let base = sources.clone().min().unwrap_or(0);
            let last = part.iter().map(|&gi| r.glyphs[gi].cluster as usize).max();
            let after = last.map_or(0, |at| {
                at + r.text[at..].chars().next().map_or(0, char::len_utf8)
            });
            let mut x = rect.x;
            let placed = part
                .iter()
                .zip(sources)
                .map(|(&gi, source)| {
                    let g = &r.glyphs[gi];
                    let at = PositionedGlyph {
                        font: g.font,
                        glyph_id: g.glyph_id,
                        cluster: (source - base).min(usize::from(u16::MAX)) as u16,
                        x: x + g.x_offset,
                        y: y + g.y_offset,
                    };
                    x += if up { g.x_advance } else { advance(gi) };
                    at
                })
                .collect();
            self.push_inline(
                parent,
                Fragment {
                    node: Some(r.dom),
                    style: r.style.clone(),
                    rect,
                    border: EdgeSizes::ZERO,
                    padding: EdgeSizes::ZERO,
                    kind: FragmentKind::Text(TextFragment {
                        font_size: r.style.font_size,
                        metrics: r.metrics,
                        baseline: y,
                        glyphs: placed,
                        text_range: base..r.source_offset(after),
                        bidi_level: r.level,
                        turn: if up { -1 } else { 0 },
                        sub: 0,
                    }),
                    margin: EdgeSizes::ZERO,
                    sub: [0; 4],
                    children: Vec::new(),
                },
            );
            pen += long;
        }
        pen
    }

    /// What was emitted, in whole px. The box tree is freed first.
    pub fn snapped(self) -> Emitted {
        let mut out = self.done();
        out.frags.snap();
        out
    }

    /// [`Self::snapped`] before snapping.
    pub fn done(self) -> Emitted {
        let Emitter {
            tree,
            pos,
            frags,
            text_control,
            top_layer,
            backdrops,
            records,
            mut grid_tracks,
            ..
        } = self;
        // Boxes in box order: an element's own grid box comes before
        // generated boxes carrying its node.
        let mut grids: Vec<_> = tree.grids.iter().collect();
        grids.sort_unstable_by_key(|(id, _)| usize::from(**id));
        for (id, info) in grids {
            if let (Some(el), taffy::DetailedLayoutInfo::Grid(g)) = (tree.node(*id).dom, info) {
                let zoom = tree.node(*id).style.zoom();
                grid_tracks.entry(el).or_insert_with(|| GridTracks {
                    columns: g.grid_template_columns(zoom),
                    rows: g.grid_template_rows(zoom),
                });
            }
        }
        drop((tree, pos));
        Emitted {
            frags,
            text_control,
            top_layer,
            backdrops,
            grid_tracks,
            records,
        }
    }
}

/// Content-box sizes of the query containers among `frags`.
pub(crate) fn container_sizes(frags: &[Fragment]) -> HashMap<DomId, ContainerSize> {
    frags
        .iter()
        .filter_map(|f| {
            if f.style.container_type == ContainerType::Normal {
                return None;
            }
            let size = f.content_box();
            f.node.map(|n| {
                (
                    n,
                    ContainerSize {
                        width: size.width,
                        height: size.height,
                        ..Default::default()
                    },
                )
            })
        })
        .collect()
}

/// The document's scrollable size (at least the viewport) and the
/// scrollable overflow rect of every inner scroll container
/// ([`each_overflow_area`]).
pub(crate) fn scroll_overflow(
    frags: &[Fragment],
    fixed: Option<&[bool]>,
    root: Option<FragmentId>,
    viewport: Size,
) -> (Size, HashMap<DomId, Rect>) {
    let mut containers = HashMap::new();
    let mut document = viewport;
    each_overflow_area(frags, 0..frags.len(), fixed, root, |i, area| {
        let f = &frags[i];
        if root == Some(FragmentId(i as u32)) {
            document = Size::new(
                viewport.width.max(area.max_x()),
                viewport.height.max(area.max_y()),
            );
        } else if let Some(n) = scrolls(f) {
            // (Of several fragments the last one counts.)
            containers.entry(n).or_insert(area);
        }
    });
    (document, containers)
}

/// The node of a scroll container's box.
fn scrolls(f: &Fragment) -> Option<DomId> {
    let scrolls = |o: Overflow| matches!(o, Overflow::Auto | Overflow::Scroll | Overflow::Hidden);
    let any = scrolls(f.style.overflow_x) || scrolls(f.style.overflow_y);
    f.node
        .filter(|_| any && matches!(f.kind, FragmentKind::Box))
}

/// More boxes than this are not looked at one by one.
const MAX_MOVED: usize = 16;

/// Bring [`scroll_overflow`]'s part of `tree` up to date after the
/// transforms of the boxes of `moved` changed; `false`: all has to be
/// measured.
pub(crate) fn moved_overflow(
    tree: &mut LayoutTree,
    fixed: Option<&[bool]>,
    moved: &[DomId],
) -> bool {
    let Some(root) = tree.root.filter(|_| moved.len() <= MAX_MOVED) else {
        return false;
    };
    let frags = &tree.fragments;
    // (Outermost first: they are in pre-order.)
    let mut scopes: Vec<std::ops::Range<usize>> = Vec::new();
    for (i, f) in frags.iter().enumerate() {
        if !f.node.is_some_and(|n| moved.contains(&n)) || matches!(f.kind, FragmentKind::Text(_)) {
            continue;
        }
        let Some(scope) = overflow_scope(frags, fixed, root, i) else {
            return false;
        };
        if scopes.iter().any(|s| s.contains(&scope)) {
            continue;
        }
        scopes.retain(|s| s.start < scope);
        scopes.push(scope..spread_end(frags, scope));
    }
    let mut found: Vec<(DomId, Rect)> = Vec::new();
    for scope in scopes {
        let (first, end) = (found.len(), scope.end);
        each_overflow_area(frags, scope, fixed, tree.root, |i, area| {
            if let Some(n) = scrolls(&frags[i])
                && !found[first..].iter().any(|(known, _)| *known == n)
            {
                found.push((n, area));
            }
        });
        // (Of a box cut into several the last one counts.)
        let split =
            |f: &Fragment| scrolls(f).is_some_and(|n| found[first..].iter().any(|(k, _)| *k == n));
        if frags[end..].iter().any(split) {
            return false;
        }
    }
    tree.scroll_overflow.extend(found);
    true
}

/// Round a fragment's edges (and its border/padding edges) to whole CSS px
/// in absolute coordinates, so adjacent boxes stay seamless; text moves with
/// its rect and its baseline is rounded.
pub(crate) fn snap(f: &mut Fragment) {
    let (r, exact) = (f.rect, f.exact_rect());
    if let FragmentKind::Text(t) = &mut f.kind
        && t.turn % 2 != 0
    {
        // A size with a middle that turns whole px into whole px.
        let w = round(r.width);
        let h = round(r.height);
        let h = if (w + h) % 2.0 == 0.0 { h } else { h + 1.0 };
        let (cx, cy) = (r.x + r.width / 2.0, r.y + r.height / 2.0);
        f.rect = Rect::new(round(cx - w / 2.0), round(cy - h / 2.0), w, h);
        let dx = f.rect.x + w / 2.0 - cx;
        let dy = f.rect.y + h / 2.0 - cy;
        let baseline = round(t.baseline + dy);
        t.shift(dx, baseline - t.baseline);
        f.sub = sub_pixels(&exact, &f.rect);
        return;
    }
    (f.rect, f.border, f.padding) = snap_box(r, f.border, f.padding);
    // (A fragment snapped before keeps what it lost then.)
    f.sub = sub_pixels(&exact, &f.rect);
    if let FragmentKind::Text(t) = &mut f.kind {
        let dx = f.rect.x - r.x;
        let exact = t.baseline + f32::from(t.sub) / 64.0;
        let baseline = round(t.baseline);
        t.sub = round((exact - baseline) * 64.0) as i8;
        t.shift(dx, baseline - t.baseline);
    }
}

/// [`Fragment::sub`] of a box laid out as `r` and snapped to `snapped`.
pub(crate) fn sub_pixels(r: &Rect, snapped: &Rect) -> [i8; 4] {
    let (x0, y0) = (layout_unit(r.x), layout_unit(r.y));
    [
        x0 - snapped.x,
        y0 - snapped.y,
        x0 + layout_unit(r.width) - snapped.max_x(),
        y0 + layout_unit(r.height) - snapped.max_y(),
    ]
    .map(|d| round(d * 64.0) as i8)
}

/// A border box `r` with border `b` and padding `p`, every edge on whole CSS
/// px. The border box's edges are rounded where they are (adjacent boxes
/// stay seamless); border widths are rounded as widths, a non-zero one to at
/// least 1 px ([`snap_width`]), so a thin border never vanishes or doubles
/// depending on the box's fractional position (style snaps widths to device
/// pixels, e.g. 1px → 0.8 CSS px at 125 %).
pub(crate) fn snap_box(r: Rect, b: EdgeSizes, p: EdgeSizes) -> (Rect, EdgeSizes, EdgeSizes) {
    let (x0, y0) = (round(r.x), round(r.y));
    let (x1, y1) = (round(r.x + r.width).max(x0), round(r.y + r.height).max(y0));
    let bl = (x0 + snap_width(b.left)).min(x1);
    let bt = (y0 + snap_width(b.top)).min(y1);
    let br = (x1 - snap_width(b.right)).max(bl);
    let bb = (y1 - snap_width(b.bottom)).max(bt);
    let border = EdgeSizes {
        left: bl - x0,
        top: bt - y0,
        right: x1 - br,
        bottom: y1 - bb,
    };
    let padding = EdgeSizes {
        left: (round(r.x + b.left + p.left) - bl).max(0.0),
        top: (round(r.y + b.top + p.top) - bt).max(0.0),
        right: (br - round(r.x + r.width - b.right - p.right)).max(0.0),
        bottom: (bb - round(r.y + r.height - b.bottom - p.bottom)).max(0.0),
    };
    (Rect::new(x0, y0, x1 - x0, y1 - y0), border, padding)
}

/// A border width on whole CSS px: rounded, but at least 1 px when non-zero.
pub(crate) fn snap_width(w: f32) -> f32 {
    if w > 0.0 { round(w).max(1.0) } else { 0.0 }
}

/// The padding and content boxes of a box at absolute `origin` as its
/// snapped fragment has them. Control inner text is laid out and placed in
/// these (not in the unsnapped boxes), so an incremental relayout that only
/// knows the control's fragment reproduces it exactly.
pub(crate) fn snapped_boxes(origin: taffy::Point<f32>, layout: &taffy::Layout) -> (Rect, Rect) {
    let layout = unit_layout(layout);
    let r = Rect::new(origin.x, origin.y, layout.size.width, layout.size.height);
    let (r, b, p) = snap_box(r, edges(layout.border), edges(layout.padding));
    let pad = r.deflate(&b);
    (pad, pad.deflate(&p))
}

/// [`subtree_end`] of a box with columns in it: the last part of a box cut
/// at column breaks need not have its last child.
pub(crate) fn spread_end(fragments: &[Fragment], i: usize) -> usize {
    let (mut at, mut end) = (i, i + 1);
    while at < end {
        let last = fragments[at].children.iter().map(|c| c.index() + 1).max();
        end = end.max(last.unwrap_or(0));
        at += 1;
    }
    end
}

/// One past the last fragment of `i`'s subtree (subtrees are contiguous in
/// pre-order).
pub(crate) fn subtree_end(fragments: &[Fragment], i: usize) -> usize {
    let mut j = i;
    while let Some(&c) = fragments[j].children.last() {
        j = c.index();
    }
    j + 1
}
