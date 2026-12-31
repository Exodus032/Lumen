//! Image decoding: format sniffing, the raster codecs plus BMP, ICO and SVG,
//! the pixel limits, orientation, and conversion to premultiplied sRGB RGBA8.

mod avif;
mod bmp;
mod changes;
mod colour;
mod exif;
mod ico;

use std::io::Cursor;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::time::Duration;

use lumen_common::image::{
    AnimatedImage, AnimationFrame, DecodedImage, FrameDisposal, MAX_ANIMATION_BYTES, ShapeHit,
    VectorImage,
};
use lumen_common::{Error, Result};
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use colour::{Colours, Icc, ToSrgb};

/// Largest accepted image, in pixels (32 Mpx = 32 × 2²⁰; 128 MiB of RGBA).
/// Checked against the header dimensions **before** pixel memory is allocated.
pub const MAX_IMAGE_PIXELS: u64 = 32 * 1024 * 1024;

/// Largest SVG rasterization, in pixels (4 Mpx; 16 MiB of RGBA). An SVG
/// drawn larger is rendered scaled down to fit and stretched (see
/// [`fit_vector_size`]), so a huge `width`/`height` can neither exhaust
/// memory nor stall a frame.
pub const MAX_SVG_PIXELS: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Png,
    Jpeg,
    Gif,
    WebP,
    Avif,
    Bmp,
    Ico,
}

fn sniff(bytes: &[u8]) -> Option<Format> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(Format::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(Format::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(Format::Gif)
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some(Format::WebP)
    } else if avif::is_avif(bytes) {
        Some(Format::Avif)
    } else if bmp::is_bmp(bytes) {
        Some(Format::Bmp)
    } else if ico::is_ico(bytes) {
        Some(Format::Ico)
    } else {
        None
    }
}

/// Whether [`decode`] reads `bytes` with a raster codec.
pub(crate) fn is_raster(bytes: &[u8]) -> bool {
    sniff(bytes).is_some()
}

/// Whether `bytes` look like an SVG document: declared `image/svg+xml`, or
/// (after a BOM and whitespace) starting like XML with an `<svg` element
/// early on.
fn is_svg(bytes: &[u8], content_type: Option<&str>) -> bool {
    let declared = content_type.is_some_and(|ct| {
        ct.split(';')
            .next()
            .is_some_and(|m| m.trim().eq_ignore_ascii_case("image/svg+xml"))
    });
    if declared {
        return true;
    }
    let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let start = text
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(text.len());
    let text = &text[start..];
    if !(text.starts_with(b"<svg") || text.starts_with(b"<?xml") || text.starts_with(b"<!")) {
        return false;
    }
    let head = &text[..text.len().min(4096)];
    head.windows(4).any(|w| w == b"<svg")
}

/// Memory for the pixels of a still picture.
pub(crate) trait Room {
    /// `len` zeroed bytes.
    fn room(&mut self, len: usize) -> Result<&mut [u8]>;
}

impl Room for Vec<u8> {
    fn room(&mut self, len: usize) -> Result<&mut [u8]> {
        *self = lumen_memory::zeroed(len)
            .ok_or_else(|| Error::Decode("no memory for its pixels".to_owned()))?;
        Ok(self)
    }
}

/// A still picture whose pixels are in a [`Room`], as they are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Still {
    pub width: u32,
    pub height: u32,
    /// Exif's (1: as stored).
    pub orientation: u8,
    /// The file ends early or is damaged.
    pub partial: bool,
}

impl Still {
    pub fn into_image(self, pixels: Vec<u8>) -> DecodedImage {
        let mut image = DecodedImage::upright(self.width, self.height, pixels, self.orientation);
        image.partial = self.partial;
        image
    }
}

pub(crate) enum Decoded {
    InRoom(Still),
    Whole(DecodedImage),
}

/// Decode `bytes` (raster formats sniffed from magic bytes, SVG by
/// [`is_svg`]; `content_type` otherwise only improves the error message)
/// into premultiplied RGBA8.
pub(crate) fn decode(bytes: &[u8], content_type: Option<&str>) -> Result<DecodedImage> {
    if is_raster(bytes) {
        return in_vec(|pixels| decode_raster(bytes, pixels));
    }
    if is_svg(bytes, content_type) {
        return decode_svg(bytes);
    }
    Err(Error::Decode(match content_type {
        Some(ct) => format!("unrecognized image data (declared as {ct})"),
        None => "unrecognized image data".to_owned(),
    }))
}

fn in_vec(decode: impl FnOnce(&mut Vec<u8>) -> Result<Decoded>) -> Result<DecodedImage> {
    let mut pixels = Vec::new();
    Ok(match decode(&mut pixels)? {
        Decoded::InRoom(still) => still.into_image(pixels),
        Decoded::Whole(image) => image,
    })
}

/// As [`decode`], of a raster format, the usual still pictures into `room`.
pub(crate) fn decode_raster(bytes: &[u8], room: &mut dyn Room) -> Result<Decoded> {
    match sniff(bytes) {
        Some(Format::Png) => return decode_png(bytes, room),
        Some(Format::Jpeg) => return decode_jpeg(bytes, room),
        Some(Format::WebP) => return decode_webp(bytes, room),
        Some(Format::Gif) => decode_gif(bytes),
        Some(Format::Avif) => avif::decode_avif(bytes),
        Some(Format::Bmp) => bmp::decode_bmp(bytes),
        Some(Format::Ico) => ico::decode_ico(bytes),
        None => Err(Error::Decode("not a raster picture".to_owned())),
    }
    .map(Decoded::Whole)
}

/// The size of a still raster image from its header ([`ImageDecoder::still_size`]).
///
/// [`ImageDecoder::still_size`]: lumen_common::image::ImageDecoder::still_size
pub(crate) fn still_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let (width, height) = match sniff(bytes)? {
        Format::Png => {
            let reader = png::Decoder::new(Cursor::new(bytes)).read_info().ok()?;
            let info = reader.info();
            if info.animation_control().is_some_and(|a| a.num_frames > 1) {
                return None;
            }
            let exif = info.exif_metadata.as_deref();
            exif::turned(info.size(), exif.map_or(1, exif::orientation))
        }
        Format::Jpeg => {
            let mut decoder = jpeg_decoder(bytes);
            decoder.decode_headers().ok()?;
            let info = decoder.info()?;
            let size = (u32::from(info.width), u32::from(info.height));
            exif::turned(size, decoder.exif().map_or(1, |e| exif::orientation(e)))
        }
        Format::WebP => {
            let decoder = image_webp::WebPDecoder::new(Cursor::new(bytes)).ok()?;
            if decoder.is_animated() && decoder.num_frames() > 1 {
                return None;
            }
            decoder.dimensions()
        }
        Format::Avif => avif::still_size(bytes)?,
        Format::Gif | Format::Bmp | Format::Ico => return None,
    };
    check_dimensions(width, height).ok()?;
    Some((width, height))
}

/// What `read` makes of an SVG. usvg and resvg assume at some places that a
/// size fits an `i32` and panic if it does not (`<image width="1e38">`);
/// that is no reason for the page to end.
pub(crate) fn unless_it_panics<T>(read: impl FnOnce() -> T) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(read)).ok()
}

/// Reads the `data:` images of an SVG, if they are not too large.
pub(crate) fn embedded_images() -> resvg::usvg::ImageHrefDataResolverFn<'static> {
    let read = resvg::usvg::ImageHrefResolver::default_data_resolver();
    Box::new(move |mime, data, options| {
        let u16_at = |at: usize| data.get(at..at + 2).map(|b| [b[0], b[1]]);
        let size = match sniff(&data) {
            Some(Format::Gif) => {
                let side = |at| u16_at(at).map(|b| u32::from(u16::from_le_bytes(b)));
                Some((side(6)?, side(8)?))
            }
            Some(Format::Png) => {
                let side =
                    |at: usize| Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?));
                Some((side(16)?, side(20)?))
            }
            Some(_) => Some(still_size(&data)?),
            None => None,
        };
        if let Some((width, height)) = size {
            check_dimensions(width, height).ok()?;
        }
        read(mime, data, options)
    })
}

/// How large the tiles of the patterns in `group` get: the most px a tile
/// covers when a unit of the image is a pixel, `scale` for a pattern's own
/// contents. resvg draws a tile whole however little of it is seen.
fn largest_tile(group: &resvg::usvg::Group, scale: f32, left: &mut u32) -> f32 {
    use resvg::usvg::{Node, Paint};
    let mut largest = 0.0_f32;
    let mut visit = |group: &resvg::usvg::Group, scale: f32, left: &mut u32| {
        largest = largest.max(largest_tile(group, scale, left));
    };
    let mut tiles = Vec::new();
    for node in group.children() {
        if *left == 0 {
            break;
        }
        *left -= 1;
        match node {
            Node::Group(g) => {
                visit(g, scale, left);
                let mut mask = g.mask();
                while let Some(m) = mask {
                    visit(m.root(), scale, left);
                    mask = m.mask();
                }
            }
            Node::Path(path) => {
                let fill = path.fill().map(|f| f.paint());
                let stroke = path.stroke().map(|s| s.paint());
                for paint in [fill, stroke].into_iter().flatten() {
                    if let Paint::Pattern(pattern) = paint {
                        let at = path.abs_transform().pre_concat(pattern.transform());
                        let (sx, sy) = at.get_scale();
                        let rect = pattern.rect();
                        tiles.push(rect.width() * rect.height() * sx * sy * scale);
                        visit(pattern.root(), scale * sx * sy, left);
                    }
                }
            }
            Node::Text(text) => visit(text.flattened(), scale, left),
            Node::Image(_) => {}
        }
    }
    tiles.into_iter().fold(largest, f32::max)
}

/// Parse an SVG once into a [`VectorImage`] with its intrinsic size; the
/// rasterizer renders it at the size it is drawn. Embedded (`data:`)
/// raster images are decoded by resvg; external references are never
/// fetched.
fn decode_svg(bytes: &[u8]) -> Result<DecodedImage> {
    use resvg::usvg;
    let text = std::str::from_utf8(bytes).map_err(|e| decode_err("SVG", e))?;
    let xml = usvg::roxmltree::Document::parse_with_options(
        text,
        usvg::roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        },
    )
    .map_err(|e| decode_err("SVG", e))?;
    let fit = ViewBoxFit::parse(xml.root_element());
    // A root `width`/`height` in absolute units gives a natural size; a
    // missing or percentage one leaves just the viewBox ratio.
    let natural_size = ["width", "height"].iter().any(|a| {
        xml.root_element()
            .attribute(*a)
            .is_some_and(|v| !v.trim().is_empty() && !v.trim_end().ends_with('%'))
    }) || fit.is_none();
    // Like `Tree::from_data_nested`: `<image>` never loads external files.
    let mut options = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: embedded_images(),
            resolve_string: Box::new(|_, _| None),
        },
        font_family: "Arial".to_owned(),
        ..usvg::Options::default()
    };
    // lumen-text's system-font scan (same fontdb version): one per process.
    options.fontdb = lumen_text::system_fonts();
    let tree = unless_it_panics(|| usvg::Tree::from_xmltree(&xml, &options))
        .ok_or_else(|| Error::Decode("SVG: impossible sizes".to_owned()))?
        .map_err(|e| decode_err("SVG", e))?;
    drop(xml);
    let size = tree.size();
    let dim = |v: f32| v.round().clamp(1.0, u32::MAX as f32) as u32;
    Ok(DecodedImage {
        width: dim(size.width()),
        height: dim(size.height()),
        pixels: Vec::new(),
        natural_size,
        animation: None,
        origin_clean: true,
        partial: false,
        turned: None,
        inner: None,
        stored: None,
        vector: Some(Arc::new(Svg {
            tile: largest_tile(tree.root(), 1.0, &mut 10_000),
            tree,
            fit,
            source_len: bytes.len(),
        })),
    })
}

/// The root `viewBox` with its `preserveAspectRatio`: how the content maps
/// into whatever viewport the image is drawn at.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ViewBoxFit {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    /// Alignment fractions `(x, y)` (`xMin` = 0, `xMid` = 0.5, `xMax` = 1);
    /// `None` = `none` (stretch).
    align: Option<(f32, f32)>,
    /// `slice` (cover) instead of `meet` (contain).
    slice: bool,
}

impl ViewBoxFit {
    fn parse(root: resvg::usvg::roxmltree::Node<'_, '_>) -> Option<ViewBoxFit> {
        let mut nums = root
            .attribute("viewBox")?
            .split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|s| !s.is_empty())
            .map(|s| s.parse::<f32>().ok());
        let mut next = || nums.next().flatten().filter(|v| v.is_finite());
        let (x, y, w, h) = (next()?, next()?, next()?, next()?);
        if !(w > 0.0 && h > 0.0) {
            return None;
        }
        let mut align = Some((0.5, 0.5));
        let mut slice = false;
        for word in root
            .attribute("preserveAspectRatio")
            .unwrap_or("")
            .split_ascii_whitespace()
        {
            let frac = |s: &str| match s {
                "Min" => Some(0.0),
                "Mid" => Some(0.5),
                "Max" => Some(1.0),
                _ => None,
            };
            match word {
                "none" => align = None,
                "slice" => slice = true,
                w if w.len() == 8 && w.starts_with('x') && w.as_bytes()[4] == b'Y' => {
                    if let (Some(ax), Some(ay)) = (frac(&w[1..4]), frac(&w[5..8])) {
                        align = Some((ax, ay));
                    }
                }
                _ => {}
            }
        }
        Some(ViewBoxFit {
            x,
            y,
            w,
            h,
            align,
            slice,
        })
    }

    /// The viewBox → viewport transform for a `width × height` viewport.
    fn transform(&self, width: f32, height: f32) -> tiny_skia::Transform {
        let (sx, sy) = (width / self.w, height / self.h);
        let Some((ax, ay)) = self.align else {
            return tiny_skia::Transform::from_row(sx, 0.0, 0.0, sy, -self.x * sx, -self.y * sy);
        };
        let s = if self.slice { sx.max(sy) } else { sx.min(sy) };
        let tx = (width - self.w * s) * ax - self.x * s;
        let ty = (height - self.h * s) * ay - self.y * s;
        tiny_skia::Transform::from_row(s, 0.0, 0.0, s, tx, ty)
    }
}

/// A parsed SVG document.
struct Svg {
    tree: resvg::usvg::Tree,
    /// The root's viewBox mapping, if it has one.
    fit: Option<ViewBoxFit>,
    /// See [`largest_tile`].
    tile: f32,
    /// Size of the source text, a proxy for the parsed tree's memory.
    source_len: usize,
}

impl VectorImage for Svg {
    /// The SVG drawn into a `width × height` viewport: with a `viewBox`,
    /// the content is mapped per `preserveAspectRatio` (like an inline
    /// `<svg>` or an SVG `<img>` resized by CSS in Chromium, never
    /// distorted unless `none`); without one, the image is scaled.
    fn render(&self, width: u32, height: u32) -> Option<Vec<u8>> {
        if u64::from(width) * u64::from(height) > MAX_SVG_PIXELS {
            return None;
        }
        let transform = self.viewport_transform(width as f32, height as f32);
        self.draw(width, height, transform)
    }

    fn render_part(&self, width: u32, height: u32, part: [u32; 4]) -> Option<Vec<u8>> {
        let [x, y, w, h] = part;
        if u64::from(w) * u64::from(h) > MAX_SVG_PIXELS {
            return None;
        }
        let transform = self
            .viewport_transform(width as f32, height as f32)
            .post_translate(-(x as f32), -(y as f32));
        self.draw(w, h, transform)
    }

    fn changed_since(
        &self,
        older: &dyn VectorImage,
        width: f32,
        height: f32,
    ) -> Option<Vec<lumen_common::geom::Rect>> {
        let older: &Svg = older.as_any()?.downcast_ref()?;
        let to = self.viewport_transform(width, height);
        let (sx, sy) = to.get_scale();
        let coarse = |svg: &Svg| {
            let tile = svg.tile * sx * sy;
            tile > MAX_SVG_PIXELS as f32
        };
        if to != older.viewport_transform(width, height) || coarse(self) || coarse(older) {
            return None;
        }
        let boxes = changes::boxes(&older.tree, &self.tree)?;
        Some(boxes.iter().map(|r| changes::place(r, to)).collect())
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn byte_size(&self) -> usize {
        self.source_len
    }

    fn hit_test(&self, width: f32, height: f32, x: f32, y: f32) -> Vec<ShapeHit> {
        let Some(inverse) = self.viewport_transform(width, height).invert() else {
            return Vec::new();
        };
        let mut p = tiny_skia::Point::from_xy(x, y);
        inverse.map_points(std::slice::from_mut(&mut p));
        let mut hits = Vec::new();
        svg_hit_group(self.tree.root(), p, &mut Vec::new(), &mut hits);
        hits.reverse();
        hits
    }
}

impl Svg {
    /// The image after `transform` in `width × height` pixels: coarser if a
    /// pattern in it would be larger than an image may be.
    fn draw(&self, width: u32, height: u32, transform: tiny_skia::Transform) -> Option<Vec<u8>> {
        let mut pixmap = tiny_skia::Pixmap::new(width, height)?;
        let (sx, sy) = transform.get_scale();
        let tile = self.tile * sx * sy;
        if tile.is_nan() || tile <= MAX_SVG_PIXELS as f32 {
            unless_it_panics(|| resvg::render(&self.tree, transform, &mut pixmap.as_mut()));
            return Some(pixmap.take());
        }
        let coarse = (MAX_SVG_PIXELS as f32 / tile).sqrt();
        let side = |v: u32| ((v as f32 * coarse).ceil() as u32).max(1);
        let mut small = tiny_skia::Pixmap::new(side(width), side(height))?;
        let transform = transform.post_scale(coarse, coarse);
        unless_it_panics(|| resvg::render(&self.tree, transform, &mut small.as_mut()));
        let paint = tiny_skia::PixmapPaint {
            quality: tiny_skia::FilterQuality::Bilinear,
            ..Default::default()
        };
        let larger = tiny_skia::Transform::from_scale(1.0 / coarse, 1.0 / coarse);
        pixmap.draw_pixmap(0, 0, small.as_ref(), &paint, larger, None);
        Some(pixmap.take())
    }

    /// Tree coordinates → a `w × h` viewport: with a `viewBox`, the
    /// content is mapped per `preserveAspectRatio`; without one, scaled.
    fn viewport_transform(&self, w: f32, h: f32) -> tiny_skia::Transform {
        let size = self.tree.size();
        let stretch = tiny_skia::Transform::from_scale(w / size.width(), h / size.height());
        self.fit
            .and_then(|fit| {
                // usvg already applied the mapping into the intrinsic size;
                // undo it and map into this viewport instead.
                let intrinsic = fit.transform(size.width(), size.height()).invert()?;
                Some(fit.transform(w, h).pre_concat(intrinsic))
            })
            .unwrap_or(stretch)
    }
}

/// The hits on `group`'s children at tree point `p`, in paint order.
/// `chain` holds the ancestor group ids.
fn svg_hit_group<'a>(
    group: &'a resvg::usvg::Group,
    p: tiny_skia::Point,
    chain: &mut Vec<&'a str>,
    out: &mut Vec<ShapeHit>,
) {
    use resvg::usvg::Node;
    chain.push(group.id());
    let rect_hit = |r: tiny_skia::Rect| {
        p.x >= r.left() && p.x <= r.right() && p.y >= r.top() && p.y <= r.bottom()
    };
    for child in group.children() {
        let mut hit = ShapeHit::default();
        let id = match child {
            Node::Group(g) => {
                svg_hit_group(g, p, chain, out);
                continue;
            }
            Node::Path(path) => {
                (hit.fill, hit.stroke) = svg_path_hit(path, p);
                path.id()
            }
            Node::Image(image) => {
                hit.fill = rect_hit(image.abs_bounding_box());
                hit.image = true;
                image.id()
            }
            Node::Text(text) => {
                // (Its cells, for either.)
                hit.fill = rect_hit(text.abs_bounding_box());
                hit.stroke = hit.fill;
                text.id()
            }
        };
        if hit.fill || hit.stroke {
            hit.ids.push(id.to_owned());
            let groups = chain.iter().rev().map(|s| (*s).to_owned());
            hit.ids.extend(groups);
            out.push(hit);
        }
    }
    chain.pop();
}

/// Whether tree point `p` is in the area of `path`, on its stroke.
fn svg_path_hit(path: &resvg::usvg::Path, p: tiny_skia::Point) -> (bool, bool) {
    let Some(inverse) = path.abs_transform().invert() else {
        return (false, false);
    };
    let mut local = p;
    inverse.map_points(std::slice::from_mut(&mut local));
    let inside = match path.fill().map(|f| f.rule()) {
        Some(resvg::usvg::FillRule::EvenOdd) => winding(path.data(), local) % 2 != 0,
        _ => winding(path.data(), local) != 0,
    };
    let on_stroke = path.stroke().is_some_and(|stroke| {
        let stroke = stroke.to_tiny_skia();
        let dashes = stroke.dash.as_ref();
        let dashed = dashes.and_then(|d| path.data().clone().dash(d, 1.0));
        let line = dashed.as_ref().unwrap_or(path.data());
        let outline = line.stroke(&stroke, 1.0);
        outline.is_some_and(|o| winding(&o, local) != 0)
    });
    (inside, on_stroke)
}

/// How often `path`, each subpath closed, goes around `p`.
fn winding(path: &tiny_skia::Path, p: tiny_skia::Point) -> i32 {
    let mut n = 0;
    for line in flatten(path) {
        n += line
            .windows(2)
            .map(|w| crossing(w[0], w[1], p))
            .sum::<i32>();
        if let [first, .., last] = line[..] {
            n += crossing(last, first, p);
        }
    }
    n
}

/// `path`'s subpaths as polylines (curves subdivided).
fn flatten(path: &tiny_skia::Path) -> Vec<Vec<tiny_skia::Point>> {
    use tiny_skia::PathSegment;
    const STEPS: usize = 12;
    type Line = Vec<tiny_skia::Point>;
    let mut lines: Vec<Line> = Vec::new();
    let mut current: Line = Vec::new();
    let end = |current: &mut Line, lines: &mut Vec<Line>| {
        if current.len() > 1 {
            lines.push(std::mem::take(current));
        } else {
            current.clear();
        }
    };
    for seg in path.segments() {
        let last = current.last().copied().unwrap_or_default();
        match seg {
            PathSegment::MoveTo(p) => {
                end(&mut current, &mut lines);
                current.push(p);
            }
            PathSegment::LineTo(p) => current.push(p),
            PathSegment::QuadTo(c, p) => {
                for i in 1..=STEPS {
                    let t = i as f32 / STEPS as f32;
                    let u = 1.0 - t;
                    current.push(tiny_skia::Point::from_xy(
                        u * u * last.x + 2.0 * u * t * c.x + t * t * p.x,
                        u * u * last.y + 2.0 * u * t * c.y + t * t * p.y,
                    ));
                }
            }
            PathSegment::CubicTo(c1, c2, p) => {
                for i in 1..=STEPS {
                    let t = i as f32 / STEPS as f32;
                    let u = 1.0 - t;
                    let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
                    current.push(tiny_skia::Point::from_xy(
                        a * last.x + b * c1.x + c * c2.x + d * p.x,
                        a * last.y + b * c1.y + c * c2.y + d * p.y,
                    ));
                }
            }
            PathSegment::Close => {
                // The next segment continues from the subpath's start.
                let start = current.first().copied();
                end(&mut current, &mut lines);
                current.extend(start);
            }
        }
    }
    end(&mut current, &mut lines);
    lines
}

/// Nonzero-winding contribution of edge `a → b` for a ray from `p`
/// towards +x.
fn crossing(a: tiny_skia::Point, b: tiny_skia::Point, p: tiny_skia::Point) -> i32 {
    let side = (b.x - a.x) * (p.y - a.y) - (p.x - a.x) * (b.y - a.y);
    if a.y <= p.y {
        if b.y > p.y && side > 0.0 {
            return 1;
        }
    } else if b.y <= p.y && side < 0.0 {
        return -1;
    }
    0
}

/// Pixel size at which to render a vector image drawn over `width × height`
/// device px: rounded, at least 1×1, scaled down uniformly to fit `limit`
/// pixels ([`MAX_SVG_PIXELS`] unless the image sets its own). `None` for
/// empty or non-finite sizes.
pub(crate) fn fit_vector_size(width: f32, height: f32, limit: u64) -> Option<(u32, u32)> {
    if !(width > 0.0 && height > 0.0 && width.is_finite() && height.is_finite()) {
        return None;
    }
    let fit = (limit as f32 / (width * height)).sqrt().min(1.0);
    let dim = |v: f32| {
        let scaled = if fit < 1.0 {
            (v * fit).floor()
        } else {
            v.round()
        };
        scaled.clamp(1.0, 65_535.0) as u32
    };
    let (w, h) = (dim(width), dim(height));
    (u64::from(w) * u64::from(h) <= limit).then_some((w, h))
}

/// Validate header dimensions against [`MAX_IMAGE_PIXELS`].
fn check_dimensions(width: u32, height: u32) -> Result<()> {
    if width == 0 || height == 0 {
        return Err(Error::Decode(format!(
            "image has no pixels ({width}x{height})"
        )));
    }
    if u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS {
        return Err(Error::TooLarge);
    }
    Ok(())
}

fn decode_err(format: &str, e: impl std::fmt::Display) -> Error {
    Error::Decode(format!("{format}: {e}"))
}

/// `channels` bytes each (1 = grey, 2 = grey+alpha, 3 = RGB, 4 = RGBA, all
/// straight alpha) as RGBA.
fn into_rgba(mut buf: Vec<u8>, channels: usize, width: u32, height: u32) -> Result<Vec<u8>> {
    let pixel_count = width as usize * height as usize;
    if buf.len() < pixel_count * channels {
        return Err(short());
    }
    buf.resize(pixel_count * 4, 0);
    spread(&mut buf, channels)?;
    Ok(buf)
}

fn short() -> Error {
    Error::Decode("decoder produced a short pixel buffer".to_owned())
}

/// As [`into_rgba`], of the pixels packed at the start of `buf`, which has
/// room for RGBA.
fn spread(buf: &mut [u8], channels: usize) -> Result<()> {
    if !(1..=4).contains(&channels) {
        return Err(short());
    }
    if channels == 4 {
        return Ok(());
    }
    // Walk backwards: pixel i's source bytes [i*c, i*c+c) lie at or before its
    // destination [i*4, i*4+4) and are never overwritten by pixels > i.
    for i in (0..buf.len() / 4).rev() {
        let s = i * channels;
        let px = match channels {
            1 => [buf[s], buf[s], buf[s], 255],
            2 => [buf[s], buf[s], buf[s], buf[s + 1]],
            _ => [buf[s], buf[s + 1], buf[s + 2], 255],
        };
        buf[i * 4..i * 4 + 4].copy_from_slice(&px);
    }
    Ok(())
}

/// Bytes of RGBA.
fn rgba_len(width: u32, height: u32) -> usize {
    width as usize * height as usize * 4
}

/// Straight RGBA as a [`DecodedImage`] has it.
fn finish(rgba: &mut [u8], colours: &Colours) {
    if let Some(to) = colours.conversion() {
        convert(rgba, &to);
    }
    premultiply(rgba);
}

/// Decoded RGBA with straight alpha, on its way to a [`DecodedImage`].
struct Straight {
    pixels: Vec<u8>,
    width: u32,
    height: u32,
    /// The file ends early or is damaged.
    partial: bool,
}

impl Straight {
    fn new(pixels: Vec<u8>, width: u32, height: u32) -> Straight {
        Straight {
            pixels,
            width,
            height,
            partial: false,
        }
    }

    fn finish(mut self, colours: &Colours) -> Result<DecodedImage> {
        finish(&mut self.pixels, colours);
        let mut image = DecodedImage::raster(self.width, self.height, self.pixels);
        image.partial = self.partial;
        Ok(image)
    }
}

/// Straight RGBA to sRGB.
fn convert(rgba: &mut [u8], to: &ToSrgb) {
    // (Neighbours are often alike.)
    let mut last = ([0; 3], to.convert([0; 3]));
    for [r, g, b, _] in rgba.as_chunks_mut::<4>().0 {
        let from = [*r, *g, *b];
        if last.0 != from {
            last = (from, to.convert(from));
        }
        [*r, *g, *b] = last.1;
    }
}

fn premultiply(rgba: &mut [u8]) {
    for px in rgba.chunks_exact_mut(4) {
        let a = u16::from(px[3]);
        if a != 255 {
            for c in &mut px[..3] {
                *c = ((u16::from(*c) * a + 127) / 255) as u8;
            }
        }
    }
}

fn png_error(e: png::DecodingError) -> Error {
    match e {
        png::DecodingError::LimitsExceeded => Error::TooLarge,
        e => decode_err("PNG", e),
    }
}

fn open_png(bytes: &[u8]) -> Result<png::Reader<Cursor<&[u8]>>> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    decoder.set_ignore_text_chunk(true);
    let header = decoder.read_header_info().map_err(png_error)?;
    check_dimensions(header.width, header.height)?;
    decoder.read_info().map_err(png_error)
}

/// Bytes per pixel of the decoder's rows.
fn png_channels(reader: &png::Reader<Cursor<&[u8]>>) -> Result<usize> {
    let (kind, depth) = reader.output_color_type();
    if depth != png::BitDepth::Eight || kind == png::ColorType::Indexed {
        return Err(Error::Decode(format!(
            "PNG: unexpected output {kind:?} {depth:?}"
        )));
    }
    Ok(kind.samples())
}

/// What the numbers mean: `cICP`, a profile, `sRGB`, or `gAMA` and `cHRM`,
/// the first that is there.
fn png_colours(info: &png::Info<'_>) -> Colours {
    let gray = matches!(
        info.color_type,
        png::ColorType::Grayscale | png::ColorType::GrayscaleAlpha
    );
    if let Some(cicp) = &info.coding_independent_code_points {
        return Colours {
            cicp: Some(colour::Cicp {
                primaries: cicp.color_primaries.into(),
                transfer: cicp.transfer_function.into(),
                matrix: cicp.matrix_coefficients.into(),
                full_range: cicp.is_video_full_range_image,
            }),
            icc: None,
        };
    }
    if let Some(profile) = &info.icc_profile {
        let colours = Colours::icc(Icc::parse(profile));
        return if colours.is_gray() == Some(gray) {
            colours
        } else {
            Colours::default()
        };
    }
    if info.srgb.is_some() {
        return Colours::default();
    }
    let Some(gamma) = info.gama_chunk else {
        return Colours::default();
    };
    let points = info
        .chrm_chunk
        .as_ref()
        .map(|c| [c.red, c.green, c.blue, c.white].map(|(x, y)| [x.into_value(), y.into_value()]));
    // (All of them must make sense.)
    let points = points.filter(|p| p.iter().flatten().all(|v| *v > 0.0));
    Colours::stated(gamma.into_value(), points)
}

fn decode_png(bytes: &[u8], room: &mut dyn Room) -> Result<Decoded> {
    let mut reader = open_png(bytes)?;
    let channels = png_channels(&reader)?;
    let info = reader.info();
    let (width, height) = (info.width, info.height);
    let interlaced = info.interlaced;
    let colours = png_colours(info);
    if info.animation_control().is_some_and(|a| a.num_frames > 1)
        && let Some(image) = decode_png_animation(bytes, &colours)?
    {
        return Ok(Decoded::Whole(image));
    }
    let size = reader.output_buffer_size().ok_or(Error::TooLarge)?;
    let rgba = room.room(rgba_len(width, height).max(size))?;
    let mut partial = false;
    match reader.next_frame(rgba) {
        Ok(_) => spread(rgba, channels)?,
        Err(png::DecodingError::LimitsExceeded) => return Err(Error::TooLarge),
        Err(_) => {
            partial = true;
            if interlaced {
                // (Passes that are missing are black, the pixels are there.)
                spread(rgba, channels)?;
            } else {
                rgba.fill(0);
                png_rows(bytes, channels, rgba)?;
            }
        }
    }
    finish(rgba, &colours);
    // (`eXIf` can be behind the pixels, but is not then.)
    let exif = reader.info().exif_metadata.as_ref();
    Ok(Decoded::InRoom(Still {
        width,
        height,
        orientation: exif.map_or(1, |e| exif::orientation(e)),
        partial,
    }))
}

/// The rows of a damaged file up to the damage.
fn png_rows(bytes: &[u8], channels: usize, rgba: &mut [u8]) -> Result<()> {
    let mut reader = open_png(bytes)?;
    let width = reader.info().width;
    for to in rgba.chunks_exact_mut(width as usize * 4) {
        let Ok(Some(row)) = reader.next_row() else {
            break;
        };
        let row = into_rgba(row.data().to_vec(), channels, width, 1)?;
        to.copy_from_slice(&row);
    }
    Ok(())
}

/// An animated PNG, its frames put together (within
/// [`MAX_ANIMATION_BYTES`]); `None` falls back to the still.
fn decode_png_animation(bytes: &[u8], colours: &Colours) -> Result<Option<DecodedImage>> {
    let mut reader = open_png(bytes)?;
    let channels = png_channels(&reader)?;
    let info = reader.info();
    let (width, height) = (info.width, info.height);
    let Some(control) = info.animation_control().copied() else {
        return Ok(None);
    };
    let canvas_len = width as usize * height as usize * 4;
    // The first image is a stand-in when no frame control is before it.
    let stand_in = info.frame_control().is_none();
    let fits = (canvas_len + 64).checked_mul(control.num_frames as usize);
    if fits.is_none_or(|bytes| bytes + 2 * canvas_len > MAX_ANIMATION_BYTES) {
        return Ok(None);
    }
    let size = reader.output_buffer_size().ok_or(Error::TooLarge)?;
    let to = colours.conversion();
    let mut canvas = vec![0; canvas_len];
    let mut frames = Vec::new();
    if stand_in {
        let mut unseen = vec![0; size];
        if reader.next_frame(&mut unseen).is_err() {
            return Ok(None);
        }
    }
    let mut buf = vec![0; size];
    while frames.len() < control.num_frames as usize {
        // A file that ends early plays what is there.
        if reader.next_frame(&mut buf).is_err() {
            break;
        }
        let Some(frame) = reader.info().frame_control().copied() else {
            break;
        };
        let (w, h) = (frame.width as usize, frame.height as usize);
        let (left, top) = (frame.x_offset as usize, frame.y_offset as usize);
        if left + w > width as usize || top + h > height as usize {
            break;
        }
        let used = w * h * channels;
        let mut pixels = into_rgba(buf[..used].to_vec(), channels, frame.width, frame.height)?;
        if let Some(to) = &to {
            convert(&mut pixels, to);
        }
        premultiply(&mut pixels);
        let before = (frame.dispose_op == png::DisposeOp::Previous).then(|| canvas.clone());
        let row_at = |y: usize| ((top + y) * width as usize + left) * 4;
        for (y, row) in pixels.chunks_exact(w * 4).enumerate() {
            let to = &mut canvas[row_at(y)..][..w * 4];
            if frame.blend_op == png::BlendOp::Source {
                to.copy_from_slice(row);
                continue;
            }
            for (to, from) in to
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(row.as_chunks::<4>().0)
            {
                let under = 255 - u16::from(from[3]);
                for (to, from) in to.iter_mut().zip(from) {
                    *to = (u16::from(*from) + (u16::from(*to) * under + 127) / 255).min(255) as u8;
                }
            }
        }
        let den = match frame.delay_den {
            0 => 100,
            den => u64::from(den),
        };
        let millis = u64::from(frame.delay_num) * 1000 / den;
        // Browsers show a <= 10 ms frame for 100 ms.
        let millis = if millis <= 10 { 100 } else { millis };
        frames.push(AnimationFrame::replacement(
            width,
            height,
            canvas.clone(),
            Duration::from_millis(millis),
        ));
        match (frame.dispose_op, before) {
            (png::DisposeOp::Previous, Some(before)) if frames.len() > 1 => canvas = before,
            // (There is nothing before the first one.)
            (png::DisposeOp::Background | png::DisposeOp::Previous, _) => {
                for y in 0..h {
                    canvas[row_at(y)..][..w * 4].fill(0);
                }
            }
            _ => {}
        }
    }
    if frames.len() < 2 {
        return Ok(None);
    }
    let mut image = DecodedImage::raster(width, height, frames[0].pixels.clone());
    image.animation = AnimatedImage::new(width, height, frames, control.num_plays).map(Arc::new);
    Ok(Some(image))
}

/// A pixel of a CMYK or YCCK JPEG in RGBA. Like Chrome, take the inks to be
/// stored inverted (as Adobe does).
fn without_inks([a, b, c, k]: [u8; 4], ycc: bool) -> [u8; 4] {
    let inks = if ycc {
        let (y, cb, cr) = (f32::from(a), f32::from(b) - 128.0, f32::from(c) - 128.0);
        [
            y + 1.402 * cr,
            y - 0.344_136 * cb - 0.714_136 * cr,
            y + 1.772 * cb,
        ]
        .map(|v| 255 - v.round() as u8)
    } else {
        [a, b, c]
    };
    let [r, g, b] = inks.map(|ink| ((u32::from(ink) * u32::from(k) + 127) / 255) as u8);
    [r, g, b, 255]
}

fn jpeg_options(to: ColorSpace) -> DecoderOptions {
    // The callers' dimension check (not zune's own 16 Ki default) decides.
    DecoderOptions::default()
        .set_max_width(usize::from(u16::MAX))
        .set_max_height(usize::from(u16::MAX))
        .jpeg_set_out_colorspace(to)
}

fn jpeg_decoder(bytes: &[u8]) -> zune_jpeg::JpegDecoder<ZCursor<&[u8]>> {
    zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), jpeg_options(ColorSpace::RGBA))
}

/// Size and RGBA pixels of a JPEG this process has made itself. (Everybody
/// else's go through [`ImageCodec`], in a helper process.)
pub fn own_jpeg(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = jpeg_decoder(bytes);
    let pixels = decoder.decode().ok()?;
    let info = decoder.info()?;
    let (width, height) = (u32::from(info.width), u32::from(info.height));
    (pixels.len() == rgba_len(width, height)).then_some((width, height, pixels))
}

fn decode_jpeg(bytes: &[u8], room: &mut dyn Room) -> Result<Decoded> {
    let mut decoder = jpeg_decoder(bytes);
    decoder
        .decode_headers()
        .map_err(|e| decode_err("JPEG", e))?;
    let info = decoder
        .info()
        .ok_or_else(|| Error::Decode("JPEG: missing frame header".to_owned()))?;
    let (width, height) = (u32::from(info.width), u32::from(info.height));
    check_dimensions(width, height)?;
    let input = decoder.input_colorspace();
    let print = input.filter(|c| matches!(c, ColorSpace::CMYK | ColorSpace::YCCK));
    if let Some(input) = print {
        // The four inks as they are: zune-jpeg 0.5 mixes up the channels
        // when it converts them.
        decoder.set_options(jpeg_options(input));
    }
    let channels = decoder
        .output_colorspace()
        .map_or(4, |cs| cs.num_components());
    let colours = Colours::icc(decoder.icc_profile().and_then(|p| Icc::parse(&p)));
    // A profile of one gray says nothing about colours.
    let fits =
        print.is_none() && (colours.is_gray() != Some(true) || input == Some(ColorSpace::Luma));
    let colours = if fits { colours } else { Colours::default() };
    let orientation = decoder.exif().map_or(1, |e| exif::orientation(e));
    let size = decoder.output_buffer_size().ok_or(Error::TooLarge)?;
    let rgba = room.room(rgba_len(width, height).max(size))?;
    let decoded = decoder.decode_into(rgba);
    let partial = decoded.is_err();
    if partial {
        // Nothing but the size is known: browsers show an empty picture.
        rgba.fill(0);
    } else {
        spread(rgba, channels)?;
        if let Some(input) = print {
            for pixel in rgba.as_chunks_mut::<4>().0 {
                *pixel = without_inks(*pixel, input == ColorSpace::YCCK);
            }
        }
        finish(rgba, &colours);
    }
    Ok(Decoded::InRoom(Still {
        width,
        height,
        orientation,
        partial,
    }))
}

fn decode_gif(bytes: &[u8]) -> Result<DecodedImage> {
    if let Some(image) = decode_gif_animation(bytes)? {
        return Ok(image);
    }
    decode_gif_settled(bytes)
}

/// Every GIF frame when the animation fits [`MAX_ANIMATION_BYTES`]; `None`
/// leaves the caller with the settled still frame. A one-frame GIF decodes to
/// a still image.
fn decode_gif_animation(bytes: &[u8]) -> Result<Option<DecodedImage>> {
    let header = GifHeader::of(bytes);
    let mut decoder = header.decoder(bytes)?;
    let (screen_w, screen_h) = (u32::from(decoder.width()), u32::from(decoder.height()));
    if u64::from(screen_w) * u64::from(screen_h) > MAX_IMAGE_PIXELS {
        return Err(Error::TooLarge);
    }
    let frame = decoder
        .next_frame_info()
        .map_err(|e| decode_err("GIF", e))?
        .ok_or_else(|| Error::Decode("GIF: no frames".to_owned()))?;
    let first = FrameGeom::of(frame);
    check_dimensions(first.w, first.h)?;
    // A zero logical screen means "use the frame's extent".
    let (width, height) = if screen_w == 0 || screen_h == 0 {
        (first.left + first.w, first.top + first.h)
    } else {
        (screen_w, screen_h)
    };
    check_dimensions(width, height)?;

    let mut frame_buf = header.read_frame(&mut decoder)?;
    let first_len = first.w as usize * first.h as usize * 4;
    if frame_buf.len() < first_len {
        return Err(Error::Decode("GIF: short frame".to_owned()));
    }
    frame_buf.truncate(first_len);
    let mut first_canvas = vec![0; width as usize * height as usize * 4];
    first.draw(&mut first_canvas, width, height, &frame_buf, false);
    premultiply(&mut first_canvas);
    premultiply(&mut frame_buf);
    let mut frames = vec![AnimationFrame::new(
        first.left,
        first.top,
        first.w,
        first.h,
        frame_buf,
        first.delay,
        first.dispose,
    )];
    let plays = match decoder.repeat() {
        gif::Repeat::Infinite => 0,
        // A GIF loop count is the number of extra plays after the first.
        gif::Repeat::Finite(repeats) => u32::from(repeats) + 1,
    };
    let canvas = width as usize * height as usize * 4;
    let mut used = frames[0].pixels.len() + 64;
    loop {
        let frame = match decoder.next_frame_info() {
            Ok(Some(frame)) => frame,
            Ok(None) => break,
            // A broken frame after a good prefix is not fatal for a still
            // image; settle instead of starting playback half-way.
            Err(_) => return Ok(None),
        };
        let geom = FrameGeom::of(frame);
        let needed = geom.w as usize * geom.h as usize * 4;
        if used + needed + 64 + 2 * canvas > MAX_ANIMATION_BYTES {
            return Ok(None);
        }
        let mut buf = match header.read_frame(&mut decoder) {
            Ok(buf) if buf.len() >= needed => buf,
            _ => return Ok(None),
        };
        buf.truncate(needed);
        premultiply(&mut buf);
        used += needed + 64;
        frames.push(AnimationFrame::new(
            geom.left,
            geom.top,
            geom.w,
            geom.h,
            buf,
            geom.delay,
            geom.dispose,
        ));
    }
    let first_pixels = first_canvas;
    if frames.len() < 2 {
        frames.clear();
    }
    let animation = if frames.is_empty() {
        None
    } else {
        let Some(animation) = AnimatedImage::new(width, height, frames, plays) else {
            return Ok(None);
        };
        Some(Arc::new(animation))
    };
    Ok(Some(DecodedImage {
        width,
        height,
        pixels: first_pixels,
        stored: None,
        vector: None,
        natural_size: true,
        inner: None,
        animation,
        origin_clean: true,
        partial: false,
        turned: None,
    }))
}

/// The settled still: a finite (or once-played) animation composites to its
/// final frame, an endless one keeps its first frame. Used when playback does
/// not fit the memory budget, exactly as before animations were played.
fn decode_gif_settled(bytes: &[u8]) -> Result<DecodedImage> {
    let header = GifHeader::of(bytes);
    let mut decoder = header.decoder(bytes)?;
    let (screen_w, screen_h) = (u32::from(decoder.width()), u32::from(decoder.height()));
    if u64::from(screen_w) * u64::from(screen_h) > MAX_IMAGE_PIXELS {
        return Err(Error::TooLarge);
    }
    let frame = decoder
        .next_frame_info()
        .map_err(|e| decode_err("GIF", e))?
        .ok_or_else(|| Error::Decode("GIF: no frames".to_owned()))?;
    let first = FrameGeom::of(frame);
    check_dimensions(first.w, first.h)?;
    let (width, height) = if screen_w == 0 || screen_h == 0 {
        (first.left + first.w, first.top + first.h)
    } else {
        (screen_w, screen_h)
    };
    check_dimensions(width, height)?;

    let frame_buf = header.read_frame(&mut decoder)?;
    if frame_buf.len() < first.w as usize * first.h as usize * 4 {
        return Err(Error::Decode("GIF: short frame".to_owned()));
    }
    let mut canvas = vec![0; width as usize * height as usize * 4];
    first.draw(&mut canvas, width, height, &frame_buf, false);
    if matches!(decoder.repeat(), gif::Repeat::Finite(_)) {
        let mut budget = MAX_IMAGE_PIXELS * 4;
        let mut last = first;
        let mut snapshot: Option<Vec<u8>> = None;
        while let Ok(Some(frame)) = decoder.next_frame_info() {
            let geom = FrameGeom::of(frame);
            let cost = u64::from(geom.w) * u64::from(geom.h);
            // (The whole frame is decoded, whatever of it is on the canvas.)
            if cost > budget.min(MAX_IMAGE_PIXELS) {
                break;
            }
            budget -= cost;
            let needed = geom.w as usize * geom.h as usize * 4;
            let buf = match header.read_frame(&mut decoder) {
                Ok(buf) if buf.len() >= needed => buf,
                _ => break,
            };
            match last.dispose {
                FrameDisposal::Background => last.clear(&mut canvas, width, height),
                FrameDisposal::Previous => {
                    if let Some(saved) = snapshot.take() {
                        canvas = saved;
                    }
                }
                FrameDisposal::Keep => {}
            }
            snapshot = (geom.dispose == FrameDisposal::Previous).then(|| canvas.clone());
            geom.draw(&mut canvas, width, height, &buf, true);
            last = geom;
        }
    }
    Straight::new(canvas, width, height).finish(&Colours::default())
}

type GifDecoder<'b> = gif::Decoder<std::io::Chain<&'b [u8], &'b [u8]>>;

/// The start of a GIF. Trackers send pixels without any color table, which
/// browsers show as transparent and the decoder refuses: such a file gets a
/// global table here, and frames that would use it are left empty.
struct GifHeader {
    bytes: Vec<u8>,
    /// How many bytes of the file `bytes` replaces.
    len: usize,
    colorless: bool,
}

impl GifHeader {
    fn of(file: &[u8]) -> GifHeader {
        let len = file.len().min(13);
        let mut bytes = file[..len].to_vec();
        let colorless = len == 13 && bytes[10] & 0x80 == 0;
        if colorless {
            // Two colors.
            bytes[10] = bytes[10] & 0x78 | 0x80;
            bytes.extend([0; 6]);
        }
        GifHeader {
            bytes,
            len,
            colorless,
        }
    }

    fn decoder<'b>(&'b self, file: &'b [u8]) -> Result<GifDecoder<'b>> {
        let mut options = gif::DecodeOptions::new();
        options.set_color_output(gif::ColorOutput::RGBA);
        options.set_memory_limit(gif::MemoryLimit::Bytes(
            NonZeroU64::new(MAX_IMAGE_PIXELS * 4).expect("non-zero limit"),
        ));
        let file = std::io::Read::chain(&self.bytes[..], &file[self.len..]);
        options.read_info(file).map_err(|e| decode_err("GIF", e))
    }

    /// The RGBA pixels of the frame whose metadata was read last.
    fn read_frame(&self, decoder: &mut GifDecoder<'_>) -> Result<Vec<u8>> {
        let mut pixels = vec![0; decoder.buffer_size()];
        decoder
            .read_into_buffer(&mut pixels)
            .map_err(|e| decode_err("GIF", e))?;
        let own = |f: &gif::Frame<'_>| f.palette.is_some();
        if self.colorless && !decoder.current_frame_info().is_some_and(own) {
            pixels.fill(0);
        }
        Ok(pixels)
    }
}

/// Placement, delay and disposal of one GIF frame.
#[derive(Clone, Copy)]
struct FrameGeom {
    left: u32,
    top: u32,
    w: u32,
    h: u32,
    delay: Duration,
    dispose: FrameDisposal,
}

impl FrameGeom {
    fn of(f: &gif::Frame<'_>) -> FrameGeom {
        // GIF delays are centiseconds; browsers clamp 0 and 10 ms delays to
        // 100 ms so a "fast" GIF does not turn into a spin.
        let delay = if f.delay <= 1 {
            Duration::from_millis(100)
        } else {
            Duration::from_millis(u64::from(f.delay) * 10)
        };
        FrameGeom {
            left: u32::from(f.left),
            top: u32::from(f.top),
            w: u32::from(f.width),
            h: u32::from(f.height),
            delay,
            dispose: match f.dispose {
                gif::DisposalMethod::Background => FrameDisposal::Background,
                gif::DisposalMethod::Previous => FrameDisposal::Previous,
                _ => FrameDisposal::Keep,
            },
        }
    }

    /// Draw the frame's RGBA rows onto the canvas (clipped to it);
    /// `over`: transparent pixels keep what is below.
    fn draw(&self, canvas: &mut [u8], width: u32, height: u32, buf: &[u8], over: bool) {
        let copy_w = self.w.min(width.saturating_sub(self.left)) as usize;
        if copy_w == 0 {
            // Beside the canvas.
            return;
        }
        for row in 0..self.h.min(height.saturating_sub(self.top)) {
            let src = &buf[row as usize * self.w as usize * 4..][..copy_w * 4];
            let dst_at = ((self.top + row) as usize * width as usize + self.left as usize) * 4;
            let dst = &mut canvas[dst_at..dst_at + copy_w * 4];
            if over {
                for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                    if s[3] != 0 {
                        d.copy_from_slice(s);
                    }
                }
            } else {
                dst.copy_from_slice(src);
            }
        }
    }

    /// Disposal to background: the frame's area becomes transparent.
    fn clear(&self, canvas: &mut [u8], width: u32, height: u32) {
        let w = self.w.min(width.saturating_sub(self.left)) as usize * 4;
        if w == 0 {
            return;
        }
        for row in 0..self.h.min(height.saturating_sub(self.top)) {
            let at = ((self.top + row) as usize * width as usize + self.left as usize) * 4;
            canvas[at..at + w].fill(0);
        }
    }
}

fn decode_webp(bytes: &[u8], room: &mut dyn Room) -> Result<Decoded> {
    let map = |e: image_webp::DecodingError| match e {
        image_webp::DecodingError::ImageTooLarge => Error::TooLarge,
        e => decode_err("WebP", e),
    };
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(bytes)).map_err(map)?;
    let (width, height) = decoder.dimensions();
    check_dimensions(width, height)?;
    let profile = decoder.icc_profile().ok().flatten();
    let colours = profile.and_then(|p| Icc::parse(&p));
    let colours = Colours::icc(colours.filter(|icc| !icc.is_gray()));
    if decoder.is_animated() && decoder.num_frames() > 1 {
        let to = colours.conversion();
        let animation = decode_webp_animation(&mut decoder, width, height, to.as_ref());
        if let Ok(Some(image)) = animation {
            return Ok(Decoded::Whole(image));
        }
        decoder.reset_animation();
    }
    let size = decoder.output_buffer_size().ok_or(Error::TooLarge)?;
    let channels = if decoder.has_alpha() { 4 } else { 3 };
    let rgba = room.room(rgba_len(width, height).max(size))?;
    let partial = match decoder.read_image(&mut rgba[..size]) {
        Ok(()) => {
            spread(rgba, channels)?;
            finish(rgba, &colours);
            false
        }
        Err(image_webp::DecodingError::ImageTooLarge) => return Err(Error::TooLarge),
        Err(_) => {
            rgba.fill(0);
            true
        }
    };
    Ok(Decoded::InRoom(Still {
        width,
        height,
        // (Its Exif orientation is not followed, in Chromium neither.)
        orientation: 1,
        partial,
    }))
}

/// Animated WebP playback: the decoder composites each frame into the full
/// canvas, so frames are stored whole (within [`MAX_ANIMATION_BYTES`]);
/// `None` falls back to the still first frame.
fn decode_webp_animation(
    decoder: &mut image_webp::WebPDecoder<Cursor<&[u8]>>,
    width: u32,
    height: u32,
    to: Option<&ToSrgb>,
) -> std::result::Result<Option<DecodedImage>, image_webp::DecodingError> {
    let size = decoder
        .output_buffer_size()
        .ok_or(image_webp::DecodingError::ImageTooLarge)?;
    let channels = if decoder.has_alpha() { 4 } else { 3 };
    let plays = match decoder.loop_count() {
        image_webp::LoopCount::Forever => 0,
        image_webp::LoopCount::Times(times) => u32::from(times.get()),
    };
    let canvas = width as usize * height as usize * 4;
    let mut frames = Vec::new();
    let mut used = 0usize;
    for _ in 0..decoder.num_frames() {
        let mut buf = vec![0; size];
        let millis = decoder.read_frame(&mut buf)?;
        // Browsers show a <= 10 ms frame for 100 ms.
        let millis = if millis <= 10 { 100 } else { millis };
        let Ok(mut pixels) = into_rgba(buf, channels, width, height) else {
            return Ok(None);
        };
        if let Some(to) = to {
            convert(&mut pixels, to);
        }
        premultiply(&mut pixels);
        used += pixels.len() + 64;
        if used + 2 * canvas > MAX_ANIMATION_BYTES {
            return Ok(None);
        }
        frames.push(AnimationFrame::replacement(
            width,
            height,
            pixels,
            Duration::from_millis(u64::from(millis)),
        ));
    }
    if frames.len() < 2 {
        return Ok(None);
    }
    let first_pixels = frames[0].pixels.clone();
    let Some(animation) = AnimatedImage::new(width, height, frames, plays) else {
        return Ok(None);
    };
    Ok(Some(DecodedImage {
        width,
        height,
        pixels: first_pixels,
        stored: None,
        vector: None,
        natural_size: true,
        inner: None,
        animation: Some(Arc::new(animation)),
        origin_clean: true,
        partial: false,
        turned: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffing() {
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\nrest"), Some(Format::Png));
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0]), Some(Format::Jpeg));
        assert_eq!(sniff(b"GIF89a.."), Some(Format::Gif));
        assert_eq!(sniff(b"RIFF\0\0\0\0WEBPVP8 "), Some(Format::WebP));
        assert_eq!(sniff(b"RIFF\0\0\0\0WAVE"), None);
        assert_eq!(sniff(b""), None);
    }

    /// Pictures are laid out by the size in their header long before they are
    /// decoded; what moves has to be decoded as a whole.
    #[test]
    fn the_header_has_the_decoded_size() {
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");
        let mut turned = Vec::new();
        for file in std::fs::read_dir(folder).unwrap() {
            let path = file.unwrap().path();
            let bytes = std::fs::read(&path).unwrap();
            let Some(size) = still_size(&bytes) else {
                continue;
            };
            let image = decode(&bytes, None).unwrap();
            assert_eq!((image.width, image.height), size, "{path:?}");
            assert!(image.animation.is_none(), "{path:?}");
            turned.push(size);
        }
        assert!(turned.len() >= 6, "{turned:?}");

        let mut moving = Vec::new();
        let mut encoder = png::Encoder::new(&mut moving, 1, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_animated(2, 0).unwrap();
        encoder.set_frame_delay(1, 5).unwrap();
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[255, 0, 0, 255]).unwrap();
        writer.write_image_data(&[0, 0, 255, 255]).unwrap();
        writer.finish().unwrap();
        assert_eq!(still_size(&moving), None);
        assert!(decode(&moving, None).unwrap().animation.is_some());
    }

    #[test]
    fn expansion_and_premultiplication() {
        let image = |buf: &[u8], channels, width| {
            let rgba = into_rgba(buf.to_vec(), channels, width, 1).unwrap();
            let image = Straight::new(rgba, width, 1).finish(&Colours::default());
            image.unwrap().pixels
        };
        let rgb = image(&[10, 20, 30, 40, 50, 60], 3, 2);
        assert_eq!(rgb, [10, 20, 30, 255, 40, 50, 60, 255]);
        assert_eq!(
            image(&[200, 128, 7, 255], 2, 2),
            [100, 100, 100, 128, 7, 7, 7, 255]
        );
        assert_eq!(image(&[9], 1, 1), [9, 9, 9, 255]);
        assert_eq!(image(&[255, 0, 100, 0], 4, 1), [0, 0, 0, 0]);
        assert!(matches!(
            into_rgba(vec![1, 2], 3, 1, 1),
            Err(Error::Decode(_))
        ));
    }

    /// Three frames: red; green at (1, 0) that goes away again; half blue.
    #[test]
    fn animated_png_frames_are_put_together() {
        let mut file = Vec::new();
        let mut encoder = png::Encoder::new(&mut file, 2, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_animated(3, 2).unwrap();
        let mut writer = encoder.write_header().unwrap();
        writer.set_frame_delay(1, 0).unwrap();
        writer
            .write_image_data(&[255, 0, 0, 255].repeat(2))
            .unwrap();
        writer.set_frame_dimension(1, 1).unwrap();
        writer.set_frame_position(1, 0).unwrap();
        writer.set_dispose_op(png::DisposeOp::Previous).unwrap();
        writer.write_image_data(&[0, 255, 0, 255]).unwrap();
        writer.set_dispose_op(png::DisposeOp::None).unwrap();
        writer.set_blend_op(png::BlendOp::Over).unwrap();
        writer.set_frame_delay(1, 2).unwrap();
        writer.write_image_data(&[0, 0, 255, 128]).unwrap();
        writer.finish().unwrap();

        let image = decode(&file, None).unwrap();
        assert_eq!(image.pixels, [255, 0, 0, 255].repeat(2));
        let animation = image.animation.expect("plays");
        assert_eq!(animation.frame_count(), 3);
        let start = std::time::Instant::now();
        let at = |ms| animation.frame_pixels_at(start + Duration::from_millis(ms))[4..].to_vec();
        assert_eq!(at(0), [255, 0, 0, 255]);
        // (No denominator means hundredths; 10 ms is taken for 100.)
        assert_eq!(at(150), [0, 255, 0, 255]);
        assert_eq!(at(250), [127, 0, 128, 255]);
        assert_eq!(at(750), [255, 0, 0, 255], "again");
        assert_eq!(at(5000), [127, 0, 128, 255], "twice is all");
    }

    #[test]
    fn damaged_files_are_shown_as_far_as_they_go() {
        let mut file = Vec::new();
        let mut encoder = png::Encoder::new(&mut file, 64, 64);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_compression(png::Compression::NoCompression);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[200; 64 * 64 * 3]).unwrap();
        writer.finish().unwrap();
        assert!(!decode(&file, None).unwrap().partial);
        let image = decode(&file[..file.len() / 2], None).unwrap();
        assert!(image.partial);
        assert_eq!((image.width, image.height), (64, 64));
        assert_eq!(image.pixels[..4], [200, 200, 200, 255]);
        assert_eq!(image.pixels[64 * 63 * 4..][..4], [0; 4]);
    }

    #[test]
    fn dimension_limit() {
        assert_eq!(check_dimensions(8192, 4096), Ok(()));
        assert_eq!(check_dimensions(8192, 4097), Err(Error::TooLarge));
        assert!(matches!(check_dimensions(0, 5), Err(Error::Decode(_))));
    }
}

#[cfg(test)]
mod svg_tests {
    use super::*;

    fn alpha_at(px: &[u8], width: u32, x: u32, y: u32) -> u8 {
        px[((y * width + x) * 4 + 3) as usize]
    }

    #[test]
    fn viewbox_maps_into_the_drawn_viewport_without_distortion() {
        let svg = |par: &str| {
            format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20" viewBox="0 0 10 10" {par}><rect width="10" height="10" fill="red"/></svg>"#
            )
        };
        let img = decode(svg("").as_bytes(), None).unwrap();
        assert_eq!((img.width, img.height), (40, 20));
        let v = img.vector.as_ref().unwrap();
        // Default `xMidYMid meet`: a centered 20×20 square.
        let px = v.render(40, 20).unwrap();
        assert_eq!(alpha_at(&px, 40, 5, 10), 0);
        assert_eq!(alpha_at(&px, 40, 20, 10), 255);
        assert_eq!(alpha_at(&px, 40, 35, 10), 0);
        // Drawn at 20×40 (CSS size): a centered 20×20 square, not stretched.
        let px = v.render(20, 40).unwrap();
        assert_eq!(alpha_at(&px, 20, 10, 5), 0);
        assert_eq!(alpha_at(&px, 20, 10, 20), 255);
        // `none` stretches the viewBox over the whole viewport.
        let img = decode(svg(r#"preserveAspectRatio="none""#).as_bytes(), None).unwrap();
        let px = img.vector.as_ref().unwrap().render(40, 20).unwrap();
        assert_eq!(alpha_at(&px, 40, 2, 10), 255);
        // `xMinYMin`: the square hugs the left edge.
        let img = decode(
            svg(r#"preserveAspectRatio="xMinYMin meet""#).as_bytes(),
            None,
        )
        .unwrap();
        let px = img.vector.as_ref().unwrap().render(40, 20).unwrap();
        assert_eq!(alpha_at(&px, 40, 2, 10), 255);
        assert_eq!(alpha_at(&px, 40, 25, 10), 0);
    }
}
