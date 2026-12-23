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

use lumen_common::canvas::{CanvasImage, CanvasService, CanvasSources, HitTest};
use lumen_common::style::{Direction, FontFamily, FontStyle, FontWeight};
use lumen_common::text::{
    FontDescriptor, FontScope, GlyphFormat, GlyphKey, OutlineVerb, TextSystem,
};
use tiny_skia::{
    BlendMode, Color as SkColor, FillRule, FilterQuality, GradientStop, IntSize, LinearGradient,
    Mask, MaskType, Paint, Path, PathBuilder, Pattern, Pixmap, PixmapPaint, PixmapRef, Point,
    RadialGradient, Rect, Shader, SpreadMode, Stroke, StrokeDash, SweepGradient, Transform,
};

/// Pixel budget of one canvas bitmap (like images, 32 Mpx).
pub const MAX_CANVAS_PIXELS: u64 = 32 << 20;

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

struct Clip {
    path: Path,
    rule: FillRule,
    transform: Transform,
}

impl Surface {
    fn new(width: u32, height: u32, alpha: bool) -> Option<Surface> {
        if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_CANVAS_PIXELS {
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
        let x1 = (x + width as i32).min(pw);
        let y1 = (y + height as i32).min(ph);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let src_w = width as usize;
        let row = p.width() as usize * 4;
        let buf = p.data_mut();
        for py in y0..y1 {
            for px in x0..x1 {
                let si = ((py - y) as usize * src_w + (px - x) as usize) * 4;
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

    fn png(&self, handle: u32) -> Option<Vec<u8>> {
        encode_png(self.surfaces.get(&handle)?.pixmap.as_ref()?)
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

    fn png(&self, handle: u32) -> Option<Vec<u8>> {
        self.lock().png(handle)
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
        direction: u8,
        align: u8,
        text: &dyn TextSystem,
    ) -> [f32; 8] {
        measure(font, content, direction, align, text)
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

/// PNG encoder producing straight-alpha RGBA8.
fn encode_png(pixmap: &Pixmap) -> Option<Vec<u8>> {
    let (w, h) = (pixmap.width(), pixmap.height());
    let mut pixels = pixmap.data().to_vec();
    unpremultiply_in_place(&mut pixels);
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, w, h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        if let Ok(mut writer) = encoder.write_header() {
            writer.write_image_data(&pixels).ok()?;
        } else {
            return None;
        }
    }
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
        let b = self.take(4);
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    }

    fn f32(&mut self) -> f32 {
        f32::from_bits(self.u32())
    }

    fn take(&mut self, n: usize) -> &'a [u8] {
        if self.pos + n > self.data.len() {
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
            stops.push((self.f32(), self.color()));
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
            dash.push(self.f32());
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

struct Line {
    width: f32,
    cap: u8,
    join: u8,
    miter: f32,
    dash_offset: f32,
    dash: Vec<f32>,
}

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

// --- fonts and text ---------------------------------------------------------

/// A parsed `ctx.font` shorthand.
pub struct FontSpec {
    pub size: f32,
    pub weight: FontWeight,
    pub style: FontStyle,
    pub families: Vec<FontFamily>,
}

impl FontSpec {
    pub fn parse(input: &str) -> Option<FontSpec> {
        let tokens: Vec<&str> = input.split_ascii_whitespace().collect();
        if tokens.is_empty() {
            return None;
        }
        let mut weight = FontWeight::NORMAL;
        let mut style = FontStyle::Normal;
        let mut size = None;
        let mut size_index = 0;
        for (i, token) in tokens.iter().enumerate() {
            if let Some(px) = parse_font_size(token) {
                size = Some(px);
                size_index = i;
                break;
            }
            match token.to_ascii_lowercase().as_str() {
                "italic" => style = FontStyle::Italic,
                "oblique" => style = FontStyle::Oblique,
                "bold" => weight = FontWeight::BOLD,
                "bolder" => weight = FontWeight(700),
                "lighter" => weight = FontWeight(300),
                "normal" | "small-caps" | "ultra-condensed" | "condensed" | "expanded"
                | "semi-condensed" | "semi-expanded" | "extra-condensed" | "extra-expanded"
                | "ultra-expanded" => {}
                other => {
                    if let Ok(n) = other.parse::<u16>()
                        && (1..=1000).contains(&n)
                    {
                        weight = FontWeight(n);
                    }
                }
            }
        }
        let size = size?;
        if !size.is_finite() || size <= 0.0 {
            return None;
        }
        let family = tokens[size_index + 1..].join(" ");
        let families = parse_families(&family);
        if families.is_empty() {
            return None;
        }
        Some(FontSpec {
            size,
            weight,
            style,
            families,
        })
    }

    pub fn descriptor(&self) -> FontDescriptor {
        FontDescriptor {
            families: self.families.clone().into(),
            size: self.size,
            weight: self.weight,
            style: self.style,
            scope: FontScope::NONE,
            script: Default::default(),
            settings: None,
            spaced: false,
        }
    }
}

fn parse_font_size(token: &str) -> Option<f32> {
    let token = token.split('/').next()?;
    let lower = token.to_ascii_lowercase();
    let units = [
        ("px", 1.0),
        ("pt", 96.0 / 72.0),
        ("pc", 16.0),
        ("in", 96.0),
        ("cm", 96.0 / 2.54),
        ("mm", 96.0 / 25.4),
        ("rem", 16.0),
        ("em", 16.0),
        ("%", 16.0 / 100.0),
    ];
    for (suffix, scale) in units {
        if let Some(number) = lower.strip_suffix(suffix)
            && !number.is_empty()
        {
            let value: f32 = number.parse().ok()?;
            if value.is_finite() {
                return Some(value * scale);
            }
        }
    }
    None
}

/// Parse a CSS (canvas) font family list.
pub fn parse_families(input: &str) -> Vec<FontFamily> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    for ch in input.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            None => match ch {
                '"' | '\'' => quote = Some(ch),
                ',' => {
                    push_family(&mut out, current.trim());
                    current.clear();
                }
                _ => current.push(ch),
            },
        }
    }
    push_family(&mut out, current.trim());
    out
}

fn push_family(out: &mut Vec<FontFamily>, name: &str) {
    if name.is_empty() {
        return;
    }
    let lower = name.to_ascii_lowercase();
    let family = match lower.as_str() {
        "serif" => FontFamily::Serif,
        "sans-serif" => FontFamily::SansSerif,
        "monospace" => FontFamily::Monospace,
        "cursive" => FontFamily::Cursive,
        "fantasy" => FontFamily::Fantasy,
        "system-ui" => FontFamily::SystemUi,
        _ => FontFamily::Named(name.to_owned()),
    };
    out.push(family);
}

fn default_font() -> FontSpec {
    FontSpec {
        size: 10.0,
        weight: FontWeight::NORMAL,
        style: FontStyle::Normal,
        families: vec![FontFamily::SansSerif],
    }
}

fn baseline_offset(baseline: u8, ascent: f32, descent: f32) -> f32 {
    match baseline {
        1 => ascent,
        2 => (ascent - descent) / 2.0,
        3 => -descent,
        4 => ascent * 0.8,
        5 => descent,
        _ => 0.0,
    }
}

fn scale_transform(anchor: f32, xscale: f32) -> Transform {
    if (xscale - 1.0).abs() < 1e-6 {
        return Transform::identity();
    }
    Transform::from_translate(anchor, 0.0)
        .post_concat(Transform::from_scale(xscale, 1.0))
        .post_concat(Transform::from_translate(-anchor, 0.0))
}

fn align_offset(align: u8, width: f32) -> f32 {
    match align {
        1 | 3 => -width,
        4 => -width / 2.0,
        _ => 0.0,
    }
}

/// `measureText` metrics: `[width, actualLeft, actualRight, actualAscent,
/// actualDescent, fontAscent, fontDescent, xHeight]`.
fn measure(
    font: &str,
    content: &str,
    direction: u8,
    align: u8,
    text_sys: &dyn TextSystem,
) -> [f32; 8] {
    let Some(spec) = FontSpec::parse(font) else {
        return [0.0; 8];
    };
    let dir = if direction == 1 {
        Direction::Rtl
    } else {
        Direction::Ltr
    };
    let shaped = text_sys.shape_with_direction(content, &spec.descriptor(), dir);
    let metrics = shaped.metrics;
    let width = shaped.width;
    let anchor = align_offset(align, width);
    let (left, right) = match align {
        1 | 3 => (width, 0.0),
        4 => (width / 2.0, width / 2.0),
        _ => (0.0, width),
    };
    let _ = anchor;
    let empty = content.is_empty();
    [
        width,
        left,
        right,
        if empty { 0.0 } else { metrics.ascent },
        if empty { 0.0 } else { metrics.descent },
        metrics.ascent,
        metrics.descent,
        metrics.x_height,
    ]
}

struct Run {
    pixmap: Pixmap,
    x: i32,
    y: i32,
    rect: Rect,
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
    /// Run `draw` with the blend mode to use. The modes that change pixels
    /// beside the shape too (`copy` clears them) act on everything within
    /// the clip. `own`: the canvas is drawn onto itself.
    fn composited(&mut self, blend: BlendMode, own: bool, draw: impl FnOnce(&mut Self, BlendMode)) {
        let bounded = !matches!(
            blend,
            BlendMode::Source
                | BlendMode::SourceIn
                | BlendMode::SourceOut
                | BlendMode::DestinationIn
                | BlendMode::DestinationAtop
        );
        if bounded {
            draw(self, blend);
            return;
        }
        if blend == BlendMode::Source && !own {
            self.fill_all(SkColor::TRANSPARENT, BlendMode::Source);
            draw(self, BlendMode::SourceOver);
        } else {
            let Some(layer) = Pixmap::new(self.surf.width, self.surf.height) else {
                return;
            };
            // (The clip applies to the layer as a whole.)
            let clips = std::mem::take(&mut self.surf.clips);
            self.surf.clip_dirty = true;
            self.under = self.surf.pixmap.replace(layer);
            draw(self, BlendMode::SourceOver);
            let layer = std::mem::replace(&mut self.surf.pixmap, self.under.take());
            self.surf.clips = clips;
            self.surf.clip_dirty = true;
            if let (Some(layer), (Some(pixmap), mask)) = (layer, self.surf.parts()) {
                let paint = PixmapPaint {
                    blend_mode: blend,
                    ..PixmapPaint::default()
                };
                pixmap.draw_pixmap(0, 0, layer.as_ref(), &paint, Transform::identity(), mask);
            }
        }
        if !self.surf.alpha {
            self.fill_all(SkColor::BLACK, BlendMode::DestinationOver);
        }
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
                let shadow = r.shadow();
                let alpha = alpha(r.f32());
                let blend = blend_mode(r.u8());
                let path = r.path();
                if let (Some(style), Some(path)) = (style, path) {
                    self.composited(blend, false, |cx, blend| {
                        cx.shadow_path(&path, ctm, rule, None, &shadow, alpha, blend);
                        cx.draw(path, ctm, rule, None, &style, alpha, blend, None);
                    });
                }
            }
            5 => {
                let ctm = r.transform();
                let style = r.style();
                let line = r.line();
                let shadow = r.shadow();
                let alpha = alpha(r.f32());
                let blend = blend_mode(r.u8());
                let path = r.path();
                if let (Some(style), Some(path)) = (style, path) {
                    self.stroke_shape(path, ctm, &line, &style, &shadow, alpha, blend);
                }
            }
            6 => {
                let ctm = r.transform();
                let style = r.style();
                let shadow = r.shadow();
                let alpha = alpha(r.f32());
                let blend = blend_mode(r.u8());
                let (x, y, w, h) = (r.f32(), r.f32(), r.f32(), r.f32());
                if let (Some(style), Some((x, y, w, h))) = (style, norm_rect(x, y, w, h)) {
                    let path = rect_path(x, y, w, h);
                    let rule = FillRule::Winding;
                    self.composited(blend, false, |cx, blend| {
                        cx.shadow_path(&path, ctm, rule, None, &shadow, alpha, blend);
                        cx.draw(path, ctm, rule, None, &style, alpha, blend, None);
                    });
                }
            }
            7 => {
                let ctm = r.transform();
                let style = r.style();
                let line = r.line();
                let shadow = r.shadow();
                let alpha = alpha(r.f32());
                let blend = blend_mode(r.u8());
                let (x, y, w, h) = (r.f32(), r.f32(), r.f32(), r.f32());
                if let (Some(style), Some((x, y, w, h))) = (style, norm_rect(x, y, w, h)) {
                    let path = rect_path(x, y, w, h);
                    self.stroke_shape(path, ctm, &line, &style, &shadow, alpha, blend);
                }
            }
            8 => {
                let ctm = r.transform();
                let (x, y, w, h) = (r.f32(), r.f32(), r.f32(), r.f32());
                if let Some((x, y, w, h)) = norm_rect(x, y, w, h) {
                    self.clear_rect(ctm, x, y, w, h);
                }
            }
            9 => {
                let ctm = r.transform();
                let src_kind = r.u8();
                let src_id = r.u32();
                let (sx, sy, sw, sh) = (r.f32(), r.f32(), r.f32(), r.f32());
                let (dx, dy, dw, dh) = (r.f32(), r.f32(), r.f32(), r.f32());
                let smooth = r.u8() != 0;
                let shadow = r.shadow();
                let alpha = alpha(r.f32());
                let blend = blend_mode(r.u8());
                let own = src_kind == 1 && src_id == self.handle;
                let from = norm_rect(sx, sy, sw, sh);
                // (Negative sizes extend the other way, they do not mirror.)
                let to = norm_rect(dx, dy, dw, dh);
                if let (Some(from), Some(to)) = (from, to) {
                    self.composited(blend, own, |cx, blend| {
                        cx.draw_image(
                            ctm,
                            (src_kind, src_id),
                            from,
                            to,
                            smooth,
                            &shadow,
                            alpha,
                            blend,
                        );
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

    fn clear_rect(&mut self, ctm: Transform, x: f32, y: f32, w: f32, h: f32) {
        let path = rect_path(x, y, w, h);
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
            &path,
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

    #[allow(clippy::too_many_arguments)]
    fn stroke_shape(
        &mut self,
        path: Path,
        ctm: Transform,
        line: &Line,
        style: &Style,
        shadow: &Shadow,
        alpha: f32,
        blend: BlendMode,
    ) {
        let rule = FillRule::Winding;
        self.composited(blend, false, |cx, blend| {
            cx.shadow_path(&path, ctm, rule, Some(line), shadow, alpha, blend);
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
            Some(stroke) => pixmap.stroke_path(path, &paint, stroke, ctm, mask),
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
        self.apply_shadow(&mut mask, ctm, shadow, alpha, blend);
    }

    fn apply_shadow(
        &mut self,
        mask: &mut Mask,
        ctm: Transform,
        shadow: &Shadow,
        alpha: f32,
        blend: BlendMode,
    ) {
        if shadow.blur > 0.0 {
            blur_mask(mask, (shadow.blur * 0.5).round().max(1.0) as u32);
        }
        let dx = ctm.sx * shadow.dx + ctm.kx * shadow.dy;
        let dy = ctm.ky * shadow.dx + ctm.sy * shadow.dy;
        let shifted = shift_mask(mask, dx.round() as i32, dy.round() as i32);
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
                self.apply_shadow(&mut mask, ctm, shadow, alpha, blend);
            }
        }
        if let (Some(pixmap), mask) = self.surf.parts() {
            let paint = paint(alpha.clamp(0.0, 1.0), blend);
            pixmap.fill_path(&path, &paint, FillRule::Winding, ctm, mask);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn text_op(&mut self, r: &mut Reader<'_>, stroke: bool) {
        let ctm = r.transform();
        let style = r.style();
        let shadow = r.shadow();
        let alpha = alpha(r.f32());
        let blend = blend_mode(r.u8());
        let font = r.string();
        let content = r.string();
        let (x, y) = (r.f32(), r.f32());
        let align = r.u8();
        let baseline = r.u8();
        let direction = r.u8();
        // `maxWidth` condense (`fillText`/`strokeText` step 5).
        let xscale = r.f32();
        let line = stroke.then(|| r.line());
        if let Some(style) = style {
            self.composited(blend, false, |cx, blend| {
                cx.fill_text(
                    ctm,
                    &style,
                    &shadow,
                    alpha,
                    blend,
                    font,
                    content,
                    x,
                    y,
                    align,
                    baseline,
                    direction,
                    xscale,
                    line.as_ref(),
                );
            });
        }
    }

    /// `fillText` (no `stroke`) or `strokeText` (glyph outlines stroked).
    #[allow(clippy::too_many_arguments)]
    fn fill_text(
        &mut self,
        ctm: Transform,
        style: &Style,
        shadow: &Shadow,
        alpha: f32,
        blend: BlendMode,
        font: &str,
        content: &str,
        x: f32,
        y: f32,
        align: u8,
        baseline: u8,
        direction: u8,
        xscale: f32,
        stroke: Option<&Line>,
    ) {
        if content.is_empty() {
            return;
        }
        let spec = FontSpec::parse(font).unwrap_or_else(default_font);
        let ctm = ctm.post_concat(scale_transform(x, xscale));
        if let Some(line) = stroke
            && let Some(path) = self.text_outline(&spec, content, x, y, align, baseline, direction)
        {
            let stroke_style = stroke_of(line);
            self.shadow_path(
                &path,
                ctm,
                FillRule::Winding,
                Some(line),
                shadow,
                alpha,
                blend,
            );
            self.draw(
                path,
                ctm,
                FillRule::Winding,
                Some(&stroke_style),
                style,
                alpha,
                blend,
                None,
            );
            return;
        }
        if shadow.present
            && shadow.color.alpha() > 0.0
            && let Some(run) = self.text_run(&spec, content, x, y, align, baseline, direction, None)
            && let Some(mut mask) = self.mask_from_run(&run, ctm)
        {
            self.apply_shadow(&mut mask, ctm, shadow, alpha, blend);
        }
        match style {
            Style::Solid(color) => {
                let Some(run) = self.text_run(
                    &spec,
                    content,
                    x,
                    y,
                    align,
                    baseline,
                    direction,
                    Some(*color),
                ) else {
                    return;
                };
                let (pixmap, mask) = self.surf.parts();
                let Some(pixmap) = pixmap else {
                    return;
                };
                pixmap.draw_pixmap(
                    run.x,
                    run.y,
                    run.pixmap.as_ref(),
                    &PixmapPaint {
                        opacity: alpha.clamp(0.0, 1.0),
                        blend_mode: blend,
                        quality: FilterQuality::Bilinear,
                    },
                    ctm,
                    mask,
                );
            }
            _ => {
                let Some(run) =
                    self.text_run(&spec, content, x, y, align, baseline, direction, None)
                else {
                    return;
                };
                let Some(mask) = self.mask_from_run(&run, ctm) else {
                    return;
                };
                self.fill_region(run.rect, ctm, style, alpha, blend, Some(&mask));
            }
        }
    }

    /// Glyph outlines of `content` as one user-space path (font units scaled
    /// by the font size), positioned like the filled run. `None` when no
    /// glyph has an outline (bitmap color glyphs).
    #[allow(clippy::too_many_arguments)]
    fn text_outline(
        &self,
        spec: &FontSpec,
        content: &str,
        x: f32,
        y: f32,
        align: u8,
        baseline: u8,
        direction: u8,
    ) -> Option<Path> {
        let dir = if direction == 1 {
            Direction::Rtl
        } else {
            Direction::Ltr
        };
        let shaped = self
            .text
            .shape_with_direction(content, &spec.descriptor(), dir);
        let anchor = x + align_offset(align, shaped.width);
        let baseline_y =
            y + baseline_offset(baseline, shaped.metrics.ascent, shaped.metrics.descent);
        let mut builder = PathBuilder::new();
        let mut pen = anchor;
        let mut any = false;
        for glyph in &shaped.glyphs {
            if let Some(outline) = self.text.glyph_outline(glyph.font, glyph.glyph_id) {
                let scale = spec.size / outline.units_per_em.max(1.0);
                let gx = pen + glyph.x_offset;
                let gy = baseline_y + glyph.y_offset;
                let mut point = 0usize;
                let mut next = || {
                    let p = outline.points.get(point).copied().unwrap_or((0.0, 0.0));
                    point += 1;
                    (gx + p.0 * scale, gy - p.1 * scale)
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
                            let c = next();
                            let p = next();
                            builder.quad_to(c.0, c.1, p.0, p.1);
                        }
                        OutlineVerb::Cubic => {
                            let c1 = next();
                            let c2 = next();
                            let p = next();
                            builder.cubic_to(c1.0, c1.1, c2.0, c2.1, p.0, p.1);
                        }
                        OutlineVerb::Close => builder.close(),
                    }
                }
                any = true;
            }
            pen += glyph.x_advance;
        }
        if any { builder.finish() } else { None }
    }

    fn mask_from_run(&mut self, run: &Run, ctm: Transform) -> Option<Mask> {
        let (width, height) = (self.surf.width, self.surf.height);
        let mut scratch = Pixmap::new(width, height)?;
        scratch.draw_pixmap(
            run.x,
            run.y,
            run.pixmap.as_ref(),
            &PixmapPaint {
                quality: FilterQuality::Bilinear,
                ..PixmapPaint::default()
            },
            ctm,
            None,
        );
        Some(Mask::from_pixmap(scratch.as_ref(), MaskType::Alpha))
    }

    /// Fill `rect` (user space) with a non-solid style through `mask`.
    fn fill_region(
        &mut self,
        rect: Rect,
        ctm: Transform,
        style: &Style,
        alpha: f32,
        blend: BlendMode,
        extra: Option<&Mask>,
    ) {
        let path = PathBuilder::from_rect(rect);
        self.draw(
            path,
            ctm,
            FillRule::Winding,
            None,
            style,
            alpha,
            blend,
            extra,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn text_run(
        &self,
        spec: &FontSpec,
        content: &str,
        x: f32,
        y: f32,
        align: u8,
        baseline: u8,
        direction: u8,
        color: Option<SkColor>,
    ) -> Option<Run> {
        let dir = if direction == 1 {
            Direction::Rtl
        } else {
            Direction::Ltr
        };
        let shaped = self
            .text
            .shape_with_direction(content, &spec.descriptor(), dir);
        let metrics = shaped.metrics;
        let width = shaped.width;
        let anchor = x + align_offset(align, width);
        let baseline_y = y + baseline_offset(baseline, metrics.ascent, metrics.descent);
        let pad = 2.0;
        let x0 = (anchor.min(anchor + width) - pad).floor();
        let x1 = (anchor.max(anchor + width) + pad).ceil();
        let y0 = (baseline_y - metrics.ascent - pad).floor();
        let y1 = (baseline_y + metrics.descent + pad).ceil();
        let (rw, rh) = ((x1 - x0) as i32, (y1 - y0) as i32);
        if rw <= 0 || rh <= 0 || u64::from(rw as u32) * u64::from(rh as u32) > MAX_CANVAS_PIXELS {
            return None;
        }
        let mut pixmap = Pixmap::new(rw as u32, rh as u32)?;
        let mut pen = anchor;
        for glyph in &shaped.glyphs {
            let bucket = ((pen - pen.floor()) * 4.0) as u8;
            let key = GlyphKey::new(glyph.font, glyph.glyph_id, spec.size, bucket);
            let Some(image) = self.text.rasterize_glyph(&key) else {
                pen += glyph.x_advance;
                continue;
            };
            let gx = (pen + glyph.x_offset + image.left as f32 - x0).round() as i32;
            let gy = (baseline_y + glyph.y_offset - image.top as f32 - y0).round() as i32;
            composite_glyph(&mut pixmap, &image, gx, gy, color);
            pen += glyph.x_advance;
        }
        Some(Run {
            pixmap,
            x: x0 as i32,
            y: y0 as i32,
            rect: Rect::from_ltrb(x0, y0, x1, y1)?,
        })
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

fn rect_path(x: f32, y: f32, w: f32, h: f32) -> Path {
    match Rect::from_xywh(x, y, w, h) {
        Some(rect) => PathBuilder::from_rect(rect),
        // An empty path paints nothing.
        None => PathBuilder::new().finish().expect("empty path"),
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
            let stroke = stroke_of(line);
            if let Some(outline) = path.stroke(&stroke, 1.0) {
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
        && let Some(outline) = path.stroke(stroke, 1.0)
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

fn blur_mask(mask: &mut Mask, radius: u32) {
    let r = radius.min(512) as i32;
    if r == 0 {
        return;
    }
    let w = mask.width() as i32;
    let h = mask.height() as i32;
    if w <= 0 || h <= 0 {
        return;
    }
    let data = mask.data_mut();
    let mut tmp = vec![0u8; data.len()];
    let window = (2 * r + 1) as u32;
    // Three box passes: a close approximation of a Gaussian with
    // sigma ≈ radius (matches Chrome's `shadowBlur / 2` sigma).
    for _ in 0..3 {
        for y in 0..h {
            let row = (y * w) as usize;
            let mut sum = 0u32;
            for k in -r..=r {
                sum += u32::from(data[row + k.clamp(0, w - 1) as usize]);
            }
            for x in 0..w {
                tmp[row + x as usize] = (sum / window) as u8;
                let add = (x + r + 1).clamp(0, w - 1) as usize;
                let sub = (x - r).clamp(0, w - 1) as usize;
                sum = sum + u32::from(data[row + add]) - u32::from(data[row + sub]);
            }
        }
        for x in 0..w {
            let mut sum = 0u32;
            for k in -r..=r {
                sum += u32::from(tmp[(k.clamp(0, h - 1) * w + x) as usize]);
            }
            for y in 0..h {
                data[(y * w + x) as usize] = (sum / window) as u8;
                let add = (y + r + 1).clamp(0, h - 1);
                let sub = (y - r).clamp(0, h - 1);
                sum = sum + u32::from(tmp[(add * w + x) as usize])
                    - u32::from(tmp[(sub * w + x) as usize]);
            }
        }
    }
}

/// `isPointInPath`/`isPointInStroke` on a recorded path.
fn hit_test(path: &[u8], spec: &HitTest) -> bool {
    let Some(path) = decode_path(path) else {
        return false;
    };
    let shift = Transform::from_translate(-spec.x, -spec.y);
    let Some(local) = path.transform(shift) else {
        return false;
    };
    let ctm = Transform::from_row(
        spec.transform[0],
        spec.transform[1],
        spec.transform[2],
        spec.transform[3],
        spec.transform[4],
        spec.transform[5],
    );
    let mut mask = match Mask::new(1, 1) {
        Some(m) => m,
        None => return false,
    };
    if spec.stroke {
        let line = Line {
            width: spec.width,
            cap: spec.cap,
            join: spec.join,
            miter: spec.miter,
            dash_offset: spec.dash_offset,
            dash: spec.dash.clone(),
        };
        let stroke = stroke_of(&line);
        match local.stroke(&stroke, 1.0) {
            Some(outline) => mask.fill_path(&outline, FillRule::Winding, true, ctm),
            None => return false,
        }
    } else {
        mask.fill_path(&local, fill_rule(spec.rule), true, ctm);
    }
    mask.data().first().is_some_and(|&a| a > 0)
}
