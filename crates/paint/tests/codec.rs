//! Image codec tests: PNG/GIF generated in-test with their encoders, JPEG and
//! WebP from tiny checked-in fixtures in `tests/fixtures/`.

use std::borrow::Cow;

use lumen_common::Error;
use lumen_common::image::{DecodedImage, ImageDecoder};
use lumen_paint::{ImageCodec, MAX_IMAGE_PIXELS};

const RED_JPEG: &[u8] = include_bytes!("fixtures/red_8x8.jpg");
/// 4×2 lossless: left half opaque red, right half blue at alpha 128.
const ALPHA_WEBP: &[u8] = include_bytes!("fixtures/alpha_4x2_lossless.webp");
/// 8×8 lossy, opaque green.
const GREEN_WEBP: &[u8] = include_bytes!("fixtures/green_8x8_lossy.webp");

fn decode(bytes: &[u8]) -> lumen_common::Result<DecodedImage> {
    ImageCodec::new().decode(bytes, None)
}

fn px(img: &DecodedImage, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * img.width + x) * 4) as usize;
    img.pixels[i..i + 4].try_into().unwrap()
}

fn assert_px_close(got: [u8; 4], expected: [u8; 4], tolerance: u8) {
    assert!(
        got.iter()
            .zip(expected)
            .all(|(g, e)| g.abs_diff(e) <= tolerance),
        "pixel {got:?} not within {tolerance} of {expected:?}"
    );
}

fn png(
    width: u32,
    height: u32,
    color: png::ColorType,
    depth: png::BitDepth,
    data: &[u8],
) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(color);
    encoder.set_depth(depth);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(data).unwrap();
    writer.finish().unwrap();
    out
}

#[test]
fn png_rgba_is_premultiplied() {
    let bytes = png(
        2,
        1,
        png::ColorType::Rgba,
        png::BitDepth::Eight,
        &[255, 0, 0, 255, 200, 100, 50, 128],
    );
    let img = decode(&bytes).unwrap();
    assert_eq!((img.width, img.height), (2, 1));
    assert_eq!(img.pixels.len(), 8);
    assert_eq!(px(&img, 0, 0), [255, 0, 0, 255]);
    assert_eq!(px(&img, 1, 0), [100, 50, 25, 128]);
}

#[test]
fn png_gray_rgb16_and_palette_expand_to_rgba() {
    let gray = decode(&png(
        2,
        1,
        png::ColorType::Grayscale,
        png::BitDepth::Eight,
        &[0, 200],
    ))
    .unwrap();
    assert_eq!(gray.pixels, [0, 0, 0, 255, 200, 200, 200, 255]);

    let rgb16 = decode(&png(
        1,
        1,
        png::ColorType::Rgb,
        png::BitDepth::Sixteen,
        &[0xFF, 0xFF, 0x80, 0x00, 0, 0],
    ))
    .unwrap();
    assert_eq!(rgb16.pixels, [255, 128, 0, 255]);

    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, 2, 1);
    encoder.set_color(png::ColorType::Indexed);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_palette(vec![0, 0, 255, 10, 20, 30]);
    encoder.set_trns(vec![255, 0]);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[0, 1]).unwrap();
    writer.finish().unwrap();
    let indexed = decode(&out).unwrap();
    assert_eq!(indexed.pixels, [0, 0, 255, 255, 0, 0, 0, 0]);
}

fn gif(screen: (u16, u16), frame: (u16, u16, u16, u16), indices: &[u8]) -> Vec<u8> {
    let palette = [255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0];
    let mut out = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut out, screen.0, screen.1, &palette).unwrap();
        let f = gif::Frame {
            left: frame.0,
            top: frame.1,
            width: frame.2,
            height: frame.3,
            transparent: Some(3),
            buffer: Cow::Borrowed(indices),
            ..gif::Frame::default()
        };
        encoder.write_frame(&f).unwrap();
        // A second frame that must be ignored.
        let second = gif::Frame {
            width: frame.2,
            height: frame.3,
            buffer: Cow::Owned(vec![2; indices.len()]),
            ..gif::Frame::default()
        };
        encoder.write_frame(&second).unwrap();
    }
    out
}

#[test]
fn gif_first_frame_with_transparency() {
    let img = decode(&gif((2, 2), (0, 0, 2, 2), &[0, 1, 2, 3])).unwrap();
    assert_eq!((img.width, img.height), (2, 2));
    assert_eq!(
        img.pixels,
        [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 0, 0, 0, 0]
    );
}

#[test]
fn gif_frame_is_placed_on_logical_screen() {
    let img = decode(&gif((3, 3), (1, 1, 2, 1), &[0, 1])).unwrap();
    assert_eq!((img.width, img.height), (3, 3));
    assert_eq!(px(&img, 0, 0), [0, 0, 0, 0]);
    assert_eq!(px(&img, 1, 1), [255, 0, 0, 255]);
    assert_eq!(px(&img, 2, 1), [0, 255, 0, 255]);
    assert_eq!(px(&img, 2, 2), [0, 0, 0, 0]);
}

#[test]
fn jpeg_fixture_decodes() {
    let img = decode(RED_JPEG).unwrap();
    assert_eq!((img.width, img.height), (8, 8));
    assert_eq!(img.pixels.len(), 8 * 8 * 4);
    for y in 0..8 {
        for x in 0..8 {
            assert_px_close(px(&img, x, y), [255, 0, 0, 255], 8);
        }
    }
}

#[test]
fn webp_lossless_with_alpha_is_premultiplied() {
    let img = decode(ALPHA_WEBP).unwrap();
    assert_eq!((img.width, img.height), (4, 2));
    assert_eq!(px(&img, 0, 0), [255, 0, 0, 255]);
    assert_eq!(px(&img, 1, 1), [255, 0, 0, 255]);
    assert_eq!(px(&img, 2, 0), [0, 0, 128, 128]);
    assert_eq!(px(&img, 3, 1), [0, 0, 128, 128]);
}

#[test]
fn webp_lossy_decodes() {
    let img = decode(GREEN_WEBP).unwrap();
    assert_eq!((img.width, img.height), (8, 8));
    assert_px_close(px(&img, 4, 4), [0, 255, 0, 255], 8);
    assert!(img.pixels.chunks_exact(4).all(|p| p[3] == 255));
}

#[test]
fn format_is_sniffed_not_taken_from_content_type() {
    let bytes = png(1, 1, png::ColorType::Rgb, png::BitDepth::Eight, &[1, 2, 3]);
    let img = ImageCodec::new()
        .decode(&bytes, Some("image/jpeg"))
        .unwrap();
    assert_eq!(img.pixels, [1, 2, 3, 255]);
    let img = ImageCodec::new()
        .decode(RED_JPEG, Some("image/png"))
        .unwrap();
    assert_eq!(img.width, 8);
}

fn assert_decode_error(bytes: &[u8], what: &str) {
    match ImageCodec::new().decode(bytes, Some("image/png")) {
        Err(Error::Decode(_)) => {}
        other => panic!("{what}: expected Error::Decode, got {other:?}"),
    }
}

#[test]
fn corrupted_data_is_a_decode_error() {
    assert_decode_error(b"", "empty");
    assert_decode_error(b"definitely not an image", "garbage");
    let good_png = png(4, 4, png::ColorType::Rgba, png::BitDepth::Eight, &[7; 64]);
    assert_decode_error(&good_png[..good_png.len() / 2], "truncated PNG");
    let mut bad_crc = good_png.clone();
    bad_crc[20] ^= 0xFF; // inside IHDR
    assert_decode_error(&bad_crc, "PNG with corrupt header");
    assert_decode_error(&RED_JPEG[..40], "truncated JPEG");
    assert_decode_error(
        &[0xFF, 0xD8, 0xFF, 0xE0, 0, 0, 1, 2, 3],
        "JPEG magic + garbage",
    );
    let good_gif = gif((2, 2), (0, 0, 2, 2), &[0, 1, 2, 3]);
    assert_decode_error(&good_gif[..14], "truncated GIF");
    assert_decode_error(&ALPHA_WEBP[..20], "truncated WebP");
    assert_decode_error(b"RIFF\x04\0\0\0WEBPjunkjunk", "WebP magic + garbage");
}

#[test]
fn huge_png_header_is_too_large() {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, 10_000, 10_000);
    encoder.set_color(png::ColorType::Rgba);
    let writer = encoder.write_header().unwrap();
    drop(writer);
    assert_eq!(decode(&out), Err(Error::TooLarge));
}

#[test]
fn huge_gif_screen_is_too_large() {
    let mut bytes = gif((2, 2), (0, 0, 2, 2), &[0, 1, 2, 3]);
    bytes[6..10].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]); // logical screen 65535×65535
    assert_eq!(decode(&bytes), Err(Error::TooLarge));
}

#[test]
fn huge_jpeg_frame_header_is_too_large() {
    let mut bytes = RED_JPEG.to_vec();
    let sof = bytes
        .windows(2)
        .position(|w| w[0] == 0xFF && matches!(w[1], 0xC0 | 0xC2))
        .expect("SOF marker");
    // Marker (2) + length (2) + precision (1), then height and width.
    bytes[sof + 5..sof + 9].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
    assert_eq!(decode(&bytes), Err(Error::TooLarge));
}

#[test]
fn huge_webp_header_is_too_large() {
    // VP8L with 14-bit width-1 and height-1 = 16382 (16383×16383 ≈ 256 Mpx).
    let mut bytes = b"RIFF".to_vec();
    bytes.extend_from_slice(&18u32.to_le_bytes());
    bytes.extend_from_slice(b"WEBPVP8L");
    bytes.extend_from_slice(&5u32.to_le_bytes());
    bytes.extend_from_slice(&[0x2F, 0xFE, 0xBF, 0xFF, 0x0F, 0x00]);
    assert_eq!(decode(&bytes), Err(Error::TooLarge));
}

#[test]
fn limit_is_32_megapixels() {
    assert_eq!(MAX_IMAGE_PIXELS, 32 * 1024 * 1024);
}
