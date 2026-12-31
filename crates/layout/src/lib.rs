//! # lumen-layout (WP5, P2-Layout) — layout
//!
//! Implements [`lumen_common::layout::LayoutEngine`] as [`TaffyLayout`]:
//!
//! 1. **Box tree** (`build`): `Document` + `StyleMap` → boxes. `display:none`
//!    subtrees are skipped, `display:contents` flattened, mixed inline/block
//!    content wrapped in anonymous blocks, list items get markers,
//!    pseudo-elements (`::before`/`::after`/`::marker`/`::first-line`/
//!    `::first-letter`) generate boxes, counters and quotes are resolved in
//!    tree order (`generated`), tables get wrapper/grid boxes, anonymous
//!    table objects and a `colspan`/`rowspan` slot grid (`table`).
//! 2. **Layout** (`tree`, `inline`, `table`): taffy 0.16's low-level API runs
//!    block (floats, margin collapsing), flexbox, grid and absolute/fixed
//!    positioning over our own tree, with mixed `calc()` lengths resolved
//!    exactly through taffy's calc handles. Inline formatting contexts are
//!    laid out by our code: white-space processing, `text-transform`, UAX #9
//!    bidi (`bidi`: level runs shaped per direction, lines reordered
//!    visually), greedy line breaking, `text-indent`, `text-align` (start/end
//!    follow `direction`, justify), line-height/baseline alignment,
//!    `vertical-align` (incl. line-box-relative top/bottom), atomic inlines,
//!    floats placed where they occur, relative offsets and inline containing
//!    blocks for absolutely positioned descendants, `<br>`. Tables use the
//!    auto or fixed column algorithm, row heights with cell alignment,
//!    `border-spacing` and collapsed borders.
//! 3. **Form controls** (`control`): `<input>`, `<textarea>` and `<select>`
//!    are atomic replaced-like boxes with intrinsic sizes from their
//!    attributes and font; their inner text (value, placeholder, masked
//!    password, labels) is an anonymous inline formatting context laid out
//!    after the main pass in the control's snapped content box; list boxes
//!    emit option rows; the focused text control gets caret geometry and a
//!    used scroll offset that keeps the selection focus visible. Control
//!    content is clipped, so it never grows `document_size`.
//! 4. **Fragments** (`emit`): an absolute-coordinate pre-order
//!    [`LayoutTree`], snapped to whole CSS px; the root fragment covers the
//!    viewport. CSS transforms (axis-aligned) do not move fragments: each
//!    transformed fragment's resolved transform goes to
//!    [`LayoutTree::transforms`]; transformed boxes are the containing
//!    block of their absolutely positioned and fixed descendants. Layout
//!    boundaries (`subtree`) are laid out again on their own in their
//!    snapped box and emitted from there.
//! 5. **Incremental relayout** (`incremental`,
//!    [`LayoutEngine::relayout_controls`]): after edits confined to text
//!    fields/textareas (whose boxes never depend on their value) only their
//!    fragment children and caret geometry are rebuilt and spliced into the
//!    previous tree — the same result as a full layout, at the cost of
//!    shaping one field's text instead of the whole document.
//!    [`LayoutEngine::relayout_subtrees`] (`subtree`) does the same for
//!    changes inside a layout boundary: an absolutely positioned box whose
//!    geometry cannot depend on its content (dropdown menus, panels); and
//!    (`memo`) for changes inside any recorded box — a formatting context
//!    of its own, or a box in a float-free block formatting context —
//!    whose layout results (size, baselines, margins) come out the same
//!    when its recorded computations are run again on the new content.
//!
//! Between calls layout keeps only those records ([`LayoutTree::memo`]:
//! each such box's layout inputs and results, about 0.1 KB per element
//! box); the whole box tree (incl. shaped text and table/bidi scratch data)
//! is dropped when [`LayoutEngine::layout`] returns. Memory peaks once, at
//! the end of the main pass (Wikipedia "Rust": ≈ 9 MB over ≈ 4.5 MB of
//! result): emission frees each box's inline runs, glyphs and line pieces
//! as soon as its fragments exist and collects fragments in fixed-size
//! chunks that are moved into an exact-size arena after the box tree is
//! gone, so box tree and fragment tree never peak together and the result
//! holds no growth slack. Per-segment structures (`Piece`, `TextRun`) are
//! kept compact.

#![forbid(unsafe_code)]

mod anchor;
mod bidi;
mod build;
mod columns;
mod control;
mod convert;
mod emit;
mod fallback;
mod frags;
mod generated;
mod incremental;
mod inline;
mod inline_build;
mod keep;
mod math;
mod mathops;
mod memo;
mod subgrid;
mod subtree;
mod table;
mod tree;
mod turn;

use lumen_common::dom::NodeId;
use lumen_common::geom::Size;
use lumen_common::layout::{
    GeometryTables, LayoutDirty, LayoutEngine, LayoutInput, LayoutMemo, LayoutTree, Relayout,
};

/// Stateless layout engine (taffy for block/flex/grid, own inline and table layout).
#[derive(Clone, Copy, Debug, Default)]
pub struct TaffyLayout;

impl TaffyLayout {
    pub fn new() -> TaffyLayout {
        TaffyLayout
    }
}

impl LayoutEngine for TaffyLayout {
    fn layout(&self, input: &LayoutInput<'_>) -> LayoutTree {
        // (Nothing is kept, so nothing can be missing.)
        let page = keep::page(input, None, &[]).ok().flatten();
        let mut out = LayoutTree {
            document_size: input.viewport,
            ..LayoutTree::default()
        };
        if let Some(mut page) = page {
            let reach = std::mem::take(&mut page.reach);
            let (records, _) = page.install(&mut out, input.viewport);
            out.memo = LayoutMemo::new(memo::Memo::new(records, reach));
        }
        out
    }

    fn layout_overlay(&self, input: &LayoutInput<'_>, overlay: NodeId) -> LayoutTree {
        let mut builder = build::Builder::new(
            input.document,
            input.styles,
            input.text,
            input.images,
            input.css_images,
            input.videos,
            input.viewport,
        );
        let Some(root) = builder.build_overlay(overlay) else {
            return LayoutTree::default();
        };
        let mut tree = builder.tree;
        taffy::compute_root_layout(
            &mut tree,
            root,
            taffy::Size {
                width: taffy::AvailableSpace::Definite(input.viewport.width),
                height: taffy::AvailableSpace::Definite(input.viewport.height),
            },
        );
        let pos = emit::absolute_positions(
            &tree,
            root,
            tree.node(root)
                .layout
                .location
                .map(lumen_common::layout::layout_unit),
        );
        control::layout_inner(&mut tree, &pos);
        let mut emitter = emit::Emitter::new(tree, pos, None);
        let root = emitter.emit_box(root, None);
        let mut out = emitter.done();
        out.cover(root, input.viewport);
        out.frags.snap();
        let mut tree = LayoutTree {
            fragments: out.frags.into_vec(),
            root: Some(root),
            text_control: out.text_control,
            top_layer: out.top_layer,
            backdrops: out.backdrops,
            grid_tracks: out.grid_tracks,
            ..LayoutTree::default()
        };
        emit::measure(&mut tree, input.viewport);
        tree
    }

    fn relayout_controls(
        &self,
        input: &LayoutInput<'_>,
        tree: &mut LayoutTree,
        controls: &[NodeId],
    ) -> bool {
        incremental::relayout_controls(input, tree, controls)
    }

    fn refresh_scroll_overflow(&self, tree: &mut LayoutTree, viewport: Size) {
        let fixed = tree.viewport_fixed();
        (tree.document_size, tree.scroll_overflow) =
            emit::scroll_overflow(&tree.fragments, fixed.as_deref(), tree.root, viewport);
    }

    fn refresh_moved_overflow(
        &self,
        tree: &mut LayoutTree,
        viewport: Size,
        geometry: &GeometryTables,
        moved: &[NodeId],
    ) {
        let fixed = geometry.fixed(tree);
        if !emit::moved_overflow(tree, fixed, moved) {
            (tree.document_size, tree.scroll_overflow) =
                emit::scroll_overflow(&tree.fragments, fixed, tree.root, viewport);
        }
    }

    fn relayout_subtrees(
        &self,
        input: &LayoutInput<'_>,
        tree: &mut LayoutTree,
        dirty: LayoutDirty<'_>,
    ) -> Relayout {
        subtree::relayout_subtrees(input, tree, dirty)
    }
}

#[cfg(test)]
mod tests {
    /// One piece per text segment and one run per text node stay alive
    /// from layout until emission: keep them small.
    #[test]
    fn per_segment_structs_stay_small() {
        use std::mem::size_of;
        assert!(size_of::<crate::inline::Piece>() <= 32);
        assert!(size_of::<crate::inline::TextRun>() <= 144);
    }
}
