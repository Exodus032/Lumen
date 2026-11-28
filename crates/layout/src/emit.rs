//! Converting the laid-out box tree into the absolute-coordinate `LayoutTree`.

use lumen_common::geom::{EdgeSizes, Rect, Size};
use lumen_common::layout::{
    Fragment, FragmentId, FragmentKind, LayoutTree, PositionedGlyph, TextFragment,
};
use taffy::NodeId;

use crate::inline::{InlineContent, PieceKind};
use crate::tree::{BoxKind, BoxTree, is_out_of_flow};

fn edges(r: taffy::Rect<f32>) -> EdgeSizes {
    EdgeSizes {
        top: r.top,
        right: r.right,
        bottom: r.bottom,
        left: r.left,
    }
}

/// Absolute border-box origins of every box (out-of-flow boxes are placed
/// relative to the containing block that hoisted them).
pub(crate) fn absolute_positions(tree: &BoxTree, root: NodeId) -> Vec<taffy::Point<f32>> {
    let mut pos = vec![taffy::Point::ZERO; tree.nodes.len()];
    pos[usize::from(root)] = tree.node(root).layout.location;
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let origin = pos[usize::from(id)];
        let node = tree.node(id);
        for &c in node.children.iter().chain(node.hoisted.iter()) {
            let child = tree.node(c);
            let hoisted = node.hoisted.contains(&c);
            if is_out_of_flow(&child.taffy) && !hoisted {
                continue;
            }
            let loc = child.layout.location;
            pos[usize::from(c)] = taffy::Point {
                x: origin.x + loc.x,
                y: origin.y + loc.y,
            };
            stack.push(c);
        }
    }
    pos
}

pub(crate) struct Emitter<'a> {
    tree: &'a BoxTree,
    pos: Vec<taffy::Point<f32>>,
    pub out: LayoutTree,
}

/// One open inline box fragment on the current line.
struct OpenBox {
    index: u32,
    frag: FragmentId,
    start_edge: bool,
}

/// Per-IFC state while emitting line fragments.
struct LineEmit<'c> {
    ic: &'c InlineContent,
    /// The IFC container's fragment.
    ifc: FragmentId,
    /// Percentage basis (the container's content width).
    basis: f32,
    /// Root baseline of the current line (document px).
    baseline: f32,
    stack: Vec<OpenBox>,
}

impl<'a> Emitter<'a> {
    pub fn new(tree: &'a BoxTree, root: NodeId) -> Emitter<'a> {
        Emitter {
            tree,
            pos: absolute_positions(tree, root),
            out: LayoutTree::default(),
        }
    }

    fn push(&mut self, parent: Option<FragmentId>, fragment: Fragment) -> FragmentId {
        let id = self.out.push(fragment);
        if let Some(p) = parent {
            self.out.fragments[p.index()].children.push(id);
        }
        id
    }

    /// Emit box `id` and its subtree; returns its fragment.
    pub fn emit_box(&mut self, id: NodeId, parent: Option<FragmentId>) -> FragmentId {
        let tree = self.tree;
        let node = tree.node(id);
        let layout = node.layout;
        let origin = self.pos[usize::from(id)];
        let rect = Rect::new(origin.x, origin.y, layout.size.width, layout.size.height);
        let kind = match &node.kind {
            BoxKind::Replaced(r) => match &r.image {
                Some(img) => FragmentKind::Image(img.clone()),
                None => FragmentKind::Box,
            },
            _ => FragmentKind::Box,
        };
        let frag = self.push(
            parent,
            Fragment {
                node: node.dom,
                style: node.style.clone(),
                rect,
                border: edges(layout.border),
                padding: edges(layout.padding),
                kind,
                children: Vec::new(),
            },
        );
        let content = Rect::new(
            origin.x + layout.border.left + layout.padding.left,
            origin.y + layout.border.top + layout.padding.top,
            0.0,
            0.0,
        );
        if node.marker.is_some() {
            self.emit_marker(id, frag, content.x, content.y);
        }
        match &node.kind {
            BoxKind::Inline(ic) => {
                self.emit_lines(ic, frag, content.x, content.y, layout.content_box_width())
            }
            _ => {
                for &c in &node.children {
                    self.emit_box(c, Some(frag));
                }
            }
        }
        frag
    }

    fn emit_marker(&mut self, id: NodeId, parent: FragmentId, cx: f32, cy: f32) {
        let node = self.tree.node(id);
        let Some(marker) = node.marker.as_deref() else {
            return;
        };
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
        let x0 = cx - marker.shaped.width;
        let mut pen = x0;
        let glyphs = marker
            .shaped
            .glyphs
            .iter()
            .map(|g| {
                let pg = PositionedGlyph {
                    font: g.font,
                    glyph_id: g.glyph_id,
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
                node: node.dom,
                style: node.style.clone(),
                rect: Rect::new(
                    x0,
                    baseline - m.ascent - half,
                    marker.shaped.width,
                    marker.line_height,
                ),
                border: EdgeSizes::ZERO,
                padding: EdgeSizes::ZERO,
                kind: FragmentKind::Text(TextFragment {
                    font_size: node.style.font_size,
                    metrics: m,
                    baseline,
                    glyphs,
                    text_range: 0..0,
                    bidi_level: 0,
                }),
                children: Vec::new(),
            },
        );
    }

    fn open_box(&mut self, line: &mut LineEmit<'_>, b: u32, start_edge: bool, x: f32) {
        let bx = &line.ic.boxes[b as usize];
        let s = &bx.style;
        let parent = line.stack.last().map_or(line.ifc, |o| o.frag);
        let top = line.baseline - bx.shift - bx.font.ascent;
        let pt = s.padding.top.resolve(line.basis);
        let pb = s.padding.bottom.resolve(line.basis);
        let rect = Rect::new(
            x,
            top - pt - s.border_width.top,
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
                children: Vec::new(),
            },
        );
        line.stack.push(OpenBox {
            index: b,
            frag,
            start_edge,
        });
    }

    /// Close the innermost open inline box at `x_end` (border-box right edge).
    fn close_box(&mut self, line: &mut LineEmit<'_>, x_end: f32, end_edge: bool) {
        let Some(open) = line.stack.pop() else { return };
        let s = &line.ic.boxes[open.index as usize].style;
        let f = &mut self.out.fragments[open.frag.index()];
        f.rect.width = (x_end - f.rect.x).max(0.0);
        if open.start_edge {
            f.border.left = s.border_width.left;
            f.padding.left = s.padding.left.resolve(line.basis);
        }
        if end_edge {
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
        let Some(res) = ic.result.as_ref() else {
            return;
        };
        let mut le = LineEmit {
            ic,
            ifc,
            basis: content_w,
            baseline: 0.0,
            stack: Vec::new(),
        };
        let mut chain: Vec<u32> = Vec::new();
        for line in &res.lines {
            let line_top = cy + line.top;
            let baseline = cy + line.baseline;
            le.baseline = baseline;
            let mut last_x = cx;
            // (run index, fragment) of the text fragment that may be extended.
            let mut current_text: Option<(u32, FragmentId)> = None;
            for k in line.start..line.end {
                let p = res.pieces[k as usize];
                let px = cx + p.x;
                let target = match p.kind {
                    PieceKind::Start(b) => ic.boxes[b as usize].parent,
                    PieceKind::Text { run, .. } => ic.texts[run as usize].parent,
                    PieceKind::End(b) => Some(b),
                    PieceKind::Atomic(a) => res.atoms[a as usize].parent,
                    PieceKind::Float { parent, .. }
                    | PieceKind::Abs { parent, .. }
                    | PieceKind::Break { parent } => parent,
                };
                // Sync the open-box stack with the piece's ancestry.
                chain.clear();
                let mut b = target;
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
                    current_text = None;
                }
                while le.stack.len() > common {
                    self.close_box(&mut le, last_x, false);
                }
                for &c in &chain[common..] {
                    self.open_box(&mut le, c, false, px);
                }
                let parent = le.stack.last().map_or(ifc, |o| o.frag);
                match p.kind {
                    PieceKind::Start(b) => {
                        current_text = None;
                        let bx = &ic.boxes[b as usize];
                        let ml = if bx.start_edge {
                            bx.style.margin.left.resolve(content_w).unwrap_or(0.0)
                        } else {
                            0.0
                        };
                        self.open_box(&mut le, b, bx.start_edge, px + ml);
                        last_x = px + p.width;
                    }
                    PieceKind::End(b) => {
                        current_text = None;
                        let bx = &ic.boxes[b as usize];
                        let mr = if bx.end_edge {
                            bx.style.margin.right.resolve(content_w).unwrap_or(0.0)
                        } else {
                            0.0
                        };
                        self.close_box(&mut le, px + p.width - mr, bx.end_edge);
                        last_x = px + p.width;
                    }
                    PieceKind::Text { run, seg } => {
                        let r = &ic.texts[run as usize];
                        let s = r.segs[seg as usize];
                        let end = if p.trim { s.ws_start } else { s.end };
                        let text_baseline = baseline - r.shift;
                        let bytes = r.text.as_bytes();
                        let (g0, g1) = (r.glyph_at(s.start as usize), r.glyph_at(end as usize));
                        if g0 >= g1 {
                            // Only hanging spaces (or out-of-order clusters): nothing to paint.
                            continue;
                        }
                        let mut pen = px;
                        let glyphs: Vec<PositionedGlyph> = r.glyphs[g0..g1]
                            .iter()
                            .enumerate()
                            .map(|(i, g)| {
                                let gi = g0 + i;
                                let pg = PositionedGlyph {
                                    font: g.font,
                                    glyph_id: g.glyph_id,
                                    x: pen + g.x_offset,
                                    y: text_baseline + g.y_offset,
                                };
                                pen += r.prefix[gi + 1] - r.prefix[gi];
                                if line.extra != 0.0 && bytes.get(g.cluster as usize) == Some(&b' ')
                                {
                                    pen += line.extra;
                                }
                                pg
                            })
                            .collect();
                        let src_end = r.source_offset(end as usize);
                        match current_text {
                            Some((cr, f)) if cr == run => {
                                let frag = &mut self.out.fragments[f.index()];
                                frag.rect.width = pen - frag.rect.x;
                                if let FragmentKind::Text(t) = &mut frag.kind {
                                    t.glyphs.extend(glyphs);
                                    t.text_range.end = src_end;
                                }
                            }
                            _ => {
                                let f = self.push(
                                    Some(parent),
                                    Fragment {
                                        node: Some(r.dom),
                                        style: r.style.clone(),
                                        rect: Rect::new(px, line_top, pen - px, line.height),
                                        border: EdgeSizes::ZERO,
                                        padding: EdgeSizes::ZERO,
                                        kind: FragmentKind::Text(TextFragment {
                                            font_size: r.style.font_size,
                                            metrics: r.metrics,
                                            baseline: text_baseline,
                                            glyphs,
                                            text_range: r.source_offset(s.start as usize)..src_end,
                                            bidi_level: 0,
                                        }),
                                        children: Vec::new(),
                                    },
                                );
                                current_text = Some((run, f));
                            }
                        }
                        last_x = pen;
                    }
                    PieceKind::Atomic(a) => {
                        current_text = None;
                        self.emit_box(res.atoms[a as usize].node, Some(parent));
                        last_x = px + p.width;
                    }
                    PieceKind::Float { node, .. } | PieceKind::Abs { node, .. } => {
                        current_text = None;
                        self.emit_box(node, Some(parent));
                    }
                    PieceKind::Break { .. } => {}
                }
            }
            while !le.stack.is_empty() {
                self.close_box(&mut le, last_x, false);
            }
        }
    }

    /// Finish: `document_size` covers the viewport and all fragments.
    pub fn finish(mut self, root: Option<FragmentId>, viewport: Size) -> LayoutTree {
        let (mut w, mut h) = (viewport.width, viewport.height);
        for f in &self.out.fragments {
            w = w.max(f.rect.max_x());
            h = h.max(f.rect.max_y());
        }
        self.out.root = root;
        self.out.document_size = Size::new(w, h);
        self.out
    }
}
