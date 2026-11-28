//! Display list → pixels with tiny-skia.
//!
//! Everything is drawn into a scratch premultiplied-RGBA `Pixmap` the size of
//! the destination rectangle, then copied out as `0x00RRGGBB`. Device mapping:
//! `device = (content - scroll) * scale + dest.origin`, with the pixmap origin
//! at `dest`'s top-left rounded to whole pixels.
//!
//! Clips are axis-aligned device-pixel rectangles. Rectangles, images and
//! glyphs are clipped geometrically; anti-aliased paths (rounded rects,
//! rounded borders, dots) that cross the clip edge are drawn through a clip
//! mask that is built lazily and reused while the clip stays the same.

use lumen_common::display::{DisplayItem, DisplayList, FrameBufferMut, RasterParams};
use lumen_common::geom::{EdgeSizes, Edges, Rect};
use lumen_common::image::DecodedImage;
use lumen_common::layout::PositionedGlyph;
use lumen_common::style::{BorderStyle, Color};
use lumen_common::text::{GlyphFormat, GlyphImage, GlyphKey, TextSystem};
use tiny_skia::{
    FillRule, FilterQuality, Mask, Paint, Path, PathBuilder, Pattern, Pixmap, PixmapRef,
    SpreadMode, Transform,
};

/// Reusable rasterization buffers (owned by `Painter`).
#[derive(Default)]
pub(crate) struct Scratch {
    pixmap: Option<Pixmap>,
    /// Clip mask (same size as the pixmap), allocated on first use.
    mask: Option<Mask>,
    /// The clip the mask currently encodes.
    mask_clip: Option<IRect>,
    clips: Vec<IRect>,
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

    fn contains(self, o: IRect) -> bool {
        o.x0 >= self.x0 && o.y0 >= self.y0 && o.x1 <= self.x1 && o.y1 <= self.y1
    }

    fn to_rect(self) -> Option<tiny_skia::Rect> {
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

pub(crate) fn rasterize(
    scratch: &mut Scratch,
    list: &DisplayList,
    text: &dyn TextSystem,
    target: &mut FrameBufferMut<'_>,
    params: &RasterParams,
) {
    let tw = target.width as usize;
    if tw == 0 {
        return;
    }
    let th = (target.height as usize).min(target.pixels.len() / tw);
    let dx0 = (params.dest.x.round().max(0.0) as usize).min(tw);
    let dy0 = (params.dest.y.round().max(0.0) as usize).min(th);
    let dx1 = (params.dest.max_x().round().max(0.0) as usize).clamp(dx0, tw);
    let dy1 = (params.dest.max_y().round().max(0.0) as usize).clamp(dy0, th);
    let (w, h) = (dx1 - dx0, dy1 - dy0);
    if w == 0 || h == 0 || !params.scale.is_finite() || params.scale <= 0.0 {
        return;
    }

    if scratch
        .pixmap
        .as_ref()
        .is_none_or(|p| p.width() as usize != w || p.height() as usize != h)
    {
        scratch.pixmap = None;
        scratch.mask = None;
        scratch.mask_clip = None;
        scratch.pixmap = Pixmap::new(w as u32, h as u32);
    }
    let Scratch {
        pixmap,
        mask,
        mask_clip,
        clips,
    } = scratch;
    let Some(pixmap) = pixmap.as_mut() else {
        return;
    };

    let bg = opaque_over_white(list.background);
    pixmap.fill(tiny_skia::Color::from_rgba8(bg.r, bg.g, bg.b, 255));

    let full = IRect {
        x0: 0,
        y0: 0,
        x1: w as i32,
        y1: h as i32,
    };
    clips.clear();
    clips.push(full);
    let mut ctx = Ctx {
        pixmap,
        mask,
        mask_clip,
        full,
        scale: params.scale,
        ox: params.dest.x - dx0 as f32 - params.scroll.x * params.scale,
        oy: params.dest.y - dy0 as f32 - params.scroll.y * params.scale,
        text,
    };
    for item in &list.items {
        let clip = *clips.last().expect("clip stack never empty");
        match item {
            DisplayItem::PushClip { rect, .. } => clips.push(clip.intersect(ctx.map(rect).snap())),
            DisplayItem::PopClip => {
                if clips.len() > 1 {
                    clips.pop();
                }
            }
            _ if clip.is_empty() => {}
            DisplayItem::Rect { rect, color, radii } => {
                ctx.rect(clip, rect, *color, &radii.0.map(|r| r.width))
            }
            DisplayItem::Border {
                rect,
                widths,
                colors,
                styles,
                radii,
            } => ctx.border(
                clip,
                rect,
                widths,
                colors,
                styles,
                &radii.0.map(|r| r.width),
            ),
            DisplayItem::Glyphs {
                color,
                font_size,
                glyphs,
            } => ctx.glyphs(clip, *color, *font_size, glyphs),
            DisplayItem::Image {
                rect,
                image,
                opacity,
            } => ctx.image(clip, rect, image, *opacity),
        }
    }

    // Every pixel is opaque (opaque background, source-over), so premultiplied
    // RGB equals straight RGB.
    let src = pixmap.data();
    for row in 0..h {
        let out = &mut target.pixels[(dy0 + row) * tw + dx0..(dy0 + row) * tw + dx1];
        let inp = &src[row * w * 4..(row + 1) * w * 4];
        for (o, px) in out.iter_mut().zip(inp.chunks_exact(4)) {
            *o = (u32::from(px[0]) << 16) | (u32::from(px[1]) << 8) | u32::from(px[2]);
        }
    }
}

/// Composite a possibly translucent canvas color over white.
fn opaque_over_white(c: Color) -> Color {
    let a = u32::from(c.a);
    let mix = |v: u8| ((u32::from(v) * a + 255 * (255 - a) + 127) / 255) as u8;
    Color::rgb(mix(c.r), mix(c.g), mix(c.b))
}

struct Ctx<'a> {
    pixmap: &'a mut Pixmap,
    mask: &'a mut Option<Mask>,
    mask_clip: &'a mut Option<IRect>,
    full: IRect,
    scale: f32,
    ox: f32,
    oy: f32,
    text: &'a dyn TextSystem,
}

fn solid_paint(color: Color, anti_alias: bool) -> Paint<'static> {
    let mut paint = Paint {
        anti_alias,
        ..Paint::default()
    };
    paint.set_color_rgba8(color.r, color.g, color.b, color.a);
    paint
}

impl Ctx<'_> {
    fn map(&self, r: &Rect) -> FRect {
        FRect {
            x0: r.x * self.scale + self.ox,
            y0: r.y * self.scale + self.oy,
            x1: r.max_x() * self.scale + self.ox,
            y1: r.max_y() * self.scale + self.oy,
        }
    }

    /// Solid, pixel-aligned rectangle fill, clipped geometrically.
    fn fill_irect(&mut self, clip: IRect, r: IRect, color: Color) {
        if let Some(rect) = r.intersect(clip).to_rect() {
            self.pixmap.fill_rect(
                rect,
                &solid_paint(color, false),
                Transform::identity(),
                None,
            );
        }
    }

    /// Anti-aliased path fill, clipped through the mask when it crosses `clip`.
    fn fill_path(&mut self, clip: IRect, path: &Path, fill_rule: FillRule, color: Color) {
        let b = path.bounds();
        let bounds = FRect {
            x0: b.left(),
            y0: b.top(),
            x1: b.right(),
            y1: b.bottom(),
        }
        .bounds();
        if bounds.intersect(clip).is_empty() {
            return;
        }
        let paint = solid_paint(color, true);
        if clip == self.full || clip.contains(bounds) {
            self.pixmap
                .fill_path(path, &paint, fill_rule, Transform::identity(), None);
            return;
        }
        if *self.mask_clip != Some(clip) || self.mask.is_none() {
            let (w, h) = (self.pixmap.width(), self.pixmap.height());
            if self.mask.is_none() {
                *self.mask = Mask::new(w, h);
            }
            let Some(mask) = self.mask.as_mut() else {
                return;
            };
            let data = mask.data_mut();
            data.fill(0);
            let c = clip.intersect(self.full);
            for y in c.y0..c.y1 {
                let row = y as usize * w as usize;
                data[row + c.x0 as usize..row + c.x1 as usize].fill(255);
            }
            *self.mask_clip = Some(clip);
        }
        self.pixmap.fill_path(
            path,
            &paint,
            fill_rule,
            Transform::identity(),
            self.mask.as_ref(),
        );
    }

    fn rect(&mut self, clip: IRect, rect: &Rect, color: Color, radii: &[f32; 4]) {
        if color.is_transparent() || rect.is_empty() {
            return;
        }
        let r = self.map(rect);
        if r.bounds().intersect(clip).is_empty() {
            return;
        }
        let radii = scaled_radii(radii, self.scale, &r);
        if radii.iter().all(|&v| v <= 0.0) {
            self.fill_irect(clip, r.snap(), color);
        } else {
            let mut pb = PathBuilder::new();
            push_rounded_rect(&mut pb, &r, &radii);
            if let Some(path) = pb.finish() {
                self.fill_path(clip, &path, FillRule::Winding, color);
            }
        }
    }

    fn border(
        &mut self,
        clip: IRect,
        rect: &Rect,
        widths: &EdgeSizes,
        colors: &Edges<Color>,
        styles: &Edges<BorderStyle>,
        radii: &[f32; 4],
    ) {
        let outer = self.map(rect);
        if outer.width() <= 0.0
            || outer.height() <= 0.0
            || outer.bounds().intersect(clip).is_empty()
        {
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
        if radii.iter().any(|&v| v > 0.0) {
            self.rounded_border(clip, &outer, &w, colors, &radii);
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
            let band = side_band(o, &wi, side);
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
    }

    /// Rounded border ring (even-odd fill between outer and inner rounded
    /// rects) in one color per run of equal-colored sides; dashed/dotted
    /// rounded borders are drawn solid.
    fn rounded_border(
        &mut self,
        clip: IRect,
        outer: &FRect,
        w: &EdgeSizes,
        colors: &Edges<Color>,
        radii: &[f32; 4],
    ) {
        let inner = outer.inset(w);
        let inner_radii = [
            (radii[0] - w.left.max(w.top)).max(0.0),
            (radii[1] - w.right.max(w.top)).max(0.0),
            (radii[2] - w.right.max(w.bottom)).max(0.0),
            (radii[3] - w.left.max(w.bottom)).max(0.0),
        ];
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
        let mut pb = PathBuilder::new();
        push_rounded_rect(&mut pb, outer, radii);
        if inner.width() > 0.0 && inner.height() > 0.0 {
            push_rounded_rect(&mut pb, &inner, &inner_radii);
        }
        if let Some(path) = pb.finish() {
            self.fill_path(clip, &path, FillRule::EvenOdd, color);
        }
    }

    fn dashed_band(&mut self, clip: IRect, band: IRect, side: Side, width: i32, color: Color) {
        let (start, len) = band_span(band, side);
        let dash = 3 * width;
        let gap = 2 * width;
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

    fn dotted_band(&mut self, clip: IRect, band: IRect, side: Side, width: i32, color: Color) {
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

    fn glyphs(&mut self, clip: IRect, color: Color, font_size: f32, glyphs: &[PositionedGlyph]) {
        let size = font_size * self.scale;
        if color.is_transparent() || !size.is_finite() || size <= 0.0 {
            return;
        }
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
            if baseline + reach < clip.y0
                || baseline - reach > clip.y1
                || pen_x + reach < clip.x0
                || pen_x - reach > clip.x1
            {
                continue;
            }
            let Some(image) = self
                .text
                .rasterize_glyph(&GlyphKey::new(g.font, g.glyph_id, size, bucket))
            else {
                continue;
            };
            blend_glyph(
                self.pixmap,
                clip,
                &image,
                pen_x + image.left,
                baseline - image.top,
                color,
            );
        }
    }

    fn image(&mut self, clip: IRect, rect: &Rect, image: &DecodedImage, opacity: f32) {
        if rect.is_empty()
            || image.width == 0
            || image.height == 0
            || opacity.is_nan()
            || opacity <= 0.0
        {
            return;
        }
        let opacity = opacity.min(1.0);
        let r = self.map(rect);
        let area = r.snap().intersect(clip);
        let Some(area_rect) = area.to_rect() else {
            return;
        };
        let Some(src) = PixmapRef::from_bytes(&image.pixels, image.width, image.height) else {
            return;
        };
        let sx = r.width() / image.width as f32;
        let sy = r.height() / image.height as f32;
        let aligned = (sx - 1.0).abs() < 1e-4
            && (sy - 1.0).abs() < 1e-4
            && (r.x0 - r.x0.round()).abs() < 1e-3
            && (r.y0 - r.y0.round()).abs() < 1e-3;
        let quality = if aligned {
            FilterQuality::Nearest
        } else {
            FilterQuality::Bilinear
        };
        let transform = Transform::from_row(sx, 0.0, 0.0, sy, r.x0, r.y0);
        let paint = Paint {
            shader: Pattern::new(src, SpreadMode::Pad, quality, opacity, transform),
            anti_alias: false,
            ..Paint::default()
        };
        self.pixmap
            .fill_rect(area_rect, &paint, Transform::identity(), None);
    }
}

/// Source-over blend of a glyph bitmap whose top-left is at (`x`, `y`).
fn blend_glyph(pixmap: &mut Pixmap, clip: IRect, glyph: &GlyphImage, x: i32, y: i32, color: Color) {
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
            let d = (py as usize * pw + px as usize) * 4;
            let dst = &mut data[d..d + 4];
            match glyph.format {
                GlyphFormat::Alpha => {
                    let coverage = u32::from(glyph.data[gy * gw as usize + gx]);
                    let a = div255(coverage * ca);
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
                    let src = &glyph.data[s..s + 4];
                    let inv = 255 - u32::from(src[3]);
                    for c in 0..4 {
                        dst[c] =
                            (u32::from(src[c]) + div255(u32::from(dst[c]) * inv)).min(255) as u8;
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

/// Corner radii in device px, reduced per CSS so adjacent radii fit.
fn scaled_radii(radii: &[f32; 4], scale: f32, r: &FRect) -> [f32; 4] {
    let mut out = radii.map(|v| {
        if v.is_finite() {
            v.max(0.0) * scale
        } else {
            0.0
        }
    });
    let (w, h) = (r.width(), r.height());
    let mut f = 1.0f32;
    for (sum, len) in [
        (out[0] + out[1], w),
        (out[3] + out[2], w),
        (out[0] + out[3], h),
        (out[1] + out[2], h),
    ] {
        if sum > len && sum > 0.0 {
            f = f.min(len / sum);
        }
    }
    if f < 1.0 {
        out = out.map(|v| v * f);
    }
    out
}

/// Append a closed rounded-rect contour (radii: tl, tr, br, bl).
fn push_rounded_rect(pb: &mut PathBuilder, r: &FRect, radii: &[f32; 4]) {
    // Cubic Bézier approximation of a quarter circle.
    const K: f32 = 0.552_284_8;
    let [tl, tr, br, bl] = *radii;
    pb.move_to(r.x0 + tl, r.y0);
    pb.line_to(r.x1 - tr, r.y0);
    if tr > 0.0 {
        pb.cubic_to(
            r.x1 - tr + tr * K,
            r.y0,
            r.x1,
            r.y0 + tr - tr * K,
            r.x1,
            r.y0 + tr,
        );
    }
    pb.line_to(r.x1, r.y1 - br);
    if br > 0.0 {
        pb.cubic_to(
            r.x1,
            r.y1 - br + br * K,
            r.x1 - br + br * K,
            r.y1,
            r.x1 - br,
            r.y1,
        );
    }
    pb.line_to(r.x0 + bl, r.y1);
    if bl > 0.0 {
        pb.cubic_to(
            r.x0 + bl - bl * K,
            r.y1,
            r.x0,
            r.y1 - bl + bl * K,
            r.x0,
            r.y1 - bl,
        );
    }
    pb.line_to(r.x0, r.y0 + tl);
    if tl > 0.0 {
        pb.cubic_to(
            r.x0,
            r.y0 + tl - tl * K,
            r.x0 + tl - tl * K,
            r.y0,
            r.x0 + tl,
            r.y0,
        );
    }
    pb.close();
}

#[cfg(test)]
mod tests {
    use super::*;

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
            scaled_radii(&[10.0, 10.0, 0.0, 0.0], 1.0, &r),
            [5.0, 5.0, 0.0, 0.0]
        );
        assert_eq!(
            scaled_radii(&[2.0, 0.0, 0.0, 0.0], 2.0, &r),
            [4.0, 0.0, 0.0, 0.0]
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
