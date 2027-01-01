//! Pages as a PDF ("Save as PDF"): text stays text that can be selected,
//! searched and copied, shapes stay sharp at any zoom, pictures keep their
//! pixels and links work. What PDF has no simple words for (shadows,
//! gradients, filters, masks, SVG) is painted by the page rasterizer and put
//! in its place as a picture.
//!
//! Glyphs are embedded as drawings of their outlines (Type 3 fonts of up to
//! 256 glyphs each), so every font works the same way: system, web, variable,
//! fallback. Only the glyphs used are written.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{self, Write};
use std::sync::Arc;

use lumen_common::display::{
    CornerRadii, DecorationLine, DecorationRun, DisplayItem, DisplayList, DisplayListBuilder,
    GlyphRun, Hole, ImageTiling, object_fit_rect,
};
use lumen_common::geom::{Edges, Point, Rect, Size};
use lumen_common::image::ImageRef;
use lumen_common::layout::PositionedGlyph;
use lumen_common::msg::PrintJob;
use lumen_common::style::{BorderStyle, Color, TextDecorationStyle, UnderlinePosition};
use lumen_common::text::{FaceGlyphs, FontKey, GlyphFormat, GlyphKey, OutlineVerb, TextSystem};

/// Pixels per CSS px of what is painted as a picture (288 dpi).
const PICTURE_SCALE: f32 = 3.0;

/// Tiles of a background drawn one by one; more become one picture.
const MAX_TILES: usize = 400;

/// Object numbers known before their content: the catalog, the page tree and
/// what all pages draw with.
const CATALOG: usize = 1;
const PAGE_TREE: usize = 2;
const RESOURCES: usize = 3;

fn deflate(data: &[u8]) -> Vec<u8> {
    let mut out = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    let written = out.write_all(data);
    debug_assert!(written.is_ok(), "into memory");
    out.finish().unwrap_or_default()
}

/// A number as short as it gets.
struct N(f32);

impl std::fmt::Display for N {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let v = if self.0.is_finite() { self.0 } else { 0.0 };
        let s = format!("{v:.3}");
        let s = s.trim_end_matches('0').trim_end_matches('.');
        f.write_str(if s == "-0" { "0" } else { s })
    }
}

/// Up to 256 glyphs of a face.
struct Font {
    object: usize,
    glyphs: Vec<u16>,
}

struct Face {
    key: FontKey,
    known: Option<FaceGlyphs>,
    units: f32,
    /// Where each glyph is: the font's index in [`Pdf::fonts`] and its code.
    codes: HashMap<u16, (usize, u8)>,
    /// Whether a glyph is a colored picture.
    colored: HashMap<u16, bool>,
    /// The font with room for more.
    open: Option<usize>,
}

const END_OF_STREAM: &[u8] = b"\nendstream\nendobj\n";

struct Pdf<'a, W: Write> {
    out: W,
    written: usize,
    /// Byte offset of each object (index = object number − 1).
    offsets: Vec<usize>,
    pages: Vec<usize>,
    faces: Vec<Face>,
    /// With the index of their face.
    fonts: Vec<(usize, Font)>,
    images: Vec<usize>,
    holes: Vec<Hole>,
    /// Pictures already written, by where they are in memory.
    known_images: HashMap<usize, Option<usize>>,
    /// Alphas in use.
    alphas: Vec<u8>,
    painter: &'a dyn DisplayListBuilder,
    text: &'a dyn TextSystem,
}

/// One page being written: its drawing, and what limits it.
struct Page {
    ops: String,
    /// What can be seen, innermost last (document px).
    clips: Vec<Rect>,
    /// Document px to device px of pictures.
    scale: f32,
    fixed: Point,
}

impl Page {
    fn seen(&self) -> Rect {
        self.clips.last().copied().unwrap_or(Rect::ZERO)
    }

    fn push_clip(&mut self, area: Rect) {
        let inside = self.seen().intersection(&area).unwrap_or(Rect::ZERO);
        self.clips.push(inside);
    }

    fn rect(&mut self, r: &Rect) {
        let _ = write!(
            self.ops,
            "{} {} {} {} re ",
            N(r.x),
            N(r.y),
            N(r.width),
            N(r.height)
        );
    }

    /// `r` with round corners as a path.
    fn rounded(&mut self, r: &Rect, radii: &CornerRadii) {
        if radii.is_zero() {
            self.rect(r);
            return;
        }
        // How far the handles of a quarter circle are out.
        const K: f32 = 0.552_284_8;
        let [tl, tr, br, bl] = radii.0;
        let (x0, y0, x1, y1) = (r.x, r.y, r.max_x(), r.max_y());
        let o = &mut self.ops;
        let _ = write!(o, "{} {} m ", N(x0 + tl.width), N(y0));
        line(o, (x1 - tr.width, y0));
        curve(
            o,
            (x1 - tr.width * (1.0 - K), y0),
            (x1, y0 + tr.height * (1.0 - K)),
            (x1, y0 + tr.height),
        );
        line(o, (x1, y1 - br.height));
        curve(
            o,
            (x1, y1 - br.height * (1.0 - K)),
            (x1 - br.width * (1.0 - K), y1),
            (x1 - br.width, y1),
        );
        line(o, (x0 + bl.width, y1));
        curve(
            o,
            (x0 + bl.width * (1.0 - K), y1),
            (x0, y1 - bl.height * (1.0 - K)),
            (x0, y1 - bl.height),
        );
        line(o, (x0, y0 + tl.height));
        curve(
            o,
            (x0, y0 + tl.height * (1.0 - K)),
            (x0 + tl.width * (1.0 - K), y0),
            (x0 + tl.width, y0),
        );
        self.ops.push_str("h ");
    }

    fn polygon(&mut self, points: &[Point]) {
        for (i, p) in points.iter().enumerate() {
            let verb = if i == 0 { "m" } else { "l" };
            let _ = write!(self.ops, "{} {} {verb} ", N(p.x), N(p.y));
        }
        self.ops.push_str("h ");
    }
}

type Xy = (f32, f32);

fn line(out: &mut String, p: Xy) {
    let _ = write!(out, "{} {} l ", N(p.0), N(p.1));
}

fn curve(out: &mut String, a: Xy, b: Xy, p: Xy) {
    for (x, y) in [a, b, p] {
        let _ = write!(out, "{} {} ", N(x), N(y));
    }
    out.push_str("c ");
}

/// Where the group opened at `at` ends (its `PopClip`).
fn group_end(items: &[DisplayItem], at: usize) -> usize {
    let mut depth = 0usize;
    for (i, item) in items.iter().enumerate().skip(at) {
        match item {
            DisplayItem::PushClip { .. }
            | DisplayItem::PushMask { .. }
            | DisplayItem::PushGradientMask { .. }
            | DisplayItem::PushMaskLayers { .. }
            | DisplayItem::PushTextMask { .. }
            | DisplayItem::PushClipPolygon { .. }
            | DisplayItem::PushFilter { .. } => depth += 1,
            DisplayItem::PopClip => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
    }
    items.len().saturating_sub(1)
}

fn run_bounds(glyphs: &[PositionedGlyph], size: f32) -> Option<Rect> {
    let (first, last) = (glyphs.first()?, glyphs.last()?);
    let (mut x0, mut x1) = (first.x.min(last.x), first.x.max(last.x));
    let (mut y0, mut y1) = (first.y, first.y);
    for g in glyphs {
        (x0, x1) = (x0.min(g.x), x1.max(g.x));
        (y0, y1) = (y0.min(g.y), y1.max(g.y));
    }
    // (Ink may reach out of the em box.)
    let reach = size * 2.0;
    Some(Rect::new(
        x0 - reach,
        y0 - reach,
        x1 - x0 + 2.0 * reach,
        y1 - y0 + 2.0 * reach,
    ))
}

/// What `item` may paint on; `None`: anywhere.
fn bounds(item: &DisplayItem) -> Option<Rect> {
    let grown =
        |r: &Rect, by: f32| Rect::new(r.x - by, r.y - by, r.width + 2.0 * by, r.height + 2.0 * by);
    match item {
        DisplayItem::Rect { rect, .. }
        | DisplayItem::Border { rect, .. }
        | DisplayItem::Image { rect, .. }
        | DisplayItem::Video { rect, .. }
        | DisplayItem::Icon { rect, .. }
        | DisplayItem::Frame { rect, .. }
        | DisplayItem::PushClip { rect, .. } => Some(grown(rect, 1.0)),
        DisplayItem::Gradient { tiling, .. }
        | DisplayItem::TiledImage { tiling, .. }
        | DisplayItem::PushMask { tiling, .. }
        | DisplayItem::PushGradientMask { tiling, .. } => Some(tiling.area),
        DisplayItem::PushFilter { bounds, .. } => Some(*bounds),
        DisplayItem::Glyphs {
            font_size, glyphs, ..
        } => run_bounds(glyphs, *font_size),
        DisplayItem::TextShadow {
            run, offset, blur, ..
        } => {
            let r = run_bounds(&run.glyphs, run.font_size)?;
            Some(grown(&r, blur * 2.0 + offset.x.abs().max(offset.y.abs())))
        }
        DisplayItem::BoxShadow {
            rect,
            offset,
            blur,
            spread,
            inset,
            ..
        } => Some(if *inset {
            *rect
        } else {
            let r = grown(rect, blur * 2.0 + spread.max(0.0) + 1.0);
            r.translate(offset.x, offset.y)
        }),
        DisplayItem::TextStroke { .. } => item.bounds(),
        DisplayItem::Decoration(run) => Some(run.bounds()),
        DisplayItem::PushClipPolygon { points } => {
            let x = points.iter().map(|p| p.x);
            let y = points.iter().map(|p| p.y);
            let x0 = x.clone().fold(f32::INFINITY, f32::min);
            let y0 = y.clone().fold(f32::INFINITY, f32::min);
            let x1 = x.fold(f32::NEG_INFINITY, f32::max);
            let y1 = y.fold(f32::NEG_INFINITY, f32::max);
            (x1 >= x0 && y1 >= y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
        }
        _ => None,
    }
}

impl<'a, W: Write> Pdf<'a, W> {
    fn new(
        out: W,
        painter: &'a dyn DisplayListBuilder,
        text: &'a dyn TextSystem,
    ) -> io::Result<Pdf<'a, W>> {
        let mut pdf = Pdf {
            out,
            written: 0,
            offsets: vec![0; RESOURCES],
            pages: Vec::new(),
            faces: Vec::new(),
            fonts: Vec::new(),
            images: Vec::new(),
            holes: Vec::new(),
            known_images: HashMap::new(),
            alphas: Vec::new(),
            painter,
            text,
        };
        pdf.put(b"%PDF-1.5\n%\xE2\xE3\xCF\xD3\n")?;
        Ok(pdf)
    }

    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.out.write_all(bytes)?;
        self.written += bytes.len();
        Ok(())
    }

    /// An object number whose content comes later.
    fn reserve(&mut self) -> usize {
        self.offsets.push(0);
        self.offsets.len()
    }

    fn object(&mut self, n: usize, body: &str) -> io::Result<()> {
        self.offsets[n - 1] = self.written;
        self.put(format!("{n} 0 obj\n{body}\nendobj\n").as_bytes())
    }

    /// `dict`: entries beside the length.
    fn stream(&mut self, dict: &str, data: &[u8]) -> io::Result<usize> {
        let n = self.reserve();
        self.offsets[n - 1] = self.written;
        let len = data.len();
        self.put(format!("{n} 0 obj\n<< {dict} /Length {len} >>\nstream\n").as_bytes())?;
        self.put(data)?;
        self.put(END_OF_STREAM)?;
        Ok(n)
    }

    fn color(&mut self, page: &mut Page, color: Color, opacity: f32) {
        let c = |v: u8| N(f32::from(v) / 255.0);
        let _ = write!(page.ops, "{} {} {} rg ", c(color.r), c(color.g), c(color.b));
        self.alpha(page, (f32::from(color.a) * opacity).round() as u8);
    }

    fn alpha(&mut self, page: &mut Page, alpha: u8) {
        if !self.alphas.contains(&alpha) {
            self.alphas.push(alpha);
        }
        let _ = write!(page.ops, "/A{alpha} gs ");
    }

    /// Where `glyph` is in the fonts written.
    fn code(&mut self, face: usize, glyph: u16) -> (usize, u8) {
        if let Some(&at) = self.faces[face].codes.get(&glyph) {
            return at;
        }
        let font = match self.faces[face].open {
            Some(f) if self.fonts[f].1.glyphs.len() < 256 => f,
            _ => {
                let object = self.reserve();
                let glyphs = Vec::new();
                self.fonts.push((face, Font { object, glyphs }));
                self.fonts.len() - 1
            }
        };
        self.faces[face].open = Some(font);
        let glyphs = &mut self.fonts[font].1.glyphs;
        let at = (font, glyphs.len() as u8);
        glyphs.push(glyph);
        self.faces[face].codes.insert(glyph, at);
        at
    }

    fn face(&mut self, key: FontKey, glyph: u16) -> usize {
        if let Some(i) = self.faces.iter().position(|f| f.key == key) {
            return i;
        }
        let units = self
            .text
            .glyph_outline(key, glyph)
            .map_or(1000.0, |o| o.units_per_em);
        self.faces.push(Face {
            key,
            known: self.text.face_glyphs(key),
            units,
            codes: HashMap::new(),
            colored: HashMap::new(),
            open: None,
        });
        self.faces.len() - 1
    }

    /// Whether `glyph` is a picture of its own colors (an emoji).
    fn colored(&mut self, face: usize, glyph: u16) -> bool {
        if let Some(&known) = self.faces[face].colored.get(&glyph) {
            return known;
        }
        let key = GlyphKey::new(self.faces[face].key, glyph, 32.0, 0);
        let image = self.text.rasterize_glyph(&key);
        let colored = image.is_some_and(|i| i.format == GlyphFormat::Rgba);
        self.faces[face].colored.insert(glyph, colored);
        colored
    }

    fn glyphs(&mut self, page: &mut Page, color: Color, size: f32, glyphs: &[PositionedGlyph]) {
        if size <= 0.0 {
            return;
        }
        page.ops.push_str("BT ");
        self.color(page, color, 1.0);
        let mut current = None;
        let mut line = f32::NAN;
        // Where the pen of the PDF is.
        let mut pen = 0.0;
        let mut open = false;
        for g in glyphs {
            let face = self.face(g.font, g.glyph_id);
            let (font, code) = self.code(face, g.glyph_id);
            let known = self.faces[face].known.as_ref();
            let advance = known
                .and_then(|k| k.advances.get(usize::from(g.glyph_id)))
                .copied()
                .unwrap_or(0.5);
            let moved = g.x - pen;
            if current != Some(font) || line != g.y || moved.abs() > size * 20.0 {
                if open {
                    page.ops.push_str("] TJ ");
                }
                if current != Some(font) {
                    let _ = write!(page.ops, "/F{font} {} Tf ", N(size));
                }
                let _ = write!(page.ops, "1 0 0 -1 {} {} Tm [", N(g.x), N(g.y));
                (current, line, open) = (Some(font), g.y, true);
            } else if moved.abs() > size * 0.001 {
                let _ = write!(page.ops, "{}", N(-moved / size * 1000.0));
            }
            let _ = write!(page.ops, "<{code:02X}>");
            pen = g.x + advance * size;
        }
        if open {
            page.ops.push_str("] TJ ");
        }
        page.ops.push_str("ET\n");
    }

    /// `items` as a picture, where they are.
    fn picture(&mut self, page: &mut Page, items: &[DisplayItem]) -> io::Result<()> {
        // A group paints where its first item lets it.
        let area = match items {
            [] => return Ok(()),
            [first, ..] => bounds(first).unwrap_or_else(|| page.seen()),
        };
        let Some(area) = area.intersection(&page.seen()) else {
            return Ok(());
        };
        if area.width <= 0.0 || area.height <= 0.0 {
            return Ok(());
        }
        let list = DisplayList {
            remote: None,
            gap: None,
            items: items.to_vec(),
            size: Size::new(area.max_x(), area.max_y()),
            background: Color::TRANSPARENT,
        };
        let scale = page.scale;
        let Some(image) = self
            .painter
            .picture(&list, area, page.fixed, scale, self.text)
        else {
            return Ok(());
        };
        if image.pixels.chunks_exact(4).all(|p| p[3] == 0) {
            return Ok(());
        }
        let object = self.image_object(image.width, image.height, &image.pixels)?;
        // (Its pixels are whole ones of the scale.)
        let (x, y) = ((area.x * scale).floor(), (area.y * scale).floor());
        let at = Rect::new(
            x / scale,
            y / scale,
            image.width as f32 / scale,
            image.height as f32 / scale,
        );
        self.alpha(page, 255);
        draw(page, object, &at);
        Ok(())
    }

    /// Write premultiplied RGBA pixels; the number in [`Self::images`].
    fn image_object(&mut self, w: u32, h: u32, rgba: &[u8]) -> io::Result<usize> {
        let opaque = rgba.chunks_exact(4).all(|p| p[3] == 255);
        let mut rgb = Vec::with_capacity(rgba.len() / 4 * 3);
        for p in rgba.chunks_exact(4) {
            let a = u32::from(p[3]);
            let plain = |c: u8| match a {
                0 => 0,
                a => ((u32::from(c) * 255 + a / 2) / a).min(255) as u8,
            };
            rgb.extend(p[..3].iter().map(|&c| plain(c)));
        }
        let mask = if opaque {
            String::new()
        } else {
            let alpha: Vec<u8> = rgba.chunks_exact(4).map(|p| p[3]).collect();
            let dict = format!(
                "/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray \
                 /BitsPerComponent 8 /Filter /FlateDecode"
            );
            let mask = self.stream(&dict, &deflate(&alpha))?;
            format!(" /SMask {mask} 0 R")
        };
        // Photos are smaller as such.
        let packed = scanlines(w, h, &rgb)?;
        let photo = (opaque && packed.len() > 64 << 10)
            .then(|| lumen_paint::canvas::encode_jpeg(w, h, rgba, 0.9))
            .flatten()
            .filter(|jpeg| jpeg.len() < packed.len() / 2);
        let (filter, data) = match photo {
            Some(jpeg) => ("/Filter /DCTDecode".to_owned(), jpeg),
            None => (
                format!(
                    "/Filter /FlateDecode /DecodeParms << /Predictor 15 /Colors 3 \
                     /BitsPerComponent 8 /Columns {w} >>"
                ),
                packed,
            ),
        };
        let dict = format!(
            "/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceRGB \
             /BitsPerComponent 8 {filter}{mask}"
        );
        let object = self.stream(&dict, &data)?;
        self.images.push(object);
        Ok(self.images.len() - 1)
    }

    /// White pixels where the page of `frame` belongs, which is painted
    /// elsewhere.
    fn hole(&mut self, page: &mut Page, rect: &Rect, frame: u32) -> io::Result<()> {
        /// Most pixels of one.
        const MOST: f32 = 2e6;
        let area = rect.width * rect.height;
        if area.is_nan() || area < 1.0 {
            return Ok(());
        }
        let scale = page.scale.min((MOST / area).sqrt());
        let side = |px: f32| (px * scale).round().max(1.0) as u32;
        let (width, height) = (side(rect.width), side(rect.height));
        let white = vec![255; width as usize * height as usize * 3];
        let dict = format!(
            "/Type /XObject /Subtype /Image /Width {width} /Height {height} \
             /ColorSpace /DeviceRGB /BitsPerComponent 8"
        );
        let object = self.stream(&dict, &white)?;
        self.images.push(object);
        let at = self.written - END_OF_STREAM.len() - white.len();
        self.holes.push(Hole {
            frame,
            at: at as u64,
            width,
            height,
            scale,
        });
        self.alpha(page, 255);
        draw(page, self.images.len() - 1, rect);
        Ok(())
    }

    /// The bitmap of `image` as it is, if it is one and not far finer than
    /// what `drawn` (document px) shows of it.
    fn plain_image(
        &mut self,
        page: &Page,
        image: &ImageRef,
        drawn: &Rect,
    ) -> io::Result<Option<usize>> {
        let plain = image.vector.is_none() && image.stored.is_none() && image.inner.is_none();
        let full = image.pixels.len() == image.width as usize * image.height as usize * 4;
        let fine = image.width as f32 > drawn.width * page.scale * 2.0;
        if !plain || !full || image.pixels.is_empty() || fine {
            return Ok(None);
        }
        let key = Arc::as_ptr(image) as usize;
        if let Some(&known) = self.known_images.get(&key) {
            return Ok(known);
        }
        let object = self.image_object(image.width, image.height, &image.pixels)?;
        self.known_images.insert(key, Some(object));
        Ok(Some(object))
    }

    fn border(
        &mut self,
        page: &mut Page,
        rect: &Rect,
        widths: &Edges<f32>,
        colors: &Edges<Color>,
        styles: &Edges<BorderStyle>,
        radii: &CornerRadii,
    ) -> bool {
        let sides = [
            (widths.top, colors.top, styles.top),
            (widths.right, colors.right, styles.right),
            (widths.bottom, colors.bottom, styles.bottom),
            (widths.left, colors.left, styles.left),
        ];
        let drawn = sides
            .iter()
            .filter(|s| s.0 > 0.0 && !s.1.is_transparent())
            .filter(|s| !matches!(s.2, BorderStyle::None | BorderStyle::Hidden));
        let Some(&(_, color, _)) = drawn.clone().next() else {
            return true;
        };
        if drawn.clone().any(|s| s.2 != BorderStyle::Solid) {
            return false;
        }
        let inner = Rect::new(
            rect.x + widths.left,
            rect.y + widths.top,
            (rect.width - widths.left - widths.right).max(0.0),
            (rect.height - widths.top - widths.bottom).max(0.0),
        );
        if drawn.clone().count() == 4 && drawn.clone().all(|s| s.1 == color) {
            let [tl, tr, br, bl] = radii.0;
            let less = |s: Size, w: f32, h: f32| {
                Size::new((s.width - w).max(0.0), (s.height - h).max(0.0))
            };
            let within = CornerRadii([
                less(tl, widths.left, widths.top),
                less(tr, widths.right, widths.top),
                less(br, widths.right, widths.bottom),
                less(bl, widths.left, widths.bottom),
            ]);
            self.color(page, color, 1.0);
            page.rounded(rect, radii);
            page.rounded(&inner, &within);
            page.ops.push_str("f*\n");
            return true;
        }
        if !radii.is_zero() {
            return false;
        }
        // Each side to the diagonals of its corners.
        let p = Point::new;
        let (x0, y0, x1, y1) = (rect.x, rect.y, rect.max_x(), rect.max_y());
        let (a0, b0, a1, b1) = (inner.x, inner.y, inner.max_x(), inner.max_y());
        let shapes = [
            [p(x0, y0), p(x1, y0), p(a1, b0), p(a0, b0)],
            [p(x1, y0), p(x1, y1), p(a1, b1), p(a1, b0)],
            [p(x1, y1), p(x0, y1), p(a0, b1), p(a1, b1)],
            [p(x0, y1), p(x0, y0), p(a0, b0), p(a0, b1)],
        ];
        for ((width, color, style), shape) in sides.iter().zip(shapes) {
            if *width > 0.0 && *style == BorderStyle::Solid && !color.is_transparent() {
                self.color(page, *color, 1.0);
                page.polygon(&shape);
                page.ops.push_str("f\n");
            }
        }
        true
    }

    /// A solid line under, over or through text; `false`: another kind.
    fn decoration(&mut self, page: &mut Page, run: &DecorationRun) -> bool {
        if run.deco.style != TextDecorationStyle::Solid {
            return false;
        }
        let width = run.thickness(1.0);
        let gap = (width / 2.0).max(0.5);
        let offset = run.deco.underline_offset;
        let offset = offset.map(|o| o.resolve(run.deco.font_size));
        let y = run.baseline
            + match run.line {
                DecorationLine::Underline => match (run.deco.underline_position, offset) {
                    (UnderlinePosition::Under, o) => run.metrics.descent + gap + o.unwrap_or(0.0),
                    (UnderlinePosition::FromFont, o) => {
                        run.metrics.underline_offset + o.unwrap_or(0.0)
                    }
                    (UnderlinePosition::Auto, Some(o)) => o,
                    (UnderlinePosition::Auto, None) => gap,
                },
                DecorationLine::Overline => -run.metrics.ascent - width,
                DecorationLine::LineThrough => -run.metrics.ascent / 3.0 - width / 2.0,
            };
        let mut parts = vec![(run.x, run.x + run.width)];
        if let Some(skip) = &run.skip {
            for (a, b) in self.crossings(skip, y, y + width) {
                let (a, b) = (a - width, b + width);
                parts = parts
                    .into_iter()
                    .flat_map(|(p, q)| [(p, q.min(a)), (p.max(b), q)])
                    .filter(|(p, q)| q > p)
                    .collect();
            }
        }
        self.color(page, run.color, 1.0);
        for (a, b) in parts {
            page.rect(&Rect::new(a, y, b - a, width));
        }
        page.ops.push_str("f\n");
        true
    }

    /// Where the ink of `run` is between two heights.
    fn crossings(&self, run: &GlyphRun, top: f32, bottom: f32) -> Vec<(f32, f32)> {
        let mut out = Vec::new();
        for g in &run.glyphs {
            let Some(outline) = self.text.glyph_outline(g.font, g.glyph_id) else {
                continue;
            };
            let k = run.font_size / outline.units_per_em;
            let mut ink: Option<(f32, f32)> = None;
            let mut last: Option<(f32, f32)> = None;
            // (Between the points of a curve it is near the lines to its
            // handles.)
            for &(x, y) in &outline.points {
                let p = (g.x + x * k, g.y - y * k);
                if let Some(q) = last {
                    for i in 0..=4 {
                        let t = i as f32 / 4.0;
                        let (x, y) = (q.0 + (p.0 - q.0) * t, q.1 + (p.1 - q.1) * t);
                        if y >= top && y <= bottom {
                            let (a, b) = ink.unwrap_or((x, x));
                            ink = Some((a.min(x), b.max(x)));
                        }
                    }
                }
                last = Some(p);
            }
            out.extend(ink);
        }
        out
    }

    fn items(&mut self, page: &mut Page, list: &DisplayList) -> io::Result<()> {
        let items = &list.items;
        // Pages scroll, what is fixed does not: one depth for both.
        let mut opened: Vec<bool> = Vec::new();
        let mut i = 0;
        while i < items.len() {
            let item = &items[i];
            let seen = bounds(item).is_none_or(|b| b.intersects(&page.seen()));
            let at = i;
            i += 1;
            match item {
                DisplayItem::PushClip { rect, radii } => {
                    page.ops.push_str("q ");
                    page.rounded(rect, radii);
                    page.ops.push_str("W n\n");
                    page.push_clip(*rect);
                    opened.push(true);
                }
                DisplayItem::PushClipPolygon { points } => {
                    page.ops.push_str("q ");
                    page.polygon(points);
                    page.ops.push_str("W n\n");
                    page.push_clip(bounds(item).unwrap_or(Rect::ZERO));
                    opened.push(true);
                }
                DisplayItem::PushMask { .. }
                | DisplayItem::PushGradientMask { .. }
                | DisplayItem::PushMaskLayers { .. }
                | DisplayItem::PushTextMask { .. }
                | DisplayItem::PushFilter { .. } => {
                    let end = group_end(items, at);
                    if seen {
                        self.picture(page, &items[at..=end])?;
                    }
                    i = end + 1;
                }
                DisplayItem::PopClip | DisplayItem::PopFixed => {
                    if opened.pop().is_some() {
                        page.ops.push_str("Q\n");
                        page.clips.pop();
                    }
                }
                DisplayItem::PushFixed => {
                    let by = page.fixed;
                    let _ = writeln!(page.ops, "q 1 0 0 1 {} {} cm", N(by.x), N(by.y));
                    let view = page.seen().translate(-by.x, -by.y);
                    page.clips.push(view);
                    opened.push(true);
                }
                _ if !seen => {}
                DisplayItem::Rect { rect, color, radii } => {
                    if !color.is_transparent() {
                        self.color(page, *color, 1.0);
                        page.rounded(rect, radii);
                        page.ops.push_str("f\n");
                    }
                }
                DisplayItem::Border {
                    rect,
                    widths,
                    colors,
                    styles,
                    radii,
                } => {
                    if !self.border(page, rect, widths, colors, styles, radii) {
                        self.picture(page, &items[at..=at])?;
                    }
                }
                DisplayItem::Glyphs {
                    color,
                    font_size,
                    glyphs,
                } => {
                    // (A line next to the edge of the page is not on it.)
                    let line = run_bounds(glyphs, *font_size).map(|b| Rect {
                        y: b.y + font_size * 0.8,
                        height: b.height - font_size * 2.4,
                        ..b
                    });
                    if !line.is_some_and(|l| l.intersects(&page.seen())) {
                        continue;
                    }
                    self.glyphs(page, *color, *font_size, glyphs);
                    let mut emoji = Vec::new();
                    for g in glyphs.iter() {
                        let face = self.face(g.font, g.glyph_id);
                        if self.colored(face, g.glyph_id) {
                            emoji.push(*g);
                        }
                    }
                    if !emoji.is_empty() {
                        let only = DisplayItem::Glyphs {
                            color: *color,
                            font_size: *font_size,
                            glyphs: emoji.into(),
                        };
                        self.picture(page, &[only])?;
                    }
                }
                DisplayItem::Decoration(run) => {
                    if !self.decoration(page, run) {
                        self.picture(page, &items[at..=at])?;
                    }
                }
                DisplayItem::Image {
                    rect,
                    image,
                    fit,
                    position,
                    opacity,
                } => {
                    let natural = (image.width as f32, image.height as f32);
                    let drawn = object_fit_rect(*rect, natural, *fit, *position);
                    match self.plain_image(page, image, &drawn)? {
                        Some(object) => {
                            page.ops.push_str("q ");
                            page.rect(rect);
                            page.ops.push_str("W n ");
                            self.alpha(page, (opacity * 255.0).round() as u8);
                            draw(page, object, &drawn);
                            page.ops.push_str("Q\n");
                        }
                        None => self.picture(page, &items[at..=at])?,
                    }
                }
                DisplayItem::TiledImage {
                    image,
                    tiling,
                    opacity,
                } => {
                    let tiles = tiles(tiling, &page.seen());
                    let object = match &tiles {
                        Some(_) => self.plain_image(page, image, &tiling.tile)?,
                        None => None,
                    };
                    match (object, tiles) {
                        (Some(object), Some(tiles)) => {
                            page.ops.push_str("q ");
                            page.rect(&tiling.area);
                            page.ops.push_str("W n ");
                            self.alpha(page, (opacity * 255.0).round() as u8);
                            for tile in tiles {
                                draw(page, object, &tile);
                            }
                            page.ops.push_str("Q\n");
                        }
                        _ => self.picture(page, &items[at..=at])?,
                    }
                }
                DisplayItem::Frame { rect, content } => {
                    let (Some(inner), scroll, _) = content.snapshot() else {
                        continue;
                    };
                    page.ops.push_str("q ");
                    page.rect(rect);
                    let (dx, dy) = (rect.x - scroll.x, rect.y - scroll.y);
                    let _ = writeln!(page.ops, "W n 1 0 0 1 {} {} cm", N(dx), N(dy));
                    let inside = page.seen().intersection(rect).unwrap_or(Rect::ZERO);
                    page.clips.push(inside.translate(-dx, -dy));
                    let fixed = std::mem::replace(&mut page.fixed, scroll);
                    if !inner.background.is_transparent() {
                        let all = page.seen();
                        self.color(page, inner.background, 1.0);
                        page.rect(&all);
                        page.ops.push_str("f\n");
                    }
                    if let Some(gap) = &inner.gap
                        && inside.width * inside.height > 0.0
                    {
                        let all = Rect::from_origin_size(scroll, rect.size());
                        self.hole(page, &all, gap.frame)?;
                    }
                    self.items(page, &inner)?;
                    page.fixed = fixed;
                    page.clips.pop();
                    page.ops.push_str("Q\n");
                }
                // (There is nothing below a filter to run it on.)
                DisplayItem::BackdropFilter { .. } => {}
                DisplayItem::TextShadow { .. }
                | DisplayItem::TextStroke { .. }
                | DisplayItem::BoxShadow { .. }
                | DisplayItem::Gradient { .. }
                | DisplayItem::Video { .. }
                | DisplayItem::Icon { .. } => self.picture(page, &items[at..=at])?,
            }
        }
        for _ in opened {
            page.ops.push_str("Q\n");
            page.clips.pop();
        }
        Ok(())
    }

    /// The glyph procedures and the dictionary of a font.
    fn write_font(&mut self, index: usize) -> io::Result<()> {
        let (face, object) = (self.fonts[index].0, self.fonts[index].1.object);
        let glyphs = std::mem::take(&mut self.fonts[index].1.glyphs);
        let (key, units) = (self.faces[face].key, self.faces[face].units);
        let mut procs = String::new();
        let mut names = String::new();
        let mut widths = String::new();
        let mut unicode = String::new();
        for (code, &glyph) in glyphs.iter().enumerate() {
            let known = self.faces[face].known.as_ref();
            let advance = known
                .and_then(|k| k.advances.get(usize::from(glyph)))
                .copied()
                .unwrap_or(0.5);
            if let Some(text) = known.and_then(|k| k.chars.get(&glyph)) {
                let _ = write!(unicode, "<{code:02X}> <");
                for unit in spelled(*text).encode_utf16() {
                    let _ = write!(unicode, "{unit:04X}");
                }
                unicode.push_str(">\n");
            }
            let width = advance * units;
            let mut draw = format!("{} 0 ", N(width));
            let outline = if self.faces[face].colored.get(&glyph) == Some(&true) {
                None
            } else {
                self.text.glyph_outline(key, glyph)
            };
            match outline.filter(|o| !o.points.is_empty()) {
                None => draw.push_str("0 0 0 0 d1"),
                Some(o) => {
                    let (mut x0, mut y0) = (f32::INFINITY, f32::INFINITY);
                    let (mut x1, mut y1) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
                    for &(x, y) in &o.points {
                        (x0, x1) = (x0.min(x), x1.max(x));
                        (y0, y1) = (y0.min(y), y1.max(y));
                    }
                    let _ = write!(draw, "{} {} {} {} d1 ", N(x0), N(y0), N(x1), N(y1));
                    outline_ops(&mut draw, &o.verbs, &o.points);
                    draw.push('f');
                }
            }
            let object = self.stream("/Filter /FlateDecode", &deflate(draw.as_bytes()))?;
            let _ = write!(procs, "/g{code} {object} 0 R ");
            let _ = write!(names, "/g{code} ");
            let _ = write!(widths, "{} ", N(width));
        }
        let entries = unicode.lines().count();
        let mut map = String::from(
            "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n\
             /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
             /CMapName /Adobe-Identity-UCS def /CMapType 2 def\n\
             1 begincodespacerange <00> <FF> endcodespacerange\n",
        );
        let lines: Vec<&str> = unicode.lines().collect();
        for part in lines.chunks(100) {
            let _ = writeln!(map, "{} beginbfchar", part.len());
            for line in part {
                let _ = writeln!(map, "{line}");
            }
            map.push_str("endbfchar\n");
        }
        map.push_str("endcmap CMapName currentdict /CMap defineresource pop end end");
        let to_unicode = if entries > 0 {
            let map = self.stream("/Filter /FlateDecode", &deflate(map.as_bytes()))?;
            format!(" /ToUnicode {map} 0 R")
        } else {
            String::new()
        };
        let scale = N6(1.0 / units);
        self.object(
            object,
            &format!(
                "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 0 0] \
                 /FontMatrix [{scale} 0 0 {scale} 0 0] /FirstChar 0 /LastChar {} \
                 /Widths [{widths}] /CharProcs << {procs}>> \
                 /Encoding << /Type /Encoding /Differences [0 {names}] >>{to_unicode} >>",
                glyphs.len().saturating_sub(1)
            ),
        )
    }

    fn finish(mut self, title: &str) -> io::Result<W> {
        for i in 0..self.fonts.len() {
            self.write_font(i)?;
        }
        let list = |name: &str, items: Vec<(String, String)>| {
            let entries: String = items.iter().map(|(k, v)| format!("/{k} {v} ")).collect();
            format!("/{name} << {entries}>> ")
        };
        let fonts = self.fonts.iter().enumerate();
        let fonts = fonts.map(|(i, f)| (format!("F{i}"), format!("{} 0 R", f.1.object)));
        let images = self.images.iter().enumerate();
        let images = images.map(|(i, o)| (format!("I{i}"), format!("{o} 0 R")));
        let alphas = self.alphas.iter().map(|&a| {
            let v = N(f32::from(a) / 255.0);
            (format!("A{a}"), format!("<< /ca {v} /CA {v} >>"))
        });
        let resources = format!(
            "<< {}{}{}>>",
            list("Font", fonts.collect()),
            list("XObject", images.collect()),
            list("ExtGState", alphas.collect())
        );
        self.object(RESOURCES, &resources)?;
        let kids: Vec<String> = self.pages.iter().map(|p| format!("{p} 0 R")).collect();
        self.object(
            PAGE_TREE,
            &format!(
                "<< /Type /Pages /Kids [{}] /Count {} >>",
                kids.join(" "),
                self.pages.len()
            ),
        )?;
        self.object(
            CATALOG,
            &format!(
                "<< /Type /Catalog /Pages {PAGE_TREE} 0 R \
                 /ViewerPreferences << /DisplayDocTitle true >> >>"
            ),
        )?;
        let info = self.reserve();
        let title: String = title.encode_utf16().map(|u| format!("{u:04X}")).collect();
        self.object(
            info,
            &format!("<< /Title <FEFF{title}> /Creator (Lumen) /Producer (Lumen) >>"),
        )?;
        let xref = self.written;
        let count = self.offsets.len() + 1;
        let mut table = format!("xref\n0 {count}\n0000000000 65535 f \n");
        for offset in &self.offsets {
            let _ = writeln!(table, "{offset:010} 00000 n ");
        }
        let _ = write!(
            table,
            "trailer\n<< /Size {count} /Root {CATALOG} 0 R /Info {info} 0 R >>\n\
             startxref\n{xref}\n%%EOF\n"
        );
        self.put(table.as_bytes())?;
        self.out.flush()?;
        Ok(self.out)
    }
}

/// A small number with enough digits.
struct N6(f32);

impl std::fmt::Display for N6 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:.9}", self.0)
    }
}

fn outline_ops(out: &mut String, verbs: &[OutlineVerb], points: &[Xy]) {
    let mut rest = points.iter().copied();
    let mut last = (0.0, 0.0);
    for verb in verbs {
        let mut next = || rest.next().unwrap_or(last);
        match verb {
            OutlineVerb::Move | OutlineVerb::Line => {
                let p = next();
                let op = if *verb == OutlineVerb::Move { "m" } else { "l" };
                let _ = write!(out, "{} {} {op} ", N(p.0), N(p.1));
                last = p;
            }
            OutlineVerb::Quad => {
                let (c, p) = (next(), next());
                let third = |a: f32, b: f32| a + (b - a) * 2.0 / 3.0;
                let near = |a: Xy| (third(a.0, c.0), third(a.1, c.1));
                curve(out, near(last), near(p), p);
                last = p;
            }
            OutlineVerb::Cubic => {
                let (a, b, p) = (next(), next(), next());
                curve(out, a, b, p);
                last = p;
            }
            OutlineVerb::Close => out.push_str("h "),
        }
    }
}

/// A joined letter as the letters it is made of.
fn spelled(c: char) -> String {
    match c {
        '\u{fb00}' => "ff",
        '\u{fb01}' => "fi",
        '\u{fb02}' => "fl",
        '\u{fb03}' => "ffi",
        '\u{fb04}' => "ffl",
        '\u{fb05}' | '\u{fb06}' => "st",
        '\u{a0}' => " ",
        c => return c.to_string(),
    }
    .to_owned()
}

fn draw(page: &mut Page, image: usize, at: &Rect) {
    let _ = writeln!(
        page.ops,
        "q {} 0 0 {} {} {} cm /I{image} Do Q",
        N(at.width),
        N(-at.height),
        N(at.x),
        N(at.max_y())
    );
}

/// The tiles of a background in sight; `None`: too many.
fn tiles(tiling: &ImageTiling, seen: &Rect) -> Option<Vec<Rect>> {
    let Some(area) = tiling.area.intersection(seen) else {
        return Some(Vec::new());
    };
    let tile = tiling.tile;
    let range = |repeats: bool, start: f32, step: f32, from: f32, to: f32| {
        if !repeats || step <= 0.0 {
            return Some(0..1);
        }
        let first = ((from - start) / step).floor();
        let last = ((to - start) / step).ceil();
        (last - first <= MAX_TILES as f32).then_some(first as i32..last as i32)
    };
    let xs = range(tiling.repeat_x, tile.x, tile.width, area.x, area.max_x())?;
    let ys = range(tiling.repeat_y, tile.y, tile.height, area.y, area.max_y())?;
    if xs.len() * ys.len() > MAX_TILES {
        return None;
    }
    let at = |x: i32, y: i32| tile.translate(x as f32 * tile.width, y as f32 * tile.height);
    Some(ys.flat_map(|y| xs.clone().map(move |x| at(x, y))).collect())
}

/// RGB pixels as PNG-filtered scanlines (the PNG encoder's data).
fn scanlines(w: u32, h: u32, rgb: &[u8]) -> io::Result<Vec<u8>> {
    let mut png = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut png, w, h);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().map_err(io::Error::other)?;
        writer.write_image_data(rgb).map_err(io::Error::other)?;
    }
    // Chunks after the 8-byte signature: length, type, data, CRC.
    let mut idat = Vec::with_capacity(png.len());
    let mut at = 8;
    while at + 8 <= png.len() {
        let len = u32::from_be_bytes([png[at], png[at + 1], png[at + 2], png[at + 3]]) as usize;
        let data = at + 8..(at + 8 + len).min(png.len());
        if &png[at + 4..at + 8] == b"IDAT" {
            idat.extend_from_slice(&png[data]);
        }
        at += 12 + len;
    }
    Ok(idat)
}

/// Write the pages of `job` to `out` as a PDF, the paper as media box;
/// `progress` gets each finished page count.
pub fn write<W: Write>(
    job: &PrintJob,
    out: W,
    painter: &dyn DisplayListBuilder,
    text: &dyn TextSystem,
    progress: impl FnMut(usize),
) -> io::Result<W> {
    write_with_holes(job, out, painter, text, progress).map(|(out, _)| out)
}

/// [`write`], and where frames are missing in it.
pub fn write_with_holes<W: Write>(
    job: &PrintJob,
    out: W,
    painter: &dyn DisplayListBuilder,
    text: &dyn TextSystem,
    mut progress: impl FnMut(usize),
) -> io::Result<(W, Vec<Hole>)> {
    // (The page's process has what it is made of.)
    if let Some(page) = &job.list.remote {
        let (mut out, gone) = (out, "the page's process does not answer");
        let file = page.pdf(job).ok_or_else(|| io::Error::other(gone))?;
        out.write_all(&file)?;
        progress(job.pages.len());
        return Ok((out, Vec::new()));
    }
    let mut pdf = Pdf::new(out, painter, text)?;
    let (width, height) = (job.paper.width * 0.75, job.paper.height * 0.75);
    let scale = job.scale * 0.75;
    for (index, &slice) in job.pages.iter().enumerate() {
        let head = job.heads.get(index).copied().flatten();
        let mut page = Page {
            ops: String::new(),
            clips: Vec::new(),
            scale: PICTURE_SCALE * job.scale,
            fixed: Point::ZERO,
        };
        let mut links = String::new();
        let mut y = job.area.y;
        for (top, bottom) in head.into_iter().chain([slice]) {
            let tall = ((bottom - top) * job.scale).min(job.area.max_y() - y);
            let view = Rect::new(0.0, top, job.area.width / job.scale, tall / job.scale);
            // Document px (down) to points (up).
            let (x0, y0) = (job.area.x * 0.75, height - y * 0.75 + top * scale);
            let _ = write!(
                page.ops,
                "q {} 0 0 {} {} {} cm ",
                N6(scale),
                N6(-scale),
                N(x0),
                N(y0)
            );
            page.rect(&view);
            page.ops.push_str("W n\n");
            page.clips = vec![view];
            page.fixed = Point::new(0.0, top);
            let background = job.list.background;
            if !background.is_transparent() && background != Color::WHITE {
                pdf.color(&mut page, background, 1.0);
                page.rect(&view);
                page.ops.push_str("f\n");
            }
            pdf.items(&mut page, &job.list)?;
            page.ops.push_str("Q\n");
            for (rect, url) in &job.links {
                let Some(r) = rect.intersection(&view).filter(|r| r.height > 0.5) else {
                    continue;
                };
                let url: String = url
                    .bytes()
                    .flat_map(|b| match b {
                        b'(' | b')' | b'\\' => vec!['\\', char::from(b)],
                        b => vec![char::from(b)],
                    })
                    .collect();
                let _ = write!(
                    links,
                    "<< /Type /Annot /Subtype /Link /Border [0 0 0] /Rect [{} {} {} {}] \
                     /A << /S /URI /URI ({url}) >> >> ",
                    N(x0 + r.x * scale),
                    N(y0 - r.max_y() * scale),
                    N(x0 + r.max_x() * scale),
                    N(y0 - r.y * scale)
                );
            }
            y += tall;
        }
        if let Some(marks) = job.marks.get(index) {
            let _ = writeln!(page.ops, "q 0.75 0 0 -0.75 0 {} cm", N(height));
            page.clips = vec![Rect::new(0.0, 0.0, job.paper.width, job.paper.height)];
            page.fixed = Point::ZERO;
            pdf.items(&mut page, marks)?;
            page.ops.push_str("Q\n");
        }
        let content = pdf.stream("/Filter /FlateDecode", &deflate(page.ops.as_bytes()))?;
        let object = pdf.reserve();
        let links = if links.is_empty() {
            links
        } else {
            format!(" /Annots [{links}]")
        };
        pdf.object(
            object,
            &format!(
                "<< /Type /Page /Parent {PAGE_TREE} 0 R /MediaBox [0 0 {} {}] \
                 /Resources {RESOURCES} 0 R /Contents {content} 0 R{links} >>",
                N(width),
                N(height)
            ),
        )?;
        pdf.pages.push(object);
        progress(index + 1);
    }
    let holes = std::mem::take(&mut pdf.holes);
    Ok((pdf.finish(&job.title)?, holes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inflate(data: &[u8]) -> String {
        use std::io::Read;
        let mut out = String::new();
        let mut reader = flate2::read::ZlibDecoder::new(data);
        reader.read_to_string(&mut out).unwrap();
        out
    }

    fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
        hay.windows(needle.len()).position(|w| w == needle)
    }

    #[test]
    fn text_shapes_and_links_are_written_as_such() {
        let text = lumen_text::LumenTextSystem::new();
        let font = crate::chrome::ui_font(16.0, lumen_common::style::FontWeight::NORMAL);
        let shaped = text.shape("Hello", &font);
        let mut x = 10.0;
        let glyphs: Vec<PositionedGlyph> = shaped
            .glyphs
            .iter()
            .map(|g| {
                let at = x;
                x += g.x_advance;
                PositionedGlyph {
                    font: g.font,
                    glyph_id: g.glyph_id,
                    cluster: 0,
                    x: at,
                    y: 820.0,
                }
            })
            .collect();
        let mut list = DisplayList::new(Size::new(600.0, 1600.0), Color::WHITE);
        list.push(DisplayItem::Rect {
            rect: Rect::new(5.0, 6.0, 70.0, 80.0),
            color: Color::rgb(255, 0, 0),
            radii: CornerRadii::ZERO,
        });
        list.push(DisplayItem::Glyphs {
            color: Color::BLACK,
            font_size: 16.0,
            glyphs: glyphs.into(),
        });
        let job = PrintJob {
            list: Arc::new(list),
            paper: Size::new(700.0, 900.0),
            area: Rect::new(50.0, 50.0, 600.0, 800.0),
            scale: 1.0,
            pages: vec![(0.0, 800.0), (800.0, 1600.0)],
            heads: Vec::new(),
            marks: Vec::new(),
            notes: Vec::new(),
            title: "T\u{e4}st".into(),
            links: vec![(
                Rect::new(10.0, 810.0, 40.0, 20.0),
                "https://a.test/(x)".into(),
            )],
        };
        let painter = lumen_paint::Painter::new();
        let bytes = write(&job, Vec::new(), &painter, &text, |_| {}).unwrap();
        let shown = String::from_utf8_lossy(&bytes);
        assert!(shown.contains("/Count 2") && shown.contains("/MediaBox [0 0 525 675]"));
        assert!(shown.contains("/URI (https://a.test/\\(x\\))"));
        assert!(shown.contains("/Title <FEFF005400E400730074>"));
        // Every xref entry points at its object's header.
        let xref = find(&bytes, b"\nxref\n").unwrap() + 1;
        let tail = std::str::from_utf8(&bytes[xref..]).unwrap();
        let entries = tail.lines().skip(3).take_while(|l| l.ends_with(" n "));
        for (i, entry) in entries.enumerate() {
            let at: usize = entry[..10].parse().unwrap();
            let header = format!("{} 0 obj\n", i + 1);
            assert!(
                bytes[at..].starts_with(header.as_bytes()),
                "object {}",
                i + 1
            );
        }
        // The rectangle is on the first page only, the text on the second,
        // and it says what it is.
        let mut streams = Vec::new();
        let mut at = 0;
        while let Some(n) = find(&bytes[at..], b"/Filter /FlateDecode /Length ") {
            let start = at + n + 29;
            let len: usize = String::from_utf8_lossy(&bytes[start..start + 9])
                .split(' ')
                .next()
                .unwrap()
                .parse()
                .unwrap();
            let data = start + find(&bytes[start..], b"stream\n").unwrap() + 7;
            streams.push(inflate(&bytes[data..data + len]));
            at = data + len;
        }
        assert!(streams[0].contains("1 0 0 rg") && streams[0].contains("5 6 70 80 re f"));
        assert!(!streams[0].contains("TJ") && !streams[1].contains("5 6 70 80"));
        assert!(streams[1].contains("BT") && streams[1].contains("<00>"));
        let map = streams.last().unwrap();
        for c in "Helo".encode_utf16() {
            assert!(map.contains(&format!("<{c:04X}>")), "{map}");
        }
    }
}
