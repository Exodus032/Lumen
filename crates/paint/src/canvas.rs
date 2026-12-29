//! Canvas 2D bitmaps and draw-command execution (tiny-skia), phase 5.
//!
//! Script records a canvas context's drawing into one compact byte buffer per
//! task instead of one call per operation. [`PaintCanvas`] implements
//! [`lumen_common::canvas::CanvasService`] over a process-wide
//! [`CanvasStore`] (surfaces are keyed by unique handles; the page owns the
//! element→handle mapping and releases them with the document). Bitmaps are
//! premultiplied RGBA ([`Pixmap`]); the pixel accessors convert to/from
//! straight alpha as the contract requires.
//!
//! Every draw command carries the context's current transform (the JS side
//! resolves style state to explicit parameters), so the rasterizer keeps no
//! state besides the clip stack. Text is shaped and rasterized through the
//! shared [`TextSystem`].

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::PoisonError;

use lumen_common::canvas::{
    CanvasImage, CanvasService, CanvasSources, HitTest, PictureFormat, TextPlace,
};
use lumen_common::style::{Color, FilterOp};
use lumen_common::text::{
    FontKey, GlyphFormat, GlyphImage, GlyphKey, OutlineVerb, ShapedGlyph, TextSystem,
};
use tiny_skia::{
    BlendMode, Color as SkColor, FillRule, FilterQuality, GradientStop, IntSize, LinearGradient,
    Mask, MaskType, Paint, Path, PathBuilder, PathSegment, Pattern, Pixmap, PixmapPaint, PixmapRef,
    Point, RadialGradient, Rect, Shader, SpreadMode, Stroke, StrokeDash, SweepGradient, Transform,
};

pub use self::text::{FontSpec, parse_families};
use self::text::{Line as TextLine, measure};
use crate::raster::{apply_filters, blur_coverage};

mod jpeg;
mod text;

/// Pixel budget of one canvas bitmap (like images, 32 Mpx).
pub const MAX_CANVAS_PIXELS: u64 = 32 << 20;

/// Longest side of a canvas (Chrome's limit).
const MAX_SIDE: u32 = 65_535;

/// A surface bitmap + its context's clip stack.
struct Surface {
    width: u32,
    height: u32,
    pixmap: Option<Pixmap>,
    alpha: bool,
    revision: u64,
    /// The newest revision a page showed.
    shown: u64,
    clips: Vec<Clip>,
    save_stack: Vec<usize>,
    clip_mask: Option<Mask>,
    clip_dirty: bool,
    /// Cross-origin pixels were drawn: script may not read the bitmap.
    tainted: bool,
}

/// The pixels of a canvas `rect` covers under `ctm`; `None`: it is turned or
/// covers a part of some.
fn whole_pixels(rect: Rect, ctm: Transform, width: u32, height: u32) -> Option<crate::scale::Area> {
    if ctm.kx != 0.0 || ctm.ky != 0.0 || ctm.sx <= 0.0 || ctm.sy <= 0.0 {
        return None;
    }
    let side = |start: f32, end: f32, limit: u32| {
        let whole = |v: f32| (v - v.round()).abs() < 1e-3;
        (whole(start) && whole(end)).then(|| {
            let pixel = |v: f32| (v.round().max(0.0) as usize).min(limit as usize);
            pixel(start)..pixel(end)
        })
    };
    let (x, y) = (|v: f32| v * ctm.sx + ctm.tx, |v: f32| v * ctm.sy + ctm.ty);
    Some(crate::scale::Area {
        x: side(x(rect.left()), x(rect.right()), width)?,
        y: side(y(rect.top()), y(rect.bottom()), height)?,
        width: width as usize,
    })
}

struct Clip {
    path: Path,
    rule: FillRule,
    transform: Transform,
}

impl Surface {
    fn new(width: u32, height: u32, alpha: bool) -> Option<Surface> {
        let area = u64::from(width) * u64::from(height);
        if area == 0 || area > MAX_CANVAS_PIXELS || width.max(height) > MAX_SIDE {
            return None;
        }
        let mut pixmap = Pixmap::new(width, height)?;
        if !alpha {
            pixmap.fill(SkColor::BLACK);
        }
        Some(Surface {
            width,
            height,
            pixmap: Some(pixmap),
            alpha,
            revision: 0,
            shown: 0,
            clips: Vec::new(),
            save_stack: Vec::new(),
            clip_mask: None,
            clip_dirty: true,
            tainted: false,
        })
    }

    /// Build (when needed) and return the current clip mask together with the
    /// destination pixmap (disjoint fields, so both borrows coexist).
    fn parts(&mut self) -> (Option<&mut Pixmap>, Option<&Mask>) {
        if self.clip_dirty {
            self.clip_mask = if self.clips.is_empty() {
                None
            } else {
                self.build_mask()
            };
            self.clip_dirty = false;
        }
        let mask = self.clip_mask.as_ref();
        (self.pixmap.as_mut(), mask)
    }

    fn build_mask(&self) -> Option<Mask> {
        let mut mask = Mask::new(self.width, self.height)?;
        let mut first = true;
        for clip in &self.clips {
            if first {
                mask.fill_path(&clip.path, clip.rule, true, clip.transform);
                first = false;
            } else {
                mask.intersect_path(&clip.path, clip.rule, true, clip.transform);
            }
        }
        Some(mask)
    }

    /// `ctx.reset()`: clear the bitmap and every piece of context state the
    /// rasterizer keeps (clip stack, save stack). The surface stays tainted,
    /// as in Chrome.
    fn hard_reset(&mut self) {
        if let Some(p) = self.pixmap.as_mut() {
            p.fill(if self.alpha {
                SkColor::TRANSPARENT
            } else {
                SkColor::BLACK
            });
        }
        self.clips.clear();
        self.save_stack.clear();
        self.clip_dirty = true;
    }

    fn byte_size(&self) -> usize {
        self.pixmap.as_ref().map_or(0, |p| p.data().len())
            + self.clip_mask.as_ref().map_or(0, |m| m.data().len())
            + self.clips.capacity() * std::mem::size_of::<Clip>()
    }

    fn image_data(&self) -> Option<CanvasImage> {
        let p = self.pixmap.as_ref()?;
        let mut pixels = p.data().to_vec();
        unpremultiply_in_place(&mut pixels);
        Some(CanvasImage {
            width: p.width(),
            height: p.height(),
            pixels,
            origin_clean: !self.tainted,
        })
    }

    fn snapshot(&self) -> Option<CanvasImage> {
        let p = self.pixmap.as_ref()?;
        Some(CanvasImage {
            width: p.width(),
            height: p.height(),
            pixels: p.data().to_vec(),
            origin_clean: !self.tainted,
        })
    }

    fn put_image_data(&mut self, x: i32, y: i32, width: u32, height: u32, data: &[u8]) {
        let Some(p) = self.pixmap.as_mut() else {
            return;
        };
        let (pw, ph) = (p.width() as i32, p.height() as i32);
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = x.saturating_add_unsigned(width).min(pw);
        let y1 = y.saturating_add_unsigned(height).min(ph);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let src_w = width as usize;
        let row = p.width() as usize * 4;
        let buf = p.data_mut();
        for py in y0..y1 {
            for px in x0..x1 {
                let si = (py.abs_diff(y) as usize * src_w + px.abs_diff(x) as usize) * 4;
                if si + 4 > data.len() {
                    continue;
                }
                let a = u32::from(data[si + 3]);
                let di = py as usize * row + px as usize * 4;
                if a == 0 {
                    buf[di..di + 4].fill(0);
                } else {
                    buf[di] = div255(u32::from(data[si]) * a) as u8;
                    buf[di + 1] = div255(u32::from(data[si + 1]) * a) as u8;
                    buf[di + 2] = div255(u32::from(data[si + 2]) * a) as u8;
                    buf[di + 3] = a as u8;
                }
            }
        }
    }
}

/// Canvas surface store (one per process, behind a mutex).
#[derive(Default)]
struct CanvasStore {
    surfaces: HashMap<u32, Surface>,
    next_handle: u32,
    next_revision: u64,
}

impl CanvasStore {
    fn alloc(&mut self) -> u32 {
        loop {
            self.next_handle = self.next_handle.wrapping_add(1);
            if self.next_handle != 0 && !self.surfaces.contains_key(&self.next_handle) {
                return self.next_handle;
            }
        }
    }

    fn touch(&mut self, handle: u32) {
        self.next_revision = self.next_revision.wrapping_add(1);
        let rev = self.next_revision;
        if let Some(s) = self.surfaces.get_mut(&handle) {
            s.revision = rev;
        }
    }

    fn create(&mut self, width: u32, height: u32, alpha: bool) -> Option<u32> {
        let mut surface = Surface::new(width, height, alpha)?;
        self.next_revision = self.next_revision.wrapping_add(1);
        surface.revision = self.next_revision;
        let handle = self.alloc();
        self.surfaces.insert(handle, surface);
        Some(handle)
    }

    fn reset(&mut self, handle: u32, width: u32, height: u32, alpha: bool) {
        if let Some(surface) = Surface::new(width, height, alpha) {
            self.surfaces.insert(handle, surface);
            self.touch(handle);
        } else {
            self.surfaces.remove(&handle);
        }
    }

    fn copy(&mut self, handle: u32) -> Option<u32> {
        let (width, height, alpha, tainted, pixels) = {
            let s = self.surfaces.get(&handle)?;
            let p = s.pixmap.as_ref()?;
            (p.width(), p.height(), s.alpha, s.tainted, p.data().to_vec())
        };
        let copy = self.create(width, height, alpha)?;
        if let Some(s) = self.surfaces.get_mut(&copy) {
            s.tainted = tainted;
            if let Some(p) = s.pixmap.as_mut() {
                p.data_mut().copy_from_slice(&pixels);
            }
        }
        Some(copy)
    }

    fn bitmap_from_pixels(
        &mut self,
        width: u32,
        height: u32,
        pixels: Vec<u8>,
        premultiplied: bool,
    ) -> Option<u32> {
        let need = width as usize * height as usize * 4;
        if pixels.len() < need {
            return None;
        }
        let handle = self.create(width, height, true)?;
        let mut pixels = pixels;
        if !premultiplied {
            premultiply_in_place(&mut pixels);
        }
        if let Some(s) = self.surfaces.get_mut(&handle)
            && let Some(p) = s.pixmap.as_mut()
        {
            p.data_mut().copy_from_slice(&pixels[..need]);
        }
        Some(handle)
    }

    fn region(&self, handle: u32, x: i32, y: i32, width: u32, height: u32) -> Option<Vec<u8>> {
        let p = self.surfaces.get(&handle)?.pixmap.as_ref()?;
        let (w, h) = (width as usize, height as usize);
        let mut out = vec![0; w.checked_mul(h)?.checked_mul(4)?];
        // The columns inside the bitmap, from the region's left edge.
        let inside = |start: i32, size: usize, limit: u32| {
            let from = (-i64::from(start)).clamp(0, size as i64);
            let to = (i64::from(limit) - i64::from(start)).clamp(from, size as i64);
            from as usize..to as usize
        };
        let (columns, rows) = (inside(x, w, p.width()), inside(y, h, p.height()));
        if columns.is_empty() {
            return Some(out);
        }
        for row in rows {
            let line = (i64::from(y) + row as i64) as usize * p.width() as usize;
            let from = (line + (i64::from(x) + columns.start as i64) as usize) * 4;
            let to = &mut out[(row * w + columns.start) * 4..(row * w + columns.end) * 4];
            to.copy_from_slice(&p.data()[from..from + to.len()]);
        }
        unpremultiply_in_place(&mut out);
        Some(out)
    }

    fn dispatch(
        &mut self,
        handle: u32,
        ops: &[u8],
        strings: &[String],
        text: &dyn TextSystem,
        sources: &mut dyn CanvasSources,
    ) -> bool {
        let Some(mut surf) = self.surfaces.remove(&handle) else {
            return false;
        };
        {
            let mut cx = OpCtx {
                surf: &mut surf,
                surfaces: &self.surfaces,
                handle,
                under: None,
                text,
                sources,
            };
            let mut r = Reader::new(ops, strings);
            while !r.done() {
                if !cx.op(&mut r) {
                    break;
                }
            }
        }
        self.surfaces.insert(handle, surf);
        self.touch(handle);
        true
    }
}

/// The process-wide canvas service (`EngineServices::canvas`).
#[derive(Default)]
pub struct PaintCanvas {
    store: Mutex<CanvasStore>,
}

impl PaintCanvas {
    pub fn new() -> PaintCanvas {
        PaintCanvas::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CanvasStore> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl CanvasService for PaintCanvas {
    fn create(&self, width: u32, height: u32, alpha: bool) -> Option<u32> {
        self.lock().create(width, height, alpha)
    }

    fn reset(&self, handle: u32, width: u32, height: u32, alpha: bool) {
        self.lock().reset(handle, width, height, alpha);
    }

    fn release(&self, handle: u32) {
        self.lock().surfaces.remove(&handle);
    }

    fn copy(&self, handle: u32) -> Option<u32> {
        self.lock().copy(handle)
    }

    fn bitmap_from_pixels(
        &self,
        width: u32,
        height: u32,
        pixels: Vec<u8>,
        premultiplied: bool,
    ) -> Option<u32> {
        self.lock()
            .bitmap_from_pixels(width, height, pixels, premultiplied)
    }

    fn dispatch(
        &self,
        handle: u32,
        ops: &[u8],
        strings: &[String],
        text: &dyn TextSystem,
        sources: &mut dyn CanvasSources,
    ) -> bool {
        self.lock().dispatch(handle, ops, strings, text, sources)
    }

    fn taint(&self, handle: u32) {
        if let Some(surface) = self.lock().surfaces.get_mut(&handle) {
            surface.tainted = true;
        }
    }

    fn origin_clean(&self, handle: u32) -> bool {
        self.lock().surfaces.get(&handle).is_none_or(|s| !s.tainted)
    }

    fn snapshot(&self, handle: u32) -> Option<CanvasImage> {
        self.lock().surfaces.get(&handle)?.snapshot()
    }

    fn compose(&self, handle: u32) -> Option<CanvasImage> {
        let mut store = self.lock();
        let surface = store.surfaces.get_mut(&handle)?;
        surface.shown = surface.revision;
        surface.snapshot()
    }

    fn shown(&self, handle: u32) -> u64 {
        self.lock().surfaces.get(&handle).map_or(0, |s| s.shown)
    }

    fn write(&self, handle: u32, write: &mut dyn FnMut(&mut [u8])) -> u64 {
        let mut store = self.lock();
        let pixmap = store.surfaces.get_mut(&handle);
        let Some(pixmap) = pixmap.and_then(|s| s.pixmap.as_mut()) else {
            return 0;
        };
        write(pixmap.data_mut());
        store.touch(handle);
        store.surfaces[&handle].revision
    }

    fn image_data(&self, handle: u32) -> Option<CanvasImage> {
        self.lock().surfaces.get(&handle)?.image_data()
    }

    fn put_image_data(&self, handle: u32, x: i32, y: i32, width: u32, height: u32, pixels: &[u8]) {
        let mut store = self.lock();
        if let Some(surface) = store.surfaces.get_mut(&handle) {
            surface.put_image_data(x, y, width, height, pixels);
        }
        store.touch(handle);
    }

    fn region(&self, handle: u32, x: i32, y: i32, width: u32, height: u32) -> Option<Vec<u8>> {
        self.lock().region(handle, x, y, width, height)
    }

    fn encode(&self, handle: u32, format: PictureFormat, quality: Option<f32>) -> Option<Vec<u8>> {
        // (Drawing elsewhere goes on meanwhile.)
        let pixmap = self.lock().surfaces.get(&handle)?.pixmap.clone()?;
        encode(pixmap, format, quality)
    }

    fn revision(&self, handle: u32) -> u64 {
        self.lock().surfaces.get(&handle).map_or(0, |s| s.revision)
    }

    fn size(&self, handle: u32) -> Option<(u32, u32)> {
        self.lock()
            .surfaces
            .get(&handle)
            .map(|s| (s.width, s.height))
    }

    fn byte_size(&self, handle: u32) -> usize {
        self.lock()
            .surfaces
            .get(&handle)
            .map_or(0, Surface::byte_size)
    }

    fn measure_text(
        &self,
        font: &str,
        content: &str,
        place: TextPlace,
        text: &dyn TextSystem,
    ) -> [f32; 12] {
        measure(font, content, place, text)
    }

    fn hit_test(&self, path: &[u8], spec: &HitTest) -> bool {
        hit_test(path, spec)
    }
}

fn div255(v: u32) -> u32 {
    (v + 128 + ((v + 128) >> 8)) >> 8
}

fn premultiply_in_place(data: &mut [u8]) {
    for px in data.chunks_exact_mut(4) {
        let a = u32::from(px[3]);
        for c in &mut px[..3] {
            *c = div255(u32::from(*c) * a) as u8;
        }
    }
}

fn unpremultiply_in_place(data: &mut [u8]) {
    for px in data.chunks_exact_mut(4) {
        let a = u32::from(px[3]);
        if a == 0 {
            px.fill(0);
        } else if a < 255 {
            for c in &mut px[..3] {
                *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
}

/// Opaque RGBA pixels as a JPEG file.
pub fn encode_jpeg(w: u32, h: u32, rgba: &[u8], quality: f32) -> Option<Vec<u8>> {
    jpeg::encode(rgba, w as usize, h as usize, quality)
}

/// Chrome's qualities when none is given. (WebP is written without loss.)
const JPEG_QUALITY: f32 = 0.92;

fn encode(mut pixmap: Pixmap, format: PictureFormat, quality: Option<f32>) -> Option<Vec<u8>> {
    let (w, h) = (pixmap.width(), pixmap.height());
    let pixels = pixmap.data_mut();
    if format == PictureFormat::Jpeg {
        let quality = quality.unwrap_or(JPEG_QUALITY);
        return jpeg::encode(pixels, w as usize, h as usize, quality);
    }
    unpremultiply_in_place(pixels);
    let mut out = Vec::new();
    if format == PictureFormat::WebP {
        // (The format holds 14 bits per side.)
        if w > 16383 || h > 16383 {
            return None;
        }
        let encoder = image_webp::WebPEncoder::new(&mut out);
        encoder
            .encode(pixels, w, h, image_webp::ColorType::Rgba8)
            .ok()?;
        return Some(out);
    }
    let mut encoder = png::Encoder::new(&mut out, w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(pixels).ok()?;
    writer.finish().ok()?;
    Some(out)
}

// --- command reader ----------------------------------------------------------

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    strings: &'a [String],
    bad: bool,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8], strings: &'a [String]) -> Reader<'a> {
        Reader {
            data,
            pos: 0,
            strings,
            bad: false,
        }
    }

    fn done(&self) -> bool {
        self.bad || self.pos >= self.data.len()
    }

    fn u8(&mut self) -> u8 {
        if self.pos >= self.data.len() {
            self.bad = true;
            return 0;
        }
        let v = self.data[self.pos];
        self.pos += 1;
        v
    }

    fn u32(&mut self) -> u32 {
        // (Nothing is left of a stream that was cut short.)
        self.take(4)
            .first_chunk()
            .map_or(0, |b| u32::from_le_bytes(*b))
    }

    fn f32(&mut self) -> f32 {
        f32::from_bits(self.u32())
    }

    fn take(&mut self, n: usize) -> &'a [u8] {
        if n > self.data.len() - self.pos {
            self.bad = true;
            return &[];
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        s
    }

    fn string(&mut self) -> &'a str {
        let i = self.u32() as usize;
        self.strings.get(i).map_or("", |s| s.as_str())
    }

    fn transform(&mut self) -> Transform {
        Transform::from_row(
            self.f32(),
            self.f32(),
            self.f32(),
            self.f32(),
            self.f32(),
            self.f32(),
        )
    }

    fn color(&mut self) -> SkColor {
        SkColor::from_rgba8(self.u8(), self.u8(), self.u8(), self.u8())
    }

    fn path(&mut self) -> Option<Path> {
        let n = self.u32() as usize;
        let data = self.take(n);
        if data.len() != n {
            return None;
        }
        decode_path(data)
    }

    fn stops(&mut self) -> Vec<(f32, SkColor)> {
        let n = self.u32() as usize;
        let mut stops = Vec::with_capacity(n.min(4096));
        for _ in 0..n {
            let stop = (self.f32(), self.color());
            if self.bad {
                break;
            }
            stops.push(stop);
        }
        stops
    }

    fn style(&mut self) -> Option<Style> {
        let style = match self.u8() {
            0 => Style::Solid(self.color()),
            1 => Style::Linear {
                x0: self.f32(),
                y0: self.f32(),
                x1: self.f32(),
                y1: self.f32(),
                stops: self.stops(),
            },
            2 => Style::Radial {
                x0: self.f32(),
                y0: self.f32(),
                r0: self.f32(),
                x1: self.f32(),
                y1: self.f32(),
                r1: self.f32(),
                stops: self.stops(),
            },
            3 => Style::Conic {
                cx: self.f32(),
                cy: self.f32(),
                start: self.f32(),
                stops: self.stops(),
            },
            4 => {
                let src = self.u8();
                let id = self.u32();
                let repeat = self.u8();
                let matrix = (self.u8() != 0).then(|| self.transform());
                Style::Pattern {
                    src,
                    id,
                    repeat,
                    matrix,
                }
            }
            _ => {
                self.bad = true;
                return None;
            }
        };
        Some(style)
    }

    fn line(&mut self) -> Line {
        let width = self.f32();
        let cap = self.u8();
        let join = self.u8();
        let miter = self.f32();
        let dash_offset = self.f32();
        let n = self.u32() as usize;
        let mut dash = Vec::with_capacity(n.min(1024));
        for _ in 0..n {
            let length = self.f32();
            if self.bad {
                break;
            }
            dash.push(length);
        }
        Line {
            width,
            cap,
            join,
            miter,
            dash_offset,
            dash,
        }
    }

    fn shadow(&mut self) -> Shadow {
        if self.u8() == 0 {
            return Shadow::default();
        }
        let color = self.color();
        Shadow {
            present: true,
            color,
            blur: self.f32(),
            dx: self.f32(),
            dy: self.f32(),
        }
    }

    fn filter(&mut self) -> Vec<FilterOp> {
        let n = self.u8();
        (0..n)
            .filter_map(|_| {
                let [kind, a, b, c] = [self.f32(), self.f32(), self.f32(), self.f32()];
                let color = [self.f32(), self.f32(), self.f32(), self.f32()].map(|v| v as u8);
                Some(match kind as u8 {
                    0 => FilterOp::Grayscale(a),
                    1 => FilterOp::Sepia(a),
                    2 => FilterOp::Saturate(a),
                    3 => FilterOp::HueRotate(a),
                    4 => FilterOp::Invert(a),
                    5 => FilterOp::Opacity(a),
                    6 => FilterOp::Brightness(a),
                    7 => FilterOp::Contrast(a),
                    8 => FilterOp::Blur(a),
                    9 => FilterOp::DropShadow {
                        x: a,
                        y: b,
                        blur: c,
                        color: Color::rgba(color[0], color[1], color[2], color[3]),
                    },
                    _ => return None,
                })
            })
            .collect()
    }

    fn common(&mut self) -> Common {
        Common {
            shadow: self.shadow(),
            alpha: alpha(self.f32()),
            blend: blend_mode(self.u8()),
            filter: self.filter(),
        }
    }
}

fn decode_path(data: &[u8]) -> Option<Path> {
    let mut r = Reader::new(data, &[]);
    let mut pb = PathBuilder::new();
    while !r.done() {
        match r.u8() {
            1 => pb.move_to(r.f32(), r.f32()),
            2 => pb.line_to(r.f32(), r.f32()),
            3 => {
                let (cx, cy, x, y) = (r.f32(), r.f32(), r.f32(), r.f32());
                pb.quad_to(cx, cy, x, y);
            }
            4 => {
                let (c1x, c1y, c2x, c2y, x, y) =
                    (r.f32(), r.f32(), r.f32(), r.f32(), r.f32(), r.f32());
                pb.cubic_to(c1x, c1y, c2x, c2y, x, y);
            }
            5 => pb.close(),
            _ => return None,
        }
    }
    pb.finish()
}

// --- styles, lines, shadows -------------------------------------------------

enum Style {
    Solid(SkColor),
    Linear {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        stops: Vec<(f32, SkColor)>,
    },
    Radial {
        x0: f32,
        y0: f32,
        r0: f32,
        x1: f32,
        y1: f32,
        r1: f32,
        stops: Vec<(f32, SkColor)>,
    },
    Conic {
        cx: f32,
        cy: f32,
        start: f32,
        stops: Vec<(f32, SkColor)>,
    },
    Pattern {
        src: u8,
        id: u32,
        repeat: u8,
        matrix: Option<Transform>,
    },
}

impl Style {
    /// The opacity shapes of this style cast their shadow with. (That of
    /// gradients and patterns varies; their shadows are full.)
    fn opacity(&self) -> f32 {
        match self {
            Style::Solid(color) => color.alpha(),
            _ => 1.0,
        }
    }
}

struct Line {
    width: f32,
    cap: u8,
    join: u8,
    miter: f32,
    dash_offset: f32,
    dash: Vec<f32>,
}

/// What every drawing command goes through.
struct Common {
    shadow: Shadow,
    alpha: f32,
    blend: BlendMode,
    filter: Vec<FilterOp>,
}

/// (Offset and blur are canvas pixels, whatever the transform.)
struct Shadow {
    present: bool,
    color: SkColor,
    blur: f32,
    dx: f32,
    dy: f32,
}

impl Default for Shadow {
    fn default() -> Shadow {
        Shadow {
            present: false,
            color: SkColor::TRANSPARENT,
            blur: 0.0,
            dx: 0.0,
            dy: 0.0,
        }
    }
}

fn with_alpha(mut color: SkColor, alpha: f32) -> SkColor {
    color.apply_opacity(alpha);
    color
}

fn stops_with_alpha(stops: &[(f32, SkColor)], alpha: f32) -> Vec<GradientStop> {
    stops
        .iter()
        .map(|(position, color)| GradientStop::new(*position, with_alpha(*color, alpha)))
        .collect()
}

fn blend_mode(code: u8) -> BlendMode {
    match code {
        1 => BlendMode::SourceIn,
        2 => BlendMode::SourceOut,
        3 => BlendMode::SourceAtop,
        4 => BlendMode::DestinationOver,
        5 => BlendMode::DestinationIn,
        6 => BlendMode::DestinationOut,
        7 => BlendMode::DestinationAtop,
        8 => BlendMode::Plus,
        9 => BlendMode::Source,
        10 => BlendMode::Xor,
        11 => BlendMode::Multiply,
        12 => BlendMode::Screen,
        13 => BlendMode::Overlay,
        14 => BlendMode::Darken,
        15 => BlendMode::Lighten,
        16 => BlendMode::ColorDodge,
        17 => BlendMode::ColorBurn,
        18 => BlendMode::HardLight,
        19 => BlendMode::SoftLight,
        20 => BlendMode::Difference,
        21 => BlendMode::Exclusion,
        22 => BlendMode::Hue,
        23 => BlendMode::Saturation,
        24 => BlendMode::Color,
        25 => BlendMode::Luminosity,
        26 => BlendMode::Clear,
        _ => BlendMode::SourceOver,
    }
}

fn fill_rule(code: u8) -> FillRule {
    if code == 1 {
        FillRule::EvenOdd
    } else {
        FillRule::Winding
    }
}

fn line_cap(code: u8) -> tiny_skia::LineCap {
    match code {
        1 => tiny_skia::LineCap::Round,
        2 => tiny_skia::LineCap::Square,
        _ => tiny_skia::LineCap::Butt,
    }
}

fn line_join(code: u8) -> tiny_skia::LineJoin {
    match code {
        1 => tiny_skia::LineJoin::Round,
        2 => tiny_skia::LineJoin::Bevel,
        _ => tiny_skia::LineJoin::Miter,
    }
}

fn stroke_of(line: &Line) -> Stroke {
    Stroke {
        width: line.width.max(0.0),
        miter_limit: line.miter.max(1.0),
        line_cap: line_cap(line.cap),
        line_join: line_join(line.join),
        dash: if line.dash.len() >= 2 {
            StrokeDash::new(line.dash.clone(), line.dash_offset)
        } else {
            None
        },
    }
}

/// Glyphs drawn into a bitmap at `x`, `y` of the canvas or of user space.
struct Run {
    pixmap: Pixmap,
    x: i32,
    y: i32,
}

fn composite_glyph(
    dst: &mut Pixmap,
    glyph: &lumen_common::text::GlyphImage,
    x: i32,
    y: i32,
    color: Option<SkColor>,
) {
    let (gw, gh) = (glyph.width as i32, glyph.height as i32);
    let bpp = match glyph.format {
        GlyphFormat::Alpha => 1,
        GlyphFormat::Rgba => 4,
    };
    if gw <= 0 || gh <= 0 || glyph.data.len() < (gw * gh) as usize * bpp {
        return;
    }
    let pw = dst.width() as i32;
    let ph = dst.height() as i32;
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + gw).min(pw);
    let y1 = (y + gh).min(ph);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let (cr, cg, cb, ca) = color.map_or((255, 255, 255, 255), |c| {
        (
            (c.red() * 255.0).round() as u32,
            (c.green() * 255.0).round() as u32,
            (c.blue() * 255.0).round() as u32,
            (c.alpha() * 255.0).round() as u32,
        )
    });
    let row = dst.width() as usize * 4;
    let data = dst.data_mut();
    for py in y0..y1 {
        let gy = (py - y) as usize;
        for px in x0..x1 {
            let gx = (px - x) as usize;
            let di = py as usize * row + px as usize * 4;
            let dst_px = &mut data[di..di + 4];
            match glyph.format {
                GlyphFormat::Alpha => {
                    let coverage = u32::from(glyph.data[gy * gw as usize + gx]);
                    let a = div255(coverage * ca);
                    if a == 0 {
                        continue;
                    }
                    let src = [div255(cr * a), div255(cg * a), div255(cb * a), a];
                    let inv = 255 - a;
                    for (d, s) in dst_px.iter_mut().zip(src) {
                        *d = (s + div255(u32::from(*d) * inv)).min(255) as u8;
                    }
                }
                GlyphFormat::Rgba => {
                    let si = (gy * gw as usize + gx) * 4;
                    let a = u32::from(glyph.data[si + 3]);
                    let inv = 255 - a;
                    for (d, c) in dst_px.iter_mut().zip(&glyph.data[si..si + 4]) {
                        *d = (u32::from(*c) + div255(u32::from(*d) * inv)).min(255) as u8;
                    }
                }
            }
        }
    }
}

// --- op execution ------------------------------------------------------------

struct OpCtx<'a> {
    surf: &'a mut Surface,
    surfaces: &'a HashMap<u32, Surface>,
    handle: u32,
    /// The surface's pixels while a drawing goes to a layer above them.
    under: Option<Pixmap>,
    text: &'a dyn TextSystem,
    sources: &'a mut dyn CanvasSources,
}

/// What `drawImage` and patterns draw (premultiplied).
struct Picture<'a> {
    width: u32,
    height: u32,
    pixels: Cow<'a, [u8]>,
    origin_clean: bool,
}

impl<'a> OpCtx<'a> {
    /// Run `draw` with the transform, shadow and blend mode to use. The modes
    /// that change pixels beside the shape too (`copy` clears them) act on
    /// everything within the clip; what a filter takes is drawn by itself
    /// first. `own`: the canvas is drawn onto itself.
    fn composited(
        &mut self,
        ctm: Transform,
        common: &Common,
        own: bool,
        draw: impl FnOnce(&mut Self, Transform, &Shadow, BlendMode),
    ) {
        let (blend, shadow) = (common.blend, &common.shadow);
        let bounded = !matches!(
            blend,
            BlendMode::Source
                | BlendMode::SourceIn
                | BlendMode::SourceOut
                | BlendMode::DestinationIn
                | BlendMode::DestinationAtop
        );
        if bounded && common.filter.is_empty() {
            draw(self, ctm, shadow, blend);
            return;
        }
        if blend == BlendMode::Source && !own && common.filter.is_empty() {
            self.fill_all(SkColor::TRANSPARENT, BlendMode::Source);
            draw(self, ctm, shadow, BlendMode::SourceOver);
        } else {
            // Room for what filters bring in from beside the canvas.
            let margin = common.filter.iter().map(reach).sum::<f32>().min(1024.0) as u32;
            let (width, height) = (self.surf.width, self.surf.height);
            let size = (width + 2 * margin, height + 2 * margin);
            let Some(layer) = Pixmap::new(size.0, size.1) else {
                return;
            };
            // (The clip applies to the layer as a whole.)
            let clips = std::mem::take(&mut self.surf.clips);
            self.surf.clip_dirty = true;
            self.under = self.surf.pixmap.replace(layer);
            (self.surf.width, self.surf.height) = size;
            let place = ctm.post_translate(margin as f32, margin as f32);
            if common.filter.is_empty() {
                draw(self, place, shadow, BlendMode::SourceOver);
            } else {
                draw(self, place, &Shadow::default(), BlendMode::SourceOver);
                if let Some(layer) = &mut self.surf.pixmap {
                    let (w, h) = (size.0 as usize, size.1 as usize);
                    apply_filters(layer.data_mut(), w, h, &common.filter, 1.0, (0.0, 0.0));
                }
                self.shade_layer(shadow);
            }
            (self.surf.width, self.surf.height) = (width, height);
            let layer = std::mem::replace(&mut self.surf.pixmap, self.under.take());
            self.surf.clips = clips;
            self.surf.clip_dirty = true;
            if let (Some(layer), (Some(pixmap), mask)) = (layer, self.surf.parts()) {
                let paint = PixmapPaint {
                    blend_mode: blend,
                    ..PixmapPaint::default()
                };
                let at = -(margin as i32);
                pixmap.draw_pixmap(at, at, layer.as_ref(), &paint, Transform::identity(), mask);
            }
        }
        if !self.surf.alpha {
            self.fill_all(SkColor::BLACK, BlendMode::DestinationOver);
        }
    }

    /// Put the shadow of everything drawn so far below it.
    fn shade_layer(&mut self, shadow: &Shadow) {
        if !shadow.present {
            return;
        }
        let Some(layer) = &self.surf.pixmap else {
            return;
        };
        // (The layer has the global alpha already.)
        let mut mask = Mask::from_pixmap(layer.as_ref(), MaskType::Alpha);
        self.apply_shadow(&mut mask, shadow, 1.0, BlendMode::DestinationOver);
    }

    /// Fill everything within the clip.
    fn fill_all(&mut self, color: SkColor, blend_mode: BlendMode) {
        let (Some(pixmap), mask) = self.surf.parts() else {
            return;
        };
        if let Some(rect) = Rect::from_xywh(0.0, 0.0, pixmap.width() as f32, pixmap.height() as f32)
        {
            let paint = Paint {
                shader: Shader::SolidColor(color),
                blend_mode,
                anti_alias: false,
                ..Paint::default()
            };
            pixmap.fill_rect(rect, &paint, Transform::identity(), mask);
        }
    }

    fn op(&mut self, r: &mut Reader<'_>) -> bool {
        let code = r.u8();
        match code {
            1 => self.surf.save_stack.push(self.surf.clips.len()),
            2 => {
                if let Some(n) = self.surf.save_stack.pop()
                    && n <= self.surf.clips.len()
                {
                    self.surf.clips.truncate(n);
                    self.surf.clip_dirty = true;
                }
            }
            3 => {
                let ctm = r.transform();
                let rule = fill_rule(r.u8());
                if let Some(path) = r.path() {
                    self.surf.clips.push(Clip {
                        path,
                        rule,
                        transform: ctm,
                    });
                    self.surf.clip_dirty = true;
                }
            }
            4 => {
                let ctm = r.transform();
                let rule = fill_rule(r.u8());
                let style = r.style();
                let common = r.common();
                let path = r.path();
                if let (Some(style), Some(path)) = (style, path) {
                    self.fill_shape(path, ctm, rule, &style, &common);
                }
            }
            5 => {
                let ctm = r.transform();
                let style = r.style();
                let line = r.line();
                let common = r.common();
                let path = r.path();
                if let (Some(style), Some(path)) = (style, path) {
                    self.stroke_shape(path, ctm, &line, &style, &common);
                }
            }
            6 => {
                let ctm = r.transform();
                let style = r.style();
                let common = r.common();
                let (x, y, w, h) = (r.f32(), r.f32(), r.f32(), r.f32());
                if let (Some(style), Some(path)) = (style, rect_path(x, y, w, h)) {
                    self.fill_shape(path, ctm, FillRule::Winding, &style, &common);
                }
            }
            7 => {
                let ctm = r.transform();
                let style = r.style();
                let line = r.line();
                let common = r.common();
                let (x, y, w, h) = (r.f32(), r.f32(), r.f32(), r.f32());
                if let (Some(style), Some(path)) = (style, rect_path(x, y, w, h)) {
                    self.stroke_shape(path, ctm, &line, &style, &common);
                }
            }
            8 => {
                let ctm = r.transform();
                let (x, y, w, h) = (r.f32(), r.f32(), r.f32(), r.f32());
                if let Some(path) = rect_path(x, y, w, h) {
                    self.clear_rect(ctm, &path);
                }
            }
            9 => {
                let ctm = r.transform();
                let src_kind = r.u8();
                let src_id = r.u32();
                let (sx, sy, sw, sh) = (r.f32(), r.f32(), r.f32(), r.f32());
                let (dx, dy, dw, dh) = (r.f32(), r.f32(), r.f32(), r.f32());
                let smooth = r.u8() != 0;
                let common = r.common();
                let own = src_kind == 1 && src_id == self.handle;
                let from = norm_rect(sx, sy, sw, sh);
                // (Negative sizes extend the other way, they do not mirror.)
                let to = norm_rect(dx, dy, dw, dh);
                if let (Some(from), Some(to)) = (from, to) {
                    let alpha = common.alpha;
                    self.composited(ctm, &common, own, |cx, ctm, shadow, blend| {
                        let source = (src_kind, src_id);
                        cx.draw_image(ctm, source, from, to, smooth, shadow, alpha, blend);
                    });
                }
            }
            10 => {
                let x = r.u32() as i32;
                let y = r.u32() as i32;
                let w = r.u32();
                let h = r.u32();
                let n = r.u32() as usize;
                let data = r.take(n);
                if data.len() == n {
                    self.surf.put_image_data(x, y, w, h, data);
                }
            }
            13 => self.surf.hard_reset(),
            11 => self.text_op(r, false),
            12 => self.text_op(r, true),
            _ => return false,
        }
        !r.bad
    }

    fn clear_rect(&mut self, ctm: Transform, path: &Path) {
        let color = if self.surf.alpha {
            SkColor::TRANSPARENT
        } else {
            SkColor::BLACK
        };
        let (pixmap, mask) = self.surf.parts();
        let Some(pixmap) = pixmap else {
            return;
        };
        pixmap.fill_path(
            path,
            &Paint {
                shader: Shader::SolidColor(color),
                blend_mode: BlendMode::Source,
                anti_alias: false,
                ..Paint::default()
            },
            FillRule::Winding,
            ctm,
            mask,
        );
    }

    fn fill_shape(
        &mut self,
        path: Path,
        ctm: Transform,
        rule: FillRule,
        style: &Style,
        common: &Common,
    ) {
        let alpha = common.alpha;
        self.composited(ctm, common, false, |cx, ctm, shadow, blend| {
            let strength = alpha * style.opacity();
            cx.shadow_path(&path, ctm, rule, None, shadow, strength, blend);
            cx.draw(path, ctm, rule, None, style, alpha, blend, None);
        });
    }

    fn stroke_shape(
        &mut self,
        path: Path,
        ctm: Transform,
        line: &Line,
        style: &Style,
        common: &Common,
    ) {
        let (rule, alpha) = (FillRule::Winding, common.alpha);
        self.composited(ctm, common, false, |cx, ctm, shadow, blend| {
            let strength = alpha * style.opacity();
            cx.shadow_path(&path, ctm, rule, Some(line), shadow, strength, blend);
            let stroke = stroke_of(line);
            cx.draw(path, ctm, rule, Some(&stroke), style, alpha, blend, None);
        });
    }

    /// Draw `path` (filled or stroked) with `style`.
    #[allow(clippy::too_many_arguments)]
    fn draw(
        &mut self,
        path: Path,
        ctm: Transform,
        rule: FillRule,
        stroke: Option<&Stroke>,
        style: &Style,
        alpha: f32,
        blend: BlendMode,
        extra: Option<&Mask>,
    ) {
        match style {
            Style::Solid(color) => {
                let shader = Shader::SolidColor(with_alpha(*color, alpha));
                self.paint_shape(&path, ctm, rule, stroke, shader, blend, extra);
            }
            Style::Linear {
                x0,
                y0,
                x1,
                y1,
                stops,
            } => {
                let Some(shader) = LinearGradient::new(
                    Point::from_xy(*x0, *y0),
                    Point::from_xy(*x1, *y1),
                    stops_with_alpha(stops, alpha),
                    SpreadMode::Pad,
                    Transform::identity(),
                ) else {
                    return;
                };
                self.paint_shape(&path, ctm, rule, stroke, shader, blend, extra);
            }
            Style::Radial {
                x0,
                y0,
                r0,
                x1,
                y1,
                r1,
                stops,
            } => {
                let Some(shader) = RadialGradient::new(
                    Point::from_xy(*x0, *y0),
                    *r0,
                    Point::from_xy(*x1, *y1),
                    *r1,
                    stops_with_alpha(stops, alpha),
                    SpreadMode::Pad,
                    Transform::identity(),
                ) else {
                    return;
                };
                self.paint_shape(&path, ctm, rule, stroke, shader, blend, extra);
            }
            Style::Conic {
                cx,
                cy,
                start,
                stops,
            } => {
                let Some(shader) = SweepGradient::new(
                    Point::from_xy(*cx, *cy),
                    (*start).to_degrees(),
                    (*start).to_degrees() + 360.0,
                    stops_with_alpha(stops, alpha),
                    SpreadMode::Pad,
                    Transform::identity(),
                ) else {
                    return;
                };
                self.paint_shape(&path, ctm, rule, stroke, shader, blend, extra);
            }
            Style::Pattern {
                src,
                id,
                repeat,
                matrix,
            } => {
                let Some(source) = self.resolve_source(*src, *id) else {
                    return;
                };
                self.surf.tainted |= !source.origin_clean;
                let Some(pixmap) =
                    PixmapRef::from_bytes(&source.pixels, source.width, source.height)
                else {
                    return;
                };
                let spread = match repeat {
                    3 => SpreadMode::Pad,
                    _ => SpreadMode::Repeat,
                };
                let matrix = matrix.unwrap_or_else(Transform::identity);
                let shader = Pattern::new(
                    pixmap,
                    spread,
                    FilterQuality::Bilinear,
                    alpha.clamp(0.0, 1.0),
                    matrix,
                );
                // `repeat-x`/`repeat-y`/`no-repeat` tile only along their axis
                // (tiny-skia's spread mode is per both axes): mask the fill to
                // the allowed tile band.
                let tile = (*repeat != 0).then(|| {
                    tile_mask(
                        self.surf.width,
                        self.surf.height,
                        &path,
                        rule,
                        ctm,
                        stroke,
                        matrix,
                        pixmap.width() as f32,
                        pixmap.height() as f32,
                        *repeat,
                    )
                });
                let tile = tile.flatten();
                let combined;
                let extra_mask = match (tile.as_ref(), extra) {
                    (Some(a), Some(b)) => {
                        let mut m = mask_clone(a);
                        multiply_mask(&mut m, b);
                        combined = Some(m);
                        combined.as_ref()
                    }
                    (Some(a), None) => Some(a),
                    (None, b) => b,
                };
                self.paint_shape(&path, ctm, rule, stroke, shader, blend, extra_mask);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_shape<'s>(
        &mut self,
        path: &Path,
        ctm: Transform,
        rule: FillRule,
        stroke: Option<&Stroke>,
        shader: Shader<'s>,
        blend: BlendMode,
        extra: Option<&Mask>,
    ) {
        let paint = Paint {
            shader,
            blend_mode: blend,
            anti_alias: true,
            ..Paint::default()
        };
        let (pixmap, clip) = self.surf.parts();
        let Some(pixmap) = pixmap else {
            return;
        };
        let mut owned = None;
        if let (Some(e), Some(c)) = (extra, clip) {
            let mut m = mask_clone(c);
            multiply_mask(&mut m, e);
            owned = Some(m);
        }
        let mask = if owned.is_some() {
            owned.as_ref()
        } else {
            extra.or(clip)
        };
        match stroke {
            Some(stroke) => {
                let seen = [0.0, 0.0, pixmap.width() as f32, pixmap.height() as f32];
                let (mut plain, mut dashes) = (stroke, None);
                let undashed;
                if let Some(dash) = &stroke.dash {
                    undashed = Stroke {
                        dash: None,
                        ..stroke.clone()
                    };
                    plain = &undashed;
                    dashes = dashed(path, dash, stroke, ctm, seen);
                    if dashes.is_none() {
                        return;
                    }
                }
                let path = dashes.as_ref().unwrap_or(path);
                pixmap.stroke_path(path, &paint, plain, ctm, mask);
            }
            None => pixmap.fill_path(path, &paint, rule, ctm, mask),
        }
    }

    fn resolve_source(&mut self, kind: u8, id: u32) -> Option<Picture<'a>> {
        let (pixmap, tainted) = match kind {
            0 => {
                let image = self.sources.element(id)?;
                return Some(Picture {
                    width: image.width,
                    height: image.height,
                    pixels: image.pixels.into(),
                    origin_clean: image.origin_clean,
                });
            }
            1 if id == self.handle => {
                // (It changes while it is drawn: copy it.)
                let pixmap = self.under.as_ref().or(self.surf.pixmap.as_ref())?;
                return Some(Picture {
                    width: pixmap.width(),
                    height: pixmap.height(),
                    pixels: pixmap.data().to_vec().into(),
                    origin_clean: !self.surf.tainted,
                });
            }
            1 if self.sources.surface(id) => {
                let surfaces: &'a HashMap<u32, Surface> = self.surfaces;
                let surface = surfaces.get(&id)?;
                (surface.pixmap.as_ref()?, surface.tainted)
            }
            _ => return None,
        };
        Some(Picture {
            width: pixmap.width(),
            height: pixmap.height(),
            pixels: pixmap.data().into(),
            origin_clean: !tainted,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn shadow_path(
        &mut self,
        path: &Path,
        ctm: Transform,
        rule: FillRule,
        stroke: Option<&Line>,
        shadow: &Shadow,
        alpha: f32,
        blend: BlendMode,
    ) {
        if !shadow.present || shadow.color.alpha() == 0.0 {
            return;
        }
        let (width, height) = (self.surf.width, self.surf.height);
        let Some(mut mask) = shape_mask(width, height, path, rule, ctm, stroke) else {
            return;
        };
        self.apply_shadow(&mut mask, shadow, alpha, blend);
    }

    fn apply_shadow(&mut self, mask: &mut Mask, shadow: &Shadow, alpha: f32, blend: BlendMode) {
        if shadow.blur > 0.0 {
            let (w, h) = (mask.width() as usize, mask.height() as usize);
            blur_coverage(mask.data_mut(), w, h, shadow.blur * 0.5);
        }
        let shifted = shift_mask(mask, shadow.dx.round() as i32, shadow.dy.round() as i32);
        let (pixmap, clip) = self.surf.parts();
        let Some(pixmap) = pixmap else {
            return;
        };
        let mut combined = None;
        if let Some(c) = clip {
            let mut m = mask_clone(&shifted);
            multiply_mask(&mut m, c);
            combined = Some(m);
        }
        let mask_ref = combined.as_ref().unwrap_or(&shifted);
        let color = with_alpha(shadow.color, alpha);
        let Some(rect) = Rect::from_xywh(0.0, 0.0, pixmap.width() as f32, pixmap.height() as f32)
        else {
            return;
        };
        pixmap.fill_rect(
            rect,
            &Paint {
                shader: Shader::SolidColor(color),
                blend_mode: blend,
                anti_alias: false,
                ..Paint::default()
            },
            Transform::identity(),
            Some(mask_ref),
        );
    }

    /// Draw the part `from` of an image to `to` (both `x, y, width, height`).
    #[allow(clippy::too_many_arguments)]
    fn draw_image(
        &mut self,
        ctm: Transform,
        (kind, id): (u8, u32),
        from: (f32, f32, f32, f32),
        to: (f32, f32, f32, f32),
        smooth: bool,
        shadow: &Shadow,
        alpha: f32,
        blend: BlendMode,
    ) {
        let Some(source) = self.resolve_source(kind, id) else {
            return;
        };
        let (sx, sy, sw, sh) = from;
        // A source rectangle beside the image draws nothing, so it does not
        // taint either; anything else does, even if clipped away.
        if sx >= source.width as f32
            || sy >= source.height as f32
            || sx + sw <= 0.0
            || sy + sh <= 0.0
        {
            return;
        }
        self.surf.tainted |= !source.origin_clean;
        let Some(picture) = PixmapRef::from_bytes(&source.pixels, source.width, source.height)
        else {
            return;
        };
        // From image to canvas; the part beside the image draws nothing.
        let (scale_x, scale_y) = (to.2 / sw, to.3 / sh);
        let mut place = Transform::from_row(
            scale_x,
            0.0,
            0.0,
            scale_y,
            to.0 - sx * scale_x,
            to.1 - sy * scale_y,
        );
        let edges = |s: f32, size: f32, limit: u32, d: f32, scale: f32| {
            let (start, end) = (s.max(0.0), (s + size).min(limit as f32));
            (d + (start - s) * scale, (end - start) * scale)
        };
        let (x, w) = edges(sx, sw, source.width, to.0, scale_x);
        let (y, h) = edges(sy, sh, source.height, to.1, scale_y);
        let Some(rect) = Rect::from_xywh(x, y, w, h) else {
            return;
        };
        let path = PathBuilder::from_rect(rect);
        let whole = ctm.pre_concat(place);
        let exact = whole.is_identity()
            || whole.is_translate() && whole.tx.fract() == 0.0 && whole.ty.fract() == 0.0;
        let quality = if smooth && !exact {
            if whole.is_translate() {
                // (tiny-skia does not filter patterns that are only moved.)
                place.sx *= 1.0 + 2.0 * f32::EPSILON;
            }
            FilterQuality::Bilinear
        } else {
            FilterQuality::Nearest
        };
        let paint = |alpha: f32, blend_mode| Paint {
            shader: Pattern::new(picture, SpreadMode::Pad, quality, alpha, place),
            blend_mode,
            anti_alias: true,
            ..Paint::default()
        };
        if shadow.present && shadow.color.alpha() > 0.0 {
            let (width, height) = (self.surf.width, self.surf.height);
            if let Some(mut scratch) = Pixmap::new(width, height) {
                let paint = paint(1.0, BlendMode::SourceOver);
                scratch.fill_path(&path, &paint, FillRule::Winding, ctm, None);
                let mut mask = Mask::from_pixmap(scratch.as_ref(), MaskType::Alpha);
                self.apply_shadow(&mut mask, shadow, alpha, blend);
            }
        }
        if let (Some(pixmap), mask) = self.surf.parts() {
            // Upright on whole pixels and unmixed, as WebGL frames mostly are.
            let unmixed = quality == FilterQuality::Nearest;
            let part = (unmixed && mask.is_none() && blend == BlendMode::SourceOver)
                .then(|| whole_pixels(rect, ctm, pixmap.width(), pixmap.height()))
                .flatten()
                .filter(|_| whole.sx > 0.0 && whole.sy > 0.0);
            if let Some(area) = part {
                let size = (source.width as usize, source.height as usize);
                let placed = crate::scale::Placed {
                    x0: whole.tx,
                    y0: whole.ty,
                    sx: whole.sx,
                    sy: whole.sy,
                    nearest: true,
                    repeat: false,
                };
                crate::scale::draw(
                    pixmap.data_mut(),
                    &area,
                    &source.pixels,
                    size,
                    placed,
                    alpha,
                    None,
                );
                return;
            }
            let paint = paint(alpha.clamp(0.0, 1.0), blend);
            pixmap.fill_path(&path, &paint, FillRule::Winding, ctm, mask);
        }
    }

    fn text_op(&mut self, r: &mut Reader<'_>, stroke: bool) {
        let ctm = r.transform();
        let style = r.style();
        let common = r.common();
        let (font, content) = (r.string(), r.string());
        let (x, y) = (r.f32(), r.f32());
        let place = TextPlace {
            align: r.u8(),
            baseline: r.u8(),
            rtl: r.u8() == 1,
        };
        // How much `maxWidth` condenses the text.
        let squeeze = r.f32();
        let line = stroke.then(|| r.line());
        let Some(style) = style else {
            return;
        };
        let Some(spec) = FontSpec::of(font) else {
            return;
        };
        let text = spec.line(content, place.rtl, self.text);
        // From the start of the line on its alphabetic baseline.
        let ctm = ctm
            .pre_translate(x, y + text.baseline(place))
            .pre_scale(squeeze, 1.0)
            .pre_translate(text.start(place), 0.0);
        let alpha = common.alpha;
        self.composited(ctm, &common, false, |cx, ctm, shadow, blend| match &line {
            Some(line) => cx.stroke_text(&text, ctm, line, &style, shadow, alpha, blend),
            None => cx.fill_text(&text, ctm, &style, shadow, alpha, blend),
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn stroke_text(
        &mut self,
        text: &TextLine,
        ctm: Transform,
        line: &Line,
        style: &Style,
        shadow: &Shadow,
        alpha: f32,
        blend: BlendMode,
    ) {
        let Some(path) = self.text_outline(text, |_| false).0 else {
            return;
        };
        let (rule, strength) = (FillRule::Winding, alpha * style.opacity());
        self.shadow_path(&path, ctm, rule, Some(line), shadow, strength, blend);
        let stroke = stroke_of(line);
        self.draw(path, ctm, rule, Some(&stroke), style, alpha, blend, None);
    }

    fn fill_text(
        &mut self,
        text: &TextLine,
        ctm: Transform,
        style: &Style,
        shadow: &Shadow,
        alpha: f32,
        blend: BlendMode,
    ) {
        // Upright text in one color is made of hinted glyphs of the size it
        // has on the canvas.
        let upright = ctm.kx == 0.0 && ctm.ky == 0.0 && ctm.sx > 0.0;
        let even = upright && (ctm.sx - ctm.sy).abs() <= ctm.sx * 1e-5;
        if let Style::Solid(color) = style
            && even
            && text.size * ctm.sx <= GLYPH_LIMIT
        {
            if shadow.present
                && let Some(run) = self.text_run(text, ctm, None)
            {
                let mut mask = self.mask_from_run(&run, Transform::identity());
                if let Some(mask) = &mut mask {
                    self.apply_shadow(mask, shadow, alpha * color.alpha(), blend);
                }
            }
            if let Some(run) = self.text_run(text, ctm, Some(*color)) {
                self.draw_run(&run, Transform::identity(), alpha, blend);
            }
            return;
        }
        // All else is made of outlines, but for the glyphs that are pictures.
        let system = self.text;
        let picture = |g: &ShapedGlyph| {
            let key = GlyphKey::new(g.font, g.glyph_id, text.size, 0);
            let image = system.rasterize_glyph(&key);
            image.is_some_and(|i| i.format == GlyphFormat::Rgba)
        };
        let (path, pictures) = self.text_outline(text, picture);
        if let Some(path) = path {
            let (rule, strength) = (FillRule::Winding, alpha * style.opacity());
            self.shadow_path(&path, ctm, rule, None, shadow, strength, blend);
            self.draw(path, ctm, rule, None, style, alpha, blend, None);
        } else if !pictures {
            // (A font without outlines.)
            let run = self.text_run(text, Transform::identity(), None);
            let Some(run) = run else {
                return;
            };
            let Some(mut mask) = self.mask_from_run(&run, ctm) else {
                return;
            };
            let (w, h) = (run.pixmap.width() as f32, run.pixmap.height() as f32);
            if let Some(area) = Rect::from_xywh(run.x as f32, run.y as f32, w, h) {
                let path = PathBuilder::from_rect(area);
                let rule = FillRule::Winding;
                self.draw(path, ctm, rule, None, style, alpha, blend, Some(&mask));
            }
            if shadow.present {
                self.apply_shadow(&mut mask, shadow, alpha, BlendMode::DestinationOver);
            }
        }
        if pictures {
            let mut only = text.clone();
            for g in &mut only.glyphs {
                if !picture(g) {
                    g.font = NO_FONT;
                }
            }
            if let Some(run) = self.text_run(&only, Transform::identity(), None) {
                self.draw_run(&run, ctm, alpha, blend);
            }
        }
    }

    fn draw_run(&mut self, run: &Run, at: Transform, alpha: f32, blend: BlendMode) {
        let (Some(pixmap), mask) = self.surf.parts() else {
            return;
        };
        let paint = PixmapPaint {
            opacity: alpha,
            blend_mode: blend,
            quality: if at.is_identity() {
                FilterQuality::Nearest
            } else {
                FilterQuality::Bilinear
            },
        };
        pixmap.draw_pixmap(run.x, run.y, run.pixmap.as_ref(), &paint, at, mask);
    }

    /// The outlines of a line from its start on the baseline, without the
    /// glyphs that are a `picture`, and whether there are any of those.
    fn text_outline(
        &self,
        text: &TextLine,
        picture: impl Fn(&ShapedGlyph) -> bool,
    ) -> (Option<Path>, bool) {
        let mut builder = PathBuilder::new();
        let mut pictures = false;
        let mut pen = 0.0;
        for glyph in &text.glyphs {
            let at = (pen + glyph.x_offset, glyph.y_offset);
            pen += glyph.x_advance;
            if picture(glyph) {
                pictures = true;
                continue;
            }
            let Some(outline) = self.text.glyph_outline(glyph.font, glyph.glyph_id) else {
                continue;
            };
            let scale = text.size / outline.units_per_em.max(1.0);
            let mut points = outline.points.iter();
            let mut next = || {
                let p = points.next().copied().unwrap_or_default();
                (at.0 + p.0 * scale, at.1 - p.1 * scale)
            };
            for verb in &outline.verbs {
                match verb {
                    OutlineVerb::Move => {
                        let p = next();
                        builder.move_to(p.0, p.1);
                    }
                    OutlineVerb::Line => {
                        let p = next();
                        builder.line_to(p.0, p.1);
                    }
                    OutlineVerb::Quad => {
                        let (c, p) = (next(), next());
                        builder.quad_to(c.0, c.1, p.0, p.1);
                    }
                    OutlineVerb::Cubic => {
                        let (c1, c2, p) = (next(), next(), next());
                        builder.cubic_to(c1.0, c1.1, c2.0, c2.1, p.0, p.1);
                    }
                    OutlineVerb::Close => builder.close(),
                }
            }
        }
        (builder.finish(), pictures)
    }

    fn mask_from_run(&mut self, run: &Run, at: Transform) -> Option<Mask> {
        let mut scratch = Pixmap::new(self.surf.width, self.surf.height)?;
        let paint = PixmapPaint {
            quality: FilterQuality::Bilinear,
            ..PixmapPaint::default()
        };
        scratch.draw_pixmap(run.x, run.y, run.pixmap.as_ref(), &paint, at, None);
        Some(Mask::from_pixmap(scratch.as_ref(), MaskType::Alpha))
    }

    /// The glyphs of a line in `color` (none: white) after `at`, which moves
    /// and scales; those beside the canvas are left out when it is what the
    /// run is drawn on.
    fn text_run(&self, text: &TextLine, at: Transform, color: Option<SkColor>) -> Option<Run> {
        let scale = at.sx;
        let mut glyphs: Vec<(std::sync::Arc<GlyphImage>, i32, i32)> = Vec::new();
        let mut pen = 0.0;
        let mut area: Option<[i32; 4]> = None;
        for glyph in &text.glyphs {
            let x = at.tx + (pen + glyph.x_offset) * scale;
            let y = at.ty + glyph.y_offset * scale;
            pen += glyph.x_advance;
            let bucket = ((x - x.floor()) * 4.0) as u8;
            let key = GlyphKey::new(glyph.font, glyph.glyph_id, text.size * scale, bucket);
            let Some(image) = self.text.rasterize_glyph(&key) else {
                continue;
            };
            // (Far from what can be drawn, but no sum of these overflows.)
            const FAR: f32 = (1 << 29) as f32;
            let left = x.floor().clamp(-FAR, FAR) as i32 + image.left;
            let top = y.round().clamp(-FAR, FAR) as i32 - image.top;
            let (right, bottom) = (left + image.width as i32, top + image.height as i32);
            let a = area.get_or_insert([left, top, right, bottom]);
            *a = [
                a[0].min(left),
                a[1].min(top),
                a[2].max(right),
                a[3].max(bottom),
            ];
            glyphs.push((image, left, top));
        }
        let [mut x0, mut y0, mut x1, mut y1] = area?;
        if !at.is_identity() {
            // (Shadows show what is itself beside the canvas.)
            let (w, h) = (self.surf.width as i32, self.surf.height as i32);
            (x0, y0) = (x0.max(-w), y0.max(-h));
            (x1, y1) = (x1.min(2 * w), y1.min(2 * h));
        }
        let (width, height) = (x1.checked_sub(x0)?, y1.checked_sub(y0)?);
        if width <= 0 || height <= 0 || width as u64 * height as u64 > MAX_CANVAS_PIXELS {
            return None;
        }
        let mut pixmap = Pixmap::new(width as u32, height as u32)?;
        for (image, left, top) in &glyphs {
            composite_glyph(&mut pixmap, image, left - x0, top - y0, color);
        }
        Some(Run {
            pixmap,
            x: x0,
            y: y0,
        })
    }
}

/// Text above this size (px on the canvas) is made of outlines.
const GLYPH_LIMIT: f32 = 256.0;
/// The font of glyphs that are not to be drawn.
const NO_FONT: FontKey = FontKey(u32::MAX);

/// How far a filter function spreads a picture, in px.
fn reach(op: &FilterOp) -> f32 {
    match *op {
        FilterOp::Blur(sigma) => (3.0 * sigma).ceil(),
        FilterOp::DropShadow { x, y, blur, .. } => (1.5 * blur + x.abs().max(y.abs())).ceil(),
        _ => 0.0,
    }
}

fn alpha(raw: f32) -> f32 {
    if raw.is_finite() {
        raw.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn norm_rect(x: f32, y: f32, w: f32, h: f32) -> Option<(f32, f32, f32, f32)> {
    if !w.is_finite() || !h.is_finite() || !x.is_finite() || !y.is_finite() || w == 0.0 || h == 0.0
    {
        return None;
    }
    Some(if w < 0.0 {
        (x + w, y, -w, h)
    } else {
        (x, y, w, h)
    })
    .map(|(x, y, w, h)| {
        if h < 0.0 {
            (x, y + h, w, -h)
        } else {
            (x, y, w, h)
        }
    })
}

/// `None` for a rectangle that is empty or has a side beyond all numbers.
fn rect_path(x: f32, y: f32, w: f32, h: f32) -> Option<Path> {
    let (x, y, w, h) = norm_rect(x, y, w, h)?;
    Some(PathBuilder::from_rect(Rect::from_xywh(x, y, w, h)?))
}

/// How fine curves have to be for `ctm`.
fn resolution(ctm: Transform) -> f32 {
    let scale = ctm.sx.hypot(ctm.ky).max(ctm.kx.hypot(ctm.sy));
    if scale.is_finite() {
        scale.clamp(1e-3, 1e3)
    } else {
        1.0
    }
}

/// The dashes of `path` whose stroke may reach `seen` (left, top, right,
/// bottom after `ctm`): a long line has a million of them.
fn dashed(
    path: &Path,
    dash: &StrokeDash,
    stroke: &Stroke,
    ctm: Transform,
    seen: [f32; 4],
) -> Option<Path> {
    let all = path.dash(dash, resolution(ctm))?;
    if all.len() < 4096 {
        return Some(all);
    }
    let [left, top, right, bottom] = seen;
    let mut corners = [(left, top), (right, top), (right, bottom), (left, bottom)]
        .map(|(x, y)| Point::from_xy(x, y));
    ctm.invert()?.map_points(&mut corners);
    // Mitres and round or square ends; and a hairline is a pixel wide.
    let reach = stroke.width * stroke.miter_limit.max(2.0) + 2.0 / resolution(ctm);
    let bounds = |points: &[Point]| {
        points.iter().fold(
            [f32::MAX, f32::MAX, f32::MIN, f32::MIN],
            |[l, t, r, b], p| [l.min(p.x), t.min(p.y), r.max(p.x), b.max(p.y)],
        )
    };
    let near = bounds(&corners);
    let mut out = PathBuilder::new();
    let mut part: Vec<PathSegment> = Vec::new();
    let mut flush = |part: &mut Vec<PathSegment>| {
        let mut points = Vec::with_capacity(8);
        for segment in &*part {
            match *segment {
                PathSegment::MoveTo(p) | PathSegment::LineTo(p) => points.push(p),
                PathSegment::QuadTo(c, p) => points.extend([c, p]),
                PathSegment::CubicTo(c, d, p) => points.extend([c, d, p]),
                PathSegment::Close => {}
            }
        }
        let [l, t, r, b] = bounds(&points);
        let apart = l - reach > near[2]
            || r + reach < near[0]
            || t - reach > near[3]
            || b + reach < near[1];
        for segment in part.drain(..).filter(|_| !apart) {
            match segment {
                PathSegment::MoveTo(p) => out.move_to(p.x, p.y),
                PathSegment::LineTo(p) => out.line_to(p.x, p.y),
                PathSegment::QuadTo(c, p) => out.quad_to(c.x, c.y, p.x, p.y),
                PathSegment::CubicTo(c, d, p) => out.cubic_to(c.x, c.y, d.x, d.y, p.x, p.y),
                PathSegment::Close => out.close(),
            }
        }
    };
    for segment in all.segments() {
        if matches!(segment, PathSegment::MoveTo(_)) {
            flush(&mut part);
        }
        part.push(segment);
    }
    flush(&mut part);
    out.finish()
}

/// What a stroke covers in user space, exact enough after `ctm`; dashes only
/// as far as they may reach `seen`.
fn stroke_outline(path: &Path, stroke: &Stroke, ctm: Transform, seen: [f32; 4]) -> Option<Path> {
    let scale = resolution(ctm);
    match &stroke.dash {
        Some(dash) => dashed(path, dash, stroke, ctm, seen)?.stroke(stroke, scale),
        None => path.stroke(stroke, scale),
    }
}

fn shape_mask(
    width: u32,
    height: u32,
    path: &Path,
    rule: FillRule,
    ctm: Transform,
    stroke: Option<&Line>,
) -> Option<Mask> {
    let mut mask = Mask::new(width, height)?;
    match stroke {
        None => mask.fill_path(path, rule, true, ctm),
        Some(line) => {
            let seen = [0.0, 0.0, width as f32, height as f32];
            if let Some(outline) = stroke_outline(path, &stroke_of(line), ctm, seen) {
                mask.fill_path(&outline, rule, true, ctm);
            }
        }
    }
    Some(mask)
}

/// The shape (filled or stroked) intersected with the tile band of a
/// pattern: `repeat-x` keeps one tile row (unbounded x), `repeat-y` one tile
/// column, `no-repeat` the single tile; full `repeat` needs no mask.
#[allow(clippy::too_many_arguments)]
fn tile_mask(
    width: u32,
    height: u32,
    path: &Path,
    rule: FillRule,
    ctm: Transform,
    stroke: Option<&Stroke>,
    matrix: Transform,
    tile_w: f32,
    tile_h: f32,
    repeat: u8,
) -> Option<Mask> {
    let mut mask = shape_mask(width, height, path, rule, ctm, None)?;
    if let Some(stroke) = stroke
        && let Some(outline) =
            stroke_outline(path, stroke, ctm, [0.0, 0.0, width as f32, height as f32])
    {
        mask.fill_path(&outline, rule, true, ctm);
    }
    let big = 1_000_000.0f32;
    let (x0, y0, x1, y1) = match repeat {
        1 => (-big, 0.0, big, tile_h),
        2 => (0.0, -big, tile_w, big),
        _ => (0.0, 0.0, tile_w, tile_h),
    };
    let mut builder = PathBuilder::new();
    let corners = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
    for (i, (x, y)) in corners.into_iter().enumerate() {
        let mut point = Point::from_xy(x, y);
        matrix.map_point(&mut point);
        if i == 0 {
            builder.move_to(point.x, point.y);
        } else {
            builder.line_to(point.x, point.y);
        }
    }
    builder.close();
    let tile_path = builder.finish()?;
    mask.intersect_path(&tile_path, FillRule::Winding, false, ctm);
    Some(mask)
}

fn mask_clone(mask: &Mask) -> Mask {
    Mask::from_vec(
        mask.data().to_vec(),
        IntSize::from_wh(mask.width(), mask.height()).expect("mask size"),
    )
    .expect("mask data")
}

fn multiply_mask(a: &mut Mask, b: &Mask) {
    if a.width() != b.width() || a.height() != b.height() {
        return;
    }
    for (x, y) in a.data_mut().iter_mut().zip(b.data()) {
        *x = div255(u32::from(*x) * u32::from(*y)) as u8;
    }
}

fn shift_mask(mask: &Mask, dx: i32, dy: i32) -> Mask {
    let (w, h) = (mask.width() as i32, mask.height() as i32);
    let mut out = Mask::new(w as u32, h as u32).expect("mask size");
    if dx == 0 && dy == 0 {
        out.data_mut().copy_from_slice(mask.data());
        return out;
    }
    // (All of it is out of sight already.)
    let (dx, dy) = (dx.clamp(-w, w), dy.clamp(-h, h));
    let src = mask.data();
    let dst = out.data_mut();
    for y in 0..h {
        let sy = y - dy;
        if sy < 0 || sy >= h {
            continue;
        }
        for x in 0..w {
            let sx = x - dx;
            if sx < 0 || sx >= w {
                continue;
            }
            dst[(y * w + x) as usize] = src[(sy * w + sx) as usize];
        }
    }
    out
}

/// `isPointInPath`/`isPointInStroke` on a recorded path. (The edge counts.)
fn hit_test(path: &[u8], spec: &HitTest) -> bool {
    let Some(mut path) = decode_path(path) else {
        return false;
    };
    let [a, b, c, d, e, f] = spec.transform;
    let ctm = Transform::from_row(a, b, c, d, e, f);
    let mut rule = fill_rule(spec.rule);
    if spec.stroke {
        let stroke = stroke_of(&Line {
            width: spec.width,
            cap: spec.cap,
            join: spec.join,
            miter: spec.miter,
            dash_offset: spec.dash_offset,
            dash: spec.dash.clone(),
        });
        rule = FillRule::Winding;
        let at = [spec.x, spec.y, spec.x, spec.y];
        match stroke_outline(&path, &stroke, ctm, at) {
            Some(outline) => path = outline,
            None => return false,
        }
    }
    let map = |p: Point| {
        let (x, y) = (f64::from(p.x), f64::from(p.y));
        let [a, b, c, d, e, f] = spec.transform.map(f64::from);
        (
            a * x + c * y + e - f64::from(spec.x),
            b * x + d * y + f - f64::from(spec.y),
        )
    };
    let mut winding = Winding::default();
    let mut start = (0.0, 0.0);
    let mut last = (0.0, 0.0);
    for segment in path.segments() {
        match segment {
            PathSegment::MoveTo(p) => {
                winding.line(last, start);
                start = map(p);
                last = start;
            }
            PathSegment::LineTo(p) => {
                let to = map(p);
                winding.line(last, to);
                last = to;
            }
            PathSegment::QuadTo(c, p) => {
                let (c, p) = (map(c), map(p));
                winding.curve(|t| quad(last, c, p, t));
                last = p;
            }
            PathSegment::CubicTo(c1, c2, p) => {
                let (c1, c2, p) = (map(c1), map(c2), map(p));
                winding.curve(|t| {
                    let (a, b) = (quad(last, c1, c2, t), quad(c1, c2, p, t));
                    (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t)
                });
                last = p;
            }
            PathSegment::Close => {
                winding.line(last, start);
                last = start;
            }
        }
    }
    winding.line(last, start);
    winding.edge
        || match rule {
            FillRule::Winding => winding.turns != 0,
            FillRule::EvenOdd => winding.turns % 2 != 0,
        }
}

type P2 = (f64, f64);

fn quad(a: P2, b: P2, c: P2, t: f64) -> P2 {
    let s = 1.0 - t;
    let (u, v, w) = (s * s, 2.0 * s * t, t * t);
    (u * a.0 + v * b.0 + w * c.0, u * a.1 + v * b.1 + w * c.1)
}

/// How often lines go around the origin.
#[derive(Default)]
struct Winding {
    turns: i32,
    /// One passes through it.
    edge: bool,
}

impl Winding {
    fn line(&mut self, a: P2, b: P2) {
        if a == b {
            return;
        }
        let side = a.0 * b.1 - b.0 * a.1;
        let length = (b.0 - a.0).hypot(b.1 - a.1);
        let within = a.0 * b.0 + a.1 * b.1 <= 0.0;
        if within && side.abs() <= 1e-4 * length {
            self.edge = true;
        }
        if (a.1 <= 0.0) != (b.1 <= 0.0) && (side > 0.0) == (b.1 > a.1) {
            self.turns += if b.1 > a.1 { 1 } else { -1 };
        }
    }

    fn curve(&mut self, at: impl Fn(f64) -> P2) {
        const STEPS: u32 = 32;
        let mut last = at(0.0);
        for i in 1..=STEPS {
            let next = at(f64::from(i) / f64::from(STEPS));
            self.line(last, next);
            last = next;
        }
    }
}
