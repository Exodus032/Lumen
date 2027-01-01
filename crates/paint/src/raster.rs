//! Display list → pixels with tiny-skia.
//!
//! Everything is drawn straight into the window buffer: the whole window is
//! viewed (`bytemuck`) as one premultiplied-RGBA `PixmapMut`, the
//! destination is filled with the canvas color, the items are drawn clipped
//! to it, and then exactly those pixels are swizzled to `0x00RRGGBB` in
//! place. Pixels outside the destination are never changed, so the chrome,
//! the page and overlays drawn into the same window stay intact. Device
//! mapping: `device = (content - scroll) * scale + dest.origin` (the origin
//! on a 1/256-px grid), pixmap pixel = window pixel. Anti-aliased paths are
//! cut only where the window or a clip cuts them, never at the destination's
//! edge (pixels outside it are saved and restored instead), so redrawing a
//! damaged sub-rectangle gives exactly the pixels of a full redraw.
//!
//! Clips: rectangular clips are device-pixel rectangles applied
//! geometrically to rectangles, images and glyphs. Anti-aliased paths
//! (rounded rects, rounded borders, dots) that cross a clip edge, and
//! anything that is not entirely inside a **rounded** clip's straight-edged
//! core, are drawn through one clip mask. The mask is rebuilt lazily (only
//! when an item needs it and the clip changed) and encodes the clip
//! rectangle times the analytic anti-aliased coverage of every rounded clip
//! and the (bilinearly sampled, tiled) alpha of every `mask-image` in
//! effect, so nested rounded, rectangular and image clips intersect.

use lumen_common::display::{
    CornerRadii, DecorationLine, DecorationRun, DisplayItem, DisplayList, FrameBufferMut, GlyphRun,
    Icon, ImageTiling, RasterParams, object_fit_rect,
};
use lumen_common::display::{MaskPaint, MaskSource};
use lumen_common::geom::{AxisTransform, EdgeSizes, Edges, Point, Rect};
use lumen_common::style::MaskComposite;
use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;

use crate::codec::fit_vector_size;
use lumen_common::image::{ImageRef, VectorImage};
use lumen_common::layout::PositionedGlyph;
use lumen_common::matrix::Projective;
use lumen_common::media::{
    ControlsBar, ControlsState, MediaPart, PictureTarget, PixelOrder, VideoSurfaceRef,
};
use lumen_common::style::{
    BlendMode, BorderStyle, Color, FilterOp, FontFamily, FontStyle, FontWeight, Gradient,
    GradientKind, GradientLayer, LayerSize, LengthPercentage, LengthPercentageAuto,
    LinearDirection, ObjectFit, RadialShape, RadialSize, TextDecorationStyle, UnderlinePosition,
};
use lumen_common::text::{
    FontDescriptor, FontScope, GlyphFormat, GlyphImage, GlyphKey, TextSystem,
};
use lumen_wide::wide;
use tiny_skia::{
    FillRule, FilterQuality, GradientStop, IntSize, LineCap, LineJoin, LinearGradient, Mask, Paint,
    Path, PathBuilder, Pattern, PixmapMut, PixmapRef, RadialGradient, SpreadMode, Stroke,
    SweepGradient, Transform,
};

mod glass;
mod kept;
mod moved;
mod shadows;

pub(crate) use kept::rasterize_moving;

/// A clip mask (1 byte per pixel of a band of full-width rows) larger than
/// this is freed after the frame instead of kept for the next one.
const MASK_KEEP_BYTES: usize = 256 * 1024;

/// Byte budget of the vector-image render cache (renders of SVGs at the
/// device size they are drawn) of what the running frame does not draw.
const VECTOR_CACHE_BYTES: usize = 2 * 1024 * 1024;

/// Budget with the renders the running frame does draw (while something
/// moves, one of the last [`RECENT`]): evicting those means rendering them
/// again for the next one.
const VECTOR_FRAME_BYTES: usize = 24 * 1024 * 1024;

/// Copying so many pixels takes as long as drawing one.
const COPY_SHARE: u64 = 8;

/// See [`VECTOR_FRAME_BYTES`].
const RECENT: u32 = 4;

/// Vector images drawn over more pixels than this are only rendered around
/// the part that shows, in steps of [`PART_STEP`] pixels (cloudflare.com
/// lays one dotted SVG behind its whole 6,900 px high page).
const WHOLE_VECTOR_PIXELS: f32 = 1_000_000.0;
const PART_STEP: u32 = 256;

/// Reusable rasterization state (owned by `Painter`). No pixel buffer: the
/// target is drawn into directly. `mask` (1 byte per pixel) covers only the
/// rows of the clip in effect and is kept between calls only up to
/// [`MASK_KEEP_BYTES`].
#[derive(Default)]
pub(crate) struct Scratch {
    mask: Vec<u8>,
    clips: Vec<Clip>,
    shapes: Vec<ClipShape>,
    vectors: VectorCache,
    kept: kept::Kept,
}

/// Renders of vector images at device sizes, least recently used evicted
/// beyond the budgets above; renders of images nobody else references
/// any more are dropped at the start of each frame.
#[derive(Default)]
pub(crate) struct VectorCache {
    entries: Vec<VectorEntry>,
    bytes: usize,
    tick: u64,
    /// `tick` when the running frame started.
    frame: u64,
    /// Those of gradient masks, while something moves: they are drawn again
    /// with every frame.
    gradients: Vec<GradientEntry>,
    moved: Vec<moved::Moved>,
    moving: bool,
}

struct GradientEntry {
    gradient: Arc<Gradient>,
    /// Its tile in the picture, and the scale.
    place: [f32; 5],
    size: (u32, u32),
    pixels: Arc<[u8]>,
    /// Frames since it was drawn.
    age: u32,
}

/// All of the gradient masks kept.
const GRADIENT_BYTES: usize = 16 << 20;

struct VectorEntry {
    source: Arc<dyn VectorImage>,
    width: u32,
    height: u32,
    /// The rectangle rendered: `[x, y, width, height]`.
    part: [u32; 4],
    pixels: Arc<[u8]>,
    used: u64,
    /// Frames since then.
    age: u32,
}

impl VectorCache {
    /// `part` of `source` rendered at `width × height`, from the cache or
    /// fresh.
    fn get(
        &mut self,
        source: &Arc<dyn VectorImage>,
        width: u32,
        height: u32,
        part: [u32; 4],
    ) -> Option<Arc<[u8]>> {
        self.tick += 1;
        let same = |e: &VectorEntry| {
            std::ptr::addr_eq(Arc::as_ptr(&e.source), Arc::as_ptr(source))
                && e.width == width
                && e.height == height
                && e.part == part
        };
        if let Some(e) = self.entries.iter_mut().find(|e| same(e)) {
            (e.used, e.age) = (self.tick, 0);
            return Some(e.pixels.clone());
        }
        let pixels: Arc<[u8]> = match self.carried_on(source, (width, height), part) {
            Some(pixels) => pixels,
            None if part == [0, 0, width, height] => source.render(width, height)?.into(),
            None => source.render_part(width, height, part)?.into(),
        };
        if pixels.len() != part[2] as usize * part[3] as usize * 4 {
            return None;
        }
        self.bytes += pixels.len();
        self.entries.push(VectorEntry {
            source: source.clone(),
            width,
            height,
            part,
            pixels: pixels.clone(),
            used: self.tick,
            age: 0,
        });
        while self.bytes > VECTOR_CACHE_BYTES && self.entries.len() > 1 {
            let oldest = (0..self.entries.len())
                .min_by_key(|&i| self.entries[i].used)
                .expect("non-empty");
            let e = &self.entries[oldest];
            let wanted = e.used > self.frame || self.moving && e.age <= RECENT;
            if wanted && self.bytes <= VECTOR_FRAME_BYTES {
                break;
            }
            let e = self.entries.swap_remove(oldest);
            self.bytes -= e.pixels.len();
        }
        Some(pixels)
    }

    /// The pixels of `part` of `source` made of those of the version of it
    /// shown before, if little has changed since.
    fn carried_on(
        &mut self,
        source: &Arc<dyn VectorImage>,
        (width, height): (u32, u32),
        part: [u32; 4],
    ) -> Option<Arc<[u8]>> {
        let [left, top, columns, rows] = part;
        let size = |w: u32, h: u32| u64::from(w) * u64::from(h);
        // (Icons are drawn as quickly as compared.)
        if !self.moving || size(columns, rows) < 4096 {
            return None;
        }
        let side = |lo: f32, hi: f32, start: u32, len: u32| {
            let at = |v: f32| (v - start as f32).clamp(0.0, len as f32) as u32;
            (at(lo.floor() - 2.0), at(hi.ceil() + 2.0))
        };
        let areas = |older: &VectorEntry| -> Option<Vec<[u32; 4]>> {
            let changed = source.changed_since(&*older.source, width as f32, height as f32)?;
            let places = changed.iter().map(|r| {
                let (x0, x1) = side(r.x, r.max_x(), left, columns);
                let (y0, y1) = side(r.y, r.max_y(), top, rows);
                [x0, y0, x1 - x0, y1 - y0]
            });
            Some(places.filter(|[_, _, w, h]| *w > 0 && *h > 0).collect())
        };
        // The version closest to it, of the latest few. (The pixels of one
        // that is still shown have to be copied: rather draw a little more
        // onto those of the one before.)
        let copied = |e: &VectorEntry| match Arc::strong_count(&e.source) {
            1 => 0,
            _ => size(columns, rows) / COPY_SHARE,
        };
        let alike = |e: &VectorEntry| (e.width, e.height, e.part) == (width, height, part);
        let olds = self.entries.iter().enumerate().rev();
        let (drawn, n, areas) = olds
            .filter(|(_, e)| alike(e))
            .take(4)
            .filter_map(|(n, e)| {
                let areas = areas(e)?;
                let drawn = areas.iter().map(|a| size(a[2], a[3])).sum::<u64>();
                Some(((drawn, copied(e)), n, areas))
            })
            .min_by_key(|((drawn, copied), ..)| drawn + copied)?;
        let (drawn, _) = drawn;
        if drawn * 2 > size(columns, rows) {
            return None;
        }
        let fresh: Vec<Vec<u8>> = areas
            .iter()
            .map(|&[x, y, w, h]| source.render_part(width, height, [left + x, top + y, w, h]))
            .collect::<Option<_>>()?;
        // The older one is done with if nobody else shows it.
        let mut pixels = match Arc::strong_count(&self.entries[n].source) {
            1 => {
                let e = self.entries.swap_remove(n);
                self.bytes -= e.pixels.len();
                e.pixels
            }
            _ => Arc::clone(&self.entries[n].pixels),
        };
        let stride = columns as usize * 4;
        let to = Arc::make_mut(&mut pixels);
        for (&[x, y, w, _], from) in areas.iter().zip(&fresh) {
            let (x, w) = (x as usize * 4, w as usize * 4);
            let rows = to.chunks_exact_mut(stride).skip(y as usize);
            for (row, from) in rows.zip(from.chunks_exact(w)) {
                row[x..x + w].copy_from_slice(from);
            }
        }
        Some(pixels)
    }

    /// The pixels of `gradient` in the tile `place` (and scale) of a picture
    /// of `size`, from the cache or as `render` makes them.
    fn gradient(
        &mut self,
        gradient: &Arc<Gradient>,
        place: [f32; 5],
        size: (u32, u32),
        render: impl FnOnce() -> Option<Arc<[u8]>>,
    ) -> Option<Arc<[u8]>> {
        let same =
            |e: &GradientEntry| (e.place, e.size) == (place, size) && e.gradient == *gradient;
        if let Some(e) = self.gradients.iter_mut().find(|e| same(e)) {
            e.age = 0;
            return Some(Arc::clone(&e.pixels));
        }
        let pixels = render()?;
        let held: usize = self.gradients.iter().map(|e| e.pixels.len()).sum();
        if self.moving && held + pixels.len() <= GRADIENT_BYTES {
            self.gradients.push(GradientEntry {
                gradient: Arc::clone(gradient),
                place,
                size,
                pixels: Arc::clone(&pixels),
                age: 0,
            });
        }
        Some(pixels)
    }

    /// A frame starts, one of many in which something moves or a single one.
    fn start(&mut self, moving: bool) {
        self.moving = moving;
        for e in &mut self.gradients {
            e.age += 1;
        }
        self.gradients.retain(|e| moving && e.age <= 2);
        moved::start(&mut self.moved, moving);
        self.release_unused();
    }

    /// Forget the images nobody else has. (While something moves, the next
    /// version of one is made of it: a few frames later at most.)
    fn release_unused(&mut self) {
        let moving = self.moving;
        self.frame = self.tick;
        let bytes = &mut self.bytes;
        self.entries.retain_mut(|e| {
            e.age += 1;
            let keep = Arc::strong_count(&e.source) > 1 || moving && e.age <= RECENT;
            if !keep {
                *bytes -= e.pixels.len();
            }
            keep
        });
    }
}

/// Pixels to draw an image with: a raster image's own bitmap or the mip
/// level of a stored one, an animated image's current frame, or a render of a vector image at the drawn device
/// size.
struct ImagePixels {
    data: PixelData,
    width: u32,
    height: u32,
    /// Of a render of a part of a vector image: where it is, and the size
    /// of the whole.
    part: Option<([u32; 2], [u32; 2])>,
}

enum PixelData {
    Raster(ImageRef),
    Frame(Arc<Vec<u8>>),
    Rendered(Arc<[u8]>),
}

impl ImagePixels {
    /// `image` as drawn over `device_w × device_h` pixels; `None` if it has
    /// no usable pixels.
    fn new(
        image: &ImageRef,
        device_w: f32,
        device_h: f32,
        vectors: &mut VectorCache,
    ) -> Option<ImagePixels> {
        match &image.vector {
            Some(v) => {
                let limit = v.pixel_limit().unwrap_or(crate::codec::MAX_SVG_PIXELS);
                let (width, height) = fit_vector_size(device_w, device_h, limit)?;
                Some(ImagePixels {
                    data: PixelData::Rendered(vectors.get(
                        v,
                        width,
                        height,
                        [0, 0, width, height],
                    )?),
                    width,
                    height,
                    part: None,
                })
            }
            None => {
                let len = image.width as usize * image.height as usize * 4;
                if let Some(animation) = &image.animation {
                    let frame = animation.frame_pixels_at(Instant::now());
                    return (len > 0 && frame.len() >= len).then(|| ImagePixels {
                        data: PixelData::Frame(frame),
                        width: image.width,
                        height: image.height,
                        part: None,
                    });
                }
                if let Some(stored) = &image.stored {
                    let mip = stored.pixels(stored.level_for(device_w, device_h))?;
                    return Some(ImagePixels {
                        data: PixelData::Frame(mip.pixels),
                        width: mip.width,
                        height: mip.height,
                        part: None,
                    });
                }
                (len > 0 && image.pixels.len() >= len).then(|| ImagePixels {
                    data: PixelData::Raster(image.clone()),
                    width: image.width,
                    height: image.height,
                    part: None,
                })
            }
        }
    }

    /// The surroundings of `shown` of a vector image drawn once over `tile`
    /// (device pixels) that is much larger than what shows of it.
    fn visible_part(
        image: &ImageRef,
        tile: &FRect,
        shown: IRect,
        vectors: &mut VectorCache,
    ) -> Option<ImagePixels> {
        let source = image.vector.as_ref()?;
        if source.pixel_limit().is_some() || tile.width() * tile.height() <= WHOLE_VECTOR_PIXELS {
            return None;
        }
        let (width, height) = fit_vector_size(tile.width(), tile.height(), u64::MAX)?;
        let steps = |lo: i32, hi: i32, start: f32, scale: f32, len: u32| {
            let lo = ((lo as f32 - start) * scale - 1.0).clamp(0.0, len as f32) as u32;
            let hi = ((hi as f32 - start) * scale + 2.0).clamp(0.0, len as f32) as u32;
            let lo = lo / PART_STEP * PART_STEP;
            (lo, hi.next_multiple_of(PART_STEP).min(len) - lo)
        };
        let (sx, sy) = (width as f32 / tile.width(), height as f32 / tile.height());
        let (x, w) = steps(shown.x0, shown.x1, tile.x0, sx, width);
        let (y, h) = steps(shown.y0, shown.y1, tile.y0, sy, height);
        if w == 0 || h == 0 {
            return None;
        }
        Some(ImagePixels {
            data: PixelData::Rendered(vectors.get(source, width, height, [x, y, w, h])?),
            width: w,
            height: h,
            part: Some(([x, y], [width, height])),
        })
    }

    fn bytes(&self) -> &[u8] {
        match &self.data {
            PixelData::Raster(image) => &image.pixels,
            PixelData::Frame(pixels) => pixels,
            PixelData::Rendered(pixels) => pixels,
        }
    }
}

/// `v.resize(len, 0)` without the amortized over-allocation of `Vec` growth.
fn resize_exact(v: &mut Vec<u8>, len: usize) {
    if len > v.capacity() {
        v.clear();
        v.reserve_exact(len);
    }
    v.resize(len, 0);
}

/// Half-open device-pixel rectangle in pixmap coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IRect {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
}

impl IRect {
    fn is_empty(self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    fn intersect(self, o: IRect) -> IRect {
        IRect {
            x0: self.x0.max(o.x0),
            y0: self.y0.max(o.y0),
            x1: self.x1.min(o.x1),
            y1: self.y1.min(o.y1),
        }
    }

    fn union(self, o: IRect) -> IRect {
        if self.is_empty() {
            return o;
        }
        if o.is_empty() {
            return self;
        }
        IRect {
            x0: self.x0.min(o.x0),
            y0: self.y0.min(o.y0),
            x1: self.x1.max(o.x1),
            y1: self.y1.max(o.y1),
        }
    }

    fn pixels(self) -> usize {
        match self.is_empty() {
            true => 0,
            false => (self.x1 - self.x0) as usize * (self.y1 - self.y0) as usize,
        }
    }

    fn contains(self, o: IRect) -> bool {
        o.x0 >= self.x0 && o.y0 >= self.y0 && o.x1 <= self.x1 && o.y1 <= self.y1
    }

    /// `None` for an empty rectangle (tiny-skia would still fill a
    /// zero-width rectangle's column).
    fn to_rect(self) -> Option<tiny_skia::Rect> {
        if self.is_empty() {
            return None;
        }
        tiny_skia::Rect::from_ltrb(
            self.x0 as f32,
            self.y0 as f32,
            self.x1 as f32,
            self.y1 as f32,
        )
    }
}

/// A device-space rectangle with float edges.
#[derive(Clone, Copy, Debug)]
struct FRect {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

impl FRect {
    fn width(&self) -> f32 {
        self.x1 - self.x0
    }

    fn height(&self) -> f32 {
        self.y1 - self.y0
    }

    /// Pixel-snapped; a non-empty rect never snaps to zero size.
    fn snap(&self) -> IRect {
        let mut r = IRect {
            x0: clamp_i32(self.x0.round()),
            y0: clamp_i32(self.y0.round()),
            x1: clamp_i32(self.x1.round()),
            y1: clamp_i32(self.y1.round()),
        };
        if r.x1 == r.x0 && self.x1 > self.x0 {
            r.x1 = r.x0 + 1;
        }
        if r.y1 == r.y0 && self.y1 > self.y0 {
            r.y1 = r.y0 + 1;
        }
        r
    }

    /// Smallest enclosing pixel rect (for culling and mask decisions).
    fn bounds(&self) -> IRect {
        IRect {
            x0: clamp_i32(self.x0.floor()),
            y0: clamp_i32(self.y0.floor()),
            x1: clamp_i32(self.x1.ceil()),
            y1: clamp_i32(self.y1.ceil()),
        }
    }

    /// Largest pixel rect inside (the pixels fully covered).
    fn interior(&self) -> IRect {
        IRect {
            x0: clamp_i32(self.x0.ceil()),
            y0: clamp_i32(self.y0.ceil()),
            x1: clamp_i32(self.x1.floor()),
            y1: clamp_i32(self.y1.floor()),
        }
    }

    fn inset(&self, e: &EdgeSizes) -> FRect {
        FRect {
            x0: self.x0 + e.left,
            y0: self.y0 + e.top,
            x1: self.x1 - e.right,
            y1: self.y1 - e.bottom,
        }
    }
}

fn clamp_i32(v: f32) -> i32 {
    // `as` saturates; keep well inside i32 so later arithmetic cannot overflow.
    v.clamp(-1.0e8, 1.0e8) as i32
}

/// The pixels of a shadow's coverage along one axis: those of the drawn
/// area and what a blur mixes into it, or those of the whole shadow without the run of equal ones in its
/// middle (from `cut` on, all but one of them).
struct ShadowAxis {
    start: i32,
    len: usize,
    cut: i32,
    removed: i32,
}

impl ShadowAxis {
    /// `edges`: per outline, its ends and the largest corner radius; a blur
    /// reaches `reach` px to either side of them.
    fn new(
        area: (i32, i32),
        whole: (i32, i32),
        edges: impl Iterator<Item = (f32, f32, f32)>,
        reach: i32,
    ) -> ShadowAxis {
        let (mut lo, mut hi) = (whole.0, whole.1);
        for (start, end, radius) in edges {
            lo = lo.max(clamp_i32((start + radius).ceil()) + reach);
            hi = hi.min(clamp_i32((end - radius).floor()) - reach);
        }
        // (What the blur brings into the area from around it.)
        let (first, last) = (
            whole.0.max(area.0.saturating_sub(reach)),
            whole.1.min(area.1.saturating_add(reach)),
        );
        let kept = (whole.1 - whole.0) - (hi - lo - 1);
        if hi - lo > 1 && kept < last - first {
            return ShadowAxis {
                start: whole.0,
                len: kept as usize,
                cut: lo,
                removed: hi - lo - 1,
            };
        }
        ShadowAxis {
            start: first,
            len: (last - first) as usize,
            cut: last,
            removed: 0,
        }
    }

    /// Where the coverage of device pixel `at` is.
    fn at(&self, at: i32) -> usize {
        let past = (at - self.cut).clamp(0, self.removed);
        (at - self.start - past) as usize
    }
}

/// Device-px corner radii `(horizontal, vertical)`, `[tl, tr, br, bl]`.
type Radii = [(f32, f32); 4];

/// One entry of the clip stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Clip {
    /// Intersection of every clip rectangle in effect and the destination
    /// (for rounded clips: their enclosing pixel bounds): what may change.
    rect: IRect,
    /// The same clips intersected with the window instead of the
    /// destination. Masked draws cover these rows, so tiny-skia cuts paths
    /// at the same edges whatever sub-rectangle of the window is redrawn.
    geo: IRect,
    /// Shaped clips in effect: `Scratch::shapes[..shapes]`.
    shapes: u32,
    /// Identity of the innermost shaped clip in effect (0 = none); with
    /// `rect` it identifies the mask contents.
    id: u32,
}

/// A clip that is not a plain pixel rectangle.
enum ClipShape {
    Rounded(RoundedShape),
    Image(ImageMask),
}

impl ClipShape {
    /// Whether every pixel of `area` is fully inside the shape.
    fn covers(&self, area: IRect) -> bool {
        match self {
            ClipShape::Rounded(r) => r.covers(area),
            ClipShape::Image(_) => area.is_empty(),
        }
    }

    /// Multiply `data` (a mask with row stride `stride` whose row 0 is pixmap
    /// row `oy`) by this shape's coverage inside `area` (mask rows).
    fn apply(&self, data: &mut [u8], stride: usize, area: IRect, oy: i32) {
        match self {
            ClipShape::Rounded(r) => r.apply(data, stride, area, oy),
            ClipShape::Image(m) => m.apply(data, stride, area, oy),
        }
    }
}

/// A `mask-image` layer in device px: the image's alpha stretched over
/// `tile`, repeated along the flagged axes (zero outside otherwise).
struct ImageMask {
    pixels: ImagePixels,
    tile: FRect,
    repeat_x: bool,
    repeat_y: bool,
}

impl ImageMask {
    fn apply(&self, data: &mut [u8], stride: usize, area: IRect, oy: i32) {
        let (iw, ih) = (self.pixels.width as usize, self.pixels.height as usize);
        let sx = self.pixels.width as f32 / self.tile.width();
        let sy = self.pixels.height as f32 / self.tile.height();
        let bytes = self.pixels.bytes();
        let columns: Vec<Option<(usize, usize, f32)>> = (area.x0..area.x1)
            .map(|x| {
                let u = (x as f32 + 0.5 - self.tile.x0) * sx - 0.5;
                sample_axis(u, iw, self.repeat_x)
            })
            .collect();
        // Rendered for these pixels: one is one. (The first and the last of
        // a row of pixels as wide as the area.)
        let same = |c: Option<&Option<(usize, usize, f32)>>, at: usize| {
            c.is_some_and(|c| c.is_some_and(|(c0, _, f)| c0 == at && f == 0.0))
        };
        let first = columns.first().and_then(|c| c.map(|(c0, ..)| c0));
        let first = first.unwrap_or_default();
        let aligned = sx == 1.0
            && same(columns.first(), first)
            && same(columns.last(), first + columns.len().saturating_sub(1));
        for y in area.y0..area.y1 {
            let row = &mut data[y as usize * stride..][..area.x1 as usize];
            let v = ((y + oy) as f32 + 0.5 - self.tile.y0) * sy - 0.5;
            let Some((r0, r1, fy)) = sample_axis(v, ih, self.repeat_y) else {
                row[area.x0 as usize..].fill(0);
                continue;
            };
            let row = &mut row[area.x0 as usize..];
            let of = |r: usize| bytes[r * iw * 4..][..iw * 4].as_chunks::<4>().0;
            let (above, below) = (of(r0), of(r1));
            if aligned && fy == 0.0 {
                times_alpha(row, &above[first..]);
                continue;
            }
            for (m, column) in row.iter_mut().zip(&columns) {
                if *m == 0 {
                    continue;
                }
                let a = column.map_or(0.0, |(c0, c1, fx)| {
                    let alpha = |row: &[[u8; 4]], c: usize| f32::from(row[c][3]);
                    let top = alpha(above, c0) * (1.0 - fx) + alpha(above, c1) * fx;
                    let bottom = alpha(below, c0) * (1.0 - fx) + alpha(below, c1) * fx;
                    top * (1.0 - fy) + bottom * fy
                });
                *m = (f32::from(*m) * a / 255.0 + 0.5) as u8;
            }
        }
    }
}

/// As tiny-skia's pipeline of small numbers has it.
fn premultiplied(color: Color) -> [u16; 4] {
    let c = tiny_skia::Color::from_rgba8(color.r, color.g, color.b, color.a).premultiply();
    [c.red(), c.green(), c.blue(), c.alpha()].map(|v| (v * 255.0 + 0.5) as u16)
}

wide! {
    /// The premultiplied `color` over each pixel of `row`, as far as `cover`
    /// says. (tiny-skia's sums.)
    fn paint_through = paint_through_plain(row: &mut [u8], cover: &[u8], color: [u16; 4]) {
        let (many, few) = row.as_chunks_mut::<4>().0.as_chunks_mut::<8>();
        let (covers, few_covers) = cover.as_chunks::<8>();
        for (row, cover) in many.iter_mut().zip(covers) {
            if *cover != [0; 8] {
                paint_some(row, cover, color);
            }
        }
        for (pixel, cover) in few.iter_mut().zip(few_covers) {
            let (pixel, cover) = (std::array::from_mut(pixel), std::array::from_ref(cover));
            paint_some(pixel, cover, color);
        }
    }
}

#[inline(always)]
fn paint_some<const N: usize>(row: &mut [[u8; 4]; N], cover: &[u8; N], color: [u16; 4]) {
    let (mut own, mut rest) = ([[0u16; 4]; N], [[0u16; 4]; N]);
    for i in 0..N {
        let c = u16::from(cover[i]);
        own[i] = [c * color[0], c * color[1], c * color[2], c * color[3]];
    }
    for own in own.as_flattened_mut() {
        *own = (*own + 255) >> 8;
    }
    for i in 0..N {
        rest[i] = [255 - own[i][3]; 4];
    }
    let parts = own.as_flattened().iter().zip(rest.as_flattened());
    for (d, (own, rest)) in row.as_flattened_mut().iter_mut().zip(parts) {
        *d = (own + ((u16::from(*d) * rest + 255) >> 8)) as u8;
    }
}

wide! {
    /// Each coverage times the alpha of its pixel.
    fn times_alpha = times_alpha_plain(row: &mut [u8], pixels: &[[u8; 4]]) {
        for (m, p) in row.iter_mut().zip(pixels) {
            let v = u16::from(*m) * u16::from(p[3]) + 128;
            *m = ((v + (v >> 8)) >> 8) as u8;
        }
    }
}

/// Bilinear sample position `s` (image px, pixel centers at integers) along
/// an axis of `n` pixels: the two source indices and the weight of the
/// second. `None` outside a non-repeated image.
fn sample_axis(s: f32, n: usize, repeat: bool) -> Option<(usize, usize, f32)> {
    if !s.is_finite() || n == 0 {
        return None;
    }
    let n = n as i64;
    if !repeat && (s < -0.5 || s >= n as f32 - 0.5) {
        return None;
    }
    let base = s.floor();
    let f = s - base;
    let i = base as i64;
    let (i0, i1) = if repeat {
        (i.rem_euclid(n), (i + 1).rem_euclid(n))
    } else {
        (i.clamp(0, n - 1), (i + 1).clamp(0, n - 1))
    };
    Some((i0 as usize, i1 as usize, f))
}

/// A rounded clip shape in device px.
#[derive(Clone, Copy, Debug)]
struct RoundedShape {
    r: FRect,
    radii: Radii,
    /// Two pixel rects (horizontal and vertical band) fully inside the shape;
    /// anything inside one of them is not affected by the curves.
    core: [IRect; 2],
}

impl RoundedShape {
    fn new(r: FRect, radii: Radii) -> RoundedShape {
        let [tl, tr, br, bl] = radii;
        let horizontal = FRect {
            y0: r.y0 + tl.1.max(tr.1),
            y1: r.y1 - bl.1.max(br.1),
            ..r
        };
        let vertical = FRect {
            x0: r.x0 + tl.0.max(bl.0),
            x1: r.x1 - tr.0.max(br.0),
            ..r
        };
        RoundedShape {
            r,
            radii,
            core: [horizontal.interior(), vertical.interior()],
        }
    }

    /// Whether every pixel of `area` is fully inside the shape.
    fn covers(&self, area: IRect) -> bool {
        area.is_empty() || self.core.iter().any(|c| c.contains(area))
    }

    /// Anti-aliased coverage (0..=1) of pixel (`x`, `y`).
    fn coverage(&self, x: i32, y: i32) -> f32 {
        let r = &self.r;
        let (px, py) = (x as f32, y as f32);
        let cov_x = (r.x1.min(px + 1.0) - r.x0.max(px)).clamp(0.0, 1.0);
        let cov_y = (r.y1.min(py + 1.0) - r.y0.max(py)).clamp(0.0, 1.0);
        let cov = cov_x * cov_y;
        if cov <= 0.0 {
            return 0.0;
        }
        let (cx, cy) = (px + 0.5, py + 0.5);
        let [tl, tr, br, bl] = self.radii;
        let corner = if cx < r.x0 + tl.0 && cy < r.y0 + tl.1 {
            Some((r.x0 + tl.0, r.y0 + tl.1, tl))
        } else if cx > r.x1 - tr.0 && cy < r.y0 + tr.1 {
            Some((r.x1 - tr.0, r.y0 + tr.1, tr))
        } else if cx > r.x1 - br.0 && cy > r.y1 - br.1 {
            Some((r.x1 - br.0, r.y1 - br.1, br))
        } else if cx < r.x0 + bl.0 && cy > r.y1 - bl.1 {
            Some((r.x0 + bl.0, r.y1 - bl.1, bl))
        } else {
            None
        };
        match corner {
            Some((ex, ey, (rx, ry))) => cov * ellipse_coverage(cx - ex, cy - ey, rx, ry),
            None => cov,
        }
    }

    /// Columns `[x0, x1)` of row `y` whose coverage is exactly 1.
    fn full_span(&self, y: i32) -> (i32, i32) {
        let r = &self.r;
        let (top, bottom) = (y as f32, y as f32 + 1.0);
        if top < r.y0 || bottom > r.y1 {
            return (0, 0);
        }
        let [tl, tr, br, bl] = self.radii;
        let mut left = r.x0;
        let mut right = r.x1;
        if top < r.y0 + tl.1 {
            left = left.max(r.x0 + tl.0);
        }
        if bottom > r.y1 - bl.1 {
            left = left.max(r.x0 + bl.0);
        }
        if top < r.y0 + tr.1 {
            right = right.min(r.x1 - tr.0);
        }
        if bottom > r.y1 - br.1 {
            right = right.min(r.x1 - br.0);
        }
        (clamp_i32(left.ceil()), clamp_i32(right.floor()))
    }

    /// Multiply `data` (a mask with row stride `stride` whose row 0 is pixmap
    /// row `oy`) by this shape's coverage inside `area` (mask rows).
    fn apply(&self, data: &mut [u8], stride: usize, area: IRect, oy: i32) {
        for y in area.y0..area.y1 {
            let (full0, full1) = self.full_span(y + oy);
            let full0 = full0.clamp(area.x0, area.x1);
            let full1 = full1.clamp(full0, area.x1);
            let row = y as usize * stride;
            let data = &mut data[row..row + area.x1 as usize];
            let mut each = |xs: Range<i32>| {
                for x in xs {
                    let m = &mut data[x as usize];
                    if *m != 0 {
                        *m = (f32::from(*m) * self.coverage(x, y + oy) + 0.5) as u8;
                    }
                }
            };
            let Some((left, right)) = self.one_curve_a_side(y + oy) else {
                each(area.x0..full0);
                each(full1..area.x1);
                continue;
            };
            // Out from the middle it covers less and less.
            let (left, right) = (left.clamp(area.x0, full0), right.clamp(full1, area.x1));
            let inner = first(area.x0..left, |x| self.coverage(x, y + oy) >= 1.0);
            let outer = first(area.x0..inner, |x| self.coverage(x, y + oy) > 0.0);
            each(outer..inner);
            each(left..full0);
            each(full1..right);
            let some = first(right..area.x1, |x| self.coverage(x, y + oy) < 1.0);
            let none = first(some..area.x1, |x| self.coverage(x, y + oy) <= 0.0);
            each(some..none);
            data[area.x0 as usize..outer as usize].fill(0);
            data[none as usize..].fill(0);
        }
    }

    /// The columns before the first and from the second on have, on row `y`,
    /// at most one curve each. `None`: too small a shape to tell, or a row
    /// on its edge.
    fn one_curve_a_side(&self, y: i32) -> Option<(i32, i32)> {
        let r = &self.r;
        let middle = y as f32 + 0.5;
        if middle < r.y0 || middle > r.y1 {
            return None;
        }
        let [tl, tr, br, bl] = self.radii;
        let side = |top: (f32, f32), bottom: (f32, f32)| {
            let (rx, ry) = match middle {
                m if m < r.y0 + top.1 => top,
                m if m > r.y1 - bottom.1 => bottom,
                _ => return Some(0.0),
            };
            (rx >= 4.0 && ry >= 4.0).then_some(rx)
        };
        let (left, right) = (r.x0 + side(tl, bl)?, r.x1 - side(tr, br)?);
        // (Pixels whose middle is beyond the other curve's are left out.)
        (left <= right).then(|| {
            (
                clamp_i32((left - 0.5).floor()),
                clamp_i32((right + 0.5).ceil()),
            )
        })
    }
}

/// The first of `xs` from which on `is` holds, or their end.
fn first(xs: Range<i32>, is: impl Fn(i32) -> bool) -> i32 {
    let (mut from, mut to) = (xs.start, xs.end.max(xs.start));
    while from < to {
        let middle = from + (to - from) / 2;
        match is(middle) {
            true => to = middle,
            false => from = middle + 1,
        }
    }
    from
}

/// Coverage of a pixel whose center is at (`dx`, `dy`) from the center of an
/// ellipse with radii `rx`, `ry`: the signed distance to the curve is
/// approximated by `f / |∇f|` with `f = (dx/rx)² + (dy/ry)² − 1`.
fn ellipse_coverage(dx: f32, dy: f32, rx: f32, ry: f32) -> f32 {
    let (nx, ny) = (dx / rx, dy / ry);
    let f = nx * nx + ny * ny - 1.0;
    let (gx, gy) = (nx / rx, ny / ry);
    let gradient = 2.0 * (gx * gx + gy * gy).sqrt();
    if gradient <= f32::EPSILON {
        return if f < 0.0 { 1.0 } else { 0.0 };
    }
    (0.5 - f / gradient).clamp(0.0, 1.0)
}

pub(crate) fn rasterize(
    scratch: &mut Scratch,
    list: &DisplayList,
    text: &dyn TextSystem,
    target: &mut FrameBufferMut<'_>,
    params: &RasterParams,
) {
    scratch.vectors.start(false);
    draw(scratch, list, text, target, params, params, None);
}

/// The pixels of `target` that `params` draws to, and the whole window.
fn destination(target: &FrameBufferMut<'_>, params: &RasterParams) -> Option<(IRect, IRect)> {
    let tw = target.width as usize;
    if tw == 0 {
        return None;
    }
    let th = (target.height as usize).min(target.pixels.len() / tw);
    let dx0 = (params.dest.x.round().max(0.0) as usize).min(tw);
    let dy0 = (params.dest.y.round().max(0.0) as usize).min(th);
    let dx1 = (params.dest.max_x().round().max(0.0) as usize).clamp(dx0, tw);
    let dy1 = (params.dest.max_y().round().max(0.0) as usize).clamp(dy0, th);
    if dx1 == dx0 || dy1 == dy0 || !params.scale.is_finite() || params.scale <= 0.0 {
        return None;
    }
    let rect = |x0: usize, y0: usize, x1: usize, y1: usize| IRect {
        x0: x0 as i32,
        y0: y0 as i32,
        x1: x1 as i32,
        y1: y1 as i32,
    };
    Some((rect(dx0, dy0, dx1, dy1), rect(0, 0, tw, th)))
}

/// Draw `params.dest` of the page laid out in the window as `page` says, with
/// the pictures `kept` of it.
fn draw(
    scratch: &mut Scratch,
    list: &DisplayList,
    text: &dyn TextSystem,
    target: &mut FrameBufferMut<'_>,
    params: &RasterParams,
    page: &RasterParams,
    kept: Option<&kept::Kept>,
) {
    let Some((full, window)) = destination(target, params) else {
        return;
    };
    for part in parts(&list.items, page, full).into_iter().flatten() {
        draw_part(scratch, list, text, target, page, kept, (part, window));
    }
}

/// `full` cut into the pixels that a video alone covers and what is around
/// them (a rounded corner, the edge of a control bar): these take much less
/// work without the rest.
fn parts(items: &[DisplayItem], page: &RasterParams, full: IRect) -> [Option<IRect>; 5] {
    let (scrolled, fixed) = origins(page);
    let space = Space {
        scale: page.scale,
        scrolled,
        fixed,
        depth: 0,
    };
    let video = video_part(items, space, full, full.pixels() / 2);
    let Some(video) = video.filter(|video| *video != full) else {
        return [Some(full), None, None, None, None];
    };
    let (y0, y1) = (video.y0, video.y1);
    let left = IRect {
        x0: full.x0,
        x1: video.x0,
        ..video
    };
    let right = IRect {
        x0: video.x1,
        x1: full.x1,
        ..video
    };
    let (above, below) = (IRect { y1: y0, ..full }, IRect { y0: y1, ..full });
    [video, above, below, left, right].map(|part| (!part.is_empty()).then_some(part))
}

/// The device origins of scrolled and of viewport-fixed content.
fn origins(page: &RasterParams) -> ((f32, f32), (f32, f32)) {
    let of = |p: Point| {
        (
            device_origin(page.dest.x, p.x, page.scale),
            device_origin(page.dest.y, p.y, page.scale),
        )
    };
    (of(page.scroll), of(page.fixed_offset))
}

/// Draw the pixels `full` of the `window`.
fn draw_part(
    scratch: &mut Scratch,
    list: &DisplayList,
    text: &dyn TextSystem,
    target: &mut FrameBufferMut<'_>,
    page: &RasterParams,
    kept: Option<&kept::Kept>,
    (full, window): (IRect, IRect),
) {
    let tw = window.x1 as usize;
    let (dx0, dx1) = (full.x0 as usize, full.x1 as usize);
    let (dy0, dy1) = (full.y0 as usize, full.y1 as usize);

    // The whole window as RGBA bytes; only the destination pixels are
    // touched. Every drawn pixel is opaque (opaque background, source-over),
    // so premultiplied RGB equals straight RGB.
    let band: &mut [u8] = bytemuck::cast_slice_mut(&mut target.pixels[..window.y1 as usize * tw]);
    let Some(pixmap) = PixmapMut::from_bytes(band, tw as u32, window.y1 as u32) else {
        return;
    };
    let (base, fixed) = origins(page);
    let mut ctx = scratch.context(pixmap, full, window, page.scale, base, fixed, text);
    if let Some((surface, picture)) = ctx.only_video(list) {
        let bytes = ctx.pixmap.data_mut();
        let order = PixelOrder::Window;
        if draw_picture(&surface, &picture, full, order, bytes, tw, (0, 0)) {
            return;
        }
    }
    let glass = kept.and_then(|k| k.covering(full));
    let cover = ctx.cover(&list.items).max(glass);
    ctx.bare = cover.is_some();
    if cover.is_none() {
        let bg = opaque_over_white(list.background);
        let bg = [bg.r, bg.g, bg.b, 255];
        for row in ctx.pixmap.data_mut()[dy0 * tw * 4..dy1 * tw * 4].chunks_exact_mut(tw * 4) {
            row[dx0 * 4..dx1 * 4].as_chunks_mut::<4>().0.fill(bg);
        }
    }
    let hidden = cover.unwrap_or(0);
    match kept {
        None => ctx.draw_from(&list.items, hidden),
        Some(kept) => ctx.draw_steps(&list.items, list.items.len(), kept, hidden),
    }
    let mask = ctx.finish();
    scratch.keep_mask(mask);

    // RGBA bytes → `0x00RRGGBB`, over the destination pixels only.
    for row in target.pixels[dy0 * tw..dy1 * tw].chunks_exact_mut(tw) {
        to_window(&mut row[dx0..dx1]);
    }
}

wide! {
    fn to_window = to_window_plain(row: &mut [u32]) {
        for px in row {
            *px = u32::from_be_bytes(px.to_ne_bytes()) >> 8;
        }
    }
}

impl Scratch {
    /// A drawing of `full`, a part of the pixmap `window`, with the origins
    /// of scrolled and of viewport-fixed content there.
    #[allow(clippy::too_many_arguments)]
    fn context<'a>(
        &'a mut self,
        pixmap: PixmapMut<'a>,
        full: IRect,
        window: IRect,
        scale: f32,
        base: (f32, f32),
        fixed: (f32, f32),
        text: &'a dyn TextSystem,
    ) -> Ctx<'a> {
        self.clips.clear();
        self.clips.push(Clip {
            rect: full,
            geo: window,
            shapes: 0,
            id: 0,
        });
        self.shapes.clear();
        Ctx {
            pixmap,
            layers: Vec::new(),
            mask_buf: &mut self.mask,
            mask: None,
            mask_key: None,
            mask_y0: 0,
            clips: &mut self.clips,
            shapes: &mut self.shapes,
            vectors: &mut self.vectors,
            next_id: 1,
            full,
            window,
            scale,
            ox: base.0,
            oy: base.1,
            base,
            fixed_origin: fixed,
            fixed_depth: 0,
            bare: false,
            glass: (&[], &[]),
            text,
        }
    }

    /// `mask`: what [`Ctx::finish`] gave.
    fn keep_mask(&mut self, mask: Option<Mask>) {
        if let Some(m) = mask {
            self.mask = m.take();
        }
        if self.mask.capacity() > MASK_KEEP_BYTES {
            self.mask = Vec::new();
        }
    }

    /// Nothing is drawn for a while.
    pub(crate) fn rest(&mut self) {
        self.kept.clear();
        self.vectors.gradients = Vec::new();
        self.vectors.moved = Vec::new();
        self.vectors.moving = false;
        self.vectors.release_unused();
    }
}

/// The premultiplied pixels of `list` on a transparent canvas of `w`×`h`
/// device pixels: `origin` and `fixed` are where the points 0 of scrolled and
/// of viewport-fixed content lie.
pub(crate) fn picture(
    list: &DisplayList,
    text: &dyn TextSystem,
    (w, h): (u32, u32),
    origin: (f32, f32),
    fixed: (f32, f32),
    scale: f32,
) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; w as usize * h as usize * 4];
    let bg = list.background;
    if bg.a != 0 {
        let a = u32::from(bg.a);
        let px = [bg.r, bg.g, bg.b, 255].map(|v| div255(u32::from(v) * a) as u8);
        buf.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&px));
    }
    let pixmap = PixmapMut::from_bytes(&mut buf, w, h)?;
    let full = IRect {
        x0: 0,
        y0: 0,
        x1: w as i32,
        y1: h as i32,
    };
    let mut scratch = Scratch::default();
    let mut ctx = scratch.context(pixmap, full, full, scale, origin, fixed, text);
    ctx.draw_items(&list.items);
    drop(ctx);
    Some(buf)
}

/// The device position of content point 0 along one axis, `dest − scroll ×
/// scale`, on a 1/256-px grid: a damage redraw (`dest` and `scroll` moved
/// together by the shell) gets bit-identical coordinates, and with them the
/// same pixels as a full redraw.
fn device_origin(dest: f32, scroll: f32, scale: f32) -> f32 {
    let v = f64::from(dest) - f64::from(scroll) * f64::from(scale);
    ((v * 256.0).round() / 256.0) as f32
}

/// Composite a possibly translucent canvas color over white.
fn opaque_over_white(c: Color) -> Color {
    let a = u32::from(c.a);
    let mix = |v: u8| ((u32::from(v) * a + 255 * (255 - a) + 127) / 255) as u8;
    Color::rgb(mix(c.r), mix(c.g), mix(c.b))
}

/// An open `filter` layer (see [`Ctx::push_filter`]).
struct FilterLayer {
    /// `clips.len()` right after its push: the `PopClip` that ends it.
    depth: usize,
    region: IRect,
    /// The backdrop under `region`, rows of RGBA.
    saved: Vec<u8>,
    ops: Arc<[FilterOp]>,
    /// The page's px at the region's corner.
    at: (f32, f32),
}

struct Ctx<'a> {
    pixmap: PixmapMut<'a>,
    /// Open `filter` layers, innermost last.
    layers: Vec<FilterLayer>,
    /// Backing store of `mask` between calls.
    mask_buf: &'a mut Vec<u8>,
    /// Clip mask covering full-width rows `mask_y0..` (the rows of the
    /// clip's `geo` it encodes), created from `mask_buf` on first use.
    mask: Option<Mask>,
    /// `(Clip::rect, Clip::id)` the mask currently encodes.
    mask_key: Option<(IRect, u32)>,
    /// First pixmap row covered by `mask`.
    mask_y0: usize,
    clips: &'a mut Vec<Clip>,
    shapes: &'a mut Vec<ClipShape>,
    vectors: &'a mut VectorCache,
    next_id: u32,
    /// The destination: the only pixels that may change.
    full: IRect,
    /// The whole pixmap (= the window buffer).
    window: IRect,
    scale: f32,
    /// Content (document) origin of the current drawing space: the scrolled
    /// one, or the viewport one inside `PushFixed`.
    ox: f32,
    oy: f32,
    /// The scrolled origins, restored when the last fixed subtree ends.
    base: (f32, f32),
    /// The viewport origins (scroll ignored), used inside fixed content.
    fixed_origin: (f32, f32),
    /// Nesting depth of `PushFixed`; the origin changes only at 0 ↔ 1.
    fixed_depth: u32,
    /// The background was left out: an item covers it.
    bare: bool,
    /// What the backdrop filters of a list make of the page, if known.
    glass: (&'a [DisplayItem], &'a [glass::Glass]),
    text: &'a dyn TextSystem,
}

/// The index of the `PopClip` closing the scope `items[start]` opens (the
/// end of the list when none does).
fn scope_end(items: &[DisplayItem], start: usize) -> usize {
    let mut depth = 0usize;
    for (i, item) in items.iter().enumerate().skip(start) {
        match item {
            item if item.opens() => depth += 1,
            DisplayItem::PopClip => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
    }
    items.len()
}

/// `src` scaled by `sx`, `sy` with its corner at `x0`, `y0`.
fn image_paint(
    src: PixmapRef<'_>,
    spread: SpreadMode,
    quality: FilterQuality,
    opacity: f32,
    [sx, sy, x0, y0]: [f32; 4],
) -> Paint<'_> {
    let transform = Transform::from_row(sx, 0.0, 0.0, sy, x0, y0);
    Paint {
        shader: Pattern::new(src, spread, quality, opacity, transform),
        anti_alias: false,
        ..Paint::default()
    }
}

/// Have `surface` draw `area` of its picture, which as a whole lies at
/// `picture`, into `bytes`, whose first pixel is `origin`.
fn draw_picture(
    surface: &VideoSurfaceRef,
    picture: &FRect,
    area: IRect,
    order: PixelOrder,
    bytes: &mut [u8],
    stride: usize,
    origin: (usize, usize),
) -> bool {
    surface.shown_at(
        picture.width().ceil() as u32,
        picture.height().ceil() as u32,
    );
    surface.draw(&mut PictureTarget {
        bytes,
        stride,
        origin,
        x: area.x0 as usize..area.x1 as usize,
        y: area.y0 as usize..area.y1 as usize,
        order,
        place: Rect::new(picture.x0, picture.y0, picture.width(), picture.height()),
    })
}

fn solid_paint(color: Color, anti_alias: bool) -> Paint<'static> {
    let mut paint = Paint {
        anti_alias,
        ..Paint::default()
    };
    paint.set_color_rgba8(color.r, color.g, color.b, color.a);
    paint
}

/// Where the px of a list lie in the pixmap.
#[derive(Clone, Copy)]
struct Space {
    scale: f32,
    /// The device positions of the points 0 of scrolled and of
    /// viewport-fixed content.
    scrolled: (f32, f32),
    fixed: (f32, f32),
    /// How many `PushFixed` are open.
    depth: u32,
}

impl Space {
    fn at(&self, r: &Rect) -> FRect {
        let (ox, oy) = match self.depth {
            0 => self.scrolled,
            _ => self.fixed,
        };
        FRect {
            x0: r.x * self.scale + ox,
            y0: r.y * self.scale + oy,
            x1: r.max_x() * self.scale + ox,
            y1: r.max_y() * self.scale + oy,
        }
    }

    /// Follow `PushFixed` and `PopFixed`.
    fn step(&mut self, item: &DisplayItem) {
        match item {
            DisplayItem::PushFixed => self.depth += 1,
            DisplayItem::PopFixed => self.depth = self.depth.saturating_sub(1),
            _ => {}
        }
    }

    /// Of what an embedded frame in `rect` shows, scrolled by `scroll`.
    fn inside(&self, rect: &Rect, scroll: Point) -> Space {
        let r = self.at(rect);
        Space {
            scale: self.scale,
            scrolled: (r.x0 - scroll.x * self.scale, r.y0 - scroll.y * self.scale),
            fixed: (r.x0, r.y0),
            depth: 0,
        }
    }

    /// Where the whole picture of a video lies, and the part of it that its
    /// box in `rect` shows.
    fn picture(
        &self,
        rect: &Rect,
        size: (u32, u32),
        fit: ObjectFit,
        position: (LengthPercentage, LengthPercentage),
    ) -> (FRect, FRect) {
        let size = (size.0 as f32, size.1 as f32);
        let picture = self.at(&object_fit_rect(*rect, size, fit, position));
        let rect = self.at(rect);
        let shown = FRect {
            x0: rect.x0.max(picture.x0),
            y0: rect.y0.max(picture.y0),
            x1: rect.x1.min(picture.x1),
            y1: rect.y1.min(picture.y1),
        };
        (picture, shown)
    }
}

/// See [`Ctx::cover`]; also the space the item found is in.
fn cover_in(items: &[DisplayItem], mut space: Space, area: IRect) -> Option<(usize, Space)> {
    let mut cover = None;
    // Scopes open around the item, and those of them that change what the
    // item draws.
    let (mut open, mut cut) = (0usize, None::<usize>);
    for (i, item) in items.iter().enumerate() {
        let fills = |rect: &Rect, radii: &CornerRadii| {
            let r = space.at(rect);
            if r.width() <= 0.0 || r.height() <= 0.0 {
                return false;
            }
            let radii = scaled_radii(radii, space.scale, &r);
            if radii.iter().all(|&(x, _)| x <= 0.0) {
                r.snap().contains(area)
            } else {
                RoundedShape::new(r, radii).covers(area)
            }
        };
        let opaque = match item {
            DisplayItem::PushFixed | DisplayItem::PopFixed => {
                space.step(item);
                false
            }
            DisplayItem::PopClip => {
                open = open.saturating_sub(1);
                cut = cut.filter(|&c| c < open);
                false
            }
            item if item.opens() => {
                let whole = matches!(item, DisplayItem::PushClip { rect, radii } if cut.is_none() && fills(rect, radii));
                if !whole {
                    cut = cut.or(Some(open));
                }
                open += 1;
                false
            }
            _ if cut.is_some() => false,
            DisplayItem::Rect { rect, color, radii } => color.a == 255 && fills(rect, radii),
            DisplayItem::Frame { rect, content } => {
                fills(rect, &CornerRadii::ZERO)
                    && content
                        .snapshot()
                        .0
                        .is_some_and(|list| list.background.a == 255 && list.gap.is_none())
            }
            DisplayItem::Video {
                rect,
                surface,
                poster,
                fit,
                position,
                opacity,
                ..
            } => {
                *opacity >= 1.0
                    && fills(rect, &CornerRadii::ZERO)
                    && !surface.is_away()
                    && !(poster.is_some() && surface.untouched())
                    && surface.has_frame()
                    && surface.video_size().is_some_and(|size| {
                        let (_, shown) = space.picture(rect, size, *fit, *position);
                        shown.width() > 0.0 && shown.height() > 0.0 && shown.snap().contains(area)
                    })
            }
            _ => false,
        };
        if opaque {
            cover = Some((i, space));
        }
    }
    cover
}

/// The last video of `items` that makes at least `least` pixels of `area`
/// alone: which ones.
fn video_part(items: &[DisplayItem], mut space: Space, area: IRect, least: usize) -> Option<IRect> {
    let mut found = None;
    // Where the open scopes leave whole pixels as they are.
    let mut whole = vec![area];
    for item in items {
        let within = *whole.last().unwrap_or(&area);
        let shown = match item {
            DisplayItem::PushFixed | DisplayItem::PopFixed => {
                space.step(item);
                continue;
            }
            DisplayItem::PopClip => {
                whole.pop();
                continue;
            }
            item if item.opens() => {
                whole.push(match item {
                    DisplayItem::PushClip { rect, radii } => {
                        let r = space.at(rect);
                        let radii = scaled_radii(radii, space.scale, &r);
                        let cut = radii.iter().fold(0f32, |most, r| most.max(r.1));
                        let inner = match cut > 0.0 {
                            true => r.interior(),
                            false => r.snap(),
                        };
                        let cut = clamp_i32(cut.ceil());
                        within.intersect(IRect {
                            y0: inner.y0.saturating_add(cut),
                            y1: inner.y1.saturating_sub(cut),
                            ..inner
                        })
                    }
                    _ => IRect {
                        y1: area.y0,
                        ..area
                    },
                });
                continue;
            }
            _ if within.pixels() < least => continue,
            DisplayItem::Video {
                rect,
                surface,
                fit,
                position,
                ..
            } => match surface.video_size().filter(|_| surface.has_frame()) {
                Some(size) => space.picture(rect, size, *fit, *position).1.snap(),
                None => continue,
            },
            DisplayItem::Frame { rect, content } => {
                let (Some(list), scroll, _) = content.snapshot() else {
                    continue;
                };
                let seen = space.at(rect).snap().intersect(within);
                let inside = space.inside(rect, scroll);
                match video_part(&list.items, inside, seen, least) {
                    Some(part) => part,
                    None => continue,
                }
            }
            _ => continue,
        };
        let part = shown.intersect(within);
        if part.pixels() >= least {
            found = Some(part);
        }
    }
    found
}

/// See [`Ctx::only_video`].
fn only_video(
    items: &[DisplayItem],
    space: Space,
    area: IRect,
) -> Option<(VideoSurfaceRef, FRect)> {
    let (cover, space) = cover_in(items, space, area)?;
    let above = || !paints(&items[cover + 1..], space, area);
    match &items[cover] {
        DisplayItem::Video {
            rect,
            surface,
            fit,
            position,
            controls: ControlsBar::None,
            ..
        } if above() => {
            let size = surface.video_size()?;
            let (picture, _) = space.picture(rect, size, *fit, *position);
            Some((surface.clone(), picture))
        }
        DisplayItem::Frame { rect, content } if above() => {
            let (list, scroll, _) = content.snapshot();
            only_video(&list?.items, space.inside(rect, scroll), area)
        }
        _ => None,
    }
}

/// Whether any of `items` may paint in `area`.
fn paints(items: &[DisplayItem], mut space: Space, area: IRect) -> bool {
    let near = |space: &Space, r: &Rect| {
        // (Antialiased edges reach a little further.)
        let r = space.at(r).bounds();
        let r = IRect {
            x0: r.x0.saturating_sub(2),
            y0: r.y0.saturating_sub(2),
            x1: r.x1.saturating_add(2),
            y1: r.y1.saturating_add(2),
        };
        !r.intersect(area).is_empty()
    };
    let mut i = 0;
    while let Some(item) = items.get(i) {
        i += 1;
        space.step(item);
        if item.opens() {
            if !near(&space, &item.scope_area()) {
                i = scope_end(items, i - 1);
            } else if matches!(item, DisplayItem::PushFilter { .. }) {
                // (May paint elsewhere than its items say.)
                return true;
            }
            continue;
        }
        let seen = !matches!(item, DisplayItem::Rect { color, .. } if color.is_transparent());
        if seen && item.bounds().is_some_and(|r| near(&space, &r)) {
            return true;
        }
    }
    false
}

impl Ctx<'_> {
    /// Paint one embedded frame's content: fill its background, clip to the
    /// frame's content box, then draw the child list with its own origin and
    /// scroll. `position: fixed` content in the child is fixed relative to
    /// the frame viewport (its content box), not the window.
    fn frame(&mut self, clip: Clip, rect: &Rect, content: &lumen_common::display::FrameContentRef) {
        let (Some(list), scroll, _size) = content.snapshot() else {
            return;
        };
        let frame = self.map(rect);
        if frame.width() <= 0.0 || frame.height() <= 0.0 {
            return;
        }
        let bounds = frame.snap();
        let area = bounds.intersect(clip.rect);
        if area.is_empty() {
            return;
        }
        if let Some(gap) = &list.gap {
            if let Some(color) = gap.sheet.filling() {
                self.fill_irect(clip, area, color);
            }
            gap.sheet.saw(lumen_common::display::GapSeen {
                frame: gap.frame,
                x: area.x0.max(0) as u32,
                y: area.y0.max(0) as u32,
                width: (area.x1 - area.x0.max(0)).max(0) as u32,
                height: (area.y1 - area.y0.max(0)).max(0) as u32,
                left: rect.x * self.scale + self.ox,
                top: rect.y * self.scale + self.oy,
                fixed: self.fixed_depth > 0,
            });
            return;
        }
        let saved = (
            self.ox,
            self.oy,
            self.base,
            self.fixed_origin,
            self.fixed_depth,
        );
        let saved_clips = self.clips.len();
        // The frame's content-box top-left on the device, then the child
        // content coordinates relative to its own scroll offset.
        let fx = rect.x * self.scale + saved.0;
        let fy = rect.y * self.scale + saved.1;
        self.ox = fx - scroll.x * self.scale;
        self.oy = fy - scroll.y * self.scale;
        self.base = (self.ox, self.oy);
        self.fixed_origin = (fx, fy);
        self.fixed_depth = 0;
        {
            let parent = self.clip();
            self.clips.push(Clip {
                rect: parent.rect.intersect(bounds),
                geo: parent.geo.intersect(bounds),
                ..parent
            });
        }
        let cover = self.cover(&list.items);
        if cover.is_none() {
            self.fill_irect(clip, area, list.background);
        }
        self.draw_from(&list.items, cover.unwrap_or(0));
        self.clips.truncate(saved_clips);
        (
            self.ox,
            self.oy,
            self.base,
            self.fixed_origin,
            self.fixed_depth,
        ) = saved;
    }

    fn draw_items(&mut self, items: &[DisplayItem]) {
        self.draw_from(items, self.cover(items).unwrap_or(0));
    }

    /// The end of the drawing: the clip mask, to be used again.
    fn finish(self) -> Option<Mask> {
        // (Releases the mask images' references until the next call.)
        self.shapes.clear();
        self.mask
    }

    /// Draw `items`. Nothing drawn by those before `hidden` would show; only
    /// what is open there matters.
    fn draw_from(&mut self, items: &[DisplayItem], hidden: usize) {
        // Items up to here belong to a layer already drawn through its map.
        let mut done = 0;
        for (i, item) in items.iter().enumerate() {
            if i < done {
                continue;
            }
            if i < hidden {
                match item {
                    DisplayItem::PushClip { .. }
                    | DisplayItem::PopClip
                    | DisplayItem::PushFixed
                    | DisplayItem::PopFixed => {}
                    item if item.opens() => {
                        done = scope_end(items, i) + 1;
                        continue;
                    }
                    _ => continue,
                }
            }
            if self.moved_layer(&items[i..]) {
                done = scope_end(items, i) + 1;
                continue;
            }
            if let DisplayItem::PushFilter { ops, bounds } = item
                && let Some(map) = match ops.last() {
                    Some(&FilterOp::Map(map)) => Some(map),
                    _ => softness(ops, self.scale).map(|_| Projective::IDENTITY),
                }
            {
                let end = scope_end(items, i);
                self.mapped_layer(&items[i + 1..end], ops, bounds, map);
                done = end + 1;
                continue;
            }
            let clip = self.clip();
            match item {
                DisplayItem::PushClip { rect, radii } => self.push_clip(rect, radii),
                DisplayItem::PushMask { image, tiling } => self.push_mask(image, tiling),
                DisplayItem::PushGradientMask { gradient, tiling } => {
                    self.push_gradient_mask(gradient, tiling)
                }
                DisplayItem::PushMaskLayers { layers } => self.push_mask_layers(layers),
                DisplayItem::PushTextMask { runs } => self.push_text_mask(runs),
                DisplayItem::PushFilter { ops, bounds } => self.push_filter(ops, bounds),
                DisplayItem::PushClipPolygon { points } => self.push_clip_polygon(points),
                DisplayItem::BackdropFilter { rect, radii, ops } => {
                    let (list, glass) = self.glass;
                    let region = clip.rect.intersect(self.map(rect).bounds());
                    let known = glass.iter().find(|g| g.is(item, list, region));
                    self.backdrop_filter(clip, rect, radii, ops, known)
                }
                DisplayItem::TextShadow {
                    run,
                    color,
                    offset,
                    blur,
                } => self.text_shadow(clip, run, *color, *offset, *blur),
                DisplayItem::TextStroke { run, color, width } => {
                    self.text_stroke(clip, run, *color, *width)
                }
                DisplayItem::PopClip => self.pop_clip(),
                DisplayItem::PushFixed => self.push_fixed(),
                DisplayItem::PopFixed => self.pop_fixed(),
                _ if clip.rect.is_empty() => {}
                DisplayItem::Rect { rect, color, radii } => self.rect(clip, rect, *color, radii),
                DisplayItem::Border {
                    rect,
                    widths,
                    colors,
                    styles,
                    radii,
                } => self.border(clip, rect, widths, colors, styles, radii),
                DisplayItem::Glyphs {
                    color,
                    font_size,
                    glyphs,
                } => self.glyphs(clip, *color, *font_size, glyphs),
                DisplayItem::Decoration(run) => self.decoration(clip, run),
                DisplayItem::Image {
                    rect,
                    image,
                    fit,
                    position,
                    opacity,
                } => self.image(clip, rect, image, *fit, *position, *opacity),
                DisplayItem::TiledImage {
                    image,
                    tiling,
                    opacity,
                } => self.tiled_image(clip, image, tiling, *opacity),
                DisplayItem::Icon { rect, icon, color } => self.icon(clip, rect, *icon, *color),
                DisplayItem::BoxShadow {
                    rect,
                    radii,
                    color,
                    offset,
                    blur,
                    spread,
                    inset,
                } => self.box_shadow(clip, rect, radii, *color, *offset, *blur, *spread, *inset),
                DisplayItem::Gradient {
                    tiling,
                    layer,
                    opacity,
                } => self.gradient(clip, tiling, layer, *opacity),
                DisplayItem::Video {
                    rect,
                    surface,
                    poster,
                    fit,
                    position,
                    opacity,
                    controls,
                } => self.video(
                    clip,
                    rect,
                    surface,
                    poster.as_ref(),
                    *fit,
                    *position,
                    *opacity,
                    *controls,
                ),
                DisplayItem::Frame { rect, content } => self.frame(clip, rect, content),
            }
        }
    }

    /// The number of the last of `items` that fills everything that shows of
    /// them with opaque pixels: a card, the page behind a dialog's sheet, a
    /// video. Nothing before it need be drawn. Redrawing a small part of the
    /// page mostly meets one.
    fn cover(&self, items: &[DisplayItem]) -> Option<usize> {
        let clip = self.clip();
        let area = clip.rect;
        if area.is_empty() || !self.layers.is_empty() || self.shape_clipped(clip, area) {
            return None;
        }
        let space = Space {
            scale: self.scale,
            scrolled: self.base,
            fixed: self.fixed_origin,
            depth: self.fixed_depth,
        };
        cover_in(items, space, area).map(|(item, _)| item)
    }

    /// The video that alone makes all pixels of the destination, and where
    /// its whole picture lies.
    fn only_video(&self, list: &DisplayList) -> Option<(VideoSurfaceRef, FRect)> {
        let space = Space {
            scale: self.scale,
            scrolled: self.base,
            fixed: self.fixed_origin,
            depth: 0,
        };
        only_video(&list.items, space, self.full)
    }

    fn map(&self, r: &Rect) -> FRect {
        FRect {
            x0: r.x * self.scale + self.ox,
            y0: r.y * self.scale + self.oy,
            x1: r.max_x() * self.scale + self.ox,
            y1: r.max_y() * self.scale + self.oy,
        }
    }

    /// The page's px at device pixel `(x, y)`.
    fn page_at(&self, x: i32, y: i32) -> (f32, f32) {
        (
            (x as f32 - self.ox) / self.scale,
            (y as f32 - self.oy) / self.scale,
        )
    }

    fn clip(&self) -> Clip {
        *self.clips.last().expect("clip stack never empty")
    }

    /// Enter viewport-fixed content: paint at the unscrolled origin.
    fn push_fixed(&mut self) {
        if self.fixed_depth == 0 {
            (self.ox, self.oy) = self.fixed_origin;
        }
        self.fixed_depth += 1;
    }

    /// Leave viewport-fixed content (no-op for an unbalanced pop).
    fn pop_fixed(&mut self) {
        self.fixed_depth = self.fixed_depth.saturating_sub(1);
        if self.fixed_depth == 0 {
            (self.ox, self.oy) = self.base;
        }
    }

    fn push_clip(&mut self, rect: &Rect, radii: &CornerRadii) {
        let parent = self.clip();
        let r = self.map(rect);
        let radii = scaled_radii(radii, self.scale, &r);
        let valid = r.width() > 0.0 && r.height() > 0.0;
        if !valid || radii.iter().all(|&(x, _)| x <= 0.0) {
            self.clips.push(Clip {
                rect: parent.rect.intersect(r.snap()),
                geo: parent.geo.intersect(r.snap()),
                ..parent
            });
            return;
        }
        self.shapes.truncate(parent.shapes as usize);
        self.shapes
            .push(ClipShape::Rounded(RoundedShape::new(r, radii)));
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.clips.push(Clip {
            rect: parent.rect.intersect(r.bounds()),
            geo: parent.geo.intersect(r.bounds()),
            shapes: parent.shapes + 1,
            id,
        });
    }

    fn pop_clip(&mut self) {
        if self
            .layers
            .last()
            .is_some_and(|l| l.depth == self.clips.len())
            && let Some(layer) = self.layers.pop()
        {
            self.composite_filter(layer);
        }
        if self.clips.len() > 1 {
            self.clips.pop();
        }
    }

    /// Start a `filter` layer: the backdrop under `bounds` (within the clip)
    /// is saved and cleared, so the content until the matching `PopClip`
    /// paints onto transparent pixels.
    fn push_filter(&mut self, ops: &Arc<[FilterOp]>, bounds: &Rect) {
        let parent = self.clip();
        let region = parent.rect.intersect(self.map(bounds).bounds());
        self.clips.push(Clip {
            rect: if region.is_empty() {
                IRect {
                    x0: 0,
                    y0: 0,
                    x1: 0,
                    y1: 0,
                }
            } else {
                region
            },
            ..parent
        });
        if region.is_empty() {
            return;
        }
        let stride = self.pixmap.width() as usize * 4;
        let (x0, x1) = (region.x0 as usize * 4, region.x1 as usize * 4);
        let data = self.pixmap.data_mut();
        let mut saved = Vec::with_capacity((x1 - x0) * (region.y1 - region.y0) as usize);
        for y in region.y0 as usize..region.y1 as usize {
            let row = &mut data[y * stride + x0..y * stride + x1];
            saved.extend_from_slice(row);
            row.fill(0);
        }
        self.layers.push(FilterLayer {
            depth: self.clips.len(),
            region,
            saved,
            ops: ops.clone(),
            at: self.page_at(region.x0, region.y0),
        });
    }

    /// `backdrop-filter`: filter the pixels painted so far inside `rect`
    /// (within the clip) in place; outside rounded corners they keep their
    /// value (coverage-blended).
    /// `known`: the outcome.
    fn backdrop_filter(
        &mut self,
        clip: Clip,
        rect: &Rect,
        radii: &CornerRadii,
        ops: &[FilterOp],
        known: Option<&glass::Glass>,
    ) {
        let r = self.map(rect);
        let region = clip.rect.intersect(r.bounds());
        if region.is_empty() {
            return;
        }
        let (w, h) = (
            (region.x1 - region.x0) as usize,
            (region.y1 - region.y0) as usize,
        );
        let stride = self.pixmap.width() as usize * 4;
        let x0 = region.x0 as usize * 4;
        let mut buf = Vec::new();
        if known.is_none() {
            buf.reserve_exact(w * h * 4);
            let data = self.pixmap.data_mut();
            for y in region.y0 as usize..region.y1 as usize {
                buf.extend_from_slice(&data[y * stride + x0..y * stride + x0 + w * 4]);
            }
            let at = self.page_at(region.x0, region.y0);
            apply_filters(&mut buf, w, h, ops, self.scale, at);
        }
        let shape =
            (!radii.is_zero()).then(|| RoundedShape::new(r, scaled_radii(radii, self.scale, &r)));
        // One mask row indexed by pixmap x (the shape's coordinates).
        let mut cov = vec![255u8; region.x1 as usize];
        let data = self.pixmap.data_mut();
        for y in region.y0..region.y1 {
            let row = match known {
                Some(glass) => glass.row(y, region.x0, region.x1),
                None => &buf[(y - region.y0) as usize * w * 4..][..w * 4],
            };
            let dst = &mut data[y as usize * stride + x0..y as usize * stride + x0 + w * 4];
            match &shape {
                None => dst.copy_from_slice(row),
                Some(shape) => {
                    cov.fill(255);
                    shape.apply(
                        &mut cov,
                        region.x1 as usize,
                        IRect {
                            x0: region.x0,
                            y0: 0,
                            x1: region.x1,
                            y1: 1,
                        },
                        y,
                    );
                    crate::scale::fade_to(dst, row, &cov[region.x0 as usize..]);
                }
            }
        }
    }

    /// Run the layer's pixels through its filter functions and composite
    /// them over the saved backdrop.
    fn composite_filter(&mut self, layer: FilterLayer) {
        let FilterLayer {
            region,
            mut saved,
            ops,
            at,
            ..
        } = layer;
        let (w, h) = (
            (region.x1 - region.x0) as usize,
            (region.y1 - region.y0) as usize,
        );
        let stride = self.pixmap.width() as usize * 4;
        let x0 = region.x0 as usize * 4;
        let data = self.pixmap.data_mut();
        // Only blended or made transparent: row by row, in place.
        let opacity = match &ops[..] {
            [] | [FilterOp::Blend(_)] => Some(255),
            &[FilterOp::Opacity(a)] | &[FilterOp::Opacity(a), FilterOp::Blend(_)] => {
                Some((a.clamp(0.0, 1.0) * 255.0).round() as u32)
            }
            _ => None,
        };
        if let Some(opacity) = opacity {
            let mode = match ops.last() {
                Some(&FilterOp::Blend(mode)) => mode,
                _ => BlendMode::Normal,
            };
            for (back, y) in saved.chunks_exact(w * 4).zip(region.y0 as usize..) {
                let row = &mut data[y * stride + x0..y * stride + x0 + w * 4];
                composite_row(row, back, opacity, mode);
            }
            return;
        }
        let mut buf = Vec::with_capacity(w * h * 4);
        for y in region.y0 as usize..region.y1 as usize {
            buf.extend_from_slice(&data[y * stride + x0..y * stride + x0 + w * 4]);
        }
        apply_filters(&mut buf, w, h, &ops, self.scale, at);
        match ops.last() {
            Some(&FilterOp::Blend(BlendMode::PlusLighter)) => {
                // Premultiplied saturating sum (Leaflet map tiles).
                for (px, back) in buf.chunks_exact(4).zip(saved.chunks_exact_mut(4)) {
                    for k in 0..4 {
                        back[k] = back[k].saturating_add(px[k]);
                    }
                }
            }
            Some(&FilterOp::Blend(mode)) => {
                for (px, back) in buf.chunks_exact(4).zip(saved.chunks_exact_mut(4)) {
                    if back[3] == 0 {
                        back.copy_from_slice(px);
                    } else if px[3] != 0 {
                        blend_pixel(mode, px, back);
                    }
                }
            }
            // Source-over onto the backdrop (premultiplied).
            _ => crate::scale::over(&mut saved, &buf),
        }
        for (row, y) in saved.chunks_exact(w * 4).zip(region.y0 as usize..) {
            data[y * stride + x0..y * stride + x0 + w * 4].copy_from_slice(row);
        }
    }

    /// Paint `items` (a layer covering `bounds`) flat into a buffer of their
    /// own, run the layer's other `ops` on it and draw it through `map`
    /// within the clip.
    fn mapped_layer(
        &mut self,
        items: &[DisplayItem],
        ops: &[FilterOp],
        bounds: &Rect,
        map: Projective,
    ) {
        let clip = self.clip();
        // The map in device px.
        let device = |s: f32, x: f32, y: f32| {
            Projective::of_axis(&AxisTransform {
                scale_x: s,
                scale_y: s,
                offset_x: x,
                offset_y: y,
            })
        };
        let to_device = device(self.scale, self.ox, self.oy);
        let map = to_device.after(&map);
        let shown = map.apply_bounds(bounds);
        let region = FRect {
            x0: shown.x,
            y0: shown.y,
            x1: shown.max_x(),
            y1: shown.max_y(),
        }
        .bounds()
        .intersect(clip.rect);
        let Some(inverse) = map.invert().filter(|_| !region.is_empty()) else {
            return;
        };
        // The part of the layer that shows, in document px: all of it when
        // some of it lies behind the viewer.
        let whole = Rect::new(
            region.x0 as f32,
            region.y0 as f32,
            (region.x1 - region.x0) as f32,
            (region.y1 - region.y0) as f32,
        );
        let cut = inverse.outline(&whole);
        let soft = softness(ops, self.scale);
        let source = if cut.len() == 4 {
            // (What lies beside it is blurred into it.)
            let beside = soft.map_or(0.0, |(_, sigma)| 3.0 * sigma);
            let shown = inverse.apply_bounds(&whole);
            let shown = Rect::new(
                shown.x - beside,
                shown.y - beside,
                shown.width + 2.0 * beside,
                shown.height + 2.0 * beside,
            );
            shown.intersection(bounds)
        } else {
            Some(*bounds)
        };
        let Some(source) = source else { return };
        // As many pixels as the map shows of it, within reason: large
        // layers get coarser, not cut.
        let middle = Point::new(
            source.x + source.width * 0.5,
            source.y + source.height * 0.5,
        );
        let grown = map.scale_at(middle) / self.scale;
        let mut scale = self.scale
            * if (0.98..1.02).contains(&grown) {
                1.0
            } else {
                grown.clamp(0.125, 4.0)
            };
        // Nothing small is left of a layer with a wide blur: it is made of
        // fewer pixels.
        let fewer = softness(ops, scale);
        scale /= fewer.map_or(1, |(step, _)| step) as f32;
        let most = 4.0 * (self.window.x1 as f32 * self.window.y1 as f32).max(1.0e6);
        let area = source.width * source.height * scale * scale;
        if area > most {
            scale *= (most / area).sqrt();
        }
        let (x0, y0) = (
            (source.x * scale).floor() - 1.0,
            (source.y * scale).floor() - 1.0,
        );
        let w = (source.max_x() * scale - x0).ceil() + 1.0;
        let h = (source.max_y() * scale - y0).ceil() + 1.0;
        if !(w >= 1.0 && h >= 1.0 && w * h <= 2.0 * most + 1.0e6) {
            return;
        }
        let (w, h) = (w as usize, h as usize);
        let mut buf = vec![0u8; w * h * 4];
        let Some(pixmap) = PixmapMut::from_bytes(&mut buf, w as u32, h as u32) else {
            return;
        };
        let full = IRect {
            x0: 0,
            y0: 0,
            x1: w as i32,
            y1: h as i32,
        };
        let mut scratch = Scratch::default();
        scratch.clips.push(Clip {
            rect: full,
            geo: full,
            shapes: 0,
            id: 0,
        });
        let mut inner = Ctx {
            pixmap,
            layers: Vec::new(),
            mask_buf: &mut scratch.mask,
            mask: None,
            mask_key: None,
            mask_y0: 0,
            clips: &mut scratch.clips,
            shapes: &mut scratch.shapes,
            vectors: self.vectors,
            next_id: 1,
            full,
            window: full,
            scale,
            ox: -x0,
            oy: -y0,
            base: (-x0, -y0),
            fixed_origin: (-x0, -y0),
            fixed_depth: 0,
            bare: false,
            glass: (&[], &[]),
            text: self.text,
        };
        inner.draw_items(items);
        drop(inner);
        let at = (x0 / scale, y0 / scale);
        filter(&mut buf, (w, h), ops, scale, at, fewer.is_some());
        let mode = ops.iter().find_map(|op| match op {
            FilterOp::Blend(mode) => Some(*mode),
            _ => None,
        });
        // Device px to buffer px.
        let back = device(scale, -x0, -y0).after(&inverse);
        let [a, b, c, d, e, f, g, k, i] = back.0;
        let straight = [b, d, g, k] == [0.0; 4] && i == 1.0 && a > 0.0 && e > 0.0;
        if straight && soft.is_some() && mode.is_none() {
            let placed = crate::scale::Placed {
                x0: (-c / a) as f32,
                y0: (-f / e) as f32,
                sx: (1.0 / a) as f32,
                sy: (1.0 / e) as f32,
                nearest: false,
                repeat: false,
            };
            let rows = self.uncut_rows(clip, region).intersect(region);
            self.upright(clip, region, rows, &buf, (w, h), placed, 1.0);
            return;
        }
        self.draw_mapped(&buf, (w, h), &back, region, mode);
    }

    /// Draw the premultiplied `buf` (`w`×`h`) where `back` finds it for the
    /// device pixels of `region` (bilinear sampling, so slanted edges come
    /// out anti-aliased).
    fn draw_mapped(
        &mut self,
        buf: &[u8],
        (w, h): (usize, usize),
        back: &Projective,
        region: IRect,
        mode: Option<BlendMode>,
    ) {
        let clip = self.clip();
        let rounded = clip.shapes > 0;
        let mut coverage = vec![255u8; if rounded { region.x1 as usize } else { 0 }];
        let stride = self.pixmap.width() as usize * 4;
        let data = self.pixmap.data_mut();
        let (x0, x1) = (region.x0 as usize, region.x1 as usize);
        let mut line = vec![[0u8; 4]; x1 - x0];
        let (buf, _) = buf.as_chunks::<4>();
        for y in region.y0..region.y1 {
            crate::turned::row(buf, (w, h), &back.0, (region.x0, y), &mut line);
            if rounded {
                coverage.fill(255);
                let row = IRect {
                    x0: region.x0,
                    y0: 0,
                    x1: region.x1,
                    y1: 1,
                };
                for shape in &self.shapes[..clip.shapes as usize] {
                    shape.apply(&mut coverage, x1, row, y);
                }
                crate::scale::cut(&mut line, &coverage[x0..]);
            }
            let row = &mut data[y as usize * stride..][x0 * 4..x1 * 4];
            let Some(mode) = mode else {
                crate::scale::over(row, line.as_flattened());
                continue;
            };
            for (under, px) in row.as_chunks_mut::<4>().0.iter_mut().zip(&line) {
                match mode {
                    _ if px[3] == 0 => {}
                    BlendMode::PlusLighter => {
                        for k in 0..4 {
                            under[k] = under[k].saturating_add(px[k]);
                        }
                    }
                    _ if under[3] == 0 => *under = *px,
                    mode => blend_pixel(mode, px, under),
                }
            }
        }
    }

    /// Intersect the clip with the alpha of a tiled mask image; nothing is
    /// drawn outside `tiling.area` and outside non-repeated tiles.
    /// Clip to the layers of a composited mask: their combined coverage as
    /// one image.
    fn push_mask_layers(&mut self, layers: &[MaskPaint]) {
        let parent = self.clip();
        let area = layers
            .iter()
            .map(|l| self.map(&l.tiling.area).snap())
            .reduce(|a, b| IRect {
                x0: a.x0.min(b.x0),
                y0: a.y0.min(b.y0),
                x1: a.x1.max(b.x1),
                y1: a.y1.max(b.y1),
            })
            .unwrap_or(IRect {
                x0: 0,
                y0: 0,
                x1: 0,
                y1: 0,
            });
        let region = parent.rect.intersect(area);
        let (w, h) = (
            (region.x1 - region.x0).max(0) as usize,
            (region.y1 - region.y0).max(0) as usize,
        );
        // Rows are indexed by device x, as in the clip mask.
        let stride = region.x1.max(0) as usize;
        let mut below: Option<Vec<u8>> = None;
        for layer in layers.iter().rev().filter(|_| w > 0 && h > 0) {
            let depth = self.clips.len();
            if !layer.radii.is_zero() {
                self.push_clip(&layer.tiling.area, &layer.radii);
            }
            match &layer.source {
                MaskSource::Image(image) => self.push_mask(image, &layer.tiling),
                MaskSource::Gradient(g) => self.push_gradient_mask(g, &layer.tiling),
            }
            let last = self.clip();
            let shown = last.rect.intersect(region);
            self.clips.truncate(depth);
            let mut own = vec![0u8; stride * h];
            if !shown.is_empty() {
                let rows = IRect {
                    y0: shown.y0 - region.y0,
                    y1: shown.y1 - region.y0,
                    ..shown
                };
                for y in rows.y0..rows.y1 {
                    let row = &mut own[y as usize * stride..][..stride];
                    row[rows.x0 as usize..rows.x1 as usize].fill(255);
                }
                for shape in &self.shapes[parent.shapes as usize..last.shapes as usize] {
                    shape.apply(&mut own, stride, rows, region.y0);
                }
            }
            below = Some(match below {
                None => own,
                Some(mut under) => {
                    for (u, a) in under.iter_mut().zip(own) {
                        let (a, b) = (u32::from(a), u32::from(*u));
                        *u = match layer.composite {
                            MaskComposite::Add => a + div255(b * (255 - a)),
                            MaskComposite::Subtract => div255(a * (255 - b)),
                            MaskComposite::Intersect => div255(a * b),
                            MaskComposite::Exclude => div255(a * (255 - b)) + div255(b * (255 - a)),
                        }
                        .min(255) as u8;
                    }
                    under
                }
            });
        }
        let mut data = vec![0u8; w * h * 4];
        if let Some(alpha) = below {
            for (y, row) in data.chunks_exact_mut((w * 4).max(1)).enumerate() {
                let from = &alpha[y * stride + region.x0 as usize..][..w];
                for (px, &a) in row.chunks_exact_mut(4).zip(from) {
                    px[3] = a;
                }
            }
        }
        self.shapes.truncate(parent.shapes as usize);
        let empty = w == 0 || h == 0;
        if !empty {
            self.shapes.push(ClipShape::Image(ImageMask {
                pixels: ImagePixels {
                    data: PixelData::Rendered(data.into()),
                    width: w as u32,
                    height: h as u32,
                    part: None,
                },
                tile: FRect {
                    x0: region.x0 as f32,
                    y0: region.y0 as f32,
                    x1: region.x1 as f32,
                    y1: region.y1 as f32,
                },
                repeat_x: false,
                repeat_y: false,
            }));
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.clips.push(Clip {
            rect: region,
            geo: parent.geo.intersect(area),
            shapes: parent.shapes + u32::from(!empty),
            id,
        });
    }

    fn push_mask(&mut self, image: &ImageRef, tiling: &ImageTiling) {
        let parent = self.clip();
        let tile = self.map(&tiling.tile);
        let mut area = self.map(&tiling.area);
        if !tiling.repeat_x {
            area.x0 = area.x0.max(tile.x0);
            area.x1 = area.x1.min(tile.x1);
        }
        if !tiling.repeat_y {
            area.y0 = area.y0.max(tile.y0);
            area.y1 = area.y1.min(tile.y1);
        }
        let pixels = (area.width() > 0.0 && area.height() > 0.0)
            .then(|| ImagePixels::new(image, tile.width(), tile.height(), self.vectors))
            .flatten();
        let Some(pixels) = pixels else {
            let nothing = IRect {
                x0: 0,
                y0: 0,
                x1: 0,
                y1: 0,
            };
            self.clips.push(Clip {
                rect: nothing,
                geo: nothing,
                ..parent
            });
            return;
        };
        self.shapes.truncate(parent.shapes as usize);
        self.shapes.push(ClipShape::Image(ImageMask {
            pixels,
            tile,
            repeat_x: tiling.repeat_x,
            repeat_y: tiling.repeat_y,
        }));
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.clips.push(Clip {
            rect: parent.rect.intersect(area.snap()),
            geo: parent.geo.intersect(area.snap()),
            shapes: parent.shapes + 1,
            id,
        });
    }

    /// Clip to the coverage of glyph `runs` (`background-clip: text`): the
    /// glyphs are rasterized into an alpha image over the visible part of
    /// their bounds, used like a `mask-image` layer.
    fn push_text_mask(&mut self, runs: &[GlyphRun]) {
        let parent = self.clip();
        let bounds = parent.rect;
        let mut placed: Vec<(i32, i32, Arc<GlyphImage>)> = Vec::new();
        let mut ink = IRect {
            x0: i32::MAX,
            y0: i32::MAX,
            x1: i32::MIN,
            y1: i32::MIN,
        };
        for run in runs {
            let size = run.font_size * self.scale;
            if !size.is_finite() || size <= 0.0 {
                continue;
            }
            for g in &run.glyphs {
                let px = g.x * self.scale + self.ox;
                let py = g.y * self.scale + self.oy;
                let quarter = clamp_i32((px * 4.0).round());
                let bucket = quarter.rem_euclid(4) as u8;
                let Some(image) = self
                    .text
                    .rasterize_glyph(&GlyphKey::new(g.font, g.glyph_id, size, bucket))
                else {
                    continue;
                };
                let x = quarter.div_euclid(4) + image.left;
                let y = clamp_i32(py.round()) - image.top;
                let area = IRect {
                    x0: x,
                    y0: y,
                    x1: x + image.width as i32,
                    y1: y + image.height as i32,
                }
                .intersect(bounds);
                if area.is_empty() {
                    continue;
                }
                ink = IRect {
                    x0: ink.x0.min(area.x0),
                    y0: ink.y0.min(area.y0),
                    x1: ink.x1.max(area.x1),
                    y1: ink.y1.max(area.y1),
                };
                placed.push((x, y, image));
            }
        }
        if placed.is_empty() || ink.is_empty() {
            let nothing = IRect {
                x0: 0,
                y0: 0,
                x1: 0,
                y1: 0,
            };
            self.clips.push(Clip {
                rect: nothing,
                geo: nothing,
                ..parent
            });
            return;
        }
        let (w, h) = ((ink.x1 - ink.x0) as usize, (ink.y1 - ink.y0) as usize);
        let mut rgba = vec![0u8; w * h * 4];
        for (x, y, image) in &placed {
            let bpp = match image.format {
                GlyphFormat::Alpha => 1,
                GlyphFormat::Rgba => 4,
            };
            let (gw, gh) = (image.width as i32, image.height as i32);
            for gy in 0..gh {
                let dy = y + gy;
                if dy < ink.y0 || dy >= ink.y1 {
                    continue;
                }
                for gx in 0..gw {
                    let dx = x + gx;
                    if dx < ink.x0 || dx >= ink.x1 {
                        continue;
                    }
                    let src = (gy * gw + gx) as usize * bpp + (bpp - 1);
                    let a = image.data.get(src).copied().unwrap_or(0);
                    let dst = ((dy - ink.y0) as usize * w + (dx - ink.x0) as usize) * 4 + 3;
                    rgba[dst] = rgba[dst].max(a);
                }
            }
        }
        let tile = FRect {
            x0: ink.x0 as f32,
            y0: ink.y0 as f32,
            x1: ink.x1 as f32,
            y1: ink.y1 as f32,
        };
        self.shapes.truncate(parent.shapes as usize);
        self.shapes.push(ClipShape::Image(ImageMask {
            pixels: ImagePixels {
                data: PixelData::Rendered(rgba.into()),
                width: w as u32,
                height: h as u32,
                part: None,
            },
            tile,
            repeat_x: false,
            repeat_y: false,
        }));
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.clips.push(Clip {
            rect: parent.rect.intersect(ink),
            geo: parent.geo.intersect(ink),
            shapes: parent.shapes + 1,
            id,
        });
    }

    /// Clip to a polygon (`clip-path: polygon()`): its anti-aliased
    /// coverage over the visible part of its bounds, used like a
    /// `mask-image` layer.
    fn push_clip_polygon(&mut self, points: &[Point]) {
        let parent = self.clip();
        let nothing = IRect {
            x0: 0,
            y0: 0,
            x1: 0,
            y1: 0,
        };
        let device: Vec<(f32, f32)> = points
            .iter()
            .map(|p| (p.x * self.scale + self.ox, p.y * self.scale + self.oy))
            .collect();
        let bounds = device.iter().fold(
            FRect {
                x0: f32::INFINITY,
                y0: f32::INFINITY,
                x1: f32::NEG_INFINITY,
                y1: f32::NEG_INFINITY,
            },
            |b, &(x, y)| FRect {
                x0: b.x0.min(x),
                y0: b.y0.min(y),
                x1: b.x1.max(x),
                y1: b.y1.max(y),
            },
        );
        let area = if bounds.x1 > bounds.x0 && bounds.y1 > bounds.y0 {
            parent.rect.intersect(bounds.bounds())
        } else {
            nothing
        };
        let mask = (!area.is_empty())
            .then(|| {
                let (w, h) = ((area.x1 - area.x0) as u32, (area.y1 - area.y0) as u32);
                let mut pb = PathBuilder::new();
                for (i, &(x, y)) in device.iter().enumerate() {
                    let (x, y) = (x - area.x0 as f32, y - area.y0 as f32);
                    if i == 0 {
                        pb.move_to(x, y);
                    } else {
                        pb.line_to(x, y);
                    }
                }
                pb.close();
                let path = pb.finish()?;
                let mut pixmap = tiny_skia::Pixmap::new(w, h)?;
                pixmap.fill_path(
                    &path,
                    &solid_paint(Color::WHITE, true),
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
                Some((pixmap.take(), w, h))
            })
            .flatten();
        let Some((rgba, w, h)) = mask else {
            self.clips.push(Clip {
                rect: nothing,
                geo: nothing,
                ..parent
            });
            return;
        };
        self.shapes.truncate(parent.shapes as usize);
        self.shapes.push(ClipShape::Image(ImageMask {
            pixels: ImagePixels {
                data: PixelData::Rendered(rgba.into()),
                width: w,
                height: h,
                part: None,
            },
            tile: FRect {
                x0: area.x0 as f32,
                y0: area.y0 as f32,
                x1: area.x1 as f32,
                y1: area.y1 as f32,
            },
            repeat_x: false,
            repeat_y: false,
        }));
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.clips.push(Clip {
            rect: parent.rect.intersect(area),
            geo: parent.geo.intersect(area),
            shapes: parent.shapes + 1,
            id,
        });
    }

    /// Whether some pixel of `area` is partially covered by a rounded clip.
    fn shape_clipped(&self, clip: Clip, area: IRect) -> bool {
        self.shapes[..clip.shapes as usize]
            .iter()
            .any(|s| !s.covers(area))
    }

    /// Make `self.mask` encode `clip` over its window-clipped rectangle
    /// (`geo`), independent of the destination, so masked anti-aliasing is
    /// the same in a damage redraw; draws that could reach outside the
    /// destination restore those pixels (`fill_path_cut`). `false` if no
    /// mask could be made (then nothing may be drawn).
    fn ensure_mask(&mut self, clip: Clip) -> bool {
        let key = (clip.rect, clip.id);
        if self.mask.is_some() && self.mask_key == Some(key) {
            return true;
        }
        let g = clip.geo.intersect(self.window);
        if clip.rect.intersect(self.full).is_empty() || g.is_empty() {
            return false;
        }
        let w = self.pixmap.width();
        let (y0, rows) = (g.y0 as usize, (g.y1 - g.y0) as u32);
        let mut buf = match self.mask.take() {
            Some(m) => m.take(),
            None => std::mem::take(self.mask_buf),
        };
        resize_exact(&mut buf, w as usize * rows as usize);
        buf.fill(0);
        let stride = w as usize;
        // Band coordinates: row `y` of the pixmap is row `y - y0` here.
        let local = IRect {
            y0: 0,
            y1: g.y1 - g.y0,
            ..g
        };
        for y in 0..rows as usize {
            buf[y * stride + g.x0 as usize..y * stride + g.x1 as usize].fill(255);
        }
        for shape in &self.shapes[..clip.shapes as usize] {
            shape.apply(&mut buf, stride, local, g.y0);
        }
        self.mask = IntSize::from_wh(w, rows).and_then(|size| Mask::from_vec(buf, size));
        self.mask_y0 = y0;
        self.mask_key = self.mask.is_some().then_some(key);
        self.mask.is_some()
    }

    /// Run `draw` on the full-width rows the mask covers, with the mask and
    /// a transform that maps pixmap coordinates into that band.
    fn draw_masked(&mut self, draw: impl FnOnce(&mut PixmapMut<'_>, Transform, &Mask)) {
        let Some(mask) = self.mask.as_ref() else {
            return;
        };
        let (w, rows) = (self.pixmap.width(), mask.height());
        let start = self.mask_y0 * w as usize * 4;
        let len = rows as usize * w as usize * 4;
        let data = self.pixmap.data_mut();
        let Some(mut band) = data
            .get_mut(start..start + len)
            .and_then(|d| PixmapMut::from_bytes(d, w, rows))
        else {
            return;
        };
        draw(
            &mut band,
            Transform::from_translate(0.0, -(self.mask_y0 as f32)),
            mask,
        );
    }

    /// Fill `rect` (pixmap coordinates) with `paint`, through the clip mask
    /// when a shaped clip cuts `area` (`rect`'s pixels inside the clip).
    fn fill_rect(&mut self, clip: Clip, area: IRect, rect: tiny_skia::Rect, paint: &Paint<'_>) {
        if !self.shape_clipped(clip, area) {
            self.pixmap
                .fill_rect(rect, paint, Transform::identity(), None);
        } else if self.ensure_mask(clip) {
            self.draw_masked(|band, t, mask| band.fill_rect(rect, paint, t, Some(mask)));
        }
    }

    /// Put the opaque pixels `from`, those of `area`, over what is there,
    /// through the clip and times `opacity`.
    fn lay_over(&mut self, clip: Clip, area: IRect, from: &[u8], opacity: f32) {
        let shaped = self.shape_clipped(clip, area);
        if shaped && !self.ensure_mask(clip) {
            return;
        }
        let mask = if shaped { self.mask.as_ref() } else { None };
        let opacity = (opacity.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
        let stride = self.pixmap.width() as usize;
        let (x0, w) = (area.x0 as usize, (area.x1 - area.x0) as usize);
        let data = self.pixmap.data_mut();
        let mut cover = vec![opacity as u8; w];
        for (from, y) in from.chunks_exact(w * 4).zip(area.y0 as usize..) {
            if let Some(mask) = mask {
                // (It covers the rows of the clip, which `area` lies in.)
                let row = &mask.data()[(y - self.mask_y0) * stride + x0..][..w];
                for (c, m) in cover.iter_mut().zip(row) {
                    *c = div255(u32::from(*m) * opacity) as u8;
                }
            }
            let to = &mut data[(y * stride + x0) * 4..][..w * 4];
            if cover.iter().all(|&c| c == 255) {
                to.copy_from_slice(from);
                continue;
            }
            crate::scale::fade_to(to, from, &cover);
        }
    }

    /// Solid, pixel-aligned rectangle fill, clipped geometrically (and through
    /// the mask where a rounded clip cuts it).
    fn fill_irect(&mut self, clip: Clip, r: IRect, color: Color) {
        let area = r.intersect(clip.rect);
        let Some(rect) = area.to_rect() else {
            return;
        };
        if self.shape_clipped(clip, area) {
            if let Some(mask) = self
                .ensure_mask(clip)
                .then_some(self.mask.as_ref())
                .flatten()
            {
                let own = premultiplied(color);
                let stride = self.pixmap.width() as usize;
                let data = self.pixmap.data_mut();
                for y in area.y0 as usize..area.y1 as usize {
                    let of =
                        |y: usize| y * stride + area.x0 as usize..y * stride + area.x1 as usize;
                    let (to, cover) = (of(y), of(y - self.mask_y0));
                    paint_through(
                        &mut data[to.start * 4..to.end * 4],
                        &mask.data()[cover],
                        own,
                    );
                }
            }
            return;
        }
        if color.a == 255 {
            self.fill_rect(clip, area, rect, &solid_paint(color, false));
            return;
        }
        // (Overlays cover whole pages: tiny-skia's sums, a row at a time.)
        let own = premultiplied(color);
        let rest = 255 - own[3];
        let width = self.pixmap.width() as usize;
        // Four pixels at a time, which compilers turn into wide additions.
        let own: [u16; 16] = std::array::from_fn(|k| own[k % 4]);
        let over = |d: &mut u8, c: u16| *d = (c + ((u16::from(*d) * rest + 255) >> 8)) as u8;
        let data = self.pixmap.data_mut();
        for y in area.y0 as usize..area.y1 as usize {
            let row =
                &mut data[(y * width + area.x0 as usize) * 4..(y * width + area.x1 as usize) * 4];
            let (wide, last) = row.as_chunks_mut::<16>();
            for px in wide {
                for (d, &c) in px.iter_mut().zip(&own) {
                    over(d, c);
                }
            }
            for (d, &c) in last.iter_mut().zip(&own) {
                over(d, c);
            }
        }
    }

    /// Anti-aliased path fill, clipped through the mask when it crosses the
    /// clip rectangle or a rounded clip's curve. Whatever the destination,
    /// tiny-skia only ever cuts a path at the window's or a clip's edges, so
    /// a damage redraw of any sub-rectangle reproduces the full redraw's
    /// pixels exactly.
    fn fill_path(&mut self, clip: Clip, path: &Path, fill_rule: FillRule, color: Color) {
        let b = path.bounds();
        let bounds = FRect {
            x0: b.left(),
            y0: b.top(),
            x1: b.right(),
            y1: b.bottom(),
        }
        .bounds();
        if bounds.intersect(clip.rect).is_empty() {
            return;
        }
        let paint = solid_paint(color, true);
        // Decided on the window-clipped clip (`geo`), not on what the
        // destination leaves of it, so a damage redraw takes the same path.
        let unclipped = clip.geo == self.window;
        if (unclipped || clip.geo.contains(bounds))
            && !self.shape_clipped(clip, bounds.intersect(clip.geo))
        {
            if self.full.contains(bounds) || self.full == self.window {
                self.pixmap
                    .fill_path(path, &paint, fill_rule, Transform::identity(), None);
            } else {
                self.fill_path_cut(path, &paint, fill_rule, bounds, false);
            }
            return;
        }
        if !self.ensure_mask(clip) {
            return;
        }
        let reach = bounds.intersect(clip.geo);
        if self.full.contains(reach) {
            self.draw_masked(|band, t, mask| {
                band.fill_path(path, &paint, fill_rule, t, Some(mask));
            });
        } else {
            self.fill_path_cut(path, &paint, fill_rule, reach, true);
        }
    }

    /// A path crossing an edge of a destination smaller than the window:
    /// drawn straight into the window pixmap (cut only where the window
    /// cuts it, or through the clip mask, which does not depend on the
    /// destination either), as when the destination is drawn whole, with
    /// the pixels it may touch outside the destination saved before and put
    /// back after. The saved pixels are `bounds` minus the destination.
    fn fill_path_cut(
        &mut self,
        path: &Path,
        paint: &Paint<'_>,
        rule: FillRule,
        bounds: IRect,
        masked: bool,
    ) {
        let r = IRect {
            x0: bounds.x0 - 1,
            y0: bounds.y0 - 1,
            x1: bounds.x1 + 1,
            y1: bounds.y1 + 1,
        }
        .intersect(self.window);
        let keep = r.intersect(self.full);
        if keep.is_empty() {
            return;
        }
        // Row by row, the column spans of `r` outside `keep`.
        let outside = |y: i32| -> [(i32, i32); 2] {
            if y < keep.y0 || y >= keep.y1 {
                [(r.x0, r.x1), (0, 0)]
            } else {
                [(r.x0, keep.x0), (keep.x1, r.x1)]
            }
        };
        let stride = self.pixmap.width() as usize * 4;
        let pixels = |r: &IRect| (r.x1 - r.x0) as usize * (r.y1 - r.y0) as usize;
        let mut saved = Vec::with_capacity((pixels(&r) - pixels(&keep)) * 4);
        {
            let data = self.pixmap.data_mut();
            for y in r.y0..r.y1 {
                for (a, b) in outside(y) {
                    if b > a {
                        let s = y as usize * stride + a as usize * 4;
                        saved.extend_from_slice(&data[s..s + (b - a) as usize * 4]);
                    }
                }
            }
        }
        if masked {
            self.draw_masked(|band, t, mask| band.fill_path(path, paint, rule, t, Some(mask)));
        } else {
            self.pixmap
                .fill_path(path, paint, rule, Transform::identity(), None);
        }
        let data = self.pixmap.data_mut();
        let mut at = 0;
        for y in r.y0..r.y1 {
            for (a, b) in outside(y) {
                if b > a {
                    let n = (b - a) as usize * 4;
                    let s = y as usize * stride + a as usize * 4;
                    data[s..s + n].copy_from_slice(&saved[at..at + n]);
                    at += n;
                }
            }
        }
    }

    fn rect(&mut self, clip: Clip, rect: &Rect, color: Color, radii: &CornerRadii) {
        if color.is_transparent() || rect.is_empty() {
            return;
        }
        let r = self.map(rect);
        if r.bounds().intersect(clip.rect).is_empty() {
            return;
        }
        let radii = scaled_radii(radii, self.scale, &r);
        if radii.iter().all(|&(x, _)| x <= 0.0) {
            self.fill_irect(clip, r.snap(), color);
        } else {
            let mut pb = PathBuilder::new();
            push_rounded_rect(&mut pb, &r, &radii);
            if let Some(path) = pb.finish() {
                self.fill_path(clip, &path, FillRule::Winding, color);
            }
        }
    }

    /// One `box-shadow` layer (see [`DisplayItem::BoxShadow`]). The shadow's
    /// silhouette is rasterized into an 8-bit coverage mask, blurred with a
    /// three-pass box blur (a Gaussian of `sigma = blur / 2`), and composited
    /// through the clip mask, so blurred edges stay anti-aliased and are cut
    /// by exactly the same clips as every other item.
    #[allow(clippy::too_many_arguments)]
    fn box_shadow(
        &mut self,
        clip: Clip,
        rect: &Rect,
        radii: &CornerRadii,
        color: Color,
        offset: Point,
        blur: f32,
        spread: f32,
        inset: bool,
    ) {
        // (The outer shadow of a box without a size is its spread alone.)
        let least = if inset { 0.0 } else { spread * 2.0 };
        let nothing = rect.width + least <= 0.0 || rect.height + least <= 0.0;
        if color.is_transparent() || nothing || !blur.is_finite() || !spread.is_finite() {
            return;
        }
        let m = self.map(rect);
        let radii = scaled_radii(radii, self.scale, &m);
        let sigma = (blur.max(0.0) * self.scale * 0.5).min(1.0e4);
        let pad = (3.0 * sigma).ceil() as i32 + 1;
        let sp = spread * self.scale;
        let (dx, dy) = (offset.x * self.scale, offset.y * self.scale);
        // Device geometry: the shadow silhouette and, for an inset shadow,
        // the hole cut out of it. The reach also covers the blur's spread.
        let (shape, shape_radii, hole, reach) = if inset {
            let hole = FRect {
                x0: m.x0 + sp + dx,
                y0: m.y0 + sp + dy,
                x1: m.x1 - sp + dx,
                y1: m.y1 - sp + dy,
            };
            (m, radii, Some((hole, adjust_radii(&radii, -sp))), m)
        } else {
            let outer = FRect {
                x0: m.x0 - sp + dx,
                y0: m.y0 - sp + dy,
                x1: m.x1 + sp + dx,
                y1: m.y1 + sp + dy,
            };
            let reach = FRect {
                x0: outer.x0 - pad as f32,
                y0: outer.y0 - pad as f32,
                x1: outer.x1 + pad as f32,
                y1: outer.y1 + pad as f32,
            };
            (outer, adjust_radii(&radii, sp), None, reach)
        };
        if shape.width() <= 0.0 || shape.height() <= 0.0 {
            return;
        }
        let area = reach.bounds().intersect(clip.rect).intersect(self.window);
        if area.is_empty() {
            return;
        }
        // Between the corners all rows and columns are alike: one of each
        // is enough.
        let edges = [
            Some((&shape, &shape_radii)),
            Some((&m, &radii)),
            hole.as_ref().map(|(r, radii)| (r, radii)),
        ];
        let edges = || edges.iter().flatten();
        let widest = |radii: &Radii, side: fn(&(f32, f32)) -> f32| {
            radii.iter().map(side).fold(0.0, f32::max)
        };
        let reach = reach.bounds();
        // (The blur also spreads what lies beside the area into it.)
        let beside = |from: i32, to: i32, least: i32, most: i32| {
            ((from - pad).max(least), (to + pad).min(most))
        };
        let xs = ShadowAxis::new(
            beside(area.x0, area.x1, reach.x0, reach.x1),
            (reach.x0, reach.x1),
            edges().map(|(r, radii)| (r.x0, r.x1, widest(radii, |c| c.0))),
            pad + 2,
        );
        let ys = ShadowAxis::new(
            beside(area.y0, area.y1, reach.y0, reach.y1),
            (reach.y0, reach.y1),
            edges().map(|(r, radii)| (r.y0, r.y1, widest(radii, |c| c.1))),
            pad + 2,
        );
        let (w, h) = (xs.len, ys.len);
        let Some(mut mask) = Mask::new(w as u32, h as u32) else {
            return;
        };
        let local = |r: &FRect| FRect {
            x0: r.x0 - xs.start as f32,
            y0: r.y0 - ys.start as f32,
            x1: r.x1 - (xs.start + xs.removed) as f32,
            y1: r.y1 - (ys.start + ys.removed) as f32,
        };
        let mut pb = PathBuilder::new();
        push_rounded_rect(&mut pb, &local(&shape), &shape_radii);
        if let Some(path) = pb.finish() {
            mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
        }
        if let Some((hole, hr)) = hole
            && hole.width() > 0.0
            && hole.height() > 0.0
        {
            let mut inner = Mask::new(w as u32, h as u32).expect("same mask size");
            let mut pb = PathBuilder::new();
            push_rounded_rect(&mut pb, &local(&hole), &hr);
            if let Some(path) = pb.finish() {
                inner.fill_path(&path, FillRule::Winding, true, Transform::identity());
            }
            let (outer, sub) = (mask.data_mut(), inner.data());
            for i in 0..outer.len() {
                outer[i] = ((outer[i] as u32 * (255 - sub[i] as u32) + 127) / 255) as u8;
            }
        }
        if sigma >= 0.5 {
            shadows::blur(mask.data_mut(), w, h, sigma);
        }
        if !inset {
            // An outer shadow is drawn outside the border box only (CSS
            // Backgrounds §6): the part under the element is clipped, so a
            // transparent element does not show its own shadow through it
            // (MDN's TOC anchors rely on this for their 2 px guide line).
            let mut own = Mask::new(w as u32, h as u32).expect("same mask size");
            let mut pb = PathBuilder::new();
            push_rounded_rect(&mut pb, &local(&m), &radii);
            if let Some(path) = pb.finish() {
                own.fill_path(&path, FillRule::Winding, true, Transform::identity());
            }
            let (shadow, inner) = (mask.data_mut(), own.data());
            for i in 0..shadow.len() {
                shadow[i] = ((shadow[i] as u32 * (255 - inner[i] as u32) + 127) / 255) as u8;
            }
        }
        // Composite through the clip (geometric rectangle + optional mask).
        let shaped = self.shape_clipped(clip, area);
        if shaped && !self.ensure_mask(clip) {
            return;
        }
        let clip_mask = if shaped { self.mask.take() } else { None };
        let mask_y0 = self.mask_y0;
        let stride = self.pixmap.width() as usize;
        let src = mask.data();
        let data = self.pixmap.data_mut();
        let a = u32::from(color.a);
        let columns: Vec<usize> = (area.x0..area.x1).map(|x| xs.at(x)).collect();
        for y in area.y0..area.y1 {
            let row = &src[ys.at(y) * w..][..w];
            let cy = y as usize;
            for (x, &column) in columns.iter().enumerate() {
                let mut cov = u32::from(row[column]) * a;
                if cov == 0 {
                    continue;
                }
                if let Some(cm) = &clip_mask {
                    let cx = area.x0 as usize + x;
                    let c = u32::from(cm.data()[(cy - mask_y0) * stride + cx]);
                    cov = (cov * c + 127) / 255;
                    if cov == 0 {
                        continue;
                    }
                }
                cov = (cov + 127) / 255;
                let i = (cy * stride + area.x0 as usize + x) * 4;
                let inv = 255 - cov;
                let over = |s: u8| ((u32::from(s) * cov + 127) / 255) as u8;
                for (k, c) in [color.r, color.g, color.b].into_iter().enumerate() {
                    data[i + k] =
                        (over(c) as u32 + (u32::from(data[i + k]) * inv + 127) / 255) as u8;
                }
                data[i + 3] = (over(255) as u32 + (u32::from(data[i + 3]) * inv + 127) / 255) as u8;
            }
        }
        self.mask = clip_mask;
    }

    /// A form-control icon, anti-aliased, scaled to the largest square that
    /// fits `rect` and centred in it.
    fn icon(&mut self, clip: Clip, rect: &Rect, icon: Icon, color: Color) {
        if color.is_transparent() || rect.is_empty() {
            return;
        }
        let r = self.map(rect);
        let side = r.width().min(r.height());
        if side.is_nan() || side <= 0.0 || r.bounds().intersect(clip.rect).is_empty() {
            return;
        }
        let x0 = r.x0 + (r.width() - side) / 2.0;
        let y0 = r.y0 + (r.height() - side) / 2.0;
        if let Some(path) = icon_path(icon, x0, y0, side) {
            self.fill_path(clip, &path, FillRule::Winding, color);
        }
    }

    fn border(
        &mut self,
        clip: Clip,
        rect: &Rect,
        widths: &EdgeSizes,
        colors: &Edges<Color>,
        styles: &Edges<BorderStyle>,
        radii: &CornerRadii,
    ) {
        let outer = self.map(rect);
        if outer.width() <= 0.0
            || outer.height() <= 0.0
            || outer.bounds().intersect(clip.rect).is_empty()
        {
            return;
        }
        let sides = [styles.top, styles.right, styles.bottom, styles.left];
        if sides.iter().any(|s| s.is_3d()) {
            self.border_3d(clip, rect, widths, colors, styles, radii);
            return;
        }
        let visible = |w: f32, s: BorderStyle, c: Color| {
            if w > 0.0
                && !c.is_transparent()
                && !matches!(s, BorderStyle::None | BorderStyle::Hidden)
            {
                w * self.scale
            } else {
                0.0
            }
        };
        let w = Edges::new(
            visible(widths.top, styles.top, colors.top),
            visible(widths.right, styles.right, colors.right),
            visible(widths.bottom, styles.bottom, colors.bottom),
            visible(widths.left, styles.left, colors.left),
        );
        let radii = scaled_radii(radii, self.scale, &outer);
        if radii.iter().any(|&(x, _)| x > 0.0) {
            self.rounded_border(clip, &outer, &w, colors, styles, &radii);
            return;
        }

        // Sides of different colors meeting at a corner join on the
        // diagonal (CSS triangles: a 0×0 box whose transparent side borders
        // cut its top border into a wedge).
        let all_solid = [styles.top, styles.right, styles.bottom, styles.left]
            .iter()
            .all(|s| {
                matches!(
                    s,
                    BorderStyle::Solid | BorderStyle::None | BorderStyle::Hidden
                )
            });
        let raw = Edges::new(
            widths.top * self.scale,
            widths.right * self.scale,
            widths.bottom * self.scale,
            widths.left * self.scale,
        );
        let differ = |a: (f32, Color), b: (f32, Color)| a.0 > 0.0 && b.0 > 0.0 && a.1 != b.1;
        let (t, r, b, l) = (
            (raw.top, colors.top),
            (raw.right, colors.right),
            (raw.bottom, colors.bottom),
            (raw.left, colors.left),
        );
        if all_solid && (differ(t, r) || differ(r, b) || differ(b, l) || differ(l, t)) {
            self.mitered_border(clip, &outer, &raw, &w, colors);
            return;
        }

        // Square corners: whole device pixels; top/bottom own the corners.
        let o = outer.snap();
        let px = |v: f32| {
            if v > 0.0 {
                (v.round() as i32).max(1)
            } else {
                0
            }
        };
        let wi = Edges::new(px(w.top), px(w.right), px(w.bottom), px(w.left));
        let sides = [
            (Side::Top, wi.top, colors.top, styles.top),
            (Side::Right, wi.right, colors.right, styles.right),
            (Side::Bottom, wi.bottom, colors.bottom, styles.bottom),
            (Side::Left, wi.left, colors.left, styles.left),
        ];
        for (side, width, color, style) in sides {
            if width == 0 {
                continue;
            }
            let band = match (style, side) {
                // (Their patterns run to the corners.)
                (BorderStyle::Dashed | BorderStyle::Dotted, Side::Left | Side::Right) => {
                    side_band(o, &Edges::new(0, wi.right, 0, wi.left), side)
                }
                _ => side_band(o, &wi, side),
            };
            match style {
                BorderStyle::Dashed => self.dashed_band(clip, band, side, width, color),
                BorderStyle::Dotted => self.dotted_band(clip, band, side, width, color),
                BorderStyle::Double if width >= 3 => {
                    let line = ((width as f32) / 3.0).round().max(1.0) as i32;
                    let (a, b) = split_double(band, side, width, line);
                    self.fill_irect(clip, a, color);
                    self.fill_irect(clip, b, color);
                }
                // Solid; groove/ridge/inset/outset approximated as solid.
                _ => self.fill_irect(clip, band, color),
            }
        }
        // The upright sides ran over the corners: with another color there,
        // the level ones get their half back.
        let mitred = |s: BorderStyle, width: i32| match s {
            BorderStyle::Dashed => true,
            BorderStyle::Dotted => width < 3,
            _ => false,
        };
        for (level, y, inward) in [(&sides[0], o.y0, 1), (&sides[2], o.y1, -1)] {
            for (upright, x, along) in [(&sides[3], o.x0, 1), (&sides[1], o.x1, -1)] {
                let (_, height, color, style) = *level;
                let (_, width, other, other_style) = *upright;
                if height == 0
                    || width == 0
                    || color == other
                    || !mitred(style, height)
                    || !mitred(other_style, width)
                {
                    continue;
                }
                let (x, y) = (x as f32, y as f32);
                let inner = x + (along * width) as f32;
                let mut pb = PathBuilder::new();
                pb.move_to(x, y);
                pb.line_to(inner, y);
                pb.line_to(inner, y + (inward * height) as f32);
                pb.close();
                if let Some(path) = pb.finish() {
                    self.fill_path(clip, &path, FillRule::Winding, color);
                }
            }
        }
    }

    /// A border with `inset`, `outset`, `groove` or `ridge` sides: solid ones
    /// in lighter and darker colors, for the latter two in two halves.
    fn border_3d(
        &mut self,
        clip: Clip,
        rect: &Rect,
        widths: &EdgeSizes,
        colors: &Edges<Color>,
        styles: &Edges<BorderStyle>,
        radii: &CornerRadii,
    ) {
        use BorderStyle::{Groove, Inset, Outset, Ridge, Solid};
        let shaded = |of: [BorderStyle; 2]| {
            // `of`: what `groove` and `ridge` look like in this half.
            let one = |color: Color, style: BorderStyle, top_left: bool| {
                let style = match style {
                    Groove => of[0],
                    Ridge => of[1],
                    s => s,
                };
                match style {
                    Inset | Outset => (edge_color(color, top_left == (style == Inset)), Solid),
                    s => (color, s),
                }
            };
            let sides = [
                one(colors.top, styles.top, true),
                one(colors.right, styles.right, false),
                one(colors.bottom, styles.bottom, false),
                one(colors.left, styles.left, true),
            ];
            let [t, r, b, l] = sides;
            (
                Edges::new(t.0, r.0, b.0, l.0),
                Edges::new(t.1, r.1, b.1, l.1),
            )
        };
        let half = |w: f32, s: BorderStyle| {
            if matches!(s, Groove | Ridge) {
                // (Whole device pixels.)
                (w * self.scale / 2.0).ceil() / self.scale
            } else {
                w
            }
        };
        let outer = EdgeSizes::new(
            half(widths.top, styles.top),
            half(widths.right, styles.right),
            half(widths.bottom, styles.bottom),
            half(widths.left, styles.left),
        );
        let (c, s) = shaded([Inset, Outset]);
        self.border(clip, rect, &outer, &c, &s, radii);
        let rest = EdgeSizes::new(
            widths.top - outer.top,
            widths.right - outer.right,
            widths.bottom - outer.bottom,
            widths.left - outer.left,
        );
        if rest.top > 0.0 || rest.right > 0.0 || rest.bottom > 0.0 || rest.left > 0.0 {
            let inside = Rect::new(
                rect.x + outer.left,
                rect.y + outer.top,
                rect.width - outer.left - outer.right,
                rect.height - outer.top - outer.bottom,
            );
            let (c, s) = shaded([Outset, Inset]);
            let radii = lumen_common::layout::inner_radii(*radii, &outer);
            self.border(clip, &inside, &rest, &c, &s, &radii);
        }
    }

    /// Solid square-cornered sides as trapezoids meeting on the corner
    /// diagonals: `raw` are the geometric widths, `w` the visible ones (zero
    /// for transparent or hidden sides, which are skipped).
    fn mitered_border(
        &mut self,
        clip: Clip,
        o: &FRect,
        raw: &EdgeSizes,
        w: &EdgeSizes,
        colors: &Edges<Color>,
    ) {
        // Whole device pixels, as the banded sides.
        let o = o.snap();
        let (x0, y0, x1, y1) = (o.x0 as f32, o.y0 as f32, o.x1 as f32, o.y1 as f32);
        let px = |v: f32| if v > 0.0 { v.round().max(1.0) } else { 0.0 };
        let (ix0, iy0, ix1, iy1) = (
            x0 + px(raw.left),
            y0 + px(raw.top),
            x1 - px(raw.right),
            y1 - px(raw.bottom),
        );
        let sides = [
            (
                w.top,
                colors.top,
                [(x0, y0), (x1, y0), (ix1, iy0), (ix0, iy0)],
            ),
            (
                w.right,
                colors.right,
                [(x1, y0), (x1, y1), (ix1, iy1), (ix1, iy0)],
            ),
            (
                w.bottom,
                colors.bottom,
                [(x1, y1), (x0, y1), (ix0, iy1), (ix1, iy1)],
            ),
            (
                w.left,
                colors.left,
                [(x0, y1), (x0, y0), (ix0, iy0), (ix0, iy1)],
            ),
        ];
        for (width, color, pts) in sides {
            if width <= 0.0 {
                continue;
            }
            let mut pb = PathBuilder::new();
            pb.move_to(pts[0].0, pts[0].1);
            for &(x, y) in &pts[1..] {
                pb.line_to(x, y);
            }
            pb.close();
            if let Some(path) = pb.finish() {
                self.fill_path(clip, &path, FillRule::Winding, color);
            }
        }
    }

    /// Rounded border ring (even-odd fill between the outer curve and the
    /// padding-edge curve, whose radii are the outer ones minus the adjacent
    /// border widths) in the color of the first visible side. A uniform
    /// dashed/dotted border strokes the ring's middle curve with the dash
    /// pattern; mixed styles are drawn solid.
    fn rounded_border(
        &mut self,
        clip: Clip,
        outer: &FRect,
        w: &EdgeSizes,
        colors: &Edges<Color>,
        styles: &Edges<BorderStyle>,
        radii: &Radii,
    ) {
        let inner = outer.inset(w);
        let inner_radii = inner_radii(radii, w);
        let color = [
            (w.top, colors.top),
            (w.right, colors.right),
            (w.bottom, colors.bottom),
            (w.left, colors.left),
        ]
        .into_iter()
        .find(|&(width, _)| width > 0.0)
        .map(|(_, c)| c);
        let Some(color) = color else { return };
        let widths = [w.top, w.right, w.bottom, w.left];
        let sides = [styles.top, styles.right, styles.bottom, styles.left];
        let visible = || widths.iter().zip(sides).filter(|(width, _)| **width > 0.0);
        let width = w.top.max(w.right).max(w.bottom).max(w.left);
        let style = visible().map(|(_, s)| s).next();
        if let Some(style @ (BorderStyle::Dashed | BorderStyle::Dotted)) = style
            && visible().all(|(x, s)| s == style && (x - width).abs() < 0.01)
            && widths.iter().all(|&x| x == 0.0 || (x - width).abs() < 0.01)
        {
            let half = width / 2.0;
            let mid = outer.inset(&EdgeSizes::new(half, half, half, half));
            let mid_radii = self::inner_radii(radii, &EdgeSizes::new(half, half, half, half));
            let mut pb = PathBuilder::new();
            push_rounded_rect(&mut pb, &mid, &mid_radii);
            let (pattern, cap) = if style == BorderStyle::Dotted {
                (vec![0.0, 2.0 * width], LineCap::Round)
            } else {
                {
                    let (dash, gap) = dash_lengths(width);
                    (vec![dash, gap], LineCap::Butt)
                }
            };
            let outline = pb.finish().and_then(|ring| {
                let dashed = ring.dash(&tiny_skia::StrokeDash::new(pattern, 0.0)?, 1.0)?;
                let stroke = Stroke {
                    width,
                    line_cap: cap,
                    ..Stroke::default()
                };
                dashed.stroke(&stroke, 1.0)
            });
            if let Some(path) = outline {
                self.fill_path(clip, &path, FillRule::Winding, color);
                return;
            }
        }
        if style == Some(BorderStyle::Double)
            && width >= 3.0 * self.scale
            && visible().all(|(_, s)| s == BorderStyle::Double)
        {
            // Two rings, each a third as wide.
            let part = |k: f32| {
                let third = |x: f32| {
                    let line = ((x + 1.0) / 3.0).floor();
                    if k == 0.0 { line } else { x - line }
                };
                EdgeSizes::new(third(w.top), third(w.right), third(w.bottom), third(w.left))
            };
            let mut pb = PathBuilder::new();
            for (from, to) in [
                (EdgeSizes::new(0.0, 0.0, 0.0, 0.0), part(0.0)),
                (part(1.0), *w),
            ] {
                for edge in [from, to] {
                    let r = outer.inset(&edge);
                    if r.width() > 0.0 && r.height() > 0.0 {
                        push_rounded_rect(&mut pb, &r, &self::inner_radii(radii, &edge));
                    }
                }
            }
            if let Some(path) = pb.finish() {
                self.fill_path(clip, &path, FillRule::EvenOdd, color);
            }
            return;
        }
        let mut pb = PathBuilder::new();
        push_rounded_rect(&mut pb, outer, radii);
        if inner.width() > 0.0 && inner.height() > 0.0 {
            push_rounded_rect(&mut pb, &inner, &inner_radii);
        }
        if let Some(path) = pb.finish() {
            self.fill_path(clip, &path, FillRule::EvenOdd, color);
        }
    }

    fn dashed_band(&mut self, clip: Clip, band: IRect, side: Side, width: i32, color: Color) {
        let (start, len) = band_span(band, side);
        let (dash, gap) = dash_lengths(width as f32);
        let (dash, gap) = (dash as i32, gap as i32);
        let count = ((len + gap) as f32 / (dash + gap) as f32).round().max(1.0) as i32;
        if count <= 1 || len <= dash {
            self.fill_irect(clip, band, color);
            return;
        }
        // Stretch the gaps so the pattern starts and ends with a full dash.
        let gap = (len - count * dash) as f32 / (count - 1) as f32;
        for k in 0..count {
            let a = start + (k as f32 * (dash as f32 + gap)).round() as i32;
            self.fill_irect(
                clip,
                band_slice(band, side, a, (a + dash).min(start + len)),
                color,
            );
        }
    }

    fn dotted_band(&mut self, clip: Clip, band: IRect, side: Side, width: i32, color: Color) {
        let (start, len) = band_span(band, side);
        let count = ((len + width) as f32 / (2 * width) as f32).round().max(1.0) as i32;
        let step = if count > 1 {
            (len - width) as f32 / (count - 1) as f32
        } else {
            0.0
        };
        if width < 3 {
            for k in 0..count {
                let a = start + (k as f32 * step).round() as i32;
                self.fill_irect(clip, band_slice(band, side, a, a + width), color);
            }
            return;
        }
        let radius = width as f32 / 2.0;
        let mut pb = PathBuilder::new();
        for k in 0..count {
            let along = start as f32 + radius + k as f32 * step;
            let (cx, cy) = match side {
                Side::Top | Side::Bottom => (along, band.y0 as f32 + radius),
                Side::Left | Side::Right => (band.x0 as f32 + radius, along),
            };
            pb.push_circle(cx, cy, radius);
        }
        if let Some(path) = pb.finish() {
            self.fill_path(clip, &path, FillRule::Winding, color);
        }
    }

    /// The outlines of the glyphs (`-webkit-text-stroke`).
    fn text_stroke(&mut self, clip: Clip, run: &GlyphRun, color: Color, width: f32) {
        let mut builder = PathBuilder::new();
        for g in &run.glyphs {
            if let Some(outline) = self.text.glyph_outline(g.font, g.glyph_id) {
                let at = (g.x * self.scale + self.ox, g.y * self.scale + self.oy);
                let scale = run.font_size * self.scale / outline.units_per_em.max(1.0);
                crate::canvas::add_outline(&mut builder, &outline, at, scale);
            }
        }
        let pen = Stroke {
            width: width * self.scale,
            ..Stroke::default()
        };
        if let Some(line) = builder.finish().and_then(|path| path.stroke(&pen, 1.0)) {
            self.fill_path(clip, &line, FillRule::Winding, color);
        }
    }

    /// A `text-shadow` layer: crisp glyphs at the offset without blur, else
    /// the run's coverage blurred like a box shadow and filled with `color`.
    fn text_shadow(&mut self, clip: Clip, run: &GlyphRun, color: Color, offset: Point, blur: f32) {
        if color.is_transparent() || !blur.is_finite() {
            return;
        }
        let sigma = (blur.max(0.0) * self.scale * 0.5).min(256.0);
        let moved: Vec<PositionedGlyph> = run
            .glyphs
            .iter()
            .map(|g| PositionedGlyph {
                x: g.x + offset.x,
                y: g.y + offset.y,
                ..*g
            })
            .collect();
        if sigma < 0.5 {
            self.glyphs(clip, color, run.font_size, &moved);
            return;
        }
        let size = run.font_size * self.scale;
        if !size.is_finite() || size <= 0.0 {
            return;
        }
        let pad = (3.0 * sigma).ceil() as i32 + 1;
        let mut placed = Vec::with_capacity(moved.len());
        let mut ink = IRect {
            x0: i32::MAX,
            y0: i32::MAX,
            x1: i32::MIN,
            y1: i32::MIN,
        };
        for g in &moved {
            let px = g.x * self.scale + self.ox;
            let py = g.y * self.scale + self.oy;
            let quarter = clamp_i32((px * 4.0).round());
            let Some(image) = self.text.rasterize_glyph(&GlyphKey::new(
                g.font,
                g.glyph_id,
                size,
                quarter.rem_euclid(4) as u8,
            )) else {
                continue;
            };
            let x = quarter.div_euclid(4) + image.left;
            let y = clamp_i32(py.round()) - image.top;
            ink = IRect {
                x0: ink.x0.min(x),
                y0: ink.y0.min(y),
                x1: ink.x1.max(x + image.width as i32),
                y1: ink.y1.max(y + image.height as i32),
            };
            placed.push((x, y, image));
        }
        if placed.is_empty() {
            return;
        }
        let reach = IRect {
            x0: ink.x0 - pad,
            y0: ink.y0 - pad,
            x1: ink.x1 + pad,
            y1: ink.y1 + pad,
        };
        let area = reach.intersect(clip.rect).intersect(self.window);
        if area.is_empty() {
            return;
        }
        // Coverage over the whole reach (the blur needs the clipped-away
        // ink too), composited over `area` only.
        let (w, h) = (
            (reach.x1 - reach.x0) as usize,
            (reach.y1 - reach.y0) as usize,
        );
        if w.saturating_mul(h) > 16 << 20 {
            return;
        }
        let mut cov = vec![0u8; w * h];
        for (x, y, image) in &placed {
            let bpp = match image.format {
                GlyphFormat::Alpha => 1,
                GlyphFormat::Rgba => 4,
            };
            let (gw, gh) = (image.width as usize, image.height as usize);
            for gy in 0..gh {
                let row = (y + gy as i32 - reach.y0) as usize * w;
                for gx in 0..gw {
                    let a = image
                        .data
                        .get((gy * gw + gx) * bpp + (bpp - 1))
                        .copied()
                        .unwrap_or(0);
                    let d = &mut cov[row + (x + gx as i32 - reach.x0) as usize];
                    *d = (*d).max(a);
                }
            }
        }
        shadows::blur(&mut cov, w, h, sigma);
        let shaped = self.shape_clipped(clip, area);
        if shaped && !self.ensure_mask(clip) {
            return;
        }
        let clip_mask = if shaped { self.mask.take() } else { None };
        let mask_y0 = self.mask_y0;
        let stride = self.pixmap.width() as usize;
        let data = self.pixmap.data_mut();
        let a = u32::from(color.a);
        for cy in area.y0..area.y1 {
            let src_row = (cy - reach.y0) as usize * w;
            for cx in area.x0..area.x1 {
                let mut c = u32::from(cov[src_row + (cx - reach.x0) as usize]) * a;
                if c == 0 {
                    continue;
                }
                if let Some(cm) = &clip_mask {
                    let m = u32::from(cm.data()[(cy as usize - mask_y0) * stride + cx as usize]);
                    c = (c * m + 127) / 255;
                    if c == 0 {
                        continue;
                    }
                }
                let c = (c + 127) / 255;
                let i = (cy as usize * stride + cx as usize) * 4;
                let inv = 255 - c;
                data[i] = ((u32::from(color.r) * c + u32::from(data[i]) * inv + 127) / 255) as u8;
                data[i + 1] =
                    ((u32::from(color.g) * c + u32::from(data[i + 1]) * inv + 127) / 255) as u8;
                data[i + 2] =
                    ((u32::from(color.b) * c + u32::from(data[i + 2]) * inv + 127) / 255) as u8;
                data[i + 3] = (c + (u32::from(data[i + 3]) * inv + 127) / 255) as u8;
            }
        }
        if let Some(cm) = clip_mask {
            self.mask = Some(cm);
        }
    }

    fn glyphs(&mut self, clip: Clip, color: Color, font_size: f32, glyphs: &[PositionedGlyph]) {
        let size = font_size * self.scale;
        if color.is_transparent() || !size.is_finite() || size <= 0.0 {
            return;
        }
        let rect = clip.rect;
        // Generous ink extent around the pen position used for culling before
        // asking the text system for a bitmap.
        let reach = (size * 2.0).ceil() as i32 + 2;
        for g in glyphs {
            let px = g.x * self.scale + self.ox;
            let py = g.y * self.scale + self.oy;
            let quarter = clamp_i32((px * 4.0).round());
            let pen_x = quarter.div_euclid(4);
            let bucket = quarter.rem_euclid(4) as u8;
            let baseline = clamp_i32(py.round());
            if baseline + reach < rect.y0
                || baseline - reach > rect.y1
                || pen_x + reach < rect.x0
                || pen_x - reach > rect.x1
            {
                continue;
            }
            let Some(image) = self
                .text
                .rasterize_glyph(&GlyphKey::new(g.font, g.glyph_id, size, bucket))
            else {
                continue;
            };
            let (x, y) = (pen_x + image.left, baseline - image.top);
            let area = IRect {
                x0: x,
                y0: y,
                x1: x + image.width as i32,
                y1: y + image.height as i32,
            }
            .intersect(rect);
            if area.is_empty() {
                continue;
            }
            let mask = if self.shape_clipped(clip, area) {
                if !self.ensure_mask(clip) {
                    continue;
                }
                self.mask.as_ref().map(|m| (m.data(), self.mask_y0))
            } else {
                None
            };
            blend_glyph(&mut self.pixmap, rect, &image, x, y, color, mask);
        }
    }

    /// One `text-decoration` line, with Blink's geometry (`TextDecorationInfo`,
    /// `DecorationLinePainter`): offsets and solid lines on whole device
    /// pixels, dashes fitted to the length, waves of a fixed period, gaps
    /// around the glyph ink the line crosses.
    fn decoration(&mut self, clip: Clip, run: &DecorationRun) {
        let s = self.scale;
        let bounds = self.map(&run.bounds());
        if run.color.is_transparent()
            || !(bounds.width() > 0.0 && bounds.height() > 0.0)
            || bounds.bounds().intersect(clip.rect).is_empty()
        {
            return;
        }
        let x0 = (run.x * s + self.ox).round();
        let x1 = ((run.x + run.width) * s + self.ox).round();
        let baseline = (run.baseline * s + self.oy).round();
        let (ascent, descent) = (run.metrics.ascent * s, run.metrics.descent * s);
        let deco = &run.deco;
        let width = run.thickness(s);
        let solid = width.floor().max(1.0);
        let wavy = deco.style == TextDecorationStyle::Wavy;
        let gap = (width / 2.0).ceil().max(1.0);
        let offset = deco.underline_offset.map(|o| o.resolve(deco.font_size) * s);
        // The line's top edge, and where a double line's second one goes.
        let (y, second) = match run.line {
            DecorationLine::Underline => {
                let y = match (deco.underline_position, offset) {
                    (UnderlinePosition::Under, o) => {
                        baseline + descent.round() + gap + o.unwrap_or(0.0).round()
                    }
                    (UnderlinePosition::FromFont, o) => {
                        baseline + (run.metrics.underline_offset * s + o.unwrap_or(0.0)).round()
                    }
                    (UnderlinePosition::Auto, Some(o)) => baseline + o.round(),
                    (UnderlinePosition::Auto, None) => baseline + gap,
                };
                (y, width + 1.0)
            }
            DecorationLine::Overline => (
                baseline - ascent - if wavy { width } else { solid },
                -(width + 1.0),
            ),
            DecorationLine::LineThrough => {
                (baseline - ascent / 3.0 - width / 2.0, (width + 1.0).floor())
            }
        };
        let top = y.round();
        // Wave geometry: period, control point distance, axis.
        let step = 0.5 + (2.0 * width + 0.5).round();
        let reach = 0.5 + (3.0 * width + 0.5).round();
        let axis = 0.5
            + match run.line {
                DecorationLine::LineThrough => y,
                _ => y + second,
            };
        // Rows the line paints, for the ink test.
        let band = match deco.style {
            TextDecorationStyle::Wavy => {
                let half = reach * 0.2887 + width / 2.0;
                (axis - half, axis + half)
            }
            TextDecorationStyle::Double => {
                let b = (y + second).round();
                (top.min(b), top.max(b) + solid)
            }
            _ => (top, top + solid),
        };
        let mut parts = vec![(x0, x1)];
        if let Some(skip) = &run.skip {
            for (a, b) in self.ink_crossings(skip, band) {
                let grow = width.min(13.0);
                let (a, b) = ((a - grow).round(), (b + grow).round());
                parts = parts
                    .into_iter()
                    .flat_map(|(p, q)| [(p, q.min(a)), (p.max(b), q)])
                    .filter(|(p, q)| q > p)
                    .collect();
            }
        }
        let path = match deco.style {
            TextDecorationStyle::Solid => None,
            TextDecorationStyle::Double => {
                let other = (y + second).round();
                for &(a, b) in &parts {
                    let line = FRect {
                        x0: a,
                        y0: other,
                        x1: b,
                        y1: other + solid,
                    };
                    self.fill_irect(clip, line.snap(), run.color);
                }
                None
            }
            TextDecorationStyle::Dotted | TextDecorationStyle::Dashed => {
                let dotted = deco.style == TextDecorationStyle::Dotted;
                dash_path(x0, x1, top, width, dotted)
            }
            TextDecorationStyle::Wavy => {
                let mut pb = PathBuilder::new();
                pb.move_to(x0, axis);
                let mut x = x0;
                while x < x1 && x - x0 < 1.0e5 {
                    pb.cubic_to(
                        x + step,
                        axis + reach,
                        x + step,
                        axis - reach,
                        x + 2.0 * step,
                        axis,
                    );
                    x += 2.0 * step;
                }
                let stroke = Stroke {
                    width,
                    ..Stroke::default()
                };
                pb.finish().and_then(|p| p.stroke(&stroke, 1.0))
            }
        };
        for (a, b) in parts {
            let part = FRect {
                x0: a,
                y0: top,
                x1: b,
                y1: top + solid,
            };
            let Some(path) = &path else {
                self.fill_irect(clip, part.snap(), run.color);
                continue;
            };
            let column = IRect {
                x0: a as i32,
                x1: b as i32,
                ..self.window
            };
            let id = self.next_id;
            self.next_id = self.next_id.wrapping_add(1).max(1);
            let cut = Clip {
                rect: clip.rect.intersect(column),
                geo: clip.geo.intersect(column),
                id,
                ..clip
            };
            if !cut.rect.is_empty() {
                self.fill_path(cut, path, FillRule::Winding, run.color);
            }
        }
    }

    /// Per glyph of `run`, the horizontal extent of its ink within the
    /// device rows `band`.
    fn ink_crossings(&mut self, run: &GlyphRun, band: (f32, f32)) -> Vec<(f32, f32)> {
        let size = run.font_size * self.scale;
        if !size.is_finite() || size <= 0.0 {
            return Vec::new();
        }
        let (y0, y1) = (clamp_i32(band.0.floor()), clamp_i32(band.1.ceil()));
        let mut out = Vec::new();
        for g in &run.glyphs {
            let px = g.x * self.scale + self.ox;
            let quarter = clamp_i32((px * 4.0).round());
            let key = GlyphKey::new(g.font, g.glyph_id, size, quarter.rem_euclid(4) as u8);
            let Some(image) = self.text.rasterize_glyph(&key) else {
                continue;
            };
            let left = quarter.div_euclid(4) + image.left;
            let top = clamp_i32((g.y * self.scale + self.oy).round()) - image.top;
            let (bpp, w) = match image.format {
                GlyphFormat::Alpha => (1, image.width as usize),
                GlyphFormat::Rgba => (4, image.width as usize),
            };
            let (mut a, mut b) = (f32::INFINITY, f32::NEG_INFINITY);
            for y in y0.max(top)..y1.min(top + image.height as i32) {
                let row = (y - top) as usize * w * bpp;
                let Some(row) = image.data.get(row..row + w * bpp) else {
                    break;
                };
                let ink = |c: usize| f32::from(row[c * bpp + bpp - 1]) / 255.0;
                // An edge pixel's coverage tells where in it the outline is.
                let solid = |c: &usize| ink(*c) > 0.02;
                if let Some(c) = (0..w).find(solid) {
                    a = a.min((left + c as i32 + 1) as f32 - ink(c));
                }
                if let Some(c) = (0..w).rev().find(solid) {
                    b = b.max((left + c as i32) as f32 + ink(c));
                }
            }
            if a < b {
                out.push((a, b));
            }
        }
        out
    }

    fn image(
        &mut self,
        clip: Clip,
        rect: &Rect,
        image: &ImageRef,
        fit: ObjectFit,
        position: (LengthPercentage, LengthPercentage),
        opacity: f32,
    ) {
        if image.width == 0 || image.height == 0 || rect.is_empty() {
            return;
        }
        let tile = object_fit_rect(
            *rect,
            (image.width as f32, image.height as f32),
            fit,
            position,
        );
        let tiling = ImageTiling {
            area: *rect,
            tile,
            repeat_x: false,
            repeat_y: false,
        };
        self.tiled_image(clip, image, &tiling, opacity);
    }

    /// A media element's surface: the poster until playback starts or the
    /// position moves (and without a frame), else the current frame, fitted into `rect` by `fit`/`position`; then the native
    /// controls bar if requested. Frames are fitted at draw time (their
    /// resolution may change without a relayout).
    #[allow(clippy::too_many_arguments)]
    fn video(
        &mut self,
        clip: Clip,
        rect: &Rect,
        surface: &VideoSurfaceRef,
        poster: Option<&ImageRef>,
        fit: ObjectFit,
        position: (LengthPercentage, LengthPercentage),
        opacity: f32,
        controls: ControlsBar,
    ) {
        if rect.is_empty() || !opacity.is_finite() || opacity <= 0.0 {
            return;
        }
        // (Whoever asks a surface for its picture says that somebody looks:
        // a decoder would run for a video far below the screen.)
        if self.map(rect).bounds().intersect(clip.rect).is_empty() {
            return;
        }
        if surface.is_away() {
            self.empty_seat(clip, rect, opacity);
            if controls != ControlsBar::None {
                self.video_controls(clip, rect, controls, &surface.controls(), opacity);
            }
            return;
        }
        let fitted = |(width, height): (u32, u32)| {
            object_fit_rect(*rect, (width as f32, height as f32), fit, position)
        };
        let still = poster.filter(|_| surface.untouched());
        if still.is_none() && self.moving_picture(clip, rect, surface, fit, position, opacity) {
            if controls != ControlsBar::None {
                self.video_controls(clip, rect, controls, &surface.controls(), opacity);
            }
            return;
        }
        let frame = match still {
            Some(poster) => Some(ImageRef::clone(poster)),
            None => {
                if let Some(size) = surface.video_size() {
                    let shown = self.map(&fitted(size));
                    surface.shown_at(shown.width().ceil() as u32, shown.height().ceil() as u32);
                }
                surface.current_frame()
            }
        };
        // (A frame may have fewer pixels than the video, or not square ones.)
        let natural = surface
            .video_size()
            .filter(|_| still.is_none() && frame.is_some());
        if let Some(image) = frame.or_else(|| poster.cloned())
            && image.width > 0
            && image.height > 0
        {
            let tile = fitted(natural.unwrap_or((image.width, image.height)));
            let tiling = ImageTiling {
                area: *rect,
                tile,
                repeat_x: false,
                repeat_y: false,
            };
            self.tiled_image(clip, &image, &tiling, opacity);
        } else if self.bare {
            // (Its frame went away after it was counted on.)
            self.rect(clip, rect, Color::BLACK, &CornerRadii::ZERO);
        }
        if controls != ControlsBar::None {
            self.video_controls(clip, rect, controls, &surface.controls(), opacity);
        }
    }

    /// Have the surface of a video draw what shows of its picture into the
    /// pixmap itself. `false`: it does not.
    #[allow(clippy::too_many_arguments)]
    fn moving_picture(
        &mut self,
        clip: Clip,
        rect: &Rect,
        surface: &VideoSurfaceRef,
        fit: ObjectFit,
        position: (LengthPercentage, LengthPercentage),
        opacity: f32,
    ) -> bool {
        let Some(size) = surface.video_size() else {
            return false;
        };
        let here = Space {
            scale: self.scale,
            scrolled: (self.ox, self.oy),
            fixed: (self.ox, self.oy),
            depth: 0,
        };
        let (picture, shown) = here.picture(rect, size, fit, position);
        let shown = shown.snap();
        let area = shown.intersect(clip.rect);
        if area.is_empty() {
            // Beside the picture nothing of it is needed, least of all an
            // image: a frame is drawn in parts, and these are its bars.
            return surface.has_frame();
        }
        let straight = match opacity >= 1.0 {
            true => self.uncut_rows(clip, shown).intersect(area),
            false => IRect {
                y1: area.y0,
                ..area
            },
        };
        let rest = if straight.is_empty() {
            [area, straight]
        } else {
            let stride = self.pixmap.width() as usize;
            let bytes = self.pixmap.data_mut();
            let order = PixelOrder::Rgba;
            if !draw_picture(surface, &picture, straight, order, bytes, stride, (0, 0)) {
                return false;
            }
            let (y0, y1) = (straight.y0, straight.y1);
            [IRect { y1: y0, ..area }, IRect { y0: y1, ..area }]
        };
        // What a rounded clip cuts, or shows through: from a picture of it as
        // large as it is shown.
        const ROWS: i32 = 64;
        let mut pixels = Vec::new();
        for part in rest.into_iter().filter(|part| !part.is_empty()) {
            for y0 in (part.y0..part.y1).step_by(ROWS as usize) {
                let y1 = (y0 + ROWS).min(part.y1);
                let part = IRect { y0, y1, ..part };
                let (w, h) = ((part.x1 - part.x0) as usize, (y1 - y0) as usize);
                pixels.resize(w * h * 4, 0);
                let at = (part.x0 as usize, y0 as usize);
                let order = PixelOrder::Rgba;
                if !draw_picture(surface, &picture, part, order, &mut pixels, w, at) {
                    return false;
                }
                self.lay_over(clip, part, &pixels, opacity);
            }
        }
        true
    }

    /// Where a video would be that has a window of its own: black, with the
    /// sign for that.
    fn empty_seat(&mut self, clip: Clip, rect: &Rect, opacity: f32) {
        let alpha = |a: f32| (a * opacity.min(1.0)).round() as u8;
        let black = Color::rgba(0, 0, 0, alpha(255.0));
        self.rect(clip, rect, black, &CornerRadii::ZERO);
        let ink = Color::rgba(255, 255, 255, alpha(140.0));
        let scale = (rect.width.min(rect.height) / 8.0 / 10.0).clamp(1.0, 4.0);
        let (cx, cy) = (rect.x + rect.width * 0.5, rect.y + rect.height * 0.5);
        self.picture_sign(clip, (cx, cy), scale, ink);
    }

    /// A frame with a small one in its corner.
    fn picture_sign(&mut self, clip: Clip, (cx, cy): (f32, f32), scale: f32, ink: Color) {
        for (x, y, w, h) in [
            (-9.0, -7.0, 18.0, 2.0),
            (-9.0, 5.0, 18.0, 2.0),
            (-9.0, -5.0, 2.0, 10.0),
            (7.0, -5.0, 2.0, 10.0),
            (0.0, -1.0, 5.0, 4.0),
        ] {
            let part = Rect::new(cx + x * scale, cy + y * scale, w * scale, h * scale);
            self.rect(clip, &part, ink, &CornerRadii::ZERO);
        }
    }

    /// `label` in the middle of `rect`.
    fn bar_label(&mut self, clip: Clip, rect: &Rect, label: &str, ink: Color) {
        let size = lumen_common::media::CONTROLS_FONT;
        let font = FontDescriptor {
            families: [FontFamily::SystemUi, FontFamily::SansSerif].into(),
            size,
            weight: FontWeight::NORMAL,
            style: FontStyle::Normal,
            scope: FontScope::NONE,
            script: Default::default(),
            settings: None,
            spaced: false,
        };
        let shaped = self.text.shape(label, &font);
        let mut x = rect.x + (rect.width - shaped.width) * 0.5;
        // (Digits stand between the baseline and about 0.7 em.)
        let y = rect.y + rect.height * 0.5 + size * 0.35;
        let mut glyphs = Vec::with_capacity(shaped.glyphs.len());
        for g in &shaped.glyphs {
            glyphs.push(PositionedGlyph {
                font: g.font,
                glyph_id: g.glyph_id,
                cluster: g.cluster as u16,
                x: x + g.x_offset,
                y: y + g.y_offset,
            });
            x += g.x_advance;
        }
        self.glyphs(clip, ink, size, &glyphs);
    }

    /// The native controls bar of a media element: a translucent bar with a
    /// play/pause button, the progress track, a volume slider, a mute and a
    /// fullscreen button (geometry from
    /// [`lumen_common::media::controls_layout`]).
    fn video_controls(
        &mut self,
        clip: Clip,
        content: &Rect,
        bar: ControlsBar,
        state: &ControlsState,
        opacity: f32,
    ) {
        let l = lumen_common::media::controls_layout(*content, bar, state.duration);
        if l.bar.is_empty() {
            return;
        }
        let op = opacity.clamp(0.0, 1.0);
        let alpha = |a: f32| (a * op).round().clamp(0.0, 255.0) as u8;
        self.rect(
            clip,
            &l.bar,
            Color::rgba(0, 0, 0, alpha(150.0)),
            &CornerRadii::ZERO,
        );
        let dim = Color::rgba(255, 255, 255, alpha(110.0));
        let white = match state.idle {
            true => dim,
            false => Color::rgba(255, 255, 255, alpha(235.0)),
        };
        // The progress and volume sliders, filled up to their value.
        let played = if state.duration.is_finite() && state.duration > 0.0 {
            (state.position / state.duration).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let loud = if state.muted || state.idle {
            0.0
        } else {
            state.volume.clamp(0.0, 1.0) as f32
        };
        for (slider, fraction) in [(l.track, played), (l.volume, loud)] {
            let cy = slider.y + slider.height * 0.5;
            let track = Rect::new(slider.x, cy - 1.5, slider.width, 3.0);
            if track.width <= 0.0 {
                continue;
            }
            self.rect(clip, &track, dim, &CornerRadii::ZERO);
            let filled = Rect::new(track.x, track.y, track.width * fraction, track.height);
            if filled.width > 0.0 {
                self.rect(clip, &filled, white, &CornerRadii::ZERO);
            }
            if state.idle {
                continue;
            }
            let knob = Rect::new(track.x + track.width * fraction - 3.0, cy - 3.0, 6.0, 6.0);
            self.rect(clip, &knob, white, &CornerRadii::uniform(3.0));
        }
        if !l.time.is_empty() {
            self.bar_label(clip, &l.time, &state.time(), white);
        }
        if !l.speed.is_empty() {
            self.bar_label(clip, &l.speed, &state.speed(), white);
        }
        // Fullscreen glyph: the four corners of a frame.
        if !l.fullscreen.is_empty() {
            let r = l.fullscreen;
            let (arm, thick, half) = (4.0, 2.0, 7.0);
            let (cx, cy) = (r.x + r.width * 0.5, r.y + r.height * 0.5);
            for (sx, sy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let edge =
                    |c: f32, s: f32, len: f32| if s < 0.0 { c - half } else { c + half - len };
                let across = Rect::new(edge(cx, sx, arm), edge(cy, sy, thick), arm, thick);
                let down = Rect::new(edge(cx, sx, thick), edge(cy, sy, arm), thick, arm);
                self.rect(clip, &across, white, &CornerRadii::ZERO);
                self.rect(clip, &down, white, &CornerRadii::ZERO);
            }
        }
        if !l.picture.is_empty() {
            let r = l.picture;
            let at = (r.x + r.width * 0.5, r.y + r.height * 0.5);
            self.picture_sign(clip, at, 1.0, white);
        }
        // Caption glyph: a box with two lines of text, underlined while on.
        if !l.captions.is_empty() {
            let r = l.captions;
            let (cx, cy) = (r.x + r.width * 0.5, r.y + r.height * 0.5);
            let ink = if state.captions { white } else { dim };
            for part in [
                Rect::new(cx - 9.0, cy - 7.0, 18.0, 2.0),
                Rect::new(cx - 9.0, cy + 5.0, 18.0, 2.0),
                Rect::new(cx - 9.0, cy - 5.0, 2.0, 10.0),
                Rect::new(cx + 7.0, cy - 5.0, 2.0, 10.0),
                Rect::new(cx - 5.0, cy - 2.0, 4.0, 2.0),
                Rect::new(cx + 1.0, cy - 2.0, 4.0, 2.0),
                Rect::new(cx - 5.0, cy + 1.0, 10.0, 2.0),
            ] {
                self.rect(clip, &part, ink, &CornerRadii::ZERO);
            }
            if state.captions {
                let under = Rect::new(cx - 9.0, cy + 9.0, 18.0, 2.0);
                self.rect(clip, &under, white, &CornerRadii::ZERO);
            }
        }
        // The control with the keyboard focus.
        if let Some(r) = state
            .focused
            .map(|p: MediaPart| l.part(p))
            .filter(|r| !r.is_empty())
        {
            let r = Rect::new(r.x + 2.0, r.y + 2.0, r.width - 4.0, r.height - 4.0);
            for side in [
                Rect::new(r.x, r.y, r.width, 2.0),
                Rect::new(r.x, r.max_y() - 2.0, r.width, 2.0),
                Rect::new(r.x, r.y + 2.0, 2.0, r.height - 4.0),
                Rect::new(r.max_x() - 2.0, r.y + 2.0, 2.0, r.height - 4.0),
            ] {
                self.rect(clip, &side, white, &CornerRadii::ZERO);
            }
        }
        // Play/pause glyph.
        let p = self.map(&l.play);
        let (cx, cy) = (p.x0 + p.width() * 0.5, p.y0 + p.height() * 0.5);
        let s = (p.width().min(p.height()) * 0.22).max(1.0);
        let mut pb = PathBuilder::new();
        if state.paused {
            pb.move_to(cx - s * 0.55, cy - s);
            pb.line_to(cx + s, cy);
            pb.line_to(cx - s * 0.55, cy + s);
            pb.close();
        } else if let (Some(a), Some(b)) = (
            tiny_skia::Rect::from_ltrb(cx - s, cy - s, cx - s * 0.25, cy + s),
            tiny_skia::Rect::from_ltrb(cx + s * 0.25, cy - s, cx + s, cy + s),
        ) {
            pb.push_rect(a);
            pb.push_rect(b);
        }
        if let Some(path) = pb.finish() {
            self.fill_path(clip, &path, FillRule::Winding, white);
        }
        // Speaker glyph, and a slash when muted.
        let m = self.map(&l.mute);
        let (mx, my) = (m.x0 + m.width() * 0.5, m.y0 + m.height() * 0.5);
        let g = (m.width().min(m.height()) * 0.2).max(1.0);
        let mut pb = PathBuilder::new();
        if let Some(box_rect) =
            tiny_skia::Rect::from_ltrb(mx - g * 1.4, my - g * 0.6, mx - g * 0.4, my + g * 0.6)
        {
            pb.push_rect(box_rect);
        }
        pb.move_to(mx - g * 0.4, my - g * 0.6);
        pb.line_to(mx + g * 0.4, my - g * 1.2);
        pb.line_to(mx + g * 0.4, my + g * 1.2);
        pb.line_to(mx - g * 0.4, my + g * 0.6);
        pb.close();
        if let Some(path) = pb.finish() {
            self.fill_path(clip, &path, FillRule::Winding, white);
        }
        if state.muted {
            let mut pb = PathBuilder::new();
            pb.move_to(mx + g * 0.2, my + g * 1.2);
            pb.line_to(mx + g * 1.4, my - g * 1.2);
            if let Some(line) = pb.finish().and_then(|p| {
                let stroke = Stroke {
                    width: (g * 0.45).max(1.0),
                    line_cap: LineCap::Round,
                    ..Stroke::default()
                };
                p.stroke(&stroke, 1.0)
            }) {
                self.fill_path(clip, &line, FillRule::Winding, white);
            }
        }
    }

    /// `image` stretched over `tiling.tile`, repeated as flagged, inside
    /// `tiling.area`: one rect fill with a pattern shader.
    fn tiled_image(&mut self, clip: Clip, image: &ImageRef, tiling: &ImageTiling, opacity: f32) {
        if tiling.area.is_empty()
            || tiling.tile.is_empty()
            || image.width == 0
            || image.height == 0
            || opacity.is_nan()
            || opacity <= 0.0
        {
            return;
        }
        let opacity = opacity.min(1.0);
        let r = self.map(&tiling.tile);
        let mut fill = self.map(&tiling.area);
        if !tiling.repeat_x {
            fill.x0 = fill.x0.max(r.x0);
            fill.x1 = fill.x1.min(r.x1);
        }
        if !tiling.repeat_y {
            fill.y0 = fill.y0.max(r.y0);
            fill.y1 = fill.y1.min(r.y1);
        }
        if fill.width() <= 0.0 || fill.height() <= 0.0 {
            return;
        }
        let area = fill.snap().intersect(clip.rect);
        let Some(area_rect) = area.to_rect() else {
            return;
        };
        let once = !tiling.repeat_x && !tiling.repeat_y;
        let part = once
            .then(|| ImagePixels::visible_part(image, &r, area, self.vectors))
            .flatten();
        let whole = || ImagePixels::new(image, r.width(), r.height(), self.vectors);
        let Some(pixels) = part.or_else(whole) else {
            return;
        };
        let Some(src) = PixmapRef::from_bytes(pixels.bytes(), pixels.width, pixels.height) else {
            return;
        };
        let ([part_x, part_y], [width, height]) = pixels
            .part
            .unwrap_or(([0, 0], [pixels.width, pixels.height]));
        let sx = r.width() / width as f32;
        let sy = r.height() / height as f32;
        let aligned = (sx - 1.0).abs() < 1e-4
            && (sy - 1.0).abs() < 1e-4
            && (r.x0 - r.x0.round()).abs() < 1e-3
            && (r.y0 - r.y0.round()).abs() < 1e-3;
        let quality = if aligned {
            FilterQuality::Nearest
        } else {
            FilterQuality::Bilinear
        };
        // (One tile that covers everything does not repeat.)
        let inside = fill.x0 >= r.x0 - 0.01
            && fill.x1 <= r.x1 + 0.01
            && fill.y0 >= r.y0 - 0.01
            && fill.y1 <= r.y1 + 0.01;
        let spread = if !inside {
            SpreadMode::Repeat
        } else {
            SpreadMode::Pad
        };
        let (x0, y0) = (r.x0 + part_x as f32 * sx, r.y0 + part_y as f32 * sy);
        if sx > 0.0 && sy > 0.0 {
            // Rounded clips cut few of its rows.
            let nearest = aligned || (sx, sy) == (1.0, 1.0);
            let placed = crate::scale::Placed {
                x0,
                y0,
                sx,
                sy,
                nearest,
                repeat: spread == SpreadMode::Repeat,
            };
            let straight = self.uncut_rows(clip, fill.snap()).intersect(area);
            let size = (pixels.width as usize, pixels.height as usize);
            self.upright(clip, area, straight, pixels.bytes(), size, placed, opacity);
            return;
        }
        let paint = image_paint(src, spread, quality, opacity, [sx, sy, x0, y0]);
        self.fill_rect(clip, area, area_rect, &paint);
    }

    /// Draw the premultiplied `pixels` into `area`, of whose rows no clip cuts
    /// `straight`.
    #[allow(clippy::too_many_arguments)]
    fn upright(
        &mut self,
        clip: Clip,
        area: IRect,
        straight: IRect,
        pixels: &[u8],
        size: (usize, usize),
        placed: crate::scale::Placed,
        opacity: f32,
    ) {
        let (y0, y1) = match straight.is_empty() {
            true => (area.y1, area.y1),
            false => (straight.y0, straight.y1),
        };
        for (part, cut) in [
            (IRect { y1: y0, ..area }, true),
            (straight, false),
            (IRect { y0: y1, ..area }, true),
        ] {
            if part.is_empty() || (cut && !self.ensure_mask(clip)) {
                continue;
            }
            // (It covers the rows of the clip, which `part` lies in.)
            let cover = self.mask.as_ref().filter(|_| cut);
            let cover = cover.map(|mask| crate::scale::Cover {
                mask: mask.data(),
                top: self.mask_y0,
            });
            let part = crate::scale::Area {
                x: part.x0 as usize..part.x1 as usize,
                y: part.y0 as usize..part.y1 as usize,
                width: self.pixmap.width() as usize,
            };
            let dst = self.pixmap.data_mut();
            crate::scale::draw(dst, &part, pixels, size, placed, opacity, cover);
        }
    }

    /// The rows of `area` that no rounded clip cuts: most of a picture with
    /// rounded corners (empty: too few to bother). The same whatever part of
    /// the window is drawn.
    fn uncut_rows(&self, clip: Clip, area: IRect) -> IRect {
        let area = area.intersect(clip.geo).intersect(self.window);
        if !self.shape_clipped(clip, area) {
            return area;
        }
        let rows = |cut: i32| IRect {
            y0: area.y0 + cut,
            y1: area.y1 - cut,
            ..area
        };
        let half = (area.y1 - area.y0) / 2;
        for cut in [4, 8, 16, 32, 64] {
            if cut >= half {
                break;
            }
            if !self.shape_clipped(clip, rows(cut)) {
                return rows(cut);
            }
        }
        rows(half)
    }

    /// A background gradient layer: a linear or radial gradient shader over
    /// the layer's tile, filling its area (clipped to the tile on
    /// non-repeating axes). Repeating gradients repeat the stop pattern.
    fn gradient(&mut self, clip: Clip, tiling: &ImageTiling, layer: &GradientLayer, opacity: f32) {
        if tiling.area.is_empty()
            || tiling.tile.is_empty()
            || !opacity.is_finite()
            || opacity <= 0.0
        {
            return;
        }
        let opacity = opacity.min(1.0);
        let r = self.map(&tiling.tile);
        let mut fill = self.map(&tiling.area);
        if !tiling.repeat_x {
            fill.x0 = fill.x0.max(r.x0);
            fill.x1 = fill.x1.min(r.x1);
        }
        if !tiling.repeat_y {
            fill.y0 = fill.y0.max(r.y0);
            fill.y1 = fill.y1.min(r.y1);
        }
        if fill.width() <= 0.0 || fill.height() <= 0.0 {
            return;
        }
        let area = fill.snap().intersect(clip.rect);
        let Some(area_rect) = area.to_rect() else {
            return;
        };
        // Tiles that repeat inside the area: one is rendered and repeated.
        let repeats = (tiling.repeat_x && (fill.x0 < r.x0 - 0.01 || fill.x1 > r.x1 + 0.01))
            || (tiling.repeat_y && (fill.y0 < r.y0 - 0.01 || fill.y1 > r.y1 + 0.01));
        if repeats {
            self.gradient_tiles(clip, r, area, area_rect, layer, opacity);
            return;
        }
        let own = own_size(layer, self.scale);
        let Some(shader) = gradient_shader(&layer.gradient, r, own, self.scale, opacity) else {
            return;
        };
        let paint = Paint {
            shader,
            anti_alias: false,
            ..Paint::default()
        };
        if self.along_an_axis(clip, area, r, layer, &paint) {
            return;
        }
        self.fill_rect(clip, area, area_rect, &paint);
    }

    /// Draw a gradient straight down or across: one column or row of it says
    /// everything. `false`: it is none.
    fn along_an_axis(
        &mut self,
        clip: Clip,
        area: IRect,
        tile: FRect,
        layer: &GradientLayer,
        paint: &Paint<'_>,
    ) -> bool {
        let GradientKind::Linear(direction) = &layer.gradient.kind else {
            return false;
        };
        let angle = linear_angle(direction, tile.width(), tile.height());
        let down = angle % 180.0 == 0.0;
        if !down && angle != 90.0 && angle != 270.0 {
            return false;
        }
        // (In the pixels of the window, so that every part of it gives the
        // same.)
        let (len, from, to) = match down {
            true => (self.pixmap.height(), area.y0, area.y1),
            false => (self.pixmap.width(), area.x0, area.x1),
        };
        let (w, h) = if down { (1, len) } else { (len, 1) };
        let strip = match down {
            true => tiny_skia::Rect::from_ltrb(0.0, from as f32, 1.0, to as f32),
            false => tiny_skia::Rect::from_ltrb(from as f32, 0.0, to as f32, 1.0),
        };
        let (Some(mut line), Some(strip)) = (tiny_skia::Pixmap::new(w, h), strip) else {
            return false;
        };
        line.fill_rect(strip, paint, Transform::identity(), None);
        let wide = (self.pixmap.width().max(self.pixmap.height()) + 1) as f32;
        let placed = crate::scale::Placed {
            x0: 0.0,
            y0: 0.0,
            sx: if down { wide } else { 1.0 },
            sy: if down { 1.0 } else { wide },
            nearest: true,
            repeat: false,
        };
        let straight = self.uncut_rows(clip, area);
        let size = (w as usize, h as usize);
        self.upright(clip, area, straight, line.data(), size, placed, 1.0);
        true
    }

    /// Fill `area` with tiles of the gradient `layer` the size of `tile`.
    fn gradient_tiles(
        &mut self,
        clip: Clip,
        tile: FRect,
        area: IRect,
        area_rect: tiny_skia::Rect,
        layer: &GradientLayer,
        opacity: f32,
    ) {
        let (w, h) = (tile.width(), tile.height());
        // Whole pixels; the pattern is stretched to the exact tile size.
        let (pw, ph) = (w.round().max(1.0), h.round().max(1.0));
        if pw * ph > (16 << 20) as f32 {
            return;
        }
        let local = FRect {
            x0: 0.0,
            y0: 0.0,
            x1: pw,
            y1: ph,
        };
        let (Some(shader), Some(mut pixmap), Some(full)) = (
            gradient_shader(
                &layer.gradient,
                local,
                own_size(layer, self.scale),
                self.scale,
                opacity,
            ),
            tiny_skia::Pixmap::new(pw as u32, ph as u32),
            tiny_skia::Rect::from_xywh(0.0, 0.0, pw, ph),
        ) else {
            return;
        };
        let fill = Paint {
            shader,
            anti_alias: false,
            ..Paint::default()
        };
        pixmap.fill_rect(full, &fill, Transform::identity(), None);
        let exact = (w - pw).abs() < 1e-3 && (h - ph).abs() < 1e-3;
        let (x, y) = if exact {
            (tile.x0.round(), tile.y0.round())
        } else {
            (tile.x0, tile.y0)
        };
        let quality = if exact {
            FilterQuality::Nearest
        } else {
            FilterQuality::Bilinear
        };
        let paint = Paint {
            shader: Pattern::new(
                pixmap.as_ref(),
                SpreadMode::Repeat,
                quality,
                1.0,
                Transform::from_row(w / pw, 0.0, 0.0, h / ph, x, y),
            ),
            anti_alias: false,
            ..Paint::default()
        };
        self.fill_rect(clip, area, area_rect, &paint);
    }

    /// Multiply the clip by the alpha of `gradient` painted into the tiles
    /// of `tiling` (`mask-image: linear-gradient(…)`), like
    /// [`Self::push_mask`] with the gradient rendered as the image. Only the
    /// visible part is rendered when one tile covers it; a repeated tile is
    /// rendered once and repeated by the mask.
    fn push_gradient_mask(&mut self, gradient: &Arc<Gradient>, tiling: &ImageTiling) {
        let parent = self.clip();
        let tile = self.map(&tiling.tile);
        let mut area = self.map(&tiling.area);
        if !tiling.repeat_x {
            area.x0 = area.x0.max(tile.x0);
            area.x1 = area.x1.min(tile.x1);
        }
        if !tiling.repeat_y {
            area.y0 = area.y0.max(tile.y0);
            area.y1 = area.y1.min(tile.y1);
        }
        let visible = parent.rect.intersect(area.snap());
        if gradient.stops.iter().all(|s| s.color.a == 255) {
            // Nothing but a clip.
            self.clips.push(Clip {
                rect: visible,
                geo: parent.geo.intersect(area.snap()),
                ..parent
            });
            return;
        }
        let repeats = (tiling.repeat_x && (area.x0 < tile.x0 || area.x1 > tile.x1))
            || (tiling.repeat_y && (area.y0 < tile.y0 || area.y1 > tile.y1));
        // The rendered rectangle: the whole tile when it repeats, else the
        // visible part of it.
        let target = if repeats {
            tile
        } else {
            FRect {
                x0: visible.x0 as f32,
                y0: visible.y0 as f32,
                x1: visible.x1 as f32,
                y1: visible.y1 as f32,
            }
        };
        let (w, h) = (target.width().ceil(), target.height().ceil());
        let pixels = (!visible.is_empty() && w >= 1.0 && h >= 1.0)
            .then(|| {
                let (w, h) = (w as u32, h as u32);
                let local = FRect {
                    x0: tile.x0 - target.x0,
                    y0: tile.y0 - target.y0,
                    x1: tile.x1 - target.x0,
                    y1: tile.y1 - target.y0,
                };
                let scale = self.scale;
                let render = || {
                    let shader = gradient_shader(gradient, local, None, scale, 1.0)?;
                    let mut pixmap = tiny_skia::Pixmap::new(w, h)?;
                    pixmap.fill_rect(
                        tiny_skia::Rect::from_xywh(0.0, 0.0, w as f32, h as f32)?,
                        &Paint {
                            shader,
                            anti_alias: false,
                            ..Paint::default()
                        },
                        Transform::identity(),
                        None,
                    );
                    Some(pixmap.take().into())
                };
                let place = [local.x0, local.y0, local.x1, local.y1, scale];
                let pixels = self.vectors.gradient(gradient, place, (w, h), render)?;
                Some(ImagePixels {
                    data: PixelData::Rendered(pixels),
                    width: w,
                    height: h,
                    part: None,
                })
            })
            .flatten();
        let Some(pixels) = pixels else {
            let nothing = IRect {
                x0: 0,
                y0: 0,
                x1: 0,
                y1: 0,
            };
            self.clips.push(Clip {
                rect: nothing,
                geo: nothing,
                ..parent
            });
            return;
        };
        self.shapes.truncate(parent.shapes as usize);
        self.shapes.push(ClipShape::Image(ImageMask {
            pixels,
            // One pixel per device px.
            tile: FRect {
                x1: target.x0 + w,
                y1: target.y0 + h,
                ..target
            },
            repeat_x: repeats && tiling.repeat_x,
            repeat_y: repeats && tiling.repeat_y,
        }));
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.clips.push(Clip {
            rect: visible,
            geo: parent.geo.intersect(area.snap()),
            shapes: parent.shapes + 1,
            id,
        });
    }
}

/// Dashes (`dotted`: dots) of a decoration line from `x0` to `x1` whose top
/// edge is `top`, spaced to end with a whole one (Blink's
/// `StyledStrokeData`).
fn dash_path(x0: f32, x1: f32, top: f32, width: f32, dotted: bool) -> Option<Path> {
    let w = width.round();
    let len = x1 - x0;
    let axis = top + (width / 2.0).floor() + if w % 2.0 == 1.0 { 0.5 } else { 0.0 };
    let (dash, gap) = match (dotted, w >= 3.0) {
        (true, _) => (w, w),
        (false, true) => (2.0 * w, w),
        (false, false) => (3.0 * w, 2.0 * w),
    };
    let least = ((len + gap) / (dash + gap)).floor();
    let spacing = |n: f32| (len - n * dash) / (n - 1.0);
    let (wide, tight) = (spacing(least), spacing(least + 1.0));
    // Small dots are squares a dot apart, wherever the last one ends up.
    let gap = if dotted && w <= 3.0 {
        gap
    } else if tight <= 0.0 || (wide - gap).abs() < (tight - gap).abs() {
        wide
    } else {
        tight
    };
    // A line shorter than two dashes is one dash.
    let period = if gap.is_finite() && gap > 0.0 {
        dash + gap
    } else {
        f32::INFINITY
    };
    let mut pb = PathBuilder::new();
    let mut x = x0;
    while x < x1 - 0.01 && x - x0 < 1.0e5 {
        if dotted && w > 3.0 {
            pb.push_circle(x + dash / 2.0, axis, width / 2.0);
        } else if let Some(r) = tiny_skia::Rect::from_ltrb(
            x,
            axis - width / 2.0,
            (x + dash).min(x1),
            axis + width / 2.0,
        ) {
            pb.push_rect(r);
        }
        x += period;
    }
    pb.finish()
}

/// The size in device px a gradient `layer` was given in CSS px: the image
/// its tile shows stretched (`border-image` parts, scaled boxes).
fn own_size(layer: &GradientLayer, scale: f32) -> Option<(f32, f32)> {
    match layer.geometry.size {
        LayerSize::Explicit(LengthPercentageAuto::Px(w), LengthPercentageAuto::Px(h))
            if w > 0.0 && h > 0.0 =>
        {
            Some((w * scale, h * scale))
        }
        _ => None,
    }
}

/// The shader painting gradient `g` into tile `r` (device px), its stops'
/// alpha times `opacity`; `own`: the gradient's size when the tile
/// stretches it; `scale`: device px per CSS px. `None` when it paints
/// nothing.
fn gradient_shader(
    g: &Gradient,
    r: FRect,
    own: Option<(f32, f32)>,
    scale: f32,
    opacity: f32,
) -> Option<tiny_skia::Shader<'static>> {
    // Beyond what pixel snapping changes.
    let stretched = |a: f32, b: f32| (a - b).abs() > 1.0f32.max(0.02 * b);
    let (r, outer) = match own {
        Some((w, h)) if stretched(r.width(), w) || stretched(r.height(), h) => (
            FRect {
                x0: 0.0,
                y0: 0.0,
                x1: w,
                y1: h,
            },
            Transform::from_row(r.width() / w, 0.0, 0.0, r.height() / h, r.x0, r.y0),
        ),
        _ => (r, Transform::identity()),
    };
    let (w, h) = (r.width().max(1.0), r.height().max(1.0));
    let mode = if g.repeating {
        SpreadMode::Repeat
    } else {
        SpreadMode::Pad
    };
    let center = |x: &LengthPercentage, y: &LengthPercentage| {
        (
            r.x0 + scaled(*x, scale).resolve(w),
            r.y0 + scaled(*y, scale).resolve(h),
        )
    };
    let shader = match &g.kind {
        GradientKind::Linear(dir) => {
            let angle = linear_angle(dir, w, h).to_radians();
            let len = (w * angle.sin().abs() + h * angle.cos().abs()).max(1e-3);
            let (cx, cy) = ((r.x0 + r.x1) * 0.5, (r.y0 + r.y1) * 0.5);
            let (dx, dy) = (angle.sin() * len * 0.5, -angle.cos() * len * 0.5);
            let stops = gradient_stops(g, len / scale, opacity);
            let (stops, from, to) = fit_stops(stops, g.repeating)?;
            let at = |t: f32| {
                tiny_skia::Point::from_xy(cx + dx * (2.0 * t - 1.0), cy + dy * (2.0 * t - 1.0))
            };
            LinearGradient::new(at(from), at(to), stops, mode, outer)
        }
        GradientKind::Radial {
            shape,
            size,
            position_x,
            position_y,
        } => {
            let (cx, cy) = center(position_x, position_y);
            let size = match size {
                RadialSize::Explicit(a, b) => {
                    RadialSize::Explicit(scaled(*a, scale), scaled(*b, scale))
                }
                s => *s,
            };
            let (rx, ry) = radial_radii(*shape, &size, cx, cy, &r, w, h);
            if !(rx > 0.0 && ry > 0.0 && rx.is_finite() && ry.is_finite()) {
                return None;
            }
            let stops = gradient_stops(g, rx / scale, opacity);
            let (stops, to) = from_zero(stops, g.repeating)?;
            // A unit circle shader mapped onto the ellipse by `transform`.
            RadialGradient::new(
                tiny_skia::Point::from_xy(0.0, 0.0),
                0.0,
                tiny_skia::Point::from_xy(0.0, 0.0),
                1.0,
                stops,
                mode,
                Transform::from_row(rx * to, 0.0, 0.0, ry * to, cx, cy).post_concat(outer),
            )
        }
        GradientKind::Conic {
            from,
            position_x,
            position_y,
        } => {
            let (cx, cy) = center(position_x, position_y);
            let stops = gradient_stops(g, 360.0, opacity);
            let stops = full_turn(stops, g.repeating);
            if stops.len() < 2 {
                return None;
            }
            // The shader's 0° points right; CSS starts at the top.
            SweepGradient::new(
                tiny_skia::Point::from_xy(0.0, 0.0),
                0.0,
                360.0,
                sk_stops(&stops),
                SpreadMode::Pad,
                Transform::from_rotate(from - 90.0)
                    .post_translate(cx, cy)
                    .post_concat(outer),
            )
        }
    }?;
    Some(shader.with_premultiplied_stops())
}

/// `l` with its lengths times `scale`.
fn scaled(l: LengthPercentage, scale: f32) -> LengthPercentage {
    match l {
        LengthPercentage::Px(v) => LengthPercentage::Px(v * scale),
        LengthPercentage::Percent(p) => LengthPercentage::Percent(p),
        LengthPercentage::Calc(c) => LengthPercentage::Calc(c.scale(scale, 1.0)),
    }
}

/// A resolved stop: position along the line (1 = its end), color.
type Stop = (f32, Color);

/// (Premultiplied, as CSS mixes them: [`gradient_shader`] says so.)
fn sk_stops(stops: &[Stop]) -> Vec<GradientStop> {
    let premultiplied = |c: Color| {
        let c = tiny_skia::Color::from_rgba8(c.r, c.g, c.b, c.a).premultiply();
        tiny_skia::Color::from_rgba(c.red(), c.green(), c.blue(), c.alpha())
    };
    let stop = |&(p, c)| Some(GradientStop::new(p, premultiplied(c)?));
    stops.iter().filter_map(stop).collect()
}

/// `a` and `b` mixed at `t`, premultiplied.
fn mix(a: Color, b: Color, t: f32) -> Color {
    let (aa, ba) = (f32::from(a.a) * (1.0 - t), f32::from(b.a) * t);
    let alpha = aa + ba;
    if alpha <= 0.0 {
        return Color::TRANSPARENT;
    }
    let ch = |x: u8, y: u8| ((f32::from(x) * aa + f32::from(y) * ba) / alpha).round() as u8;
    Color::rgba(
        ch(a.r, b.r),
        ch(a.g, b.g),
        ch(a.b, b.b),
        alpha.round() as u8,
    )
}

/// The color of ascending `stops` at `p` (padded beyond the ends).
fn color_at(stops: &[Stop], p: f32) -> Color {
    let k = stops.partition_point(|s| s.0 <= p);
    match (k.checked_sub(1).map(|i| stops[i]), stops.get(k)) {
        (Some(a), Some(b)) if b.0 > a.0 => mix(a.1, b.1, (p - a.0) / (b.0 - a.0)),
        (Some(a), _) => a.1,
        (None, Some(b)) => b.1,
        (None, None) => Color::TRANSPARENT,
    }
}

/// Stops on 0..=1 and the positions 0 and 1 stand for: the pattern itself
/// when it repeats, else the whole line extended to outlying stops.
fn fit_stops(stops: Vec<Stop>, repeating: bool) -> Option<(Vec<GradientStop>, f32, f32)> {
    let (first, last) = (stops.first()?, stops.last()?);
    let (from, to) = if repeating {
        (first.0, last.0)
    } else {
        (first.0.min(0.0), last.0.max(1.0))
    };
    if to - from < 1e-5 {
        // A pattern without length is its last color.
        let c = last.1;
        return Some((sk_stops(&[(0.0, c), (1.0, c)]), 0.0, 1.0));
    }
    let fitted: Vec<Stop> = stops
        .iter()
        .map(|&(p, c)| ((p - from) / (to - from), c))
        .collect();
    Some((sk_stops(&fitted), from, to))
}

/// Stops of a ray, which starts at 0: `(stops on 0..=1, the position 1
/// stands for)`. A repeating pattern is turned to start there.
fn from_zero(stops: Vec<Stop>, repeating: bool) -> Option<(Vec<GradientStop>, f32)> {
    let (first, last) = (*stops.first()?, *stops.last()?);
    if !repeating {
        let to = last.0.max(1.0);
        let fitted: Vec<Stop> = window(&stops, 0.0, to, 1.0 / to);
        return Some((sk_stops(&fitted), to));
    }
    let period = last.0 - first.0;
    if period < 1e-5 {
        return Some((sk_stops(&[(0.0, last.1), (1.0, last.1)]), 1.0));
    }
    let turned = repeated(&stops, period);
    Some((
        sk_stops(&window(&turned, 0.0, period, 1.0 / period)),
        period,
    ))
}

/// The stops of `stops` repeated every `period` to cover `0..=period`.
fn repeated(stops: &[Stop], period: f32) -> Vec<Stop> {
    let first = stops[0].0;
    let start = first - (first / period).ceil() * period - first;
    (0..3)
        .flat_map(|k| {
            stops
                .iter()
                .map(move |&(p, c)| (p + start + k as f32 * period, c))
        })
        .collect()
}

/// `stops` cut to `lo..=hi`, positions from 0 times `scale`.
fn window(stops: &[Stop], lo: f32, hi: f32, scale: f32) -> Vec<Stop> {
    let mut out = Vec::with_capacity(stops.len() + 2);
    if stops[0].0 != lo {
        out.push((0.0, color_at(stops, lo)));
    }
    out.extend(
        stops
            .iter()
            .filter(|s| (lo..=hi).contains(&s.0))
            .map(|&(p, c)| ((p - lo) * scale, c)),
    );
    if out.last().is_none_or(|s| s.0 < (hi - lo) * scale) {
        out.push(((hi - lo) * scale, color_at(stops, hi)));
    }
    out
}

/// Conic stops over the full turn, a repeating pattern written out.
fn full_turn(stops: Vec<Stop>, repeating: bool) -> Vec<Stop> {
    let (Some(first), Some(last)) = (stops.first(), stops.last()) else {
        return Vec::new();
    };
    let period = last.0 - first.0;
    if !repeating || period >= 1.0 && first.0 <= 0.0 {
        return window(&stops, 0.0, 1.0, 1.0);
    }
    // Finer than about a device pixel at any useful radius: its last color.
    if period < 1.0 / 2000.0 {
        return vec![(0.0, last.1), (1.0, last.1)];
    }
    let start = -(first.0 / period).ceil() * period;
    let count = (1.0 / period).ceil() as usize + 2;
    let all: Vec<Stop> = (0..count)
        .flat_map(|k| {
            stops
                .iter()
                .map(move |&(p, c)| (p + start + k as f32 * period, c))
        })
        .collect();
    window(&all, 0.0, 1.0, 1.0)
}

/// Direction of a linear gradient as CSS degrees (0 = to top, 90 = to right,
/// clockwise); corners depend on the box's aspect ratio.
fn linear_angle(dir: &LinearDirection, w: f32, h: f32) -> f32 {
    match dir {
        LinearDirection::Angle(a) => a.rem_euclid(360.0),
        LinearDirection::Corner { right, bottom } => {
            let sx = if *right { 1.0 } else { -1.0 };
            let sy = if *bottom { 1.0 } else { -1.0 };
            (sx * w).atan2(-sy * h).to_degrees().rem_euclid(360.0)
        }
    }
}

/// Horizontal and vertical radii of a radial gradient's ending shape, in
/// device px, inside tile `r` centered at (`cx`, `cy`).
fn radial_radii(
    shape: RadialShape,
    size: &RadialSize,
    cx: f32,
    cy: f32,
    r: &FRect,
    w: f32,
    h: f32,
) -> (f32, f32) {
    let (dl, dr) = (cx - r.x0, r.x1 - cx);
    let (dt, db) = (cy - r.y0, r.y1 - cy);
    if let RadialSize::Explicit(a, b) = size {
        let rx = a.resolve(w).max(0.0);
        let ry = b.resolve(h).max(0.0);
        return if shape == RadialShape::Circle {
            (rx, rx)
        } else {
            (rx, ry)
        };
    }
    let (min_x, max_x) = (dl.min(dr), dl.max(dr));
    let (min_y, max_y) = (dt.min(db), dt.max(db));
    if shape == RadialShape::Circle {
        let radius = match size {
            RadialSize::ClosestSide => min_x.min(min_y),
            RadialSize::FarthestSide => max_x.max(max_y),
            RadialSize::ClosestCorner => [(dl, dt), (dl, db), (dr, dt), (dr, db)]
                .into_iter()
                .map(|(x, y): (f32, f32)| x.hypot(y))
                .fold(f32::INFINITY, f32::min),
            RadialSize::FarthestCorner | RadialSize::Explicit(..) => {
                [(dl, dt), (dl, db), (dr, dt), (dr, db)]
                    .into_iter()
                    .map(|(x, y): (f32, f32)| x.hypot(y))
                    .fold(0.0, f32::max)
            }
        };
        return (radius, radius);
    }
    // The ellipse through that corner with the proportions of the
    // `*-side` one (CSS Images 3 §3.2.2).
    let through = |(x, y): (f32, f32), (side_x, side_y): (f32, f32)| {
        if side_x <= 0.0 || side_y <= 0.0 {
            return (side_x, side_y);
        }
        let ratio = side_x / side_y;
        let rx = x.hypot(y * ratio);
        (rx, rx / ratio)
    };
    let corner = |pick: fn(f32, f32) -> bool| -> (f32, f32) {
        let mut best = (dl, dt);
        let mut best_d = dl.hypot(dt);
        for (x, y) in [(dl, dt), (dl, db), (dr, dt), (dr, db)] {
            let d = x.hypot(y);
            if pick(d, best_d) {
                best = (x, y);
                best_d = d;
            }
        }
        best
    };
    match size {
        RadialSize::ClosestSide => (min_x, min_y),
        RadialSize::FarthestSide => (max_x, max_y),
        RadialSize::ClosestCorner => through(corner(|d, best| d < best), (min_x, min_y)),
        RadialSize::FarthestCorner | RadialSize::Explicit(..) => {
            through(corner(|d, best| d > best), (max_x, max_y))
        }
    }
}

/// The stops of `g` with resolved positions: an omitted first/last is 0/1,
/// runs of omitted interior positions are spread evenly between their
/// positioned neighbours, positions never decrease, and hints become stops.
/// `basis` is the gradient line (linear),
/// ray (radial) or turn (conic, degrees) length in the unit of the stops'
/// lengths.
fn gradient_stops(g: &Gradient, basis: f32, opacity: f32) -> Vec<Stop> {
    let n = g.stops.len();
    if n < 2 {
        return Vec::new();
    }
    let basis = basis.max(1e-3);
    let resolve = |p: LengthPercentage| match p {
        LengthPercentage::Px(v) => v / basis,
        LengthPercentage::Percent(p) => p,
        LengthPercentage::Calc(c) => c.resolve(basis) / basis,
    };
    // Stops and hints in order; a hint has no color.
    let mut items: Vec<(Option<f32>, Option<Color>)> = Vec::with_capacity(n + g.hints.len());
    let mut hints = g.hints.iter().peekable();
    for (i, s) in g.stops.iter().enumerate() {
        items.push((s.position.map(resolve), Some(s.color.with_opacity(opacity))));
        while let Some((_, p)) = hints.next_if(|h| h.0 == i) {
            items.push((Some(resolve(*p)), None));
        }
    }
    let n = items.len();
    items[0].0.get_or_insert(0.0);
    items[n - 1].0.get_or_insert(1.0);
    let mut floor = f32::NEG_INFINITY;
    for p in items.iter_mut().filter_map(|i| i.0.as_mut()) {
        *p = p.max(floor);
        floor = *p;
    }
    let mut i = 0;
    while i < n {
        if items[i].0.is_some() {
            i += 1;
            continue;
        }
        let start = i;
        while items[i].0.is_none() {
            i += 1;
        }
        let a = items[start - 1].0.unwrap_or(0.0);
        let b = items[i].0.unwrap_or(1.0);
        let count = (i - start + 1) as f32;
        for (k, item) in items[start..i].iter_mut().enumerate() {
            item.0 = Some(a + (b - a) * (k + 1) as f32 / count);
        }
    }
    let mut out: Vec<Stop> = Vec::with_capacity(n);
    for (k, &(p, c)) in items.iter().enumerate() {
        let p = p.unwrap_or(0.0);
        let Some(c) = c else {
            if let (Some(&(a, from)), Some(&(Some(b), Some(to)))) = (out.last(), items.get(k + 1)) {
                hint_stops(&mut out, (a, from), p, (b, to));
            }
            continue;
        };
        out.push((p, c));
    }
    out
}

/// The stops standing for a color hint at `at` between two stops (Blink's
/// `ReplaceColorHintsWithColorStops`).
fn hint_stops(out: &mut Vec<Stop>, from: Stop, at: f32, to: Stop) {
    let (left, right, total) = (at - from.0, to.0 - at, to.0 - from.0);
    if total <= 0.0 || (left - right).abs() < 1e-6 {
        return;
    }
    if left <= 0.0 {
        out.push((from.0, to.1));
        return;
    }
    if right <= 0.0 {
        out.push((to.0, from.1));
        return;
    }
    let mut points = [0.0f32; 9];
    if left > right {
        for (y, p) in points[..7].iter_mut().enumerate() {
            *p = from.0 + left * (7 + y) as f32 / 13.0;
        }
        points[7] = at + right / 3.0;
        points[8] = at + right * 2.0 / 3.0;
    } else {
        points[0] = from.0 + left / 3.0;
        points[1] = from.0 + left * 2.0 / 3.0;
        for (y, p) in points[2..].iter_mut().enumerate() {
            *p = at + right * y as f32 / 13.0;
        }
    }
    let power = 0.5f32.ln() / (left / total).ln();
    out.extend(points.map(|p| {
        let t = ((p - from.0) / total).powf(power);
        (p, mix(from.1, to.1, t))
    }));
}

/// Source-over blend of a glyph bitmap whose top-left is at (`x`, `y`),
/// optionally modulated by the clip `mask` (its data and first pixmap row).
fn blend_glyph(
    pixmap: &mut PixmapMut<'_>,
    clip: IRect,
    glyph: &GlyphImage,
    x: i32,
    y: i32,
    color: Color,
    mask: Option<(&[u8], usize)>,
) {
    let (gw, gh) = (glyph.width as i32, glyph.height as i32);
    let bpp = match glyph.format {
        GlyphFormat::Alpha => 1,
        GlyphFormat::Rgba => 4,
    };
    if gw <= 0 || gh <= 0 || glyph.data.len() < (gw * gh) as usize * bpp {
        return;
    }
    let area = IRect {
        x0: x,
        y0: y,
        x1: x + gw,
        y1: y + gh,
    }
    .intersect(clip);
    if area.is_empty() {
        return;
    }
    let pw = pixmap.width() as usize;
    let data = pixmap.data_mut();
    let (cr, cg, cb, ca) = (
        u32::from(color.r),
        u32::from(color.g),
        u32::from(color.b),
        u32::from(color.a),
    );
    for py in area.y0..area.y1 {
        let gy = (py - y) as usize;
        for px in area.x0..area.x1 {
            let gx = (px - x) as usize;
            let i = py as usize * pw + px as usize;
            let clip_alpha = mask.map_or(255, |(m, y0)| {
                u32::from(m[(py as usize - y0) * pw + px as usize])
            });
            if clip_alpha == 0 {
                continue;
            }
            let dst = &mut data[i * 4..i * 4 + 4];
            match glyph.format {
                GlyphFormat::Alpha => {
                    let coverage = u32::from(glyph.data[gy * gw as usize + gx]);
                    let mut a = div255(coverage * ca);
                    if clip_alpha < 255 {
                        a = div255(a * clip_alpha);
                    }
                    if a == 0 {
                        continue;
                    }
                    let inv = 255 - a;
                    dst[0] = div255(cr * a + u32::from(dst[0]) * inv) as u8;
                    dst[1] = div255(cg * a + u32::from(dst[1]) * inv) as u8;
                    dst[2] = div255(cb * a + u32::from(dst[2]) * inv) as u8;
                    dst[3] = (a + div255(u32::from(dst[3]) * inv)) as u8;
                }
                GlyphFormat::Rgba => {
                    let s = (gy * gw as usize + gx) * 4;
                    let src: [u32; 4] =
                        std::array::from_fn(|c| div255(u32::from(glyph.data[s + c]) * clip_alpha));
                    let inv = 255 - src[3].min(255);
                    for (d, s) in dst.iter_mut().zip(src) {
                        *d = (s + div255(u32::from(*d) * inv)).min(255) as u8;
                    }
                }
            }
        }
    }
}

/// `round(v / 255)` for `v <= 255 * 255 * 2`.
fn div255(v: u32) -> u32 {
    (v + 128 + ((v + 128) >> 8)) >> 8
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Top,
    Right,
    Bottom,
    Left,
}

/// The pixel band of one border side; top/bottom span the full width.
fn side_band(o: IRect, w: &Edges<i32>, side: Side) -> IRect {
    let left_top = (o.y0 + w.top).min(o.y1);
    let left_bottom = (o.y1 - w.bottom).max(left_top);
    match side {
        Side::Top => IRect {
            y1: (o.y0 + w.top).min(o.y1),
            ..o
        },
        Side::Bottom => IRect {
            y0: (o.y1 - w.bottom).max(o.y0),
            ..o
        },
        Side::Left => IRect {
            x0: o.x0,
            x1: (o.x0 + w.left).min(o.x1),
            y0: left_top,
            y1: left_bottom,
        },
        Side::Right => IRect {
            x0: (o.x1 - w.right).max(o.x0),
            x1: o.x1,
            y0: left_top,
            y1: left_bottom,
        },
    }
}

/// Start and length of a band along its side's direction.
fn band_span(band: IRect, side: Side) -> (i32, i32) {
    match side {
        Side::Top | Side::Bottom => (band.x0, band.x1 - band.x0),
        Side::Left | Side::Right => (band.y0, band.y1 - band.y0),
    }
}

/// The part of `band` between `a` and `b` along its direction.
fn band_slice(band: IRect, side: Side, a: i32, b: i32) -> IRect {
    match side {
        Side::Top | Side::Bottom => IRect {
            x0: a,
            x1: b,
            ..band
        },
        Side::Left | Side::Right => IRect {
            y0: a,
            y1: b,
            ..band
        },
    }
}

/// Outer and inner stripes of a `double` border band.
fn split_double(band: IRect, side: Side, width: i32, line: i32) -> (IRect, IRect) {
    let inner_offset = width - line;
    match side {
        Side::Top => (
            IRect {
                y1: band.y0 + line,
                ..band
            },
            IRect {
                y0: band.y0 + inner_offset,
                ..band
            },
        ),
        Side::Bottom => (
            IRect {
                y0: band.y1 - line,
                ..band
            },
            IRect {
                y1: band.y1 - inner_offset,
                ..band
            },
        ),
        Side::Left => (
            IRect {
                x1: band.x0 + line,
                ..band
            },
            IRect {
                x0: band.x0 + inner_offset,
                ..band
            },
        ),
        Side::Right => (
            IRect {
                x0: band.x1 - line,
                ..band
            },
            IRect {
                x1: band.x1 - inner_offset,
                ..band
            },
        ),
    }
}

/// Corner radii in device px, reduced per CSS (one factor for all corners)
/// so the radii along each side fit its length. Corners with a zero or
/// invalid radius on either axis are square.
fn scaled_radii(radii: &CornerRadii, scale: f32, r: &FRect) -> Radii {
    let mut out = radii.0.map(|s| {
        let (x, y) = (s.width * scale, s.height * scale);
        if x.is_finite() && y.is_finite() && x > 0.0 && y > 0.0 {
            (x, y)
        } else {
            (0.0, 0.0)
        }
    });
    let [tl, tr, br, bl] = out;
    let (w, h) = (r.width(), r.height());
    let mut f = 1.0f32;
    for (sum, len) in [
        (tl.0 + tr.0, w),
        (bl.0 + br.0, w),
        (tl.1 + bl.1, h),
        (tr.1 + br.1, h),
    ] {
        if sum > len && sum > 0.0 {
            f = f.min(len.max(0.0) / sum);
        }
    }
    if f < 1.0 {
        out = out.map(|(x, y)| (x * f, y * f));
    }
    out
}

/// Radii of the padding-edge curve inside a border of widths `w`: each axis
/// shrinks by the adjacent border width; a corner reaching zero on either
/// axis is square.
fn inner_radii(radii: &Radii, w: &EdgeSizes) -> Radii {
    let sub = |(x, y): (f32, f32), h: f32, v: f32| {
        let (x, y) = ((x - h).max(0.0), (y - v).max(0.0));
        if x > 0.0 && y > 0.0 {
            (x, y)
        } else {
            (0.0, 0.0)
        }
    };
    let [tl, tr, br, bl] = *radii;
    [
        sub(tl, w.left, w.top),
        sub(tr, w.right, w.top),
        sub(br, w.right, w.bottom),
        sub(bl, w.left, w.bottom),
    ]
}

/// Radii grown (positive `d`) or shrunk (negative) uniformly on both axes;
/// a corner reaching zero on either axis becomes square.
fn adjust_radii(radii: &Radii, d: f32) -> Radii {
    radii.map(|(x, y)| {
        let (x, y) = ((x + d).max(0.0), (y + d).max(0.0));
        if x > 0.0 && y > 0.0 {
            (x, y)
        } else {
            (0.0, 0.0)
        }
    })
}

/// Blur a coverage mask with a three-pass box blur, a close approximation of
/// a Gaussian with standard deviation `sigma` (each box has radius
/// `(sqrt(4·sigma² + 1) - 1) / 2`). Edges repeat the border value.
/// Apply CSS filter functions in order to a premultiplied RGBA buffer
/// (`w`×`h`) whose corner is `at` of the page; lengths are CSS px, scaled
/// to device px by `scale`.
pub(crate) fn apply_filters(
    buf: &mut [u8],
    w: usize,
    h: usize,
    ops: &[FilterOp],
    scale: f32,
    at: (f32, f32),
) {
    filter(buf, (w, h), ops, scale, at, false);
}

/// [`apply_filters`]; `soft`: to a layer drawn with fewer pixels for its wide
/// blur ([`softness`]).
fn filter(
    buf: &mut [u8],
    (w, h): (usize, usize),
    ops: &[FilterOp],
    scale: f32,
    at: (f32, f32),
    soft: bool,
) {
    for op in ops {
        match *op {
            FilterOp::Svg(ref f) => crate::svg_filter::apply(buf, (w, h), f, at, scale),
            // (The fewer pixels of a soft layer are such averages.)
            FilterOp::Blur(sigma) if soft => Reduced::of(1, w, h, sigma * scale).apply(buf),
            FilterOp::Blur(sigma) => {
                if sigma * scale >= 0.5 {
                    blur_rgba(buf, w, h, sigma * scale);
                }
            }
            FilterOp::DropShadow { x, y, blur, color } => {
                let mut alpha: Vec<u8> = buf.chunks_exact(4).map(|p| p[3]).collect();
                let sigma = blur * 0.5 * scale;
                if sigma >= 0.5 {
                    blur_coverage(&mut alpha, w, h, sigma);
                }
                // (Farther than the picture is large, nothing is seen of it.)
                let shift = |by: f32, side: usize| {
                    ((by * scale).round() as isize).clamp(-(side as isize), side as isize)
                };
                let (dx, dy) = (shift(x, w), shift(y, h));
                let ca = u32::from(color.a);
                for py in 0..h {
                    let sy = py as isize - dy;
                    for px in 0..w {
                        let sx = px as isize - dx;
                        let a = if sx < 0 || sy < 0 || sx >= w as isize || sy >= h as isize {
                            0
                        } else {
                            div255(u32::from(alpha[sy as usize * w + sx as usize]) * ca)
                        };
                        if a == 0 {
                            continue;
                        }
                        // The content over its shadow.
                        let p = &mut buf[(py * w + px) * 4..(py * w + px) * 4 + 4];
                        let inv = 255 - u32::from(p[3]);
                        let shadow = [
                            div255(u32::from(color.r) * a),
                            div255(u32::from(color.g) * a),
                            div255(u32::from(color.b) * a),
                            a,
                        ];
                        for k in 0..4 {
                            p[k] = (u32::from(p[k]) + div255(shadow[k] * inv)).min(255) as u8;
                        }
                    }
                }
            }
            // Applied when compositing (`composite_filter`).
            FilterOp::Blend(_) | FilterOp::Map(_) => {}
            FilterOp::Opacity(a) => {
                let a = (a.clamp(0.0, 1.0) * 255.0).round() as u32;
                for v in buf.iter_mut() {
                    *v = div255(u32::from(*v) * a) as u8;
                }
            }
            ref op => recolor_all(buf, &color_matrix(op)),
        }
    }
}

wide! {
    fn recolor_all = recolor_plain(buf: &mut [u8], matrix: &[[f32; 4]; 3]) {
        let (many, few) = buf.as_chunks_mut::<4>().0.as_chunks_mut::<8>();
        for pixels in many {
            recolor(pixels, matrix);
        }
        for pixel in few {
            recolor(std::array::from_mut(pixel), matrix);
        }
    }
}

/// The premultiplied `pixels` with the colors that `matrix` makes of theirs.
#[inline(always)]
fn recolor<const N: usize>(pixels: &mut [[u8; 4]; N], matrix: &[[f32; 4]; 3]) {
    // (Whole words and loops over all pixels, step by step: anything else
    // compilers do pixel by pixel, which takes ten times as long.)
    let words = pixels.map(u32::from_le_bytes);
    let mut from = [[0f32; N]; 4];
    for (k, channel) in from.iter_mut().enumerate() {
        for (v, word) in channel.iter_mut().zip(words) {
            *v = (word >> (8 * k) & 255) as i32 as f32;
        }
    }
    let [r, g, b, a] = from;
    let mut out = words.map(|word| word & 0xFF00_0000);
    for (k, row) in matrix.iter().enumerate() {
        for i in 0..N {
            // (Of premultiplied values only the constant part of the matrix
            // has to be multiplied.)
            let v = row[0] * r[i] + row[1] * g[i] + row[2] * b[i] + row[3] * a[i];
            let v = v.max(0.0).min(a[i]) + 0.5;
            // The whole part: what 2²³ leaves room for, rounded, less one if
            // that was up.
            const ROOM: f32 = 8_388_608.0;
            let near = v + ROOM;
            let whole = (near.to_bits() & 511) - u32::from(near - ROOM > v);
            out[i] |= whole << (8 * k);
        }
    }
    *pixels = out.map(u32::to_le_bytes);
}

wide! {
    /// Composite the premultiplied `row`, made transparent by `opacity`, onto
    /// the backdrop `back` with `mode`: `row` becomes the result.
    fn composite_row = composite_plain(row: &mut [u8], back: &[u8], opacity: u32, mode: BlendMode) {
        if let BlendMode::Multiply | BlendMode::Screen | BlendMode::Darken | BlendMode::Lighten = mode {
            if opacity < 255 {
                for v in row.iter_mut() {
                    *v = div255(u32::from(*v) * opacity) as u8;
                }
            }
            // Without a division by the alphas, and so alike for all pixels.
            match mode {
                BlendMode::Multiply => blend_row(row, back, |s, b, _| u32::from(s) * u32::from(b)),
                BlendMode::Screen => blend_row(row, back, |s, b, [sa, ba]| {
                    let (s, b) = (u32::from(s), u32::from(b));
                    s * u32::from(ba) + b * u32::from(sa) - s * b
                }),
                BlendMode::Darken => blend_row(row, back, |s, b, [sa, ba]| {
                    (u32::from(s) * u32::from(ba)).min(u32::from(b) * u32::from(sa))
                }),
                _ => blend_row(row, back, |s, b, [sa, ba]| {
                    (u32::from(s) * u32::from(ba)).max(u32::from(b) * u32::from(sa))
                }),
            }
            return;
        }
        if mode == BlendMode::Normal {
            let (many, few) = row.as_chunks_mut::<4>().0.as_chunks_mut::<8>();
            let (backs, few_backs) = back.as_chunks::<4>().0.as_chunks::<8>();
            for (row, back) in many.iter_mut().zip(backs) {
                fade_onto(row, back, opacity as u16);
            }
            for (px, back) in few.iter_mut().zip(few_backs) {
                let (px, back) = (std::array::from_mut(px), std::array::from_ref(back));
                fade_onto(px, back, opacity as u16);
            }
            return;
        }
        for (px, back) in row.chunks_exact_mut(4).zip(back.chunks_exact(4)) {
            let px: &mut [u8; 4] = px.try_into().expect("four");
            let back: [u8; 4] = back.try_into().expect("four");
            if px[3] == 0 && *px == [0; 4] {
                *px = back;
                continue;
            }
            if opacity < 255 {
                *px = px.map(|v| div255(u32::from(v) * opacity) as u8);
            }
            match mode {
                BlendMode::PlusLighter => {
                    for (v, b) in px.iter_mut().zip(back) {
                        *v = v.saturating_add(b);
                    }
                }
                _ if back[3] == 0 => {}
                _ if px[3] == 0 => *px = back,
                _ => {
                    let mut out = back;
                    blend_pixel(mode, px, &mut out);
                    *px = out;
                }
            }
        }
    }
}

/// `row` times `opacity` over `back` becomes the row.
#[inline(always)]
fn fade_onto<const N: usize>(row: &mut [[u8; 4]; N], back: &[[u8; 4]; N], opacity: u16) {
    // (In 16 bits: 255² and what rounds it fit.)
    let of = |v: u16| (v + 128 + ((v + 128) >> 8)) >> 8;
    let (mut faded, mut rest) = ([[0u16; 4]; N], [[0u16; 4]; N]);
    for (faded, &v) in faded.as_flattened_mut().iter_mut().zip(row.as_flattened()) {
        *faded = of(u16::from(v) * opacity);
    }
    for (rest, faded) in rest.iter_mut().zip(&faded) {
        *rest = [255 - faded[3]; 4];
    }
    let under = back.as_flattened().iter().zip(rest.as_flattened());
    let row = row.as_flattened_mut().iter_mut();
    for ((out, faded), (&back, rest)) in row.zip(faded.as_flattened()).zip(under) {
        *out = (faded + of(u16::from(back) * rest)).min(255) as u8;
    }
}

/// Blend `row` with the backdrop `back`; `mixed` is `αs·αb·B(Cb, Cs)` (of
/// 255²) of the premultiplied values and the two alphas.
#[inline(always)]
fn blend_row(row: &mut [u8], back: &[u8], mixed: impl Fn(u8, u8, [u8; 2]) -> u32) {
    let pixels = row.as_chunks_mut::<4>().0.iter_mut();
    for (px, back) in pixels.zip(back.as_chunks::<4>().0) {
        let (sa, ba) = (px[3], back[3]);
        *px = std::array::from_fn(|k| {
            let (s, b) = (px[k], back[k]);
            let alone = u32::from(s) * u32::from(255 - ba) + u32::from(b) * u32::from(255 - sa);
            // (No colour is more than its alpha, but for rounding.)
            div255((alone + mixed(s, b, [sa, ba])).min(255 * 255)) as u8
        });
    }
}

/// Composite premultiplied source `src` onto backdrop `dst` with `mode`
/// (Compositing and Blending §5: `Co = Cs·(1−αb) + Cb·(1−αs) +
/// αs·αb·B(Cb, Cs)` on premultiplied colors).
fn blend_pixel(mode: BlendMode, src: &[u8], dst: &mut [u8]) {
    let sa = f32::from(src[3]) / 255.0;
    let da = f32::from(dst[3]) / 255.0;
    let unpremul = |p: &[u8], a: f32| -> [f32; 3] {
        if a == 0.0 {
            [0.0; 3]
        } else {
            [0, 1, 2].map(|k| (f32::from(p[k]) / 255.0 / a).min(1.0))
        }
    };
    let (cs, cb) = (unpremul(src, sa), unpremul(dst, da));
    let mixed = blend_colors(mode, cb, cs);
    for k in 0..3 {
        let sc = f32::from(src[k]) / 255.0;
        let dc = f32::from(dst[k]) / 255.0;
        let co = sc * (1.0 - da) + dc * (1.0 - sa) + sa * da * mixed[k];
        dst[k] = (co.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    }
    dst[3] = ((sa + da - sa * da).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
}

/// `B(Cb, Cs)` of a blend mode on unpremultiplied colors.
fn blend_colors(mode: BlendMode, cb: [f32; 3], cs: [f32; 3]) -> [f32; 3] {
    let sep = |f: fn(f32, f32) -> f32| [0, 1, 2].map(|k| f(cb[k], cs[k]));
    fn hard_light(b: f32, s: f32) -> f32 {
        if s <= 0.5 {
            b * 2.0 * s
        } else {
            let s2 = 2.0 * s - 1.0;
            b + s2 - b * s2
        }
    }
    match mode {
        BlendMode::Normal => cs,
        BlendMode::Multiply => sep(|b, s| b * s),
        BlendMode::Screen => sep(|b, s| b + s - b * s),
        BlendMode::Overlay => sep(|b, s| hard_light(s, b)),
        BlendMode::Darken => sep(f32::min),
        BlendMode::Lighten => sep(f32::max),
        BlendMode::ColorDodge => sep(|b, s| {
            if b == 0.0 {
                0.0
            } else if s >= 1.0 {
                1.0
            } else {
                (b / (1.0 - s)).min(1.0)
            }
        }),
        BlendMode::ColorBurn => sep(|b, s| {
            if b >= 1.0 {
                1.0
            } else if s <= 0.0 {
                0.0
            } else {
                1.0 - ((1.0 - b) / s).min(1.0)
            }
        }),
        BlendMode::HardLight => sep(hard_light),
        BlendMode::SoftLight => sep(|b, s| {
            if s <= 0.5 {
                b - (1.0 - 2.0 * s) * b * (1.0 - b)
            } else {
                let d = if b <= 0.25 {
                    ((16.0 * b - 12.0) * b + 4.0) * b
                } else {
                    b.sqrt()
                };
                b + (2.0 * s - 1.0) * (d - b)
            }
        }),
        BlendMode::Difference => sep(|b, s| (b - s).abs()),
        BlendMode::Exclusion => sep(|b, s| b + s - 2.0 * b * s),
        BlendMode::PlusLighter => sep(|b, s| (b + s).min(1.0)),
        BlendMode::Hue => set_lum(set_sat(cs, sat(cb)), lum(cb)),
        BlendMode::Saturation => set_lum(set_sat(cb, sat(cs)), lum(cb)),
        BlendMode::Color => set_lum(cs, lum(cb)),
        BlendMode::Luminosity => set_lum(cb, lum(cs)),
    }
}

fn lum(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

fn set_lum(c: [f32; 3], l: f32) -> [f32; 3] {
    let d = l - lum(c);
    let c = c.map(|v| v + d);
    let l = lum(c);
    let n = c[0].min(c[1]).min(c[2]);
    let x = c[0].max(c[1]).max(c[2]);
    c.map(|v| {
        let mut v = v;
        if n < 0.0 && l - n != 0.0 {
            v = l + (v - l) * l / (l - n);
        }
        if x > 1.0 && x - l != 0.0 {
            v = l + (v - l) * (1.0 - l) / (x - l);
        }
        v
    })
}

fn sat(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}

fn set_sat(c: [f32; 3], s: f32) -> [f32; 3] {
    let x = c[0].max(c[1]).max(c[2]);
    let n = c[0].min(c[1]).min(c[2]);
    if x > n {
        c.map(|v| (v - n) * s / (x - n))
    } else {
        [0.0; 3]
    }
}

/// RGB rows `[r, g, b, offset]` of a color-transform filter function
/// (Filter Effects §13, on unpremultiplied colors).
pub(crate) fn color_matrix(op: &FilterOp) -> [[f32; 4]; 3] {
    match *op {
        FilterOp::Grayscale(a) => {
            let a = 1.0 - a;
            [
                [
                    0.2126 + 0.7874 * a,
                    0.7152 - 0.7152 * a,
                    0.0722 - 0.0722 * a,
                    0.0,
                ],
                [
                    0.2126 - 0.2126 * a,
                    0.7152 + 0.2848 * a,
                    0.0722 - 0.0722 * a,
                    0.0,
                ],
                [
                    0.2126 - 0.2126 * a,
                    0.7152 - 0.7152 * a,
                    0.0722 + 0.9278 * a,
                    0.0,
                ],
            ]
        }
        FilterOp::Sepia(a) => {
            let a = 1.0 - a;
            [
                [0.393 + 0.607 * a, 0.769 - 0.769 * a, 0.189 - 0.189 * a, 0.0],
                [0.349 - 0.349 * a, 0.686 + 0.314 * a, 0.168 - 0.168 * a, 0.0],
                [0.272 - 0.272 * a, 0.534 - 0.534 * a, 0.131 + 0.869 * a, 0.0],
            ]
        }
        FilterOp::Saturate(s) => [
            [0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s, 0.0],
            [0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s, 0.0],
            [0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s, 0.0],
        ],
        FilterOp::HueRotate(deg) => {
            let (sin, cos) = deg.to_radians().sin_cos();
            [
                [
                    0.213 + cos * 0.787 - sin * 0.213,
                    0.715 - cos * 0.715 - sin * 0.715,
                    0.072 - cos * 0.072 + sin * 0.928,
                    0.0,
                ],
                [
                    0.213 - cos * 0.213 + sin * 0.143,
                    0.715 + cos * 0.285 + sin * 0.140,
                    0.072 - cos * 0.072 - sin * 0.283,
                    0.0,
                ],
                [
                    0.213 - cos * 0.213 - sin * 0.787,
                    0.715 - cos * 0.715 + sin * 0.715,
                    0.072 + cos * 0.928 + sin * 0.072,
                    0.0,
                ],
            ]
        }
        FilterOp::Invert(a) => [
            [1.0 - 2.0 * a, 0.0, 0.0, a],
            [0.0, 1.0 - 2.0 * a, 0.0, a],
            [0.0, 0.0, 1.0 - 2.0 * a, a],
        ],
        FilterOp::Brightness(b) => [[b, 0.0, 0.0, 0.0], [0.0, b, 0.0, 0.0], [0.0, 0.0, b, 0.0]],
        FilterOp::Contrast(c) => {
            let o = 0.5 - 0.5 * c;
            [[c, 0.0, 0.0, o], [0.0, c, 0.0, o], [0.0, 0.0, c, o]]
        }
        _ => [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ],
    }
}

/// How many device pixels of a layer that the filter `ops` leaves nothing
/// small of can be one, and how far it blurs (the standard deviation, in px).
fn softness(ops: &[FilterOp], scale: f32) -> Option<(usize, f32)> {
    let mut widest = 0.0f32;
    for op in ops {
        match op {
            FilterOp::Blur(sigma) => widest = widest.max(*sigma),
            FilterOp::Svg(_) | FilterOp::DropShadow { .. } => return None,
            _ => {}
        }
    }
    let step = blur_step(widest * scale);
    (step > 1).then_some((step, widest))
}

/// How many pixels per axis [`Reduced`] averages into one: what keeps
/// at least 4 samples per standard deviation.
fn blur_step(sigma: f32) -> usize {
    let mut step = 1;
    while step < 32 && (step * 8) as f32 <= sigma {
        step *= 2;
    }
    step
}

/// A wide blur of `w`×`h` pixels, which leaves nothing smaller than `step`
/// of them to see: the average of each `step × step` block is blurred and
/// interpolated between the block centers. Averages are in 1/256.
struct Reduced {
    w: usize,
    h: usize,
    sigma: f32,
    step: usize,
    /// In blocks.
    width: usize,
    height: usize,
}

impl Reduced {
    /// `None`: the blur is not wide.
    fn new(w: usize, h: usize, sigma: f32) -> Option<Reduced> {
        let step = blur_step(sigma);
        (step > 1 && w > 0 && h > 0).then(|| Reduced::of(step, w, h, sigma))
    }

    fn of(step: usize, w: usize, h: usize, sigma: f32) -> Reduced {
        Reduced {
            w,
            h,
            sigma,
            step,
            width: w.div_ceil(step),
            height: h.div_ceil(step),
        }
    }

    /// The averages of the blocks that the columns `xs` and rows `ys`, whole
    /// blocks, make; `row` has these columns of a row.
    fn average<'r>(
        &self,
        xs: Range<usize>,
        ys: Range<usize>,
        row: impl Fn(usize) -> &'r [u8],
        out: &mut [[u16; 4]],
    ) {
        let step = self.step;
        let first = xs.start / step;
        // (At most 32 rows of bytes: their sums fit.)
        let mut sums = vec![0u16; xs.len() * 4];
        for top in ys.clone().step_by(step) {
            let rows = top..(top + step).min(ys.end);
            sums.fill(0);
            for y in rows.clone() {
                for (sum, &v) in sums.iter_mut().zip(row(y)) {
                    *sum += u16::from(v);
                }
            }
            let line = &mut out[top / step * self.width + first..];
            for (block, out) in sums.chunks(step * 4).zip(line) {
                let mut sum = [0u32; 4];
                for p in block.as_chunks::<4>().0 {
                    for k in 0..4 {
                        sum[k] += u32::from(p[k]);
                    }
                }
                let n = (rows.len() * block.len() / 4) as u32;
                *out = sum.map(|v| (v * 256 / n) as u16);
            }
        }
    }

    fn blur(&self, small: &mut [[u16; 4]]) {
        blur_blocks(self, small);
    }

    /// The pixels in the columns `xs` and rows `ys`.
    fn expand(&self, small: &[[u16; 4]], xs: Range<usize>, ys: Range<usize>, out: &mut [u8]) {
        expand_blocks(self, small, xs, ys, out);
    }

    /// Blur the rows of `buf`.
    fn apply(&self, buf: &mut [u8]) {
        let (w, h) = (self.w, self.h);
        let mut small = vec![[0; 4]; self.width * self.height];
        let row = |y: usize| &buf[y * w * 4..(y + 1) * w * 4];
        self.average(0..w, 0..h, row, &mut small);
        self.blur(&mut small);
        self.expand(&small, 0..w, 0..h, buf);
    }
}

wide! {
    /// See [`Reduced::blur`].
    fn blur_blocks = blur_blocks_plain(blur: &Reduced, small: &mut [[u16; 4]]) {
        let (sw, sh) = (blur.width, blur.height);
        // Averaging and interpolating blur by `step² / 4` already.
        let variance = (blur.sigma / blur.step as f32).powi(2) - 0.25;
        // Three boxes of odd widths whose variances add up to it.
        let ideal = (4.0 * variance + 1.0).sqrt();
        // (Wider ones change nothing more, and their sums must fit.)
        let narrow = (((ideal - 1.0) / 2.0) as usize).clamp(1, 4096);
        let wl = (2 * narrow + 1) as f32;
        let narrow_boxes = ((12.0 * variance - 3.0 * wl * wl - 12.0 * wl - 9.0) / (-4.0 * wl - 4.0))
            .round()
            .clamp(0.0, 3.0) as usize;
        for pass in 0..3 {
            let r = narrow + usize::from(pass >= narrow_boxes);
            box_blur::<u16, u32, 4>(small.as_flattened_mut(), sw, sh, r);
        }
    }
}

wide! {
    /// See [`Reduced::expand`].
    fn expand_blocks = expand_blocks_plain(
        blur: &Reduced,
        small: &[[u16; 4]],
        xs: Range<usize>,
        ys: Range<usize>,
        out: &mut [u8],
    ) {
        let (sw, sh, step) = (blur.width, blur.height, blur.step as f32);
        // The two samples around pixel `i` and the second one's weight in 1/256.
        let around = |i: usize, len: usize| {
            let at = ((i as f32 + 0.5) / step - 0.5).clamp(0.0, (len - 1) as f32);
            let lo = at as usize;
            (lo, (lo + 1).min(len - 1), ((at - lo as f32) * 256.0) as u32)
        };
        let columns: Vec<_> = xs.map(|x| around(x, sw)).collect();
        let (Some(first), Some(last)) = (columns.first(), columns.last()) else {
            return;
        };
        let used = first.0..last.1 + 1;
        let mut line = vec![[0u16; 4]; sw];
        for (y, row) in ys.zip(out.chunks_exact_mut(columns.len() * 4)) {
            let (y0, y1, t) = around(y, sh);
            let of = |y: usize| small[y * sw..][used.clone()].as_flattened();
            let pairs = of(y0).iter().zip(of(y1));
            let line_out = line[used.clone()].as_flattened_mut();
            for (out, (&a, &b)) in line_out.iter_mut().zip(pairs) {
                *out = ((u32::from(a) * (256 - t) + u32::from(b) * t) >> 8) as u16;
            }
            let (many, few) = columns.as_chunks::<8>();
            let (many_out, few_out) = row.as_chunks_mut::<4>().0.as_chunks_mut::<8>();
            for (out, columns) in many_out.iter_mut().zip(many) {
                between(&line, columns, out);
            }
            for (out, column) in few_out.iter_mut().zip(few) {
                between(&line, &[*column], std::array::from_mut(out));
            }
        }
    }
}

/// For each of `columns` what lies between two samples of `line` (in 1/256),
/// with a weight (of 256) of the latter, rounded.
#[inline(always)]
fn between<const N: usize>(
    line: &[[u16; 4]],
    columns: &[(usize, usize, u32); N],
    out: &mut [[u8; 4]; N],
) {
    let (a, b) = (columns.map(|c| line[c.0]), columns.map(|c| line[c.1]));
    let t = columns.map(|c| [c.2; 4]);
    let pairs = a.as_flattened().iter().zip(b.as_flattened());
    let out = out.as_flattened_mut().iter_mut();
    for ((out, (&a, &b)), &t) in out.zip(pairs).zip(t.as_flattened()) {
        *out = ((u32::from(a) * (256 - t) + u32::from(b) * t + (1 << 15)) >> 16) as u8;
    }
}

/// Gaussian-ish blur of each channel of a premultiplied RGBA buffer.
fn blur_rgba(buf: &mut [u8], w: usize, h: usize, sigma: f32) {
    if let Some(blur) = Reduced::new(w, h, sigma) {
        return blur.apply(buf);
    }
    three_boxes::<4>(buf, w, h, sigma);
    within_alpha(buf);
}

wide! {
    /// Rounding in separate channels can leave color above alpha.
    fn within_alpha = within_alpha_plain(buf: &mut [u8]) {
        for p in buf.as_chunks_mut::<4>().0 {
            *p = p.map(|v| v.min(p[3]));
        }
    }
}

pub(crate) fn blur_coverage(data: &mut [u8], w: usize, h: usize, sigma: f32) {
    three_boxes::<1>(data, w, h, sigma);
}

wide! {
    /// Three box blurs, about a gaussian one, of pixels of `N` bytes.
    fn three_boxes = three_boxes_plain<const N: usize>(data: &mut [u8], w: usize, h: usize, sigma: f32) {
        let r = (((4.0 * f64::from(sigma) * f64::from(sigma) + 1.0).sqrt() - 1.0) / 2.0).round();
        let r = r.clamp(1.0, 4096.0) as usize;
        for _ in 0..3 {
            // (Sums in 16 bits are twice as fast.)
            match r {
                ..64 => box_blur::<u8, u16, N>(data, w, h, r),
                _ => box_blur::<u8, u32, N>(data, w, h, r),
            }
        }
    }
}

/// What a box adds up of values `T`.
trait Sum<T>: Copy + Default + From<T> + std::ops::AddAssign + std::ops::SubAssign {
    /// Such that [`Self::mean`] with it divides by the odd `win` ≥ 3.
    fn divisor(win: usize) -> (Self, u32);
    /// Exact for sums of `win` values.
    fn mean(self, by: (Self, u32)) -> T;
}

/// `win` below 128.
impl Sum<u8> for u16 {
    fn divisor(win: usize) -> (u16, u32) {
        let shift = win.ilog2();
        ((1usize << (16 + shift)).div_ceil(win) as u16, shift)
    }

    #[inline(always)]
    fn mean(self, (factor, shift): (u16, u32)) -> u8 {
        (((u32::from(self) * u32::from(factor)) >> 16) as u16 >> shift) as u8
    }
}

/// `win` below 2¹⁴.
impl Sum<u8> for u32 {
    fn divisor(win: usize) -> (u32, u32) {
        <u32 as Sum<u16>>::divisor(win)
    }

    #[inline(always)]
    fn mean(self, by: (u32, u32)) -> u8 {
        <u32 as Sum<u16>>::mean(self, by) as u8
    }
}

/// `win` below 2¹⁴.
impl Sum<u16> for u32 {
    fn divisor(win: usize) -> (u32, u32) {
        let shift = win.ilog2();
        ((1u64 << (32 + shift)).div_ceil(win as u64) as u32, shift)
    }

    #[inline(always)]
    fn mean(self, (factor, shift): (u32, u32)) -> u16 {
        (((u64::from(self) * u64::from(factor)) >> 32) as u32 >> shift) as u16
    }
}

/// Each value becomes the mean of those `r` pixels around it in its row,
/// rounded down, and that the mean of the `r` rows around; the ends repeat.
/// Only the rows of one box are held besides.
#[inline(always)]
fn box_blur<T: Copy + Default, S: Sum<T>, const N: usize>(
    data: &mut [T],
    w: usize,
    h: usize,
    r: usize,
) {
    if w == 0 || h == 0 {
        return;
    }
    let (line, held) = (w * N, (2 * r + 2).min(h));
    let by = S::divisor(2 * r + 1);
    // Row `y` once blurred along itself is at `y % held`.
    let mut rows = vec![T::default(); line * held];
    let mut wide = vec![T::default(); line + (2 * r + 1) * N];
    let mut sums = vec![S::default(); line];
    let mut next = 0;
    for y in 0..h {
        while next < h.min(y + r + 2) {
            let from = &data[next * line..][..line];
            box_blur_row::<T, S, N>(
                from,
                &mut rows[next % held * line..][..line],
                &mut wide,
                r,
                by,
            );
            next += 1;
        }
        let row = |y: usize| &rows[y.min(h - 1) % held * line..][..line];
        if y == 0 {
            for y in 0..=2 * r {
                for (sum, &v) in sums.iter_mut().zip(row(y.saturating_sub(r))) {
                    *sum += v.into();
                }
            }
        }
        let ends = row(y + r + 1).iter().zip(row(y.saturating_sub(r)));
        let out = data[y * line..][..line].iter_mut().zip(&mut sums);
        for ((out, sum), (&add, &sub)) in out.zip(ends) {
            *out = sum.mean(by);
            *sum += add.into();
            *sum -= sub.into();
        }
    }
}

/// The row `from` of [`box_blur`]; `wide` is space for it with its ends
/// repeated.
#[inline(always)]
fn box_blur_row<T: Copy, S: Sum<T>, const N: usize>(
    from: &[T],
    out: &mut [T],
    wide: &mut [T],
    r: usize,
    by: (S, u32),
) {
    let (from, _) = from.as_chunks::<N>();
    let (all, _) = wide.as_chunks_mut::<N>();
    let (Some(&first), Some(&last)) = (from.first(), from.last()) else {
        return;
    };
    all[..r].fill(first);
    all[r..r + from.len()].copy_from_slice(from);
    all[r + from.len()..].fill(last);
    // Few are added up anew, many bytes at a time.
    if r <= 4 {
        let all = all.as_flattened();
        let (many, few) = out.as_chunks_mut::<32>();
        let done = many.len() * 32;
        for (i, out) in many.iter_mut().enumerate() {
            means::<T, S, 32, N>(&all[i * 32..], r, by, out);
        }
        for (i, out) in few.as_chunks_mut::<N>().0.iter_mut().enumerate() {
            means::<T, S, N, N>(&all[done + i * N..], r, by, out);
        }
        return;
    }
    let all = &*all;
    let mut sums = [S::default(); N];
    for p in &all[..2 * r + 1] {
        for (sum, &v) in sums.iter_mut().zip(p) {
            *sum += v.into();
        }
    }
    let ends = all[2 * r + 1..].iter().zip(all);
    for (out, (add, sub)) in out.as_chunks_mut::<N>().0.iter_mut().zip(ends) {
        for k in 0..N {
            out[k] = sums[k].mean(by);
            sums[k] += add[k].into();
            sums[k] -= sub[k].into();
        }
    }
}

/// `L` values, each the mean of the `2 * r + 1` every `N` from its place
/// in `from` on.
#[inline(always)]
fn means<T: Copy, S: Sum<T>, const L: usize, const N: usize>(
    from: &[T],
    r: usize,
    by: (S, u32),
    out: &mut [T; L],
) {
    let mut sums = [S::default(); L];
    for from in from.windows(L).step_by(N).take(2 * r + 1) {
        for (sum, &v) in sums.iter_mut().zip(from) {
            *sum += v.into();
        }
    }
    for (out, sum) in out.iter_mut().zip(sums) {
        *out = sum.mean(by);
    }
}

/// The premultiplied `buf` (`w`×`h`, nothing around it) at `(x, y)`, more
/// than −1 each and below its size, between the four pixels there.
pub(crate) fn sample(buf: &[u8], (w, h): (usize, usize), x: f32, y: f32) -> [u8; 4] {
    // (Rounded down, without a call.)
    let low = |v: f32| v as i32 - i32::from(v < 0.0);
    let (ix, iy) = (low(x), low(y));
    let tx = ((x - ix as f32) * 256.0) as u64;
    let ty = ((y - iy as f32) * 256.0) as u64;
    let pixel = |bytes: &[u8]| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let [p00, p10, p01, p11] =
        if ix >= 0 && iy >= 0 && (ix as usize) + 1 < w && (iy as usize) + 1 < h {
            let at = (iy as usize * w + ix as usize) * 4;
            let (top, bottom) = (&buf[at..at + 8], &buf[at + w * 4..at + w * 4 + 8]);
            let four = [
                pixel(top),
                pixel(&top[4..]),
                pixel(bottom),
                pixel(&bottom[4..]),
            ];
            // Most of a layer is one color.
            if four.iter().all(|p| *p == four[0]) {
                return four[0].to_le_bytes();
            }
            four
        } else {
            [(0, 0), (1, 0), (0, 1), (1, 1)].map(|(dx, dy)| {
                let (x, y) = (ix + dx, iy + dy);
                let inside = x >= 0 && y >= 0 && (x as usize) < w && (y as usize) < h;
                if inside {
                    pixel(&buf[(y as usize * w + x as usize) * 4..])
                } else {
                    0
                }
            })
        };
    // Two channels at a time, 32 bits each: at most 255 << 16 and a half.
    const TWO: u64 = 0x0000_00FF_0000_00FF;
    let pair = |p: u32, shift: u32| {
        let p = u64::from(p >> shift);
        (p | p << 16) & TWO
    };
    let mix = |shift: u32| {
        let top = pair(p00, shift) * (256 - tx) + pair(p10, shift) * tx;
        let bottom = pair(p01, shift) * (256 - tx) + pair(p11, shift) * tx;
        ((top * (256 - ty) + bottom * ty + 0x0000_8000_0000_8000) >> 16) & TWO
    };
    // Channels 0 and 2, 1 and 3.
    let (even, odd) = (mix(0), mix(8));
    [even as u8, odd as u8, (even >> 32) as u8, (odd >> 32) as u8]
}

/// Outline of `icon` in the `side`-px square at `(x0, y0)` (device px), as a
/// fillable path. Shapes are designed on a unit square: the check mark, the
/// chevron and the close mark are stroked polylines, the dash a bar; stroke
/// widths follow [`Icon`]'s docs (check ≈ 1/6 of the height).
fn icon_path(icon: Icon, x0: f32, y0: f32, side: f32) -> Option<Path> {
    let at = |x: f32, y: f32| (x0 + x * side, y0 + y * side);
    let mut pb = PathBuilder::new();
    let (lines, width): (&[&[(f32, f32)]], f32) = match icon {
        // The long arm runs parallel to (just below) the anti-diagonal.
        Icon::Check => (&[&[(0.2, 0.5), (0.4, 0.7), (0.8, 0.3)]], 1.0 / 6.0),
        Icon::ChevronDown => (&[&[(0.25, 0.375), (0.5, 0.625), (0.75, 0.375)]], 0.125),
        // Ends inset by half the stroke's diagonal extent (0.1 / 2√2), so
        // the butt-capped strokes stay inside the square.
        Icon::Close => (
            &[
                &[(0.035, 0.035), (0.965, 0.965)],
                &[(0.965, 0.035), (0.035, 0.965)],
            ],
            0.1,
        ),
        Icon::Play => {
            svg_path(&mut pb, "M8 5v14l11-7z", x0, y0, side / 24.0);
            return pb.finish();
        }
        Icon::Pause => {
            svg_path(
                &mut pb,
                "M6 19h4V5H6v14zM14 5v14h4V5h-4z",
                x0,
                y0,
                side / 24.0,
            );
            return pb.finish();
        }
        Icon::Return => (
            &[
                &[(0.9, 0.9), (0.15, 0.15)],
                &[(0.6, 0.1), (0.1, 0.1), (0.1, 0.6)],
            ],
            0.1,
        ),
        // Chrome's indicator images: Material glyphs on a 24-unit grid. The
        // calendar is a 16×15 image fitted (`background-size: contain`) into
        // the square: 15/16 of the side, top-left, centred horizontally in
        // its own 16-wide box.
        Icon::Calendar => {
            let s = side * 15.0 / 16.0 / 24.0;
            svg_path(&mut pb, CALENDAR_PATH, x0 + side / 32.0, y0, s);
            return pb.finish();
        }
        Icon::Clock => {
            svg_path(&mut pb, CLOCK_PATH, x0, y0, side / 24.0);
            return pb.finish();
        }
        Icon::DatalistArrow => {
            // Chrome's ▼ (measured at 13.33 px: 8 × 7 px in the 8.8 px box).
            let (l, t) = at(0.04, 0.24);
            let (r, _) = at(0.92, 0.24);
            let (cx, b) = at(0.48, 0.98);
            pb.move_to(l, t);
            pb.line_to(r, t);
            pb.line_to(cx, b);
            pb.close();
            return pb.finish();
        }
        Icon::Dash => {
            let (l, t) = at(0.2, 0.5 - 1.0 / 12.0);
            let (r, b) = at(0.8, 0.5 + 1.0 / 12.0);
            pb.push_rect(tiny_skia::Rect::from_ltrb(l, t, r, b)?);
            return pb.finish();
        }
        Icon::Speaker | Icon::SpeakerOff => {
            // Speaker body (a pentagon) plus two sound-wave arcs.
            let body = [
                (0.12, 0.4),
                (0.34, 0.4),
                (0.6, 0.18),
                (0.6, 0.82),
                (0.34, 0.6),
                (0.12, 0.6),
            ];
            let (x, y) = at(body[0].0, body[0].1);
            pb.move_to(x, y);
            for &(x, y) in &body[1..] {
                let (x, y) = at(x, y);
                pb.line_to(x, y);
            }
            pb.close();
            if icon == Icon::SpeakerOff {
                for (from, to) in [((0.72, 0.38), (0.96, 0.62)), ((0.96, 0.38), (0.72, 0.62))] {
                    let (x, y) = at(from.0, from.1);
                    pb.move_to(x, y);
                    let (x, y) = at(to.0, to.1);
                    pb.line_to(x, y);
                }
            } else {
                // Inner wave.
                let (x, y) = at(0.68, 0.38);
                pb.move_to(x, y);
                let (x1, y1) = at(0.78, 0.4);
                let (x2, y2) = at(0.78, 0.6);
                let (x3, y3) = at(0.68, 0.62);
                pb.cubic_to(x1, y1, x2, y2, x3, y3);
                // Outer wave.
                let (x, y) = at(0.74, 0.28);
                pb.move_to(x, y);
                let (x1, y1) = at(0.94, 0.35);
                let (x2, y2) = at(0.94, 0.65);
                let (x3, y3) = at(0.74, 0.72);
                pb.cubic_to(x1, y1, x2, y2, x3, y3);
            }
            let stroke = Stroke {
                width: (1.0 / 12.0) * side,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Stroke::default()
            };
            return pb.finish()?.stroke(&stroke, 1.0);
        }
    };
    for points in lines {
        let (x, y) = at(points[0].0, points[0].1);
        pb.move_to(x, y);
        for &(px, py) in &points[1..] {
            let (x, y) = at(px, py);
            pb.line_to(x, y);
        }
    }
    let stroke = Stroke {
        width: width * side,
        line_cap: LineCap::Butt,
        line_join: LineJoin::Miter,
        ..Stroke::default()
    };
    pb.finish()?.stroke(&stroke, 1.0)
}

/// Material "event" glyph (Chrome's date picker indicator).
const CALENDAR_PATH: &str = "M20 3h-1V1h-2v2H7V1H5v2H4c-1.1 0-2 .9-2 2v16c0 1.1.9 2 2 2h16c1.1 0 2-.9 2-2V5c0-1.1-.9-2-2-2zm0 18H4V8h16v13z";
/// Material "schedule" glyph (Chrome's time picker indicator).
const CLOCK_PATH: &str = "M11.99 2C6.47 2 2 6.48 2 12s4.47 10 9.99 10C17.52 22 22 17.52 22 12S17.52 2 11.99 2zM12 20c-4.42 0-8-3.58-8-8s3.58-8 8-8 8 3.58 8 8-3.58 8-8 8zM12.5 7H11v6l5.25 3.15.75-1.23-4.5-2.67z";

/// Append SVG path data `d` (M/L/H/V/C/S/Z, absolute and relative), its
/// user units scaled by `scale` and offset to `(x0, y0)`.
fn svg_path(pb: &mut PathBuilder, d: &str, x0: f32, y0: f32, scale: f32) {
    let b = d.as_bytes();
    let mut i = 0;
    // Next number, skipping separators (`.5.5` and `1-2` split as in SVG).
    let num = |i: &mut usize| -> Option<f32> {
        while *i < b.len() && (b[*i] == b' ' || b[*i] == b',') {
            *i += 1;
        }
        let start = *i;
        if *i < b.len() && (b[*i] == b'-' || b[*i] == b'+') {
            *i += 1;
        }
        let mut dot = false;
        while *i < b.len() && (b[*i].is_ascii_digit() || (b[*i] == b'.' && !dot)) {
            dot |= b[*i] == b'.';
            *i += 1;
        }
        d[start..*i].parse().ok()
    };
    let at = |x: f32, y: f32| (x0 + x * scale, y0 + y * scale);
    let (mut cx, mut cy) = (0.0f32, 0.0f32);
    let (mut sx, mut sy) = (0.0f32, 0.0f32);
    // Second control point of the last curve (for S).
    let mut ctrl: Option<(f32, f32)> = None;
    let mut cmd = b'M';
    while i < b.len() {
        if b[i].is_ascii_alphabetic() {
            cmd = b[i];
            i += 1;
            if cmd.eq_ignore_ascii_case(&b'z') {
                pb.close();
                (cx, cy) = (sx, sy);
                ctrl = None;
                continue;
            }
        }
        let rel = cmd.is_ascii_lowercase();
        let (ox, oy) = if rel { (cx, cy) } else { (0.0, 0.0) };
        match cmd.to_ascii_uppercase() {
            b'M' | b'L' => {
                let (Some(x), Some(y)) = (num(&mut i), num(&mut i)) else {
                    return;
                };
                (cx, cy) = (ox + x, oy + y);
                let (px, py) = at(cx, cy);
                if cmd.eq_ignore_ascii_case(&b'm') {
                    pb.move_to(px, py);
                    (sx, sy) = (cx, cy);
                    // Further pairs are line-tos.
                    cmd = if rel { b'l' } else { b'L' };
                } else {
                    pb.line_to(px, py);
                }
                ctrl = None;
            }
            b'H' => {
                let Some(x) = num(&mut i) else { return };
                cx = if rel { cx + x } else { x };
                let (px, py) = at(cx, cy);
                pb.line_to(px, py);
                ctrl = None;
            }
            b'V' => {
                let Some(y) = num(&mut i) else { return };
                cy = if rel { cy + y } else { y };
                let (px, py) = at(cx, cy);
                pb.line_to(px, py);
                ctrl = None;
            }
            c @ (b'C' | b'S') => {
                let (x1, y1) = if c == b'C' {
                    let (Some(x), Some(y)) = (num(&mut i), num(&mut i)) else {
                        return;
                    };
                    (ox + x, oy + y)
                } else {
                    ctrl.map_or((cx, cy), |(px, py)| (2.0 * cx - px, 2.0 * cy - py))
                };
                let (Some(x2), Some(y2), Some(x), Some(y)) =
                    (num(&mut i), num(&mut i), num(&mut i), num(&mut i))
                else {
                    return;
                };
                let (x2, y2, x, y) = (ox + x2, oy + y2, ox + x, oy + y);
                let (a, b1) = at(x1, y1);
                let (c2, d2) = at(x2, y2);
                let (e, f) = at(x, y);
                pb.cubic_to(a, b1, c2, d2, e, f);
                ctrl = Some((x2, y2));
                (cx, cy) = (x, y);
            }
            _ => return,
        }
    }
}

/// Append a closed rounded-rect contour with elliptical corners (radii: tl,
/// tr, br, bl as `(horizontal, vertical)`).
fn push_rounded_rect(pb: &mut PathBuilder, r: &FRect, radii: &Radii) {
    // Cubic Bézier approximation of a quarter ellipse.
    const K: f32 = 0.552_284_8;
    let [tl, tr, br, bl] = *radii;
    pb.move_to(r.x0 + tl.0, r.y0);
    pb.line_to(r.x1 - tr.0, r.y0);
    if tr.0 > 0.0 {
        let (rx, ry) = tr;
        pb.cubic_to(
            r.x1 - rx + rx * K,
            r.y0,
            r.x1,
            r.y0 + ry - ry * K,
            r.x1,
            r.y0 + ry,
        );
    }
    pb.line_to(r.x1, r.y1 - br.1);
    if br.0 > 0.0 {
        let (rx, ry) = br;
        pb.cubic_to(
            r.x1,
            r.y1 - ry + ry * K,
            r.x1 - rx + rx * K,
            r.y1,
            r.x1 - rx,
            r.y1,
        );
    }
    pb.line_to(r.x0 + bl.0, r.y1);
    if bl.0 > 0.0 {
        let (rx, ry) = bl;
        pb.cubic_to(
            r.x0 + rx - rx * K,
            r.y1,
            r.x0,
            r.y1 - ry + ry * K,
            r.x0,
            r.y1 - ry,
        );
    }
    pb.line_to(r.x0, r.y0 + tl.1);
    if tl.0 > 0.0 {
        let (rx, ry) = tl;
        pb.cubic_to(
            r.x0,
            r.y0 + ry - ry * K,
            r.x0 + rx - rx * K,
            r.y0,
            r.x0 + rx,
            r.y0,
        );
    }
    pb.close();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A vector image that records the sizes it is rendered at.
    struct Recording(std::sync::Mutex<Vec<(u32, u32)>>);

    impl VectorImage for Recording {
        fn render(&self, width: u32, height: u32) -> Option<Vec<u8>> {
            self.0.lock().unwrap().push((width, height));
            Some(vec![255; width as usize * height as usize * 4])
        }

        fn byte_size(&self) -> usize {
            0
        }
    }

    /// [`blur_coverage`] is three times the mean of the pixels around, ends
    /// repeated, rounded down.
    #[test]
    fn blurs_are_means() {
        let naive = |src: &[u8], w: usize, h: usize, r: isize, (dx, dy): (isize, isize)| {
            let at = |x: isize, y: isize| {
                let (x, y) = (x.clamp(0, w as isize - 1), y.clamp(0, h as isize - 1));
                u32::from(src[y as usize * w + x as usize])
            };
            let mut out = Vec::new();
            for y in 0..h as isize {
                for x in 0..w as isize {
                    let sum: u32 = (-r..=r).map(|d| at(x + d * dx, y + d * dy)).sum();
                    out.push((sum / (2 * r as u32 + 1)) as u8);
                }
            }
            out
        };
        let mut seed = 7u32;
        for (w, h, r) in [
            (1, 1, 1),
            (5, 3, 4),
            (40, 33, 1),
            (33, 40, 9),
            (64, 7, 31),
            (90, 5, 63),
        ] {
            let mut src: Vec<u8> = (0..w * h * 4)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    // (Often full.)
                    (seed >> 23).min(255) as u8
                })
                .collect();
            let along = |src: &[u8]| {
                naive(
                    &naive(src, w, h, r as isize, (1, 0)),
                    w,
                    h,
                    r as isize,
                    (0, 1),
                )
            };
            for wide in [false, true] {
                let mut out = src[..w * h].to_vec();
                let expected = along(&out);
                match wide {
                    true => box_blur::<u8, u32, 1>(&mut out, w, h, r),
                    false => box_blur::<u8, u16, 1>(&mut out, w, h, r),
                }
                assert_eq!(out, expected, "{w}x{h} {r}");
            }
            // Four channels are blurred each by itself.
            let channel = |src: &[u8], k: usize| -> Vec<u8> {
                src.iter().skip(k).step_by(4).copied().collect()
            };
            let expected: Vec<_> = (0..4).map(|k| along(&channel(&src, k))).collect();
            box_blur::<u8, u16, 4>(&mut src, w, h, r);
            for (k, expected) in expected.iter().enumerate() {
                assert_eq!(channel(&src, k), *expected, "{w}x{h} {r}");
            }
        }
        let sums = |win: usize| {
            [
                0,
                1,
                win - 1,
                win,
                128 * win - 1,
                128 * win,
                255 * win - 1,
                255 * win,
            ]
        };
        for win in (3..16384).step_by(2) {
            for sum in sums(win) {
                let by = <u32 as Sum<u16>>::divisor(win);
                assert_eq!(Sum::<u8>::mean(sum as u32, by), (sum / win) as u8);
                let sum = sum * 256;
                assert_eq!(Sum::<u16>::mean(sum as u32, by), (sum / win) as u16);
            }
        }
        for win in (3..128).step_by(2) {
            let by = <u16 as Sum<u8>>::divisor(win);
            for sum in 0..=255 * win {
                assert_eq!((sum as u16).mean(by), (sum / win) as u8);
            }
        }
    }

    /// [`sample`] weighs the four pixels around, those outside being nothing.
    #[test]
    fn samples_lie_between_four_pixels() {
        let (w, h) = (4usize, 3usize);
        let buf: Vec<u8> = (0..w * h * 4)
            .map(|i| if i < 24 { 200 } else { (i * 37 % 256) as u8 })
            .collect();
        let texel = |x: i64, y: i64, k: usize| {
            let inside = x >= 0 && y >= 0 && x < w as i64 && y < h as i64;
            let at = |i: i64| i as usize;
            if inside {
                u32::from(buf[(at(y) * w + at(x)) * 4 + k])
            } else {
                0
            }
        };
        for i in 0..160 {
            for j in 0..130 {
                let (x, y) = (i as f32 * 0.031 - 0.999, j as f32 * 0.03 - 0.98);
                if x >= w as f32 || y >= h as f32 {
                    continue;
                }
                let (fx, fy) = (x.floor(), y.floor());
                let (tx, ty) = (((x - fx) * 256.0) as u32, ((y - fy) * 256.0) as u32);
                let (ix, iy) = (fx as i64, fy as i64);
                let expected: [u8; 4] = std::array::from_fn(|k| {
                    let top = texel(ix, iy, k) * (256 - tx) + texel(ix + 1, iy, k) * tx;
                    let bottom = texel(ix, iy + 1, k) * (256 - tx) + texel(ix + 1, iy + 1, k) * tx;
                    ((top * (256 - ty) + bottom * ty + (1 << 15)) >> 16) as u8
                });
                assert_eq!(sample(&buf, (w, h), x, y), expected, "{x} {y}");
            }
        }
    }

    /// A vector image of which a dot moves is only drawn anew around it.
    #[test]
    fn the_next_version_of_a_vector_image_is_made_of_the_last() {
        let at = |x: u32| {
            let svg = format!(
                r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="80"><linearGradient id="g"><stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/></linearGradient><rect width="120" height="80" rx="9" fill="url(#g)"/><circle cx="{x}" cy="30" r="5" fill="lime"/></svg>"##
            );
            let image = crate::codec::decode(svg.as_bytes(), None).unwrap();
            image.vector.clone().unwrap()
        };
        let whole = [0, 0, 240, 160];
        let mut cache = VectorCache::default();
        // Another, larger one than the budget, is drawn before it.
        let large = at(60);
        for part in [whole, [32, 0, 160, 96]] {
            for x in [20, 24, 28] {
                cache.start(true);
                cache.get(&large, 960, 640, [0, 0, 960, 640]).unwrap();
                let image = at(x);
                let whole = image.render_part(240, 160, part).unwrap();
                if x > 20 {
                    let pixels = cache.carried_on(&image, (240, 160), part);
                    assert!(*pixels.expect("made of the last") == *whole, "{x}");
                }
                assert!(*cache.get(&image, 240, 160, part).unwrap() == *whole);
            }
        }
        drop(large);
        cache.start(false);
        assert!(cache.entries.is_empty() && cache.bytes == 0);
    }

    fn frame(scratch: &mut Scratch, items: Vec<DisplayItem>, w: u32, h: u32, scale: f32) {
        paint(scratch, items, w, h, scale);
    }

    /// A box above and left of what is painted still throws its shadow there.
    #[test]
    fn shadows_reach_in_from_outside() {
        let mut list = DisplayList::new(lumen_common::geom::Size::new(200.0, 300.0), Color::WHITE);
        for radii in [CornerRadii::default(), CornerRadii::uniform(12.0)] {
            list.items = vec![DisplayItem::BoxShadow {
                rect: Rect::new(20.0, 20.0, 100.0, 80.0),
                radii,
                color: Color::rgb(0, 0, 0),
                offset: Point::ZERO,
                blur: 40.0,
                spread: 0.0,
                inset: false,
            }];
            let paint = |x: u32, y: u32, w: u32, h: u32| {
                let mut pixels = vec![0u32; (w * h) as usize];
                let mut target = FrameBufferMut {
                    width: w,
                    height: h,
                    pixels: &mut pixels,
                };
                let params = RasterParams {
                    dest: Rect::new(0.0, 0.0, w as f32, h as f32),
                    scroll: Point::new(x as f32, y as f32),
                    scale: 1.0,
                    fixed_offset: Point::ZERO,
                };
                let text = lumen_common::fakes::FixedWidthText;
                rasterize(&mut Scratch::default(), &list, &text, &mut target, &params);
                pixels
            };
            let whole = paint(0, 0, 200, 300);
            for (x, y, w, h) in [(0, 101, 200, 99), (121, 0, 79, 300), (125, 105, 40, 40)] {
                let part = paint(x, y, w, h);
                assert!(
                    part.iter().any(|p| *p & 0xFF < 0xF0),
                    "a shadow at {x}, {y}"
                );
                for (at, pixel) in part.iter().enumerate() {
                    let (px, py) = (x + at as u32 % w, y + at as u32 / w);
                    let there = whole[(py * 200 + px) as usize];
                    let near = |s: u32| (pixel >> s & 0xFF).abs_diff(there >> s & 0xFF) <= 1;
                    assert!(near(0) && near(8) && near(16), "{px}, {py}");
                }
            }
        }
    }

    fn pixels(scratch: &mut Scratch, items: Vec<DisplayItem>, w: u32, h: u32) -> Vec<u32> {
        paint(scratch, items, w, h, 1.0)
    }

    fn paint(
        scratch: &mut Scratch,
        items: Vec<DisplayItem>,
        w: u32,
        h: u32,
        scale: f32,
    ) -> Vec<u32> {
        let list = DisplayList {
            remote: None,
            gap: None,
            items,
            size: lumen_common::geom::Size::new(w as f32, h as f32),
            background: Color::WHITE,
        };
        let mut pixels = vec![0u32; (w * h) as usize];
        let mut fb = FrameBufferMut {
            width: w,
            height: h,
            pixels: &mut pixels,
        };
        let params = RasterParams {
            dest: Rect::new(0.0, 0.0, w as f32, h as f32),
            scroll: lumen_common::geom::Point::ZERO,
            scale,
            fixed_offset: Point::ZERO,
        };
        rasterize(
            scratch,
            &list,
            &lumen_common::fakes::FixedWidthText,
            &mut fb,
            &params,
        );
        pixels
    }

    /// A 20 px masked icon in a 1920×1004 viewport needs a mask of its 20
    /// rows (38 KB), not of the viewport (1.9 MB); big masks are not kept.
    #[test]
    fn clip_mask_covers_only_the_clip_rows() {
        let icon = Rect::new(100.0, 500.0, 20.0, 20.0);
        let mask = Arc::new(lumen_common::image::DecodedImage::raster(
            1,
            1,
            vec![0, 0, 0, 255],
        ));
        let items = vec![
            DisplayItem::PushMask {
                image: mask,
                tiling: ImageTiling {
                    area: icon,
                    tile: icon,
                    repeat_x: false,
                    repeat_y: false,
                },
            },
            DisplayItem::Rect {
                rect: icon,
                color: Color::BLACK,
                radii: CornerRadii::ZERO,
            },
            DisplayItem::PopClip,
        ];
        let mut scratch = Scratch::default();
        frame(&mut scratch, items, 1920, 1004, 1.0);
        assert_eq!(scratch.mask.len(), 1920 * 20);

        // A rounded clip over the whole viewport: a full-size mask, freed
        // after the frame.
        let items = vec![
            DisplayItem::PushClip {
                rect: Rect::new(0.0, 0.0, 1920.0, 1004.0),
                radii: CornerRadii::uniform(8.0),
            },
            DisplayItem::Rect {
                rect: Rect::new(0.0, 0.0, 1920.0, 1004.0),
                color: Color::BLACK,
                radii: CornerRadii::ZERO,
            },
            DisplayItem::PopClip,
        ];
        frame(&mut scratch, items, 1920, 1004, 1.0);
        assert_eq!(scratch.mask.capacity(), 0);
    }

    /// A layer with a wide blur is drawn with fewer pixels, which nobody can
    /// tell, and a part of it as in the whole.
    #[test]
    fn soft_layers_look_as_with_all_their_pixels() {
        let (w, h, sigma) = (240usize, 160usize, 20.0f32);
        let dot = DisplayItem::Rect {
            rect: Rect::new(70.0, 50.0, 90.0, 60.0),
            color: Color::rgba(200, 80, 10, 255),
            radii: CornerRadii::uniform(30.0),
        };
        let layer = |op| {
            vec![
                DisplayItem::PushFilter {
                    ops: [op].into(),
                    bounds: Rect::new(10.0, -10.0, 210.0, 180.0),
                },
                dot.clone(),
                DisplayItem::PopClip,
            ]
        };
        assert_eq!(softness(&[FilterOp::Blur(sigma)], 1.0).unwrap().0, 4);
        let soft = pixels(
            &mut Scratch::default(),
            layer(FilterOp::Blur(sigma)),
            w as u32,
            h as u32,
        );
        // The same by hand.
        let size = (w as u32, h as u32 + 40);
        let whole = lumen_common::geom::Size::new(w as f32, h as f32);
        let mut sharp = DisplayList::new(whole, Color::TRANSPARENT);
        sharp.items.push(dot.clone());
        let zero = (0.0, 20.0);
        let text = lumen_text::LumenTextSystem::new();
        let mut buf = picture(&sharp, &text, size, zero, zero, 1.0).unwrap();
        blur_rgba(&mut buf, w, h + 40, sigma);
        for y in 0..h {
            for x in 0..w {
                let p = &buf[((y + 20) * w + x) * 4..][..4];
                let over = |k: usize| u32::from(p[k]) + 255 - u32::from(p[3]);
                let got = soft[y * w + x];
                for (k, shift) in [(0, 16), (1, 8), (2, 0)] {
                    let got = got >> shift & 255;
                    assert!(got.abs_diff(over(k)) <= 3, "{x},{y}: {got} {}", over(k));
                }
            }
        }
    }

    /// A wide blur is computed on averages; it is still the Gaussian (as far
    /// as three boxes are).
    #[test]
    fn wide_blurs_are_gaussian() {
        let (w, h, sigma) = (300usize, 260usize, 24.0f32);
        let (x0, x1, y0, y1) = (100, 203, 90, 171);
        let mut buf = vec![0u8; w * h * 4];
        for y in y0..y1 {
            for x in x0..x1 {
                buf[(y * w + x) * 4..][..4].copy_from_slice(&[200, 100, 0, 255]);
            }
        }
        assert!(blur_step(sigma) > 1);
        blur_rgba(&mut buf, w, h, sigma);
        // The Gaussian's weight between two edges, summed per pixel.
        let share = |at: usize, lo: usize, hi: usize| {
            let g = |i: usize| (-0.5 * ((i as f32 - at as f32) / sigma).powi(2)).exp();
            (lo..hi).map(g).sum::<f32>() / (sigma * std::f32::consts::TAU.sqrt())
        };
        for y in (0..h).step_by(7) {
            for x in (0..w).step_by(7) {
                let k = share(x, x0, x1) * share(y, y0, y1);
                let p = &buf[(y * w + x) * 4..][..4];
                for (got, full) in p.iter().zip([200.0, 100.0, 0.0, 255.0]) {
                    let off = f32::from(*got) - full * k;
                    assert!(off.abs() <= 6.0, "({x}, {y}): {p:?}, expected {full} * {k}");
                }
            }
        }
    }

    /// The straight sides of a shadow are computed once: a large box has
    /// the corners of a small one and even sides between them.
    #[test]
    fn large_shadows_have_the_corners_of_small_ones() {
        let paint = |w: f32, h: f32, inset: bool| {
            let shadow = DisplayItem::BoxShadow {
                rect: Rect::new(60.0, 60.0, w, h),
                radii: CornerRadii::uniform(12.0),
                color: Color::BLACK,
                offset: Point::new(3.0, 5.0),
                blur: 20.0,
                spread: 2.0,
                inset,
            };
            let mut scratch = Scratch::default();
            pixels(&mut scratch, vec![shadow], 720, 720)
        };
        for inset in [false, true] {
            let (small, large) = (paint(110.0, 110.0, inset), paint(580.0, 580.0, inset));
            let at = |p: &[u32], x: usize, y: usize| p[y * 720 + x];
            for y in 0..115 {
                for x in 0..115 {
                    assert_eq!(at(&small, x, y), at(&large, x, y), "{x},{y} {inset}");
                    let (ex, ey) = (x + 115, y + 115);
                    assert_eq!(
                        at(&small, ex, ey),
                        at(&large, ex + 470, ey + 470),
                        "{ex},{ey} {inset}"
                    );
                }
                assert_eq!(at(&large, 200, y), at(&large, 500, y));
                assert_eq!(at(&large, y, 200), at(&large, y, 500));
            }
        }
        let axis = ShadowAxis::new((0, 720), (20, 680), [(60.0, 640.0, 12.0)].into_iter(), 33);
        assert_eq!(axis.len, 171, "72 + 33 px at each end and one between");
    }

    /// An image much larger than what shows of it is only rendered around
    /// that, and renders a frame draws stay for the next one.
    #[test]
    fn a_huge_vector_image_renders_what_shows() {
        #[derive(Default)]
        struct Parts(std::sync::Mutex<Vec<[u32; 4]>>);
        impl VectorImage for Parts {
            fn render(&self, width: u32, height: u32) -> Option<Vec<u8>> {
                self.render_part(width, height, [0, 0, width, height])
            }

            fn render_part(&self, _: u32, height: u32, part: [u32; 4]) -> Option<Vec<u8>> {
                self.0.lock().unwrap().push(part);
                // A row's color tells its place in the whole image.
                let rows = part[1]..part[1] + part[3];
                let row = |y: u32| [(y * 255 / height) as u8, 0, 0, 255].repeat(part[2] as usize);
                Some(rows.flat_map(row).collect())
            }

            fn byte_size(&self) -> usize {
                0
            }
        }
        let sources: Vec<Arc<Parts>> = (0..4).map(|_| Arc::default()).collect();
        let items = || {
            let sizes = [
                (700.0, 6000.0),
                (600.0, 600.0),
                (600.0, 600.0),
                (600.0, 600.0),
            ];
            let image = |(source, (w, h)): (&Arc<Parts>, (f32, f32))| {
                let rect = Rect::new(0.0, 0.0, w, h);
                DisplayItem::TiledImage {
                    image: Arc::new(lumen_common::image::DecodedImage {
                        width: w as u32,
                        height: h as u32,
                        pixels: Vec::new(),
                        stored: None,
                        vector: Some(source.clone()),
                        natural_size: true,
                        inner: None,
                        animation: None,
                        origin_clean: true,
                        partial: false,
                        turned: None,
                    }),
                    tiling: ImageTiling {
                        area: rect,
                        tile: rect,
                        repeat_x: false,
                        repeat_y: false,
                    },
                    opacity: 1.0,
                }
            };
            let mut items: Vec<_> = sources.iter().zip(sizes).map(image).collect();
            items.reverse();
            items
        };
        let mut scratch = Scratch::default();
        let mut shown = Vec::new();
        for _ in 0..3 {
            shown = pixels(&mut scratch, items(), 700, 700);
        }
        assert_eq!(*sources[0].0.lock().unwrap(), [[0, 0, 700, 768]]);
        for source in &sources[1..] {
            assert_eq!(source.0.lock().unwrap().len(), 1, "drawn every frame");
        }
        assert_eq!(shown[600 * 700] >> 16 & 0xff, 600 * 255 / 6000);
    }

    /// Vector images render at the drawn device size, once while cached,
    /// and the render is dropped when the page drops the image.
    #[test]
    fn vector_renders_are_sized_cached_and_released() {
        let source = Arc::new(Recording(Default::default()));
        let vector: Arc<dyn VectorImage> = source.clone();
        let image = Arc::new(lumen_common::image::DecodedImage {
            width: 595,
            height: 945,
            pixels: Vec::new(),
            stored: None,
            vector: Some(vector),
            natural_size: true,
            inner: None,
            animation: None,
            origin_clean: true,
            partial: false,
            turned: None,
        });
        let tile = Rect::new(10.0, 10.0, 10.0, 16.0);
        let items = || {
            vec![DisplayItem::TiledImage {
                image: image.clone(),
                tiling: ImageTiling {
                    area: Rect::new(0.0, 10.0, 40.0, 16.0),
                    tile,
                    repeat_x: false,
                    repeat_y: false,
                },
                opacity: 1.0,
            }]
        };
        let mut scratch = Scratch::default();
        frame(&mut scratch, items(), 40, 40, 2.0);
        frame(&mut scratch, items(), 40, 40, 2.0);
        assert_eq!(*source.0.lock().unwrap(), [(20, 32)]);
        assert_eq!(scratch.vectors.bytes, 20 * 32 * 4);
        let weak = Arc::downgrade(&source);
        drop((source, image));
        frame(&mut scratch, Vec::new(), 40, 40, 2.0);
        assert!(scratch.vectors.entries.is_empty());
        assert_eq!(scratch.vectors.bytes, 0);
        assert!(weak.upgrade().is_none(), "the parsed SVG is freed too");
    }

    /// The modes worked out in whole numbers are those worked out exactly.
    #[test]
    fn whole_rows_blend_like_single_pixels() {
        let values = [0u8, 1, 60, 127, 200, 254, 255];
        let pixels: Vec<[u8; 4]> = values
            .iter()
            .flat_map(|&a| values.iter().map(move |&c| (a, c)))
            .map(|(a, c)| [div255(u32::from(c) * u32::from(a)) as u8, a, 0, a])
            .collect();
        for mode in [
            BlendMode::Multiply,
            BlendMode::Screen,
            BlendMode::Darken,
            BlendMode::Lighten,
        ] {
            for back in &pixels {
                let mut row = pixels.clone();
                let backs = vec![*back; row.len()];
                composite_row(row.as_flattened_mut(), backs.as_flattened(), 255, mode);
                for (got, src) in row.iter().zip(&pixels) {
                    let mut exact = *back;
                    match (src[3], back[3]) {
                        (_, 0) => exact = *src,
                        (0, _) => {}
                        _ => blend_pixel(mode, src, &mut exact),
                    }
                    let off = got.iter().zip(&exact).map(|(a, b)| a.abs_diff(*b)).max();
                    assert!(
                        off <= Some(1),
                        "{mode:?} {src:?} on {back:?}: {got:?}, {exact:?}"
                    );
                }
            }
        }
    }

    /// Layers that are only made transparent are drawn over each pixel by
    /// itself, rounded; blurs are interpolated many channels at a time.
    #[test]
    fn many_channels_at_once_are_as_good_as_one() {
        let backs: Vec<[u8; 4]> = (0..=255u8).map(|v| [v, 255 - v, 255, v]).collect();
        for opacity in [0u32, 1, 77, 128, 254, 255] {
            for a in [0u8, 1, 90, 200, 255] {
                let px = [a, a / 2, 0, a];
                let mut row = vec![px; backs.len()];
                composite_row(
                    row.as_flattened_mut(),
                    backs.as_flattened(),
                    opacity,
                    BlendMode::Normal,
                );
                for (got, back) in row.iter().zip(&backs) {
                    let faded = px.map(|v| div255(u32::from(v) * opacity));
                    let one = |k: usize| faded[k] + div255(u32::from(back[k]) * (255 - faded[3]));
                    assert_eq!(got.map(u32::from), std::array::from_fn(|k| one(k).min(255)));
                }
            }
        }
        for t in [0u32, 1, 127, 255] {
            for (a, b) in [
                ([0, 65280, 300, 9], [65280, 0, 65280, 77]),
                ([65280; 4], [65280; 4]),
            ] {
                let one = |k: usize| {
                    let (a, b): (u32, u32) = (a[k].into(), b[k].into());
                    ((((a * (256 - t) + b * t) >> 8) + 128) >> 8) as u8
                };
                let mut out = [[0; 4]];
                between(&[a, b], &[(0, 1, t)], &mut out);
                assert_eq!(out, [std::array::from_fn(one)]);
            }
        }
    }

    /// Only the pixels on the curves are looked at one by one; the mask is the
    /// same.
    #[test]
    fn rounded_shapes_cover_what_their_pixels_say() {
        let r = |x0: f32, y0: f32, x1: f32, y1: f32| FRect { x0, y0, x1, y1 };
        let even = |rx: f32, ry: f32| [(rx, ry); 4];
        for (rect, radii) in [
            (r(3.0, 2.0, 83.0, 62.0), even(40.0, 30.0)),
            (r(3.3, 2.7, 82.4, 61.1), even(20.0, 11.0)),
            (
                r(-9.5, 0.0, 95.0, 50.0),
                [(70.0, 9.0), (34.0, 40.0), (5.0, 9.0), (0.0, 0.0)],
            ),
            (r(10.0, 10.0, 24.0, 60.0), even(7.0, 25.0)),
            (r(10.0, 10.0, 70.0, 13.0), even(1.5, 1.5)),
        ] {
            let shape = RoundedShape::new(rect, radii);
            let (w, h) = (90i32, 70i32);
            let mut mask = vec![200u8; (w * h) as usize];
            let area = IRect {
                x0: 2,
                y0: 0,
                x1: w - 1,
                y1: h,
            };
            shape.apply(&mut mask, w as usize, area, 0);
            for y in 0..h {
                let (full0, full1) = shape.full_span(y);
                for x in area.x0..area.x1 {
                    let full = (full0..full1).contains(&x);
                    let cover = if full { 1.0 } else { shape.coverage(x, y) };
                    let expected = (200.0 * cover + 0.5) as u8;
                    let got = mask[(y * w + x) as usize];
                    assert_eq!(got, expected, "{x},{y} of {rect:?}");
                }
            }
        }
    }

    /// What is compiled for processors with wider vectors gives the same
    /// pixels.
    #[test]
    fn wider_vectors_change_no_pixel() {
        let (w, h) = (67usize, 41usize);
        let buf = some_pixels(w * h);
        let matrix = color_matrix(&FilterOp::Sepia(0.7));
        let both = |f: &dyn Fn(&mut Vec<u8>, bool)| {
            let (mut narrow, mut broad) = (buf.clone(), buf.clone());
            f(&mut narrow, false);
            f(&mut broad, true);
            assert!(narrow == broad && narrow != buf);
        };
        both(&|b, wider| match wider {
            true => three_boxes::<4>(b, w, h, 3.0),
            false => three_boxes_plain::<4>(b, w, h, 3.0),
        });
        both(&|b, wider| match wider {
            true => recolor_all(b, &matrix),
            false => recolor_plain(b, &matrix),
        });
        both(&|b, wider| {
            let back = some_pixels(w * h);
            for mode in [BlendMode::Normal, BlendMode::Multiply, BlendMode::Lighten] {
                match wider {
                    true => composite_row(b, &back, 99, mode),
                    false => composite_plain(b, &back, 99, mode),
                }
            }
        });
        both(&|b, wider| {
            let blur = Reduced::new(w, h, 20.0).expect("a wide blur");
            let mut small = vec![[0; 4]; blur.width * blur.height];
            if wider {
                return blur.apply(b);
            }
            let row = |y: usize| &b[y * w * 4..][..w * 4];
            blur.average(0..w, 0..h, row, &mut small);
            blur_blocks_plain(&blur, &mut small);
            expand_blocks_plain(&blur, &small, 0..w, 0..h, b);
        });
    }

    /// Premultiplied pixels of all kinds.
    fn some_pixels(n: usize) -> Vec<u8> {
        let mut seed = 7u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 24
        };
        (0..n)
            .flat_map(|_| {
                let a = next();
                let mut of = || (next() * a / 255) as u8;
                [of(), of(), of(), a as u8]
            })
            .collect()
    }

    #[test]
    #[ignore = "a measurement"]
    fn speed_of_filters() {
        let (w, h) = (1280usize, 544usize);
        let buf = some_pixels(w * h);
        let matrix = color_matrix(&FilterOp::Grayscale(1.0));
        let time = |name: &str, f: &dyn Fn(&mut Vec<u8>)| {
            let mut b = buf.clone();
            let best = (0..12).map(|_| {
                let t = Instant::now();
                f(&mut b);
                t.elapsed().as_nanos() as f64 / (w * h) as f64
            });
            eprintln!(
                "{name:20} {:.2} ns per pixel",
                best.fold(f64::MAX, f64::min)
            );
        };
        time("boxes", &|b| three_boxes_plain::<4>(b, w, h, 3.0));
        time("boxes, wide", &|b| three_boxes::<4>(b, w, h, 3.0));
        time("matrix", &|b| recolor_plain(b, &matrix));
        time("matrix, wide", &|b| recolor_all(b, &matrix));
        time("faded", &|b| {
            composite_plain(b, &buf, 99, BlendMode::Normal)
        });
        time("faded, wide", &|b| {
            composite_row(b, &buf, 99, BlendMode::Normal)
        });
        time("reduced", &|b| blur_rgba(b, w, h, 20.0));
        let blur = Reduced::new(w, h, 20.0).expect("a wide blur");
        let small = || vec![[9u16; 4]; blur.width * blur.height];
        let row = |y: usize| &buf[y * w * 4..][..w * 4];
        time("- averages", &|_| {
            blur.average(0..w, 0..h, row, &mut small())
        });
        time("- boxes", &|_| blur.blur(&mut small()));
        time("- expanded", &|b| blur.expand(&small(), 0..w, 0..h, b));
        time("over", &|b| crate::scale::over(b, &buf));
        time("window", &|b| to_window_plain(bytemuck::cast_slice_mut(b)));
        time("window, wide", &|b| to_window(bytemuck::cast_slice_mut(b)));
        let stop =
            |at: f32, a: u8| GradientStop::new(at, tiny_skia::Color::from_rgba8(a / 2, a, 9, a));
        let (middle, r) = (tiny_skia::Point::from_xy(640.0, 272.0), 500.0);
        let (stops, all) = (
            vec![stop(0.0, 200), stop(0.3, 90), stop(0.7, 0)],
            tiny_skia::Rect::from_xywh(0.0, 0.0, w as f32, h as f32).unwrap(),
        );
        let (pad, ts) = (SpreadMode::Pad, Transform::identity());
        let shader = RadialGradient::new(middle, 0.0, middle, r, stops, pad, ts).unwrap();
        let paint = Paint {
            shader,
            anti_alias: false,
            ..Paint::default()
        };
        time("gradient", &|b| {
            let mut to = PixmapMut::from_bytes(b, w as u32, h as u32).unwrap();
            to.fill_rect(all, &paint, ts, None);
        });
        let cover: Vec<u8> = buf.iter().step_by(4).copied().collect();
        let color = [20, 40, 60, 90];
        time("through", &|b| paint_through_plain(b, &cover, color));
        time("through, wide", &|b| paint_through(b, &cover, color));
    }

    #[test]
    fn div255_is_rounded_division() {
        for v in (0..=255 * 255).step_by(7) {
            assert_eq!(div255(v), (v as f32 / 255.0).round() as u32, "v = {v}");
        }
    }

    #[test]
    fn radii_are_reduced_to_fit() {
        let r = FRect {
            x0: 0.0,
            y0: 0.0,
            x1: 10.0,
            y1: 40.0,
        };
        assert_eq!(
            scaled_radii(&CornerRadii::circular([10.0, 10.0, 0.0, 0.0]), 1.0, &r),
            [(5.0, 5.0), (5.0, 5.0), (0.0, 0.0), (0.0, 0.0)]
        );
        assert_eq!(
            scaled_radii(&CornerRadii::circular([2.0, 0.0, 0.0, 0.0]), 2.0, &r),
            [(4.0, 4.0), (0.0, 0.0), (0.0, 0.0), (0.0, 0.0)]
        );
        // Elliptical: vertical radii 30 + 30 > 40 scale everything by 2/3.
        let mut radii = CornerRadii::ZERO;
        radii.0[0] = lumen_common::geom::Size::new(3.0, 30.0);
        radii.0[3] = lumen_common::geom::Size::new(3.0, 30.0);
        assert_eq!(
            scaled_radii(&radii, 1.0, &r),
            [(2.0, 20.0), (0.0, 0.0), (0.0, 0.0), (2.0, 20.0)]
        );
        // Zero on one axis means a square corner.
        radii.0[0] = lumen_common::geom::Size::new(3.0, 0.0);
        assert_eq!(scaled_radii(&radii, 1.0, &r)[0], (0.0, 0.0));
    }

    #[test]
    fn inner_radii_subtract_adjacent_borders() {
        let w = Edges::new(2.0, 4.0, 6.0, 8.0);
        let inner = inner_radii(&[(10.0, 5.0), (3.0, 3.0), (10.0, 10.0), (10.0, 10.0)], &w);
        assert_eq!(inner, [(2.0, 3.0), (0.0, 0.0), (6.0, 4.0), (2.0, 4.0)]);
    }

    #[test]
    fn rounded_shape_coverage() {
        let shape = RoundedShape::new(
            FRect {
                x0: 0.0,
                y0: 0.0,
                x1: 40.0,
                y1: 20.0,
            },
            [(8.0, 4.0); 4],
        );
        assert_eq!(shape.coverage(0, 0), 0.0, "outside the ellipse");
        assert_eq!(shape.coverage(20, 10), 1.0, "center");
        assert_eq!(shape.coverage(20, 0), 1.0, "top edge between the corners");
        let edge = shape.coverage(1, 1);
        assert!(edge > 0.0 && edge < 1.0, "anti-aliased edge: {edge}");
        // Inside the vertical core band (x 8..32): unaffected by the curves.
        assert!(shape.covers(IRect {
            x0: 18,
            y0: 2,
            x1: 22,
            y1: 18
        }));
        assert!(!shape.covers(IRect {
            x0: 0,
            y0: 0,
            x1: 4,
            y1: 4
        }));
        let mut mask = vec![255u8; 40 * 20];
        shape.apply(
            &mut mask,
            40,
            IRect {
                x0: 0,
                y0: 0,
                x1: 40,
                y1: 20,
            },
            0,
        );
        assert_eq!(mask[0], 0);
        assert_eq!(mask[10 * 40 + 20], 255);
        assert_eq!(
            mask[10 * 40],
            255,
            "left extreme of the ellipse at mid-height"
        );
    }

    #[test]
    fn snapping_keeps_hairlines() {
        let r = FRect {
            x0: 1.2,
            y0: 3.4,
            x1: 5.0,
            y1: 3.6,
        }
        .snap();
        assert_eq!(
            r,
            IRect {
                x0: 1,
                y0: 3,
                x1: 5,
                y1: 4
            }
        );
    }
}

/// Chrome's dash and gap lengths for a dashed line `width` thick.
fn dash_lengths(width: f32) -> (f32, f32) {
    if width >= 3.0 {
        (2.0 * width, width)
    } else {
        (3.0 * width, 2.0 * width)
    }
}

/// The `dark` or light side of a 3D border in `color`, as Chromium shades
/// them: one side is darker; the other one is the color itself, or lighter if
/// that hardly differs from black.
fn edge_color(color: Color, dark: bool) -> Color {
    let top = f32::from(color.r.max(color.g).max(color.b)) / 255.0;
    let to = |value: f32| {
        let part = |v: u8| (f32::from(v) / 255.0 * (value / top) * 255.999) as u8;
        Color::rgba(part(color.r), part(color.g), part(color.b), color.a)
    };
    if dark {
        return match top {
            0.0 => color,
            v => to((v - 0.33).max(0.0)),
        };
    }
    let linear = |v: u8| match f32::from(v) / 255.0 {
        v if v <= 0.04045 => v / 12.92,
        v => ((v + 0.055) / 1.055).powf(2.4),
    };
    let luminance = 0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b);
    // (A contrast of 1.75 with black.)
    if luminance >= 0.0375 {
        color
    } else if top == 0.0 {
        Color::rgba(0x54, 0x54, 0x54, color.a)
    } else {
        to((top + 0.33).min(1.0))
    }
}

#[cfg(test)]
mod edge_tests {
    use super::*;

    /// Dark and light sides measured in Chromium 150 (149 had others).
    #[test]
    fn border_shades_are_chromiums() {
        for (color, dark, light) in [
            ([0, 0, 0], [0, 0, 0], [0x54, 0x54, 0x54]),
            ([0x10, 0x10, 0x10], [0, 0, 0], [0x64, 0x64, 0x64]),
            ([0x36, 0x36, 0x36], [0, 0, 0], [0x8A, 0x8A, 0x8A]),
            ([0x37, 0x37, 0x37], [0, 0, 0], [0x37, 0x37, 0x37]),
            ([0, 0x40, 0], [0, 0, 0], [0, 0x94, 0]),
            ([0, 0x41, 0], [0, 0, 0], [0, 0x41, 0]),
            ([0x5F, 0, 0], [0x0B, 0, 0], [0xB3, 0, 0]),
            ([0x38, 0x38, 0], [0, 0, 0], [0x8C, 0x8C, 0]),
            ([0x76, 0x76, 0x76], [0x21, 0x21, 0x21], [0x76, 0x76, 0x76]),
            ([0xAA, 0xAA, 0xAA], [0x56, 0x56, 0x56], [0xAA, 0xAA, 0xAA]),
            ([0xFF, 0xFF, 0xFF], [0xAB, 0xAB, 0xAB], [0xFF, 0xFF, 0xFF]),
        ] {
            let [r, g, b] = color;
            for (is_dark, expected) in [(true, dark), (false, light)] {
                let c = edge_color(Color::rgb(r, g, b), is_dark);
                let near = [c.r, c.g, c.b]
                    .iter()
                    .zip(expected)
                    .all(|(a, b)| a.abs_diff(b) <= 1);
                assert!(near, "{color:x?} {is_dark}: {c:?}");
            }
        }
    }
}
