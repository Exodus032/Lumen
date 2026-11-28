//! The box tree and its taffy integration (low-level taffy API: we own the
//! tree, taffy runs block/flex/grid, our inline layout runs for inline
//! formatting contexts).

use std::sync::Arc;

use lumen_common::dom::NodeId as DomId;
use lumen_common::image::ImageRef;
use lumen_common::style::ComputedStyle;
use lumen_common::text::ShapedText;
use taffy::{
    AvailableSpace, BlockContext, Cache, CacheTree, CoreStyle, Layout, LayoutBlockContainer,
    LayoutContainingBlock, LayoutFlexboxContainer, LayoutGridContainer, LayoutOutput,
    LayoutPartialTree, MaybeMath, MaybeResolve, NodeId, ResolveOrZero, RunMode, SizingMode,
    TraversePartialTree, compute_block_layout, compute_cached_layout, compute_flexbox_layout,
    compute_grid_layout, compute_oof_layout,
};

use crate::inline::{self, InlineContent};

pub(crate) type TaffyInput = taffy::LayoutInput;

/// A replaced element's intrinsic data.
#[derive(Debug)]
pub(crate) struct Replaced {
    /// The decoded image, if any (`<img>` with an `ImageMap` entry).
    pub image: Option<ImageRef>,
    /// Natural size in CSS px (image size, or a UA default for other replaced elements).
    pub natural: Option<(f32, f32)>,
}

/// An outside list marker, positioned left of the list item's first line.
#[derive(Debug)]
pub(crate) struct Marker {
    pub shaped: ShapedText,
    pub line_height: f32,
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
}

#[derive(Debug)]
pub(crate) struct BoxNode {
    pub kind: BoxKind,
    /// Originating element; `None` for anonymous boxes.
    pub dom: Option<DomId>,
    pub style: Arc<ComputedStyle>,
    pub taffy: taffy::Style,
    pub children: Vec<NodeId>,
    pub marker: Option<Box<Marker>>,
    cache: Cache,
    pub layout: Layout,
    pub hoisted: Vec<NodeId>,
    /// First baseline (from the border-box top) of the last full layout.
    pub first_baseline: Option<f32>,
}

impl BoxNode {
    pub fn new(
        kind: BoxKind,
        dom: Option<DomId>,
        style: Arc<ComputedStyle>,
        taffy: taffy::Style,
    ) -> BoxNode {
        BoxNode {
            kind,
            dom,
            style,
            taffy,
            children: Vec::new(),
            marker: None,
            cache: Cache::new(),
            layout: Layout::with_order(0),
            hoisted: Vec::new(),
            first_baseline: None,
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct BoxTree {
    pub nodes: Vec<BoxNode>,
}

impl BoxTree {
    pub fn push(&mut self, node: BoxNode) -> NodeId {
        self.nodes.push(node);
        NodeId::from(self.nodes.len() - 1)
    }

    #[inline]
    pub fn node(&self, id: NodeId) -> &BoxNode {
        &self.nodes[usize::from(id)]
    }

    #[inline]
    pub fn node_mut(&mut self, id: NodeId) -> &mut BoxNode {
        &mut self.nodes[usize::from(id)]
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
        compute_cached_layout(self, id, inputs, |tree, id, inputs| {
            let idx = usize::from(id);
            let mut output = match &tree.nodes[idx].kind {
                BoxKind::Block => compute_block_layout(tree, id, inputs, ctx),
                BoxKind::Flex => compute_flexbox_layout(tree, id, inputs),
                BoxKind::Grid => compute_grid_layout(tree, id, inputs),
                BoxKind::Inline(_) => inline::compute_inline(tree, id, inputs, ctx),
                BoxKind::Replaced(_) => compute_replaced(tree, id, inputs),
            };
            if inputs.run_mode == RunMode::PerformLayout {
                tree.nodes[idx].first_baseline = output.baselines.first;
                compute_oof_layout(tree, id, &mut output);
            }
            output
        })
    }
}

/// Sizing of replaced elements (CSS 2.2 §10.3.2 / §10.6.2 with the §10.4 constraints).
fn compute_replaced(tree: &mut BoxTree, id: NodeId, inputs: TaffyInput) -> LayoutOutput {
    let node = tree.node(id);
    let BoxKind::Replaced(r) = &node.kind else {
        unreachable!("compute_replaced on a non-replaced box")
    };
    let style = &node.taffy;
    let parent = inputs.parent_size;
    let zero_calc = |_, _| 0.0;
    let padding = style.padding.resolve_or_zero(parent.width, zero_calc);
    let border = style.border.resolve_or_zero(parent.width, zero_calc);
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
        let s = style.size.maybe_resolve(parent, zero_calc);
        let mn = style.min_size.maybe_resolve(parent, zero_calc);
        let mx = style.max_size.maybe_resolve(parent, zero_calc);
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
    let natural = r.natural.unwrap_or((0.0, 0.0));
    let ratio = style
        .aspect_ratio
        .or_else(|| (natural.0 > 0.0 && natural.1 > 0.0).then(|| natural.0 / natural.1));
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
            if w == 0.0 && h == 0.0 {
                // No natural size: honour a lone aspect ratio against the available width.
                if let (Some(r), AvailableSpace::Definite(avail)) =
                    (style.aspect_ratio, inputs.available_space.width)
                {
                    w = (avail - pb.width).max(0.0);
                    h = w / r;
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
    type CoreContainerStyle<'a> = &'a taffy::Style;
    type CustomIdent = String;

    fn get_core_container_style(&self, id: NodeId) -> &taffy::Style {
        &self.node(id).taffy
    }

    fn set_unrounded_layout(&mut self, id: NodeId, layout: &Layout) {
        self.node_mut(id).layout = *layout;
    }

    fn compute_child_layout(&mut self, id: NodeId, inputs: TaffyInput) -> LayoutOutput {
        self.compute_node(id, inputs, None)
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
}

impl CacheTree for BoxTree {
    fn cache_get(&self, id: NodeId, inputs: &TaffyInput) -> Option<LayoutOutput> {
        self.node(id).cache.get(inputs)
    }

    fn cache_store(&mut self, id: NodeId, inputs: &TaffyInput, output: LayoutOutput) {
        self.node_mut(id).cache.store(inputs, output);
    }

    fn cache_clear(&mut self, id: NodeId) {
        self.node_mut(id).cache.clear();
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
}

/// Resolve a `position: relative` offset for a box placed by our inline layout.
pub(crate) fn relative_offset(style: &taffy::Style, cb: taffy::Size<f32>) -> taffy::Point<f32> {
    if style.position != taffy::Position::Relative {
        return taffy::Point::ZERO;
    }
    let calc = |_, _| 0.0;
    let left = style.inset.left.maybe_resolve(Some(cb.width), calc);
    let right = style.inset.right.maybe_resolve(Some(cb.width), calc);
    let top = style.inset.top.maybe_resolve(Some(cb.height), calc);
    let bottom = style.inset.bottom.maybe_resolve(Some(cb.height), calc);
    taffy::Point {
        x: left.or(right.map(|r| -r)).unwrap_or(0.0),
        y: top.or(bottom.map(|b| -b)).unwrap_or(0.0),
    }
}

/// Whether taffy treats this box as out of flow (absolute/fixed).
pub(crate) fn is_out_of_flow(style: &taffy::Style) -> bool {
    style.position().is_out_of_flow()
}
