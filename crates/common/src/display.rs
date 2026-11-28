//! Display list contract and rasterization.
//!
//! The page engine turns a [`LayoutTree`] into a [`DisplayList`] (via
//! [`DisplayListBuilder`], implemented by `lumen-paint`) covering the **whole
//! document** in document coordinates, and ships it to the shell inside
//! `EngineEvent::FrameReady`. The shell keeps only that `Arc<DisplayList>` and
//! rasterizes the visible slice on demand ([`Rasterizer`]), so scrolling needs
//! no engine round-trip and no retained page bitmaps (RAM).
//!
//! The shell also builds small display lists for its own chrome (tab strip,
//! omnibox) with the same item types.

use crate::geom::{EdgeSizes, Edges, Point, Rect, Size};
use crate::image::ImageRef;
use crate::layout::{LayoutTree, PositionedGlyph};
use crate::style::{BorderStyle, Color};
use crate::text::TextSystem;

/// One paint operation. Coordinates in CSS px (document space for pages,
/// window space for chrome). Items paint in list order (painter's algorithm).
#[derive(Clone, Debug, PartialEq)]
pub enum DisplayItem {
    /// Filled (optionally rounded) rectangle.
    Rect { rect: Rect, color: Color, radii: CornerRadii },
    /// Border ring inside `rect` (the border box).
    Border { rect: Rect, widths: EdgeSizes, colors: Edges<Color>, styles: Edges<BorderStyle>, radii: CornerRadii },
    /// Glyph run in one color and size; each glyph names its own font.
    Glyphs { color: Color, font_size: f32, glyphs: Vec<PositionedGlyph> },
    /// Image scaled to fill `rect`. `opacity` in `0.0..=1.0` (accumulated
    /// ancestor opacity) is multiplied into the image's alpha.
    Image { rect: Rect, image: ImageRef, opacity: f32 },
    /// Intersect the clip with `rect` (rounded by `radii`, e.g. `overflow:
    /// hidden` or an `<img>` with `border-radius`) until the matching
    /// [`DisplayItem::PopClip`].
    PushClip { rect: Rect, radii: CornerRadii },
    PopClip,
}

/// Used corner radii in px, `[top-left, top-right, bottom-right,
/// bottom-left]`; `width` is the horizontal and `height` the vertical radius
/// (elliptical corners). Already reduced so adjacent curves don't overlap.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CornerRadii(pub [Size; 4]);

impl CornerRadii {
    pub const ZERO: CornerRadii = CornerRadii([Size::ZERO; 4]);

    /// Four circular corners of radius `r`.
    pub const fn uniform(r: f32) -> CornerRadii {
        CornerRadii([Size::new(r, r); 4])
    }

    /// Circular corners with per-corner radii (tl, tr, br, bl).
    pub const fn circular(r: [f32; 4]) -> CornerRadii {
        CornerRadii([Size::new(r[0], r[0]), Size::new(r[1], r[1]), Size::new(r[2], r[2]), Size::new(r[3], r[3])])
    }

    pub fn is_zero(&self) -> bool {
        self.0.iter().all(|s| s.width <= 0.0 || s.height <= 0.0)
    }
}

/// A complete, immutable-once-built list of paint operations.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayList {
    pub items: Vec<DisplayItem>,
    /// Extent of the content (document size for pages).
    pub size: Size,
    /// Canvas background (propagated from root/body per CSS); fills the
    /// whole target before items are drawn.
    pub background: Color,
}

impl DisplayList {
    pub fn new(size: Size, background: Color) -> DisplayList {
        DisplayList { items: Vec::new(), size, background }
    }

    pub fn push(&mut self, item: DisplayItem) {
        self.items.push(item);
    }
}

/// Builds a display list from layout. Implemented by `lumen-paint` (`Painter`).
pub trait DisplayListBuilder: Send + Sync {
    /// Emit items in CSS painting order (backgrounds, borders, then content;
    /// positioned descendants after in-flow ones, sorted by z-index;
    /// `overflow != visible` → clip; `visibility: hidden` → skip; `opacity`
    /// approximated by alpha multiplication). Text decorations become `Rect`s.
    fn build(&self, tree: &LayoutTree) -> DisplayList;
}

/// A mutable view of a window-sized pixel buffer in the softbuffer format:
/// one `u32` per pixel = `0x00RRGGBB`, row-major, stride == `width`.
pub struct FrameBufferMut<'a> {
    pub width: u32,
    pub height: u32,
    pub pixels: &'a mut [u32],
}

/// Where and how to draw a display list into a [`FrameBufferMut`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RasterParams {
    /// Target rectangle in **device** pixels; nothing is drawn outside it.
    pub dest: Rect,
    /// The content-space point (CSS px) that maps to `dest`'s top-left
    /// corner, i.e. the scroll offset for pages, `Point::ZERO` for chrome.
    pub scroll: Point,
    /// Device pixels per CSS px (window scale factor).
    pub scale: f32,
}

/// Software rasterizer. Implemented by `lumen-paint` (`Painter`, tiny-skia).
pub trait Rasterizer: Send + Sync {
    /// Fill `params.dest` with `list.background`, then draw the items that
    /// intersect the visible region. Glyph bitmaps come from `text`
    /// (`TextSystem::rasterize_glyph` at `font_size * scale`).
    fn rasterize(&self, list: &DisplayList, text: &dyn TextSystem, target: &mut FrameBufferMut<'_>, params: &RasterParams);
}
