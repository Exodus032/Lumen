//! Canvas 2D contract: the process-wide bitmap store and rasterizer used by
//! `HTMLCanvasElement`/`OffscreenCanvas` script bindings (implemented by
//! `lumen-paint`).
//!
//! Script records drawing commands into one compact byte buffer per task and
//! hands it to [`CanvasService::dispatch`]; the page only keeps the
//! element→handle mapping (for painting the canvas as a replaced image and
//! for document lifetime) and asks the service for [`CanvasService::snapshot`]
//! when the surface changed.
//!
//! All bitmaps are premultiplied RGBA8 unless a method says otherwise.
//! Handles are process-unique; the page releases every handle it created
//! through [`CanvasService::create`] when the element is recycled or the
//! document goes away.

use std::sync::Arc;

use crate::image::ImageRef;
use crate::text::TextSystem;

/// A bitmap: premultiplied RGBA8 in the canvas store, straight RGBA8 from
/// [`CanvasService::image_data`] (`getImageData`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanvasImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    /// Script may read the pixels (HTML "origin-clean"); drawing an unclean
    /// image taints the surface.
    pub origin_clean: bool,
}

/// The picture of an `<img>`/`<video>` for a canvas (premultiplied RGBA8):
/// games draw large ones with every frame, so its pixels are not copied.
#[derive(Clone, Debug)]
pub struct ElementImage {
    pub width: u32,
    pub height: u32,
    pub pixels: ElementPixels,
    /// See [`CanvasImage::origin_clean`].
    pub origin_clean: bool,
}

/// `width * height * 4` bytes, whoever has them.
#[derive(Clone, Debug)]
pub enum ElementPixels {
    Own(Vec<u8>),
    Shared(Arc<Vec<u8>>),
    Image(ImageRef),
}

impl std::ops::Deref for ElementPixels {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            ElementPixels::Own(pixels) => pixels,
            ElementPixels::Shared(pixels) => pixels,
            ElementPixels::Image(image) => &image.pixels,
        }
    }
}

impl From<CanvasImage> for ElementImage {
    fn from(image: CanvasImage) -> ElementImage {
        ElementImage {
            width: image.width,
            height: image.height,
            pixels: ElementPixels::Own(image.pixels),
            origin_clean: image.origin_clean,
        }
    }
}

impl From<ElementImage> for CanvasImage {
    fn from(image: ElementImage) -> CanvasImage {
        CanvasImage {
            width: image.width,
            height: image.height,
            pixels: match image.pixels {
                ElementPixels::Own(pixels) => pixels,
                shared => shared.to_vec(),
            },
            origin_clean: image.origin_clean,
        }
    }
}

/// What a batch of drawing commands may read besides its own surface.
pub trait CanvasSources {
    /// Pixels of the `<img>`/`<video>` with this node index (premultiplied).
    fn element(&mut self, node: u32) -> Option<ElementImage>;

    /// Whether the drawing realm may use the surface `handle`: handles are
    /// process-wide, so another document's must not resolve.
    fn surface(&mut self, handle: u32) -> bool;
}

/// What `toBlob()` and its relatives write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PictureFormat {
    Png,
    Jpeg,
    WebP,
}

/// Where text goes relative to its anchor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextPlace {
    /// 0 start, 1 end, 2 left, 3 right, 4 center.
    pub align: u8,
    /// 0 alphabetic, 1 top, 2 middle, 3 bottom, 4 hanging, 5 ideographic.
    pub baseline: u8,
    /// The base direction.
    pub rtl: bool,
}

/// Parameters of `isPointInPath`/`isPointInStroke`.
#[derive(Clone, Debug)]
pub struct HitTest {
    /// Test the stroke outline of the path instead of its inside.
    pub stroke: bool,
    /// The point, in canvas (device) coordinates.
    pub x: f32,
    pub y: f32,
    /// 0 = nonzero, 1 = evenodd.
    pub rule: u8,
    /// The context's current transform (`a, b, c, d, e, f`).
    pub transform: [f32; 6],
    pub width: f32,
    /// 0 = butt, 1 = round, 2 = square.
    pub cap: u8,
    /// 0 = miter, 1 = round, 2 = bevel.
    pub join: u8,
    pub miter: f32,
    pub dash_offset: f32,
    pub dash: Vec<f32>,
}

/// The process-wide canvas store and rasterizer (`EngineServices::canvas`).
pub trait CanvasService: Send + Sync {
    /// Create a new surface and return its handle. `None` when the pixel
    /// budget (32 Mpx, like images) or a zero dimension makes the bitmap
    /// empty.
    fn create(&self, width: u32, height: u32, alpha: bool) -> Option<u32>;

    /// Width/height attributes changed: reset the context state and the
    /// bitmap (alpha is the context's `getContext` option).
    fn reset(&self, handle: u32, width: u32, height: u32, alpha: bool);

    /// Free a surface (element recycled or document gone).
    fn release(&self, handle: u32);

    /// Copy of a surface (`createImageBitmap`, `transferToImageBitmap`),
    /// tainted if the original is.
    fn copy(&self, handle: u32) -> Option<u32>;

    /// A surface from RGBA8 pixels (straight when `premultiplied` is false).
    fn bitmap_from_pixels(
        &self,
        width: u32,
        height: u32,
        pixels: Vec<u8>,
        premultiplied: bool,
    ) -> Option<u32>;

    /// Apply one batch of drawing commands. `sources` resolves the elements
    /// and vets the surfaces `drawImage`/`createPattern` refer to; drawing an
    /// unclean image or a tainted surface taints this one.
    fn dispatch(
        &self,
        handle: u32,
        ops: &[u8],
        strings: &[String],
        text: &dyn TextSystem,
        sources: &mut dyn CanvasSources,
    ) -> bool;

    /// Mark a surface as holding pixels script may not read. Only
    /// [`Self::reset`] clears it.
    fn taint(&self, handle: u32);

    /// Whether script may read the surface back (`true` for unknown handles).
    /// The methods returning pixels do not check it themselves: painting
    /// needs them too.
    fn origin_clean(&self, handle: u32) -> bool;

    /// Premultiplied copy of the bitmap.
    fn snapshot(&self, handle: u32) -> Option<CanvasImage>;

    /// [`Self::snapshot`] for painting the element: the page now shows what
    /// the surface holds (see [`Self::shown`]). The pixels go into `room`,
    /// those of a picture nobody needs any more.
    fn compose(&self, handle: u32, room: Vec<u8>) -> Option<CanvasImage>;

    /// The page would show what the surface holds, if it were in view: that
    /// counts as shown.
    fn pass_over(&self, handle: u32);

    /// Whether the bitmap is `pixels`, of this size: what the page shows
    /// already.
    fn is_still(&self, handle: u32, size: (u32, u32), pixels: &[u8]) -> bool;

    /// The newest revision of the surface a page showed (0: none yet). A
    /// WebGL drawing buffer is cleared once its frame was shown.
    fn shown(&self, handle: u32) -> u64;

    /// Let `write` replace the bitmap: premultiplied RGBA8 rows, top row
    /// first. Returns the new [`Self::revision`], 0 for an unknown handle.
    fn write(&self, handle: u32, write: &mut dyn FnMut(&mut [u8])) -> u64;

    /// Straight-alpha pixels (`getImageData`).
    fn image_data(&self, handle: u32) -> Option<CanvasImage>;

    /// Replace a region with straight-alpha pixels (`putImageData`; the
    /// caller clips it to the bitmap and ignores clipped-out regions).
    fn put_image_data(&self, handle: u32, x: i32, y: i32, width: u32, height: u32, pixels: &[u8]);

    /// Straight-alpha pixels of a part of the bitmap (`getImageData`);
    /// transparent where it goes beyond the bitmap.
    fn region(&self, handle: u32, x: i32, y: i32, width: u32, height: u32) -> Option<Vec<u8>>;

    /// The bitmap as a file (`toDataURL`, `toBlob`, `convertToBlob`).
    /// `quality` is 0–1, `None` the format's usual one.
    fn encode(&self, handle: u32, format: PictureFormat, quality: Option<f32>) -> Option<Vec<u8>>;

    /// Changes when the surface content changed; the page compares it each
    /// rendering update to refresh its painting snapshot. 0 = unknown handle.
    fn revision(&self, handle: u32) -> u64;

    /// Bitmap dimensions (`OffscreenCanvas`, `ImageBitmap`, `createImageBitmap`).
    fn size(&self, handle: u32) -> Option<(u32, u32)>;

    /// Bytes the surface holds (memory accounting).
    fn byte_size(&self, handle: u32) -> usize;

    /// `measureText`: the members of `TextMetrics` in the order of the
    /// standard, `emHeight…` after `actual…`. `font` is what the commands
    /// that draw text name.
    fn measure_text(
        &self,
        font: &str,
        text: &str,
        place: TextPlace,
        text_system: &dyn TextSystem,
    ) -> [f32; 12];

    /// `isPointInPath`/`isPointInStroke`.
    fn hit_test(&self, path: &[u8], spec: &HitTest) -> bool;
}
