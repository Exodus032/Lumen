//! Image decoding: format sniffing, the four MVP codecs, the pixel limit and
//! conversion to premultiplied RGBA8.

use std::io::Cursor;
use std::num::NonZeroU64;

use lumen_common::image::DecodedImage;
use lumen_common::{Error, Result};

/// Largest accepted image, in pixels (32 Mpx = 32 × 2²⁰; 128 MiB of RGBA).
/// Checked against the header dimensions **before** pixel memory is allocated.
pub const MAX_IMAGE_PIXELS: u64 = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Png,
    Jpeg,
    Gif,
    WebP,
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
    } else {
        None
    }
}

/// Decode `bytes` (format sniffed from magic bytes; `content_type` only
/// improves the error message) into premultiplied RGBA8.
pub(crate) fn decode(bytes: &[u8], content_type: Option<&str>) -> Result<DecodedImage> {
    match sniff(bytes) {
        Some(Format::Png) => decode_png(bytes),
        Some(Format::Jpeg) => decode_jpeg(bytes),
        Some(Format::Gif) => decode_gif(bytes),
        Some(Format::WebP) => decode_webp(bytes),
        None => Err(Error::Decode(match content_type {
            Some(ct) => format!("unrecognized image data (declared as {ct})"),
            None => "unrecognized image data".to_owned(),
        })),
    }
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

/// Turn `pixel_count` pixels of `channels` bytes each (1 = grey, 2 = grey+alpha,
/// 3 = RGB, 4 = RGBA, all straight alpha) into premultiplied RGBA, in place.
fn into_premultiplied_rgba(
    mut buf: Vec<u8>,
    channels: usize,
    width: u32,
    height: u32,
) -> Result<DecodedImage> {
    let pixel_count = width as usize * height as usize;
    if !(1..=4).contains(&channels) || buf.len() < pixel_count * channels {
        return Err(Error::Decode(
            "decoder produced a short pixel buffer".to_owned(),
        ));
    }
    buf.truncate(pixel_count * channels);
    if channels != 4 {
        buf.resize(pixel_count * 4, 0);
        // Walk backwards: pixel i's source bytes [i*c, i*c+c) lie at or before its
        // destination [i*4, i*4+4) and are never overwritten by pixels > i.
        for i in (0..pixel_count).rev() {
            let s = i * channels;
            let px = match channels {
                1 => [buf[s], buf[s], buf[s], 255],
                2 => [buf[s], buf[s], buf[s], buf[s + 1]],
                _ => [buf[s], buf[s + 1], buf[s + 2], 255],
            };
            buf[i * 4..i * 4 + 4].copy_from_slice(&px);
        }
    }
    premultiply(&mut buf);
    Ok(DecodedImage {
        width,
        height,
        pixels: buf,
    })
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

fn decode_png(bytes: &[u8]) -> Result<DecodedImage> {
    let map = |e: png::DecodingError| match e {
        png::DecodingError::LimitsExceeded => Error::TooLarge,
        e => decode_err("PNG", e),
    };
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    decoder.set_ignore_text_chunk(true);
    let header = decoder.read_header_info().map_err(map)?;
    check_dimensions(header.width, header.height)?;
    let mut reader = decoder.read_info().map_err(map)?;
    let size = reader.output_buffer_size().ok_or(Error::TooLarge)?;
    let mut buf = vec![0; size];
    let frame = reader.next_frame(&mut buf).map_err(map)?;
    let channels = match frame.color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => {
            return Err(Error::Decode("PNG: palette not expanded".to_owned()));
        }
    };
    if frame.bit_depth != png::BitDepth::Eight {
        return Err(Error::Decode(format!(
            "PNG: unexpected output bit depth {:?}",
            frame.bit_depth
        )));
    }
    into_premultiplied_rgba(buf, channels, frame.width, frame.height)
}

fn decode_jpeg(bytes: &[u8]) -> Result<DecodedImage> {
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;

    // Let the dimension check below (not zune's own 16 Ki default) decide.
    let options = DecoderOptions::default()
        .set_max_width(usize::from(u16::MAX))
        .set_max_height(usize::from(u16::MAX))
        .jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder
        .decode_headers()
        .map_err(|e| decode_err("JPEG", e))?;
    let info = decoder
        .info()
        .ok_or_else(|| Error::Decode("JPEG: missing frame header".to_owned()))?;
    let (width, height) = (u32::from(info.width), u32::from(info.height));
    check_dimensions(width, height)?;
    let channels = decoder
        .output_colorspace()
        .map_or(4, |cs| cs.num_components());
    let pixels = decoder.decode().map_err(|e| decode_err("JPEG", e))?;
    into_premultiplied_rgba(pixels, channels, width, height)
}

fn decode_gif(bytes: &[u8]) -> Result<DecodedImage> {
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::RGBA);
    options.set_memory_limit(gif::MemoryLimit::Bytes(
        NonZeroU64::new(MAX_IMAGE_PIXELS * 4).expect("non-zero limit"),
    ));
    let mut decoder = options.read_info(bytes).map_err(|e| decode_err("GIF", e))?;
    let (screen_w, screen_h) = (u32::from(decoder.width()), u32::from(decoder.height()));
    if u64::from(screen_w) * u64::from(screen_h) > MAX_IMAGE_PIXELS {
        return Err(Error::TooLarge);
    }
    let frame = decoder
        .next_frame_info()
        .map_err(|e| decode_err("GIF", e))?
        .ok_or_else(|| Error::Decode("GIF: no frames".to_owned()))?;
    let (left, top) = (u32::from(frame.left), u32::from(frame.top));
    let (frame_w, frame_h) = (u32::from(frame.width), u32::from(frame.height));
    check_dimensions(frame_w, frame_h)?;
    // A zero logical screen means "use the frame's extent".
    let (width, height) = if screen_w == 0 || screen_h == 0 {
        (left + frame_w, top + frame_h)
    } else {
        (screen_w, screen_h)
    };
    check_dimensions(width, height)?;

    let mut frame_buf = vec![0; decoder.buffer_size()];
    decoder
        .read_into_buffer(&mut frame_buf)
        .map_err(|e| decode_err("GIF", e))?;
    if frame_buf.len() < frame_w as usize * frame_h as usize * 4 {
        return Err(Error::Decode("GIF: short frame".to_owned()));
    }

    let pixels = if left == 0 && top == 0 && frame_w == width && frame_h == height {
        frame_buf
    } else {
        // Place the first frame on a transparent canvas of the logical screen.
        let mut canvas = vec![0; width as usize * height as usize * 4];
        let copy_w = frame_w.min(width.saturating_sub(left)) as usize * 4;
        for row in 0..frame_h.min(height.saturating_sub(top)) {
            let src = row as usize * frame_w as usize * 4;
            let dst = ((top + row) as usize * width as usize + left as usize) * 4;
            canvas[dst..dst + copy_w].copy_from_slice(&frame_buf[src..src + copy_w]);
        }
        canvas
    };
    into_premultiplied_rgba(pixels, 4, width, height)
}

fn decode_webp(bytes: &[u8]) -> Result<DecodedImage> {
    let map = |e: image_webp::DecodingError| match e {
        image_webp::DecodingError::ImageTooLarge => Error::TooLarge,
        e => decode_err("WebP", e),
    };
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(bytes)).map_err(map)?;
    let (width, height) = decoder.dimensions();
    check_dimensions(width, height)?;
    let size = decoder.output_buffer_size().ok_or(Error::TooLarge)?;
    let channels = if decoder.has_alpha() { 4 } else { 3 };
    let mut buf = vec![0; size];
    decoder.read_image(&mut buf).map_err(map)?;
    into_premultiplied_rgba(buf, channels, width, height)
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

    #[test]
    fn expansion_and_premultiplication() {
        let img = into_premultiplied_rgba(vec![10, 20, 30, 40, 50, 60], 3, 2, 1).unwrap();
        assert_eq!(img.pixels, [10, 20, 30, 255, 40, 50, 60, 255]);
        let img = into_premultiplied_rgba(vec![200, 128, 7, 255], 2, 2, 1).unwrap();
        assert_eq!(img.pixels, [100, 100, 100, 128, 7, 7, 7, 255]);
        let img = into_premultiplied_rgba(vec![9], 1, 1, 1).unwrap();
        assert_eq!(img.pixels, [9, 9, 9, 255]);
        let img = into_premultiplied_rgba(vec![255, 0, 100, 0], 4, 1, 1).unwrap();
        assert_eq!(img.pixels, [0, 0, 0, 0]);
        assert!(matches!(
            into_premultiplied_rgba(vec![1, 2], 3, 1, 1),
            Err(Error::Decode(_))
        ));
    }

    #[test]
    fn dimension_limit() {
        assert_eq!(check_dimensions(8192, 4096), Ok(()));
        assert_eq!(check_dimensions(8192, 4097), Err(Error::TooLarge));
        assert!(matches!(check_dimensions(0, 5), Err(Error::Decode(_))));
    }
}
