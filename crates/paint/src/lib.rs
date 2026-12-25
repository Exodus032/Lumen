//! # lumen-paint (WP6) — painting and images
//!
//! * [`Painter`] implements [`DisplayListBuilder`] (layout fragments → display
//!   items in CSS painting order, including form-control widgets in the
//!   [`ACCENT_LIGHT`]/[`ACCENT_DARK`] default accents; `patch` re-paints only
//!   incrementally relaid-out subtrees) and [`Rasterizer`] (display list →
//!   pixels via tiny-skia, drawn straight into a softbuffer-style
//!   `0x00RRGGBB` frame buffer; widget icons as anti-aliased paths).
//! * [`ImageCodec`] implements [`ImageDecoder`] for PNG, JPEG, GIF,
//!   WebP and AVIF (animations play; settled still above the budget),
//!   ICO/CUR (largest entry, PNG or BMP) and SVG (rasterized by resvg
//!   at the size it is drawn, capped at
//!   [`MAX_SVG_PIXELS`]), producing premultiplied RGBA and refusing raster
//!   images above [`MAX_IMAGE_PIXELS`] before allocating pixel memory.
//!
//! See `PLAN.md` WP6 for the full specification.

#![forbid(unsafe_code)]

mod builder;
pub mod canvas;
mod codec;
mod raster;
mod svg_filter;

use std::fmt;
use std::sync::{Mutex, PoisonError};

use lumen_common::Result;
use lumen_common::display::{
    DisplayList, DisplayListBuilder, FrameBufferMut, RasterParams, Rasterizer, Repaint,
};
use lumen_common::dom::NodeId;
use lumen_common::geom::Rect;
use lumen_common::image::{DecodedImage, ImageDecoder};
use lumen_common::layout::LayoutTree;
use lumen_common::text::TextSystem;

pub use builder::{ACCENT_DARK, ACCENT_LIGHT, DARK_CANVAS};
pub use canvas::{MAX_CANVAS_PIXELS, PaintCanvas};
pub use codec::{MAX_IMAGE_PIXELS, MAX_SVG_PIXELS};

/// Display-list builder + tiny-skia rasterizer.
///
/// Building keeps no state in the `Painter`; each thread remembers how it
/// painted its last list so `patch` can replace just the re-laid-out part.
/// Rasterizing draws straight into the target buffer
/// (no window-sized scratch pixmap): only the destination rectangle's pixels
/// are written, so the chrome, the page viewport and overlays can share one
/// window buffer and one `Painter`. The only per-frame allocation is a
/// one-byte-per-pixel clip mask over the rows of the clip in effect, made
/// only when an anti-aliased path crosses a clip edge or a rounded or image
/// clip cuts an item, and kept for the next frame only up to 256 KiB.
/// Concurrent `rasterize` calls serialize on that state.
#[derive(Default)]
pub struct Painter {
    scratch: Mutex<raster::Scratch>,
}

impl Painter {
    pub fn new() -> Painter {
        Painter::default()
    }
}

impl fmt::Debug for Painter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Painter").finish_non_exhaustive()
    }
}

impl DisplayListBuilder for Painter {
    /// Reserves one item per fragment up front.
    fn build(&self, tree: &LayoutTree) -> DisplayList {
        builder::build(tree, tree.fragments.len())
    }

    /// Hints beyond 8 items per fragment are capped (a stale estimate from
    /// another page must not pin a huge, mostly empty list).
    fn build_with_capacity(&self, tree: &LayoutTree, capacity: usize) -> DisplayList {
        builder::build(tree, capacity.min(tree.fragments.len() * 8 + 64))
    }

    fn build_subset(
        &self,
        tree: &LayoutTree,
        inside: &dyn Fn(NodeId) -> bool,
    ) -> Option<(DisplayList, Rect)> {
        builder::build_subset(tree, inside)
    }

    /// Re-paints only the subtrees the incremental relayout replaced, using
    /// what this thread remembers of the last list it built or patched (see
    /// `builder/patch.rs`); declines whenever the result could differ from
    /// [`DisplayListBuilder::build`].
    fn patch(
        &self,
        tree: &LayoutTree,
        list: &DisplayList,
        roots: &[NodeId],
        repainted: &[Repaint],
    ) -> Option<DisplayList> {
        builder::patch(tree, list, roots, repainted)
    }
}

impl Rasterizer for Painter {
    fn rasterize(
        &self,
        list: &DisplayList,
        text: &dyn TextSystem,
        target: &mut FrameBufferMut<'_>,
        params: &RasterParams,
    ) {
        let mut scratch = self.scratch.lock().unwrap_or_else(PoisonError::into_inner);
        raster::rasterize(&mut scratch, list, text, target, params);
    }
}

/// PNG/JPEG/GIF/WebP/AVIF/ICO/SVG decoder producing premultiplied RGBA.
#[derive(Clone, Copy, Debug, Default)]
pub struct ImageCodec;

impl ImageCodec {
    pub fn new() -> ImageCodec {
        ImageCodec
    }
}

impl ImageDecoder for ImageCodec {
    fn decode(&self, bytes: &[u8], content_type: Option<&str>) -> Result<DecodedImage> {
        codec::decode(bytes, content_type)
    }

    fn still_size(&self, bytes: &[u8]) -> Option<(u32, u32)> {
        codec::still_size(bytes)
    }
}
