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

use crate::text::TextSystem;

/// A bitmap: premultiplied RGBA8 in the canvas store, straight RGBA8 from
/// [`CanvasService::image_data`] (`getImageData`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanvasImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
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

    /// Copy of a surface (`createImageBitmap`, `transferToImageBitmap`).
    fn copy(&self, handle: u32) -> Option<u32>;

    /// A surface from RGBA8 pixels (straight when `premultiplied` is false).
    fn bitmap_from_pixels(
        &self,
        width: u32,
        height: u32,
        pixels: Vec<u8>,
        premultiplied: bool,
    ) -> Option<u32>;

    /// Apply one batch of drawing commands. `image` resolves an `<img>` node
    /// index referenced by `drawImage`/`createPattern` (premultiplied
    /// pixels); canvas/`ImageBitmap` sources are resolved by the service.
    fn dispatch(
        &self,
        handle: u32,
        ops: &[u8],
        strings: &[String],
        text: &dyn TextSystem,
        image: &mut dyn FnMut(u32) -> Option<CanvasImage>,
    ) -> bool;

    /// Premultiplied copy of the bitmap (painting the element).
    fn snapshot(&self, handle: u32) -> Option<CanvasImage>;

    /// Straight-alpha pixels (`getImageData`).
    fn image_data(&self, handle: u32) -> Option<CanvasImage>;

    /// Replace a region with straight-alpha pixels (`putImageData`; the
    /// caller clips it to the bitmap and ignores clipped-out regions).
    fn put_image_data(&self, handle: u32, x: i32, y: i32, width: u32, height: u32, pixels: &[u8]);

    /// PNG-encode the bitmap (`toDataURL`, `toBlob`, `convertToBlob`).
    fn png(&self, handle: u32) -> Option<Vec<u8>>;

    /// Changes when the surface content changed; the page compares it each
    /// rendering update to refresh its painting snapshot. 0 = unknown handle.
    fn revision(&self, handle: u32) -> u64;

    /// Bitmap dimensions (`OffscreenCanvas`, `ImageBitmap`, `createImageBitmap`).
    fn size(&self, handle: u32) -> Option<(u32, u32)>;

    /// Bytes the surface holds (memory accounting).
    fn byte_size(&self, handle: u32) -> usize;

    /// `measureText`: `[width, actualLeft, actualRight, actualAscent,
    /// actualDescent, fontAscent, fontDescent, xHeight]`.
    fn measure_text(
        &self,
        font: &str,
        text: &str,
        direction: u8,
        align: u8,
        text_system: &dyn TextSystem,
    ) -> [f32; 8];

    /// `isPointInPath`/`isPointInStroke`.
    fn hit_test(&self, path: &[u8], spec: &HitTest) -> bool;
}
