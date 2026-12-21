//! Converting the laid-out box tree into the absolute-coordinate `LayoutTree`,
//! including visual-order line emission and pixel snapping.

use std::collections::HashMap;
use std::sync::Arc;

use lumen_common::dom::NodeId as DomId;
use lumen_common::geom::{AxisTransform, EdgeSizes, Edges, Point, Rect, Size};
use lumen_common::layout::{
    Backdrop, Fragment, FragmentId, FragmentKind, GridTracks, LayoutTree, PositionedGlyph,
    TextControlGeometry, TextFragment, VideoFragment,
};
use lumen_common::style::{
    BorderStyle, ComputedStyle, ContainerSize, ContainerType, CornerRadius, Direction, Display,
    ListStyleType, Overflow, Position,
};
use lumen_common::text::FontMetrics;
use taffy::NodeId;

use crate::columns::{ColumnData, ColumnMap};
use crate::control::{self, CARET_WIDTH, ControlBox, ListBox};
use crate::inline::{InlineContent, InlineResult, PieceKind};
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
        for &c in node.children.iter().chain(node.hoisted.iter()) {
            let child = tree.node(c);
            let hoisted = node.hoisted.contains(&c);
            if is_out_of_flow(&child.taffy) && !hoisted {
                continue;
            }
            let loc = child.layout.location;
            pos[usize::from(c)] = taffy::Point {
                x: origin.x + loc.x,
                y: origin.y + loc.y + if hoisted { 0.0 } else { shift },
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
        return -trim;
    }
    let l = &node.layout;
    let top = l.border.top + l.padding.top;
    let avail = l.size.height - top - l.border.bottom - l.padding.bottom;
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
    ((avail - used) / 2.0).max(0.0) - trim
}

/// Fragments under construction, in fixed-size chunks: growing one big
/// `Vec` would hold the old and the doubled buffer at once (and keep up to
/// half of it as slack). [`Frags::into_vec`] moves them into an exact-size
/// `Vec`, freeing each chunk as it goes.
#[derive(Default)]
struct Frags {
    chunks: Vec<Vec<Fragment>>,
    len: usize,
}

impl Frags {
    const CHUNK: usize = 1024;

    fn push(&mut self, fragment: Fragment) -> FragmentId {
        let id = FragmentId(u32::try_from(self.len).expect("too many fragments"));
        match self.chunks.last_mut() {
            Some(c) if c.len() < Self::CHUNK => c.push(fragment),
            _ => {
                let mut c = Vec::with_capacity(if self.len == 0 { 16 } else { Self::CHUNK });
                c.push(fragment);
                self.chunks.push(c);
            }
        }
        self.len += 1;
        id
    }

    fn get_mut(&mut self, id: FragmentId) -> &mut Fragment {
        let i = id.index();
        // The first chunk grows from 16 up to CHUNK, the others start full size.
        &mut self.chunks[i / Self::CHUNK][i % Self::CHUNK]
    }

    fn into_vec(self) -> Vec<Fragment> {
        let mut out = Vec::with_capacity(self.len);
        for chunk in self.chunks {
            out.extend(chunk);
        }
        out
    }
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
            boundaries,
            symbol_style: None,
            top_layer: Vec::new(),
            backdrops: Vec::new(),
            colmap: None,
            records: crate::memo::Records::default(),
            grid_tracks: HashMap::new(),
        }
    }

    fn push(&mut self, parent: Option<FragmentId>, fragment: Fragment) -> FragmentId {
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
        let layout = self.tree.nodes[idx].layout;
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
            rect.y += dy;
        }
        let node = &self.tree.nodes[idx];
        let kind = match &node.kind {
            BoxKind::Replaced(r) => match (&r.video, &r.image) {
                (Some(surface), poster) => FragmentKind::Video(VideoFragment {
                    surface: surface.clone(),
                    poster: poster.clone(),
                    controls: r.controls,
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
            children: Vec::new(),
        };
        // A top-layer root is emitted here, never from a boundary subtree:
        // its backdrop goes right before it under the same parent.
        if let Some(bx) = self.boundaries
            && !node.top_layer
            && let Some(el) = node.dom
            && subtree::is_boundary_kind(&node.kind)
            && let Some(fixed_height) = bx.boundary(el)
        {
            // Content-independent geometry: the snapped box full layout
            // would emit, and its height only if that is fixed too.
            let frame = Frame::new(&fragment, &node.style, fixed_height);
            if let Some(out) = subtree::layout_boundary(bx.input(), el, &frame) {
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
            self.emit_marker(id, frag, cx, cy, content_w);
        }
        let node = &mut self.tree.nodes[idx];
        let kind = std::mem::replace(&mut node.kind, BoxKind::Block);
        let children = std::mem::take(&mut node.children);
        match &kind {
            BoxKind::Inline(ic) => self.emit_lines(ic, frag, cx, cy, content_w),
            BoxKind::Control(cb) => self.emit_control(cb, frag, origin, &layout),
            BoxKind::Columns(cd) if self.colmap.is_none() => {
                self.emit_columns(cd, frag, origin, &layout, &children);
            }
            _ => {
                for &c in &children {
                    self.emit_box(c, Some(frag));
                }
            }
        }
        frag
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
            let wlayout = self.tree.nodes[usize::from(child)].layout;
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
                        content_left + content_width - step + gap / 2.0 - rule.width / 2.0
                    } else {
                        content_left + step - gap / 2.0 - rule.width / 2.0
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
                    self.push(
                        Some(frag),
                        Fragment {
                            node: None,
                            style: Arc::new(style),
                            rect: Rect::new(x, gy, rule.width, g.height),
                            border: EdgeSizes::new(0.0, 0.0, 0.0, rule.width),
                            padding: EdgeSizes::ZERO,
                            kind: FragmentKind::Box,
                            margin: EdgeSizes::ZERO,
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
        _cx: f32,
        _cy: f32,
        content_w: f32,
    ) {
        let idx = usize::from(wrapper);
        let node = &mut self.tree.nodes[idx];
        let kind = std::mem::replace(&mut node.kind, BoxKind::Block);
        let children = std::mem::take(&mut node.children);
        match kind {
            BoxKind::Inline(ic) => self.emit_lines_mapped(&ic, frag, _cx, _cy, content_w),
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
        let layout = self.tree.nodes[idx].layout;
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
                    rect: Rect::new(
                        rect.x + map.x_shift(c),
                        start + map.y_shift(c),
                        layout.size.width,
                        end - start,
                    ),
                    border,
                    padding,
                    kind: fkind,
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
                    children: Vec::new(),
                },
            );
            return frag;
        }
        let first = segs[0].3;
        if has_marker {
            let cx = origin.x + layout.border.left + layout.padding.left + map.x_shift(c0);
            let cy = origin.y + layout.border.top + layout.padding.top + map.y_shift(c0);
            let content_w = layout.content_box_width();
            self.emit_marker(id, first, cx, cy, content_w);
        }
        match &mut kind {
            BoxKind::Inline(ic) => {
                let base_y = origin.y + layout.border.top + layout.padding.top;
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
                                let top = base_y + l.top;
                                top >= start - 0.01 && top < end - 0.01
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

    /// Append a separately laid-out subtree (`out.fragments[0]` is its
    /// root, local ids) as a child of `parent`.
    fn append(&mut self, parent: Option<FragmentId>, mut out: LayoutTree) -> FragmentId {
        if let Some(r) = out.memo.take::<crate::memo::Records>() {
            self.records.absorb(r);
        }
        self.grid_tracks
            .extend(std::mem::take(&mut out.grid_tracks));
        let offset = self.frags.len as u32;
        for (k, mut f) in out.fragments.into_iter().enumerate() {
            for c in &mut f.children {
                c.0 += offset;
            }
            if k == 0 {
                self.push(parent, f);
            } else {
                self.frags.push(f);
            }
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
                self.emit_lines(ic, frag, ox, oy, w);
            }
            return;
        };
        let (mut sx, mut sy) = (0.0f32, 0.0f32);
        let mut lines = Vec::new();
        if edit.focus.is_some() || cb.scroll != Point::ZERO {
            lines = control::caret_lines(ic, edit, cb, w);
            let (lo, hi) = control::extent_x(&lines);
            sx = cb
                .scroll
                .x
                .clamp(lo.min(0.0), (hi + CARET_WIDTH - w).max(0.0));
            if edit.multiline {
                let bottom = lines.last().map_or(0.0, |l| l.top + l.height);
                sy = cb.scroll.y.clamp(0.0, (bottom - content_h).max(0.0));
            }
            if let Some(focus) = &edit.focus {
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
            let top = cy + i as f32 * rh - sy;
            if top >= cy + h {
                break;
            }
            let f = self.push(
                Some(parent),
                Fragment {
                    node: Some(row.dom),
                    style: row.style.clone(),
                    rect: Rect::new(cx, top, w, rh),
                    border: EdgeSizes::ZERO,
                    padding: EdgeSizes::ZERO,
                    kind: FragmentKind::Box,
                    margin: EdgeSizes::ZERO,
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
                cx + w - row.indent - row.shaped.width
            } else {
                cx + row.indent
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
            self.push(
                Some(f),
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
                    }),
                    margin: EdgeSizes::ZERO,
                    children: Vec::new(),
                },
            );
        }
    }

    fn emit_marker(&mut self, id: NodeId, parent: FragmentId, cx: f32, cy: f32, content_w: f32) {
        let Some(marker) = self.tree.node_mut(id).marker.take() else {
            return;
        };
        let node = self.tree.node(id);
        let m = marker.shaped.metrics;
        let half = (marker.line_height - (m.ascent + m.descent)) / 2.0;
        let origin = self.pos[usize::from(id)];
        let baseline = match &node.kind {
            BoxKind::Inline(ic) => ic
                .result
                .as_ref()
                .and_then(|r| r.lines.iter().find(|l| l.height > 0.0))
                .map(|l| cy + l.baseline),
            _ => node.first_baseline.map(|b| origin.y + b),
        }
        .unwrap_or(cy + half + m.ascent);
        let dom = node.dom;
        if let Some(symbol) = marker.symbol {
            self.emit_symbol_marker(&marker, symbol, parent, dom, baseline, cx, content_w);
            return;
        }
        // Outside markers sit before the start edge of the content box.
        let x0 = if marker.style.direction == Direction::Rtl {
            cx + content_w
        } else {
            cx - marker.shaped.width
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
        self.push(
            Some(parent),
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
                }),
                margin: EdgeSizes::ZERO,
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
        cx: f32,
        content_w: f32,
    ) {
        let a = marker.shaped.metrics.ascent.round() as i32;
        let offset = a * 2 / 3;
        let size = ((offset + 1) / 2) as f32;
        let gap = (offset + 7) as f32;
        let x = if marker.style.direction == Direction::Rtl {
            cx + content_w + gap - size
        } else {
            cx - gap
        };
        let y = (baseline - a as f32).floor() + (3 * (a - offset) / 2) as f32;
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
                Rect::new(x - 0.5, y - 0.5, size + 1.0, size + 1.0),
                EdgeSizes::all(1.0),
            )
        } else {
            (Rect::new(x, y, size, size), EdgeSizes::ZERO)
        };
        self.push(
            Some(parent),
            Fragment {
                node: dom,
                style,
                rect,
                border,
                padding: EdgeSizes::ZERO,
                kind: FragmentKind::Box,
                margin: EdgeSizes::ZERO,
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
        let top = line.baseline - shift - bx.font.ascent;
        let pt = s.padding.top.resolve(line.basis);
        let pb = s.padding.bottom.resolve(line.basis);
        let rect = Rect::new(
            x + dx,
            top - pt - s.border_width.top + dy,
            0.0,
            bx.font.ascent + bx.font.descent + pt + pb + s.border_width.top + s.border_width.bottom,
        );
        let frag = self.push(
            Some(parent),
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
        cy: f32,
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
        for (li, line) in res.lines.iter().enumerate().take(end).skip(start) {
            let texts = ic.texts_for(li);
            let mut cx = base_x;
            let mut yshift = y_shift;
            if mapped && let Some(map) = &self.colmap {
                let c = map.column_of(cy + line.top + yshift);
                cx += map.x_shift(c);
                yshift += map.y_shift(c);
            }
            let line_top = cy + line.top + yshift;
            let baseline = cy + line.baseline + yshift;
            le.baseline = baseline;
            le.line = li;
            let mut last_x = cx;
            // (run index, fragment) of the text fragment that may be extended.
            let mut current_text: Option<(u32, FragmentId)> = None;
            // Text fragments of this line and the last one's data, for
            // `text-overflow: ellipsis`.
            let mut line_text: Vec<FragmentId> = Vec::new();
            let mut line_right = 0.0f32;
            let mut last_text: Option<(Option<DomId>, Arc<ComputedStyle>, FontMetrics, f32)> = None;
            let mut last_text_parent = ifc;
            for k in line.start..line.end {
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
                        last_text = Some((Some(r.dom), r.style.clone(), r.metrics, text_baseline));
                        last_text_parent = parent;
                        let bytes = r.text.as_bytes();
                        let (g0, g1) = (r.glyph_at(s.start as usize), r.glyph_at(end as usize));
                        if g0 >= g1 {
                            // Only hanging spaces: nothing to paint.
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
                                let f = self.push(
                                    Some(parent),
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
                                        }),
                                        margin: EdgeSizes::ZERO,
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
                && let Some((node, style, metrics, text_baseline)) = last_text.clone()
            {
                let edge = cx + content_w;
                let start = if clamp_end {
                    line_right.min(edge - e.width).max(cx)
                } else {
                    (edge - e.width).max(cx)
                };
                for &f in &line_text {
                    if let FragmentKind::Text(t) = &mut self.frags.get_mut(f).kind {
                        t.glyphs.retain(|g| g.x < start);
                    }
                    let frag = self.frags.get_mut(f);
                    frag.rect.width = (start.min(frag.rect.max_x()) - frag.rect.x).max(0.0);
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
                self.push(
                    Some(last_text_parent),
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
                        }),
                        margin: EdgeSizes::ZERO,
                        children: Vec::new(),
                    },
                );
            }
        }
    }

    /// The fragments in an exact-size arena (unsnapped) and the text
    /// control geometry; the records of boundary subtrees laid out on their
    /// own in `memo` ([`crate::memo::Records`]). The box tree is freed
    /// first.
    pub fn into_tree(self) -> LayoutTree {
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
                grid_tracks.entry(el).or_insert_with(|| GridTracks {
                    columns: g.grid_template_columns(1.0),
                    rows: g.grid_template_rows(1.0),
                });
            }
        }
        drop((tree, pos));
        LayoutTree {
            fragments: frags.into_vec(),
            text_control,
            top_layer,
            backdrops,
            grid_tracks,
            memo: records.into_memo(),
            ..LayoutTree::default()
        }
    }

    /// Finish: the root fragment covers the viewport, every fragment is
    /// snapped to whole CSS px, `document_size` covers the viewport and all
    /// fragments except control content (clipped to its control).
    pub fn finish(self, root: Option<FragmentId>, viewport: Size) -> LayoutTree {
        let mut out = self.into_tree();
        for b in &out.backdrops {
            out.fragments[b.fragment.index()].rect =
                Rect::new(0.0, 0.0, viewport.width, viewport.height);
        }
        if let Some(r) = root {
            let f = &mut out.fragments[r.index()];
            f.rect.width = f.rect.width.max(viewport.width - f.rect.x);
            f.rect.height = f.rect.height.max(viewport.height - f.rect.y);
        }
        for f in &mut out.fragments {
            snap(f);
        }
        out.root = root;
        out.document_size = document_size(&out.fragments, viewport);
        let fixed = out.viewport_fixed();
        out.scroll_overflow = scroll_overflow(&out.fragments, fixed.as_deref(), root);
        out.transforms = resolve_transforms(&out.fragments);
        out.container_sizes = container_sizes(&out.fragments);
        out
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
                    },
                )
            })
        })
        .collect()
}

/// The scrollable size: the viewport grown to cover all (snapped)
/// fragments except control content (clipped to its control).
pub(crate) fn document_size(frags: &[Fragment], viewport: Size) -> Size {
    let (mut w, mut h) = (viewport.width, viewport.height);
    let mut i = 0;
    while i < frags.len() {
        let f = &frags[i];
        w = w.max(f.rect.max_x());
        h = h.max(f.rect.max_y());
        i = if matches!(f.kind, FragmentKind::Control(..)) {
            subtree_end(frags, i)
        } else {
            i + 1
        };
    }
    Size::new(w, h)
}

/// Scrollable overflow rects of every inner scroll container (CSS Overflow
/// 3): the padding box grown to cover the **margin boxes** of all descendant
/// fragments that belong to it. Positioned descendants are included when
/// layout placed them against a containing block inside the container (the
/// fragment tree nests them there); viewport-fixed subtrees are not, and a
/// scroll container clips what is below it (only its own margin box reaches
/// its parent's area) — `overflow: clip` boxes propagate nothing either.
pub(crate) fn scroll_overflow(
    frags: &[Fragment],
    fixed: Option<&[bool]>,
    root: Option<FragmentId>,
) -> HashMap<DomId, Rect> {
    let n = frags.len();
    let mut out = HashMap::new();
    if n == 0 {
        return out;
    }
    let mut parent = vec![u32::MAX; n];
    for (i, f) in frags.iter().enumerate() {
        for c in &f.children {
            if c.index() > i && c.index() < n {
                parent[c.index()] = i as u32;
            }
        }
    }
    // Union of the descendants' margin boxes, accumulated from children
    // (fragments are in pre-order, so a reverse walk sees children first).
    let mut acc = vec![Rect::ZERO; n];
    let mut has = vec![false; n];
    let scrollable =
        |o: Overflow| matches!(o, Overflow::Auto | Overflow::Scroll | Overflow::Hidden);
    let clips = |o: Overflow| o == Overflow::Clip;
    for i in (0..n).rev() {
        let f = &frags[i];
        let is_fixed = fixed.and_then(|v| v.get(i)).copied().unwrap_or(false);
        let is_box = matches!(f.kind, FragmentKind::Box);
        let container = is_box
            && f.node.is_some()
            && root != Some(FragmentId(i as u32))
            && (scrollable(f.style.overflow_x) || scrollable(f.style.overflow_y));
        let clipped = is_box && (clips(f.style.overflow_x) || clips(f.style.overflow_y));
        let own = f.rect.inflate(&f.margin);
        let inner = if has[i] { Some(acc[i]) } else { None };
        acc[i] = Rect::ZERO;
        has[i] = false;
        let contribution = if container {
            // The descendants' boxes reach every ancestor's area (not just
            // the direct children: a nested wrapper must not hide what is
            // below it from the scroll extent).
            if let Some(node) = f.node {
                let area = inner.map_or_else(|| f.padding_box(), |i| i.union(&f.padding_box()));
                out.insert(node, area);
            }
            own
        } else if clipped {
            own
        } else if let Some(inner) = inner {
            own.union(&inner)
        } else {
            own
        };
        let mut p = parent[i];
        // An absolutely positioned box's overflow belongs to its containing
        // block: scroll containers between it and that block do not get it
        // (Wikipedia's suggestion footer, positioned against the menu, made
        // the list inside scroll).
        if is_box && f.style.position == Position::Absolute {
            while p != u32::MAX {
                let a = &frags[p as usize].style;
                if a.position != Position::Static || a.transform.is_some() {
                    break;
                }
                p = parent[p as usize];
            }
        }
        // A viewport-fixed subtree contributes nothing to its (non-fixed)
        // ancestors, but inside it boxes accumulate normally: a scroll
        // container that is itself fixed (a dialog, a popup menu) must see
        // its descendants' overflow.
        let parent_fixed = fixed
            .and_then(|v| v.get(p as usize))
            .copied()
            .unwrap_or(false);
        if p != u32::MAX && (!is_fixed || parent_fixed) {
            let p = p as usize;
            acc[p] = if has[p] {
                acc[p].union(&contribution)
            } else {
                contribution
            };
            has[p] = true;
        }
    }
    out
}

/// The non-identity transforms of transformable fragments (boxes,
/// controls, replaced elements — not text, not non-replaced inline boxes),
/// resolved against their snapped border boxes.
pub(crate) fn resolve_transforms(fragments: &[Fragment]) -> Vec<(FragmentId, AxisTransform)> {
    fragments
        .iter()
        .enumerate()
        .filter_map(|(i, f)| {
            let t = f.style.transform.as_ref()?;
            let inline_box =
                matches!(f.kind, FragmentKind::Box) && f.style.display == Display::Inline;
            if f.node.is_none() || matches!(f.kind, FragmentKind::Text(_)) || inline_box {
                return None;
            }
            let r = t.resolve(f.style.transform_origin, &f.rect);
            (!r.is_identity()).then_some((FragmentId(i as u32), r))
        })
        .collect()
}

/// Round a fragment's edges (and its border/padding edges) to whole CSS px
/// in absolute coordinates, so adjacent boxes stay seamless; text moves with
/// its rect and its baseline is rounded.
pub(crate) fn snap(f: &mut Fragment) {
    let r = f.rect;
    (f.rect, f.border, f.padding) = snap_box(r, f.border, f.padding);
    if let FragmentKind::Text(t) = &mut f.kind {
        let dx = f.rect.x - r.x;
        let baseline = t.baseline.round();
        let dy = baseline - t.baseline;
        t.baseline = baseline;
        for g in &mut t.glyphs {
            g.x += dx;
            g.y += dy;
        }
    }
}

/// A border box `r` with border `b` and padding `p`, every edge on whole CSS
/// px. The border box's edges are rounded where they are (adjacent boxes
/// stay seamless); border widths are rounded as widths, a non-zero one to at
/// least 1 px ([`snap_width`]), so a thin border never vanishes or doubles
/// depending on the box's fractional position (style snaps widths to device
/// pixels, e.g. 1px → 0.8 CSS px at 125 %).
pub(crate) fn snap_box(r: Rect, b: EdgeSizes, p: EdgeSizes) -> (Rect, EdgeSizes, EdgeSizes) {
    let (x0, y0) = (r.x.round(), r.y.round());
    let (x1, y1) = (
        (r.x + r.width).round().max(x0),
        (r.y + r.height).round().max(y0),
    );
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
        left: ((r.x + b.left + p.left).round() - bl).max(0.0),
        top: ((r.y + b.top + p.top).round() - bt).max(0.0),
        right: (br - (r.x + r.width - b.right - p.right).round()).max(0.0),
        bottom: (bb - (r.y + r.height - b.bottom - p.bottom).round()).max(0.0),
    };
    (Rect::new(x0, y0, x1 - x0, y1 - y0), border, padding)
}

/// A border width on whole CSS px: rounded, but at least 1 px when non-zero.
pub(crate) fn snap_width(w: f32) -> f32 {
    if w > 0.0 { w.round().max(1.0) } else { 0.0 }
}

/// The padding and content boxes of a box at absolute `origin` as its
/// snapped fragment has them. Control inner text is laid out and placed in
/// these (not in the unsnapped boxes), so an incremental relayout that only
/// knows the control's fragment reproduces it exactly.
pub(crate) fn snapped_boxes(origin: taffy::Point<f32>, layout: &taffy::Layout) -> (Rect, Rect) {
    let r = Rect::new(origin.x, origin.y, layout.size.width, layout.size.height);
    let (r, b, p) = snap_box(r, edges(layout.border), edges(layout.padding));
    let pad = r.deflate(&b);
    (pad, pad.deflate(&p))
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
