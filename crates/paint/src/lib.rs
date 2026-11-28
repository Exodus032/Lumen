//! # lumen-paint (WP6) — painting and images
//!
//! * [`Painter`] implements [`DisplayListBuilder`] (layout fragments → display
//!   items in CSS painting order) and [`Rasterizer`] (display list → pixels via
//!   tiny-skia, written into a softbuffer-style `0x00RRGGBB` frame buffer).
//! * [`ImageCodec`] implements [`ImageDecoder`] for PNG, JPEG, GIF (first frame)
//!   and WebP, producing premultiplied RGBA and refusing images above
//!   [`MAX_IMAGE_PIXELS`] before allocating pixel memory.
//!
//! See `PLAN.md` WP6 for the full specification.

#![forbid(unsafe_code)]

mod builder;
mod codec;
mod raster;

use std::fmt;
use std::sync::{Mutex, PoisonError};

use lumen_common::Result;
use lumen_common::display::{
    DisplayList, DisplayListBuilder, FrameBufferMut, RasterParams, Rasterizer,
};
use lumen_common::image::{DecodedImage, ImageDecoder};
use lumen_common::layout::LayoutTree;
use lumen_common::text::TextSystem;

pub use codec::MAX_IMAGE_PIXELS;

/// Display-list builder + tiny-skia rasterizer.
///
/// Building is stateless. Rasterizing reuses one scratch pixmap sized to the
/// last `dest` rectangle (`width × height × 4` bytes, ≈ 8 MiB at 1080p),
/// reallocated only when the destination size changes, plus an optional clip
/// mask of the same pixel count that is allocated only when an anti-aliased
/// path has to be clipped. Concurrent `rasterize` calls serialize on that
/// scratch state.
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
    fn build(&self, tree: &LayoutTree) -> DisplayList {
        builder::build(tree)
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

/// PNG/JPEG/GIF/WebP decoder producing premultiplied RGBA.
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
}
