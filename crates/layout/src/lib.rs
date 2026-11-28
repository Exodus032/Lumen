//! # lumen-layout (WP5) — layout
//!
//! Implements [`lumen_common::layout::LayoutEngine`] as [`TaffyLayout`]:
//!
//! 1. **Box tree** (`build`): `Document` + `StyleMap` → boxes. `display:none`
//!    subtrees are skipped, `display:contents` flattened, mixed inline/block
//!    content wrapped in anonymous blocks, list items get markers, tables are
//!    approximated (table → block, row → flex row, cell → flex item).
//! 2. **Layout** (`tree`, `inline`): taffy 0.16's low-level API runs block
//!    (floats, margin collapsing), flexbox, grid and absolute/fixed
//!    positioning over our own tree. Inline formatting contexts are laid out
//!    by our code: white-space processing, `text-transform`, shaping through
//!    [`TextSystem`](lumen_common::text::TextSystem), greedy line breaking on
//!    break opportunities, `text-indent`, `text-align` (incl. justify),
//!    line-height/baseline alignment, `vertical-align`, atomic inlines,
//!    floats inside inline content and `<br>`.
//! 3. **Fragments** (`emit`): an absolute-coordinate pre-order
//!    [`LayoutTree`].
//!
//! Layout is stateless and keeps no caches between calls: the whole box tree
//! (incl. shaped text) is dropped when [`LayoutEngine::layout`] returns.

#![forbid(unsafe_code)]

mod build;
mod convert;
mod emit;
mod inline;
mod inline_build;
mod tree;

use lumen_common::layout::{LayoutEngine, LayoutInput, LayoutTree};

/// Stateless layout engine (taffy for block/flex/grid, own inline layout).
#[derive(Clone, Copy, Debug, Default)]
pub struct TaffyLayout;

impl TaffyLayout {
    pub fn new() -> TaffyLayout {
        TaffyLayout
    }
}

impl LayoutEngine for TaffyLayout {
    fn layout(&self, input: &LayoutInput<'_>) -> LayoutTree {
        let mut builder =
            build::Builder::new(input.document, input.styles, input.text, input.images);
        let Some(root) = builder.build_root() else {
            return LayoutTree {
                fragments: Vec::new(),
                root: None,
                document_size: input.viewport,
            };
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
        let mut emitter = emit::Emitter::new(&tree, root);
        let root_fragment = emitter.emit_box(root, None);
        emitter.finish(Some(root_fragment), input.viewport)
    }
}
