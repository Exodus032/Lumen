//! Runs [`SvgFilter`]s: resvg applies them to a layer's pixels handed to it
//! as an image.

use std::sync::Arc;

use lumen_common::filter::SvgFilter;
use resvg::{tiny_skia, usvg};

use crate::codec::{embedded_images, unless_it_panics};

/// Filter the premultiplied RGBA buffer `buf` (`w`×`h`), whose pixel (0, 0)
/// is `at` of the page (its px, `scale` pixels each).
pub(crate) fn apply(
    buf: &mut [u8],
    (w, h): (usize, usize),
    filter: &SvgFilter,
    at: (f32, f32),
    scale: f32,
) {
    let filtered = png_of(buf, w, h).and_then(|png| {
        let markup = filter.document((w, h), at, scale, "layer")?;
        let options = usvg::Options {
            image_href_resolver: usvg::ImageHrefResolver {
                resolve_data: embedded_images(),
                resolve_string: Box::new(move |href, _| {
                    (href == "layer").then(|| usvg::ImageKind::PNG(png.clone()))
                }),
            },
            ..usvg::Options::default()
        };
        let tree = unless_it_panics(|| usvg::Tree::from_str(&markup, &options))?.ok()?;
        let mut out = tiny_skia::Pixmap::new(w as u32, h as u32)?;
        let same = tiny_skia::Transform::identity();
        unless_it_panics(|| resvg::render(&tree, same, &mut out.as_mut()))?;
        Some(out)
    });
    // A filter in error leaves the box as it is.
    if let Some(out) = filtered {
        buf.copy_from_slice(out.data());
    }
}

/// `buf` as a stored (uncompressed) PNG.
fn png_of(buf: &[u8], w: usize, h: usize) -> Option<Arc<Vec<u8>>> {
    let mut straight = Vec::with_capacity(buf.len());
    for p in buf.chunks_exact(4) {
        let a = u32::from(p[3]);
        let up = |v: u8| match a {
            0 => 0,
            255 => v,
            a => ((u32::from(v) * 255 + a / 2) / a).min(255) as u8,
        };
        straight.extend_from_slice(&[up(p[0]), up(p[1]), up(p[2]), p[3]]);
    }
    let mut out = Vec::with_capacity(buf.len() + 1024);
    let mut encoder = png::Encoder::new(&mut out, w as u32, h as u32);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::NoCompression);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&straight).ok()?;
    writer.finish().ok()?;
    Some(Arc::new(out))
}
