//! Image codec tests: PNG/GIF generated in-test with their encoders, JPEG and
//! WebP from tiny checked-in fixtures in `tests/fixtures/`.

use std::borrow::Cow;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::Error;
use lumen_common::image::{DecodedImage, ImageDecoder};
use lumen_paint::{ImageCodec, MAX_IMAGE_PIXELS};

const RED_JPEG: &[u8] = include_bytes!("fixtures/red_8x8.jpg");
/// 4×2 lossless: left half opaque red, right half blue at alpha 128.
const ALPHA_WEBP: &[u8] = include_bytes!("fixtures/alpha_4x2_lossless.webp");
/// 8×8 lossy, opaque green.
const GREEN_WEBP: &[u8] = include_bytes!("fixtures/green_8x8_lossy.webp");

/// Also checks that the header, if it is enough, says the same size.
fn decode(bytes: &[u8]) -> lumen_common::Result<DecodedImage> {
    let image = ImageCodec::new().decode(bytes, None);
    if let (Ok(image), Some(size)) = (&image, ImageCodec::new().still_size(bytes)) {
        assert_eq!((image.width, image.height), size);
        assert!(image.animation.is_none() && image.vector.is_none());
    }
    image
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

/// An endlessly looping two-frame GIF.
fn gif(screen: (u16, u16), frame: (u16, u16, u16, u16), indices: &[u8]) -> Vec<u8> {
    let palette = [255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0];
    let mut out = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut out, screen.0, screen.1, &palette).unwrap();
        encoder.set_repeat(gif::Repeat::Infinite).unwrap();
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
        // A second frame that the looping animation does not show.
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

/// A tracking pixel without any color table is a transparent image, not a
/// broken one.
#[test]
fn gif_without_colors_is_transparent() {
    let pixel =
        b"GIF89a\x01\0\x01\0\0\0\0!\xf9\x04\x01\0\0\0\0,\0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0;";
    let image = decode(pixel).unwrap();
    assert_eq!((image.width, image.height), (1, 1));
    assert_eq!(image.pixels, [0; 4]);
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

/// A GIF played once (no looping extension) plays through and stops on its
/// last frame: frames composite over the kept ones, transparent pixels show
/// through, and background disposal clears a frame's area.
#[test]
fn gif_played_once_ends_on_its_last_frame() {
    let palette = [255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0];
    let mut out = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut out, 3, 1, &palette).unwrap();
        let frame = |left: u16, width: u16, indices: Vec<u8>, dispose| gif::Frame {
            left,
            width,
            height: 1,
            transparent: Some(3),
            dispose,
            buffer: Cow::Owned(indices),
            ..gif::Frame::default()
        };
        // Red everywhere, kept.
        encoder
            .write_frame(&frame(0, 3, vec![0, 0, 0], gif::DisposalMethod::Keep))
            .unwrap();
        // Green over the middle, transparent on the right; then cleared.
        encoder
            .write_frame(&frame(1, 2, vec![1, 3], gif::DisposalMethod::Background))
            .unwrap();
        // Blue on the right only.
        encoder
            .write_frame(&frame(2, 1, vec![2], gif::DisposalMethod::Keep))
            .unwrap();
    }
    let img = decode(&out).unwrap();
    let animation = img.animation.as_ref().expect("a 3-frame GIF animates");
    assert_eq!(animation.frame_count(), 3);
    // Delays of 0 are clamped to 100 ms, so one play lasts 300 ms.
    let t0 = Instant::now();
    let first = img.frame_at(t0).expect("animated");
    assert_eq!(first[..4], [255, 0, 0, 255], "starts on the first frame");
    assert_eq!(&img.pixels[..], &first[..]);
    let middle = img.frame_at(t0 + Duration::from_millis(100)).unwrap();
    assert_eq!(
        &middle[..],
        [255, 0, 0, 255, 0, 255, 0, 255, 255, 0, 0, 255],
        "green over the kept red"
    );
    let last = img.frame_at(t0 + Duration::from_millis(200)).unwrap();
    assert_eq!(
        &last[..],
        [255, 0, 0, 255, 0, 0, 0, 0, 0, 0, 255, 255],
        "background disposal cleared the middle before the blue frame"
    );
    // A finite animation stops: the last frame stays and no repaint is due.
    assert_eq!(
        &img.frame_at(t0 + Duration::from_secs(10)).unwrap()[..],
        &last[..]
    );
    assert_eq!(animation.next_change(t0 + Duration::from_millis(300)), None);
    assert_eq!(animation.frame_index_at(t0 + Duration::from_secs(10)), 2);
}

/// A looping GIF advances on its delays, restarts at the end of a play, and
/// wraps its clock (the shell schedules repaints from `next_change`).
#[test]
fn gif_loop_advances_frames_and_wraps() {
    let img = decode(&gif((2, 2), (0, 0, 2, 2), &[0, 1, 2, 3])).unwrap();
    let animation = img.animation.as_ref().expect("an endlessly looping GIF");
    assert_eq!(animation.frame_count(), 2);
    let t0 = Instant::now();
    let first = img.frame_at(t0).expect("animated");
    assert_eq!(&img.pixels[..], &first[..]);
    // Frame delays of 0 (= 0 ms in the file) are clamped to 100 ms.
    assert_eq!(animation.frame_index_at(t0 + Duration::from_millis(99)), 0);
    assert_eq!(animation.frame_index_at(t0 + Duration::from_millis(100)), 1);
    assert_eq!(
        animation.next_change(t0),
        Some(t0 + Duration::from_millis(100))
    );
    let second = img.frame_at(t0 + Duration::from_millis(100)).unwrap();
    assert_eq!(second[..4], [0, 0, 255, 255], "second frame is solid blue");
    assert_eq!(
        animation.next_change(t0 + Duration::from_millis(100)),
        Some(t0 + Duration::from_millis(200))
    );
    // The next play starts from the first frame, not a leftover canvas.
    let wrapped = img.frame_at(t0 + Duration::from_millis(200)).unwrap();
    assert_eq!(&wrapped[..], &first[..]);
    assert_eq!(
        animation.next_change(t0 + Duration::from_millis(200)),
        Some(t0 + Duration::from_millis(300))
    );
}

/// `DisposalMethod::Previous` restores the canvas the frame was painted over.
#[test]
fn gif_previous_disposal_restores_the_canvas() {
    let palette = [255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0];
    let mut out = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut out, 3, 1, &palette).unwrap();
        let frame = |left: u16, indices: Vec<u8>, dispose| gif::Frame {
            left,
            width: 1,
            height: 1,
            transparent: Some(3),
            dispose,
            buffer: Cow::Owned(indices),
            ..gif::Frame::default()
        };
        encoder
            .write_frame(&gif::Frame {
                width: 3,
                height: 1,
                buffer: Cow::Borrowed(&[0, 0, 0]),
                ..gif::Frame::default()
            })
            .unwrap();
        encoder
            .write_frame(&frame(0, vec![1], gif::DisposalMethod::Previous))
            .unwrap();
        encoder
            .write_frame(&gif::Frame {
                left: 1,
                width: 1,
                height: 1,
                transparent: Some(3),
                buffer: Cow::Borrowed(&[2]),
                ..gif::Frame::default()
            })
            .unwrap();
    }
    let img = decode(&out).unwrap();
    let t0 = Instant::now();
    let _ = img.frame_at(t0).unwrap();
    let over = img.frame_at(t0 + Duration::from_millis(100)).unwrap();
    assert_eq!(over[..4], [0, 255, 0, 255], "green covers red");
    let restored = img.frame_at(t0 + Duration::from_millis(200)).unwrap();
    assert_eq!(
        &restored[..],
        [255, 0, 0, 255, 0, 0, 255, 255, 255, 0, 0, 255],
        "the green pixel was restored before the blue frame was painted"
    );
}

/// An animation that would exceed the per-image budget falls back to the
/// settled still: a finite GIF shows its final frame, as before playback.
#[test]
fn gif_animation_above_budget_falls_back_to_the_settled_frame() {
    let palette = [255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0];
    let mut out = Vec::new();
    {
        let mut encoder = gif::Encoder::new(&mut out, 1000, 1000, &palette).unwrap();
        for index in 0..3u8 {
            let frame = gif::Frame {
                width: 1000,
                height: 1000,
                buffer: Cow::Owned(vec![index; 1000 * 1000]),
                ..gif::Frame::default()
            };
            encoder.write_frame(&frame).unwrap();
        }
    }
    let img = decode(&out).unwrap();
    assert!(
        img.animation.is_none(),
        "3 full 1000x1000 frames exceed the 16 MiB animation budget"
    );
    assert_eq!((img.width, img.height), (1000, 1000));
    // Played once: the settled frame is the last one (blue), not the first.
    assert_eq!(px(&img, 0, 0), [0, 0, 255, 255]);
    assert_eq!(px(&img, 999, 999), [0, 0, 255, 255]);
}

/// A RIFF chunk (fourcc, little-endian size, padded payload).
fn webp_chunk(fourcc: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + data.len() + 1);
    out.extend_from_slice(fourcc);
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
    out
}

/// An animated WebP: solid-colour RGBA frames with `(color, delay ms)` each,
/// assembled from the lossless encoder's VP8L payloads.
fn animated_webp(width: u16, height: u16, frames: &[([u8; 4], u16)]) -> Vec<u8> {
    let mut chunks = Vec::new();
    for (color, delay) in frames {
        let pixels: Vec<u8> = color
            .iter()
            .copied()
            .cycle()
            .take(width as usize * height as usize * 4)
            .collect();
        let mut still = Vec::new();
        image_webp::WebPEncoder::new(&mut still)
            .encode(
                &pixels,
                u32::from(width),
                u32::from(height),
                image_webp::ColorType::Rgba8,
            )
            .unwrap();
        let payload_len = u32::from_le_bytes(still[16..20].try_into().unwrap()) as usize;
        let payload = &still[20..20 + payload_len];
        let mut frame = Vec::new();
        frame.extend_from_slice(&0u32.to_le_bytes()[..3]); // frame x / 2
        frame.extend_from_slice(&0u32.to_le_bytes()[..3]); // frame y / 2
        frame.extend_from_slice(&(u32::from(width) - 1).to_le_bytes()[..3]);
        frame.extend_from_slice(&(u32::from(height) - 1).to_le_bytes()[..3]);
        frame.extend_from_slice(&(u32::from(*delay)).to_le_bytes()[..3]);
        frame.push(0); // alpha-blend, no disposal
        frame.extend_from_slice(&webp_chunk(b"VP8L", payload));
        chunks.extend_from_slice(&webp_chunk(b"ANMF", &frame));
    }
    let mut vp8x = vec![0b0001_0010, 0, 0, 0]; // alpha + animation
    vp8x.extend_from_slice(&(u32::from(width) - 1).to_le_bytes()[..3]);
    vp8x.extend_from_slice(&(u32::from(height) - 1).to_le_bytes()[..3]);
    let mut anim = vec![0u8; 4]; // background colour
    anim.extend_from_slice(&0u16.to_le_bytes()); // loop forever
    let mut body = Vec::new();
    body.extend_from_slice(b"WEBP");
    body.extend_from_slice(&webp_chunk(b"VP8X", &vp8x));
    body.extend_from_slice(&webp_chunk(b"ANIM", &anim));
    body.extend_from_slice(&chunks);
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

/// Animated WebP frames play on their (composited) delays and loop.
#[test]
fn webp_animation_plays_frames() {
    let bytes = animated_webp(2, 2, &[([255, 0, 0, 255], 100), ([0, 0, 255, 255], 50)]);
    let img = decode(&bytes).unwrap();
    let animation = img.animation.as_ref().expect("an animated WebP");
    assert_eq!(animation.frame_count(), 2);
    let t0 = Instant::now();
    let first = img.frame_at(t0).expect("animated");
    assert_px_close(first[..4].try_into().unwrap(), [255, 0, 0, 255], 1);
    let second = img.frame_at(t0 + Duration::from_millis(100)).unwrap();
    assert_px_close(second[..4].try_into().unwrap(), [0, 0, 255, 255], 1);
    assert_eq!(
        animation.next_change(t0 + Duration::from_millis(100)),
        Some(t0 + Duration::from_millis(150))
    );
    let wrapped = img.frame_at(t0 + Duration::from_millis(150)).unwrap();
    assert_px_close(wrapped[..4].try_into().unwrap(), [255, 0, 0, 255], 1);
}

/// An animated WebP above the animation budget falls back to the still
/// first frame (the decoder is reset and read as a single image).
#[test]
fn a_resting_animation_keeps_its_file_and_its_clock() {
    let file = animated_webp(64, 64, &[([200, 0, 0, 255], 50), ([0, 200, 0, 255], 5000)]);
    let codec: Arc<dyn ImageDecoder> = Arc::new(ImageCodec::new());
    assert_eq!(codec.still_size(&file), None);
    let image = DecodedImage::open(file.clone(), None, &codec).unwrap();
    let animation = image.animation.as_ref().unwrap();
    let start = Instant::now();
    let second = start + Duration::from_millis(100);
    animation.frame_pixels_at(start);
    let shown = animation.frame_pixels_at(second);
    let rest = Duration::from_secs(1);
    assert_eq!(animation.rest(second, rest), Some(second + rest));
    assert!(!animation.resting(), "used just now");
    assert_eq!(animation.rest(second + rest, rest), None);
    assert!(animation.resting());
    assert_eq!(image.byte_size(), file.len());
    assert_eq!(animation.frame_index_at(second), 1, "the clock went on");
    assert_eq!(animation.frame_pixels_at(second), shown);
}

#[test]
fn stills_open_undecoded_unless_they_are_small() {
    let codec: Arc<dyn ImageDecoder> = Arc::new(ImageCodec::new());
    let file = png(
        300,
        200,
        png::ColorType::Rgb,
        png::BitDepth::Eight,
        &[9; 300 * 200 * 3],
    );
    let image = DecodedImage::open(file.clone(), None, &codec).unwrap();
    assert_eq!((image.width, image.height), (300, 200));
    assert_eq!(image.byte_size(), file.len());
    assert_eq!(image.bitmap().unwrap()[..4], [9, 9, 9, 255]);
    let icon = DecodedImage::open(RED_JPEG.to_vec(), None, &codec).unwrap();
    assert_eq!(icon.byte_size(), 8 * 8 * 4);
}

#[test]
fn webp_animation_above_budget_falls_back_to_the_still_frame() {
    let bytes = animated_webp(
        1000,
        1000,
        &[
            ([255, 0, 0, 255], 100),
            ([0, 0, 255, 255], 100),
            ([0, 255, 0, 255], 100),
        ],
    );
    let img = decode(&bytes).unwrap();
    assert!(
        img.animation.is_none(),
        "3 full 1000x1000 frames exceed 16 MiB"
    );
    assert_eq!((img.width, img.height), (1000, 1000));
    assert_px_close(px(&img, 0, 0), [255, 0, 0, 255], 1);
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
    // (A readable header is enough: the rest shows as far as it goes.)
    let cut = decode(&good_png[..good_png.len() / 2]).expect("a truncated PNG");
    assert!(cut.partial && (cut.width, cut.height) == (4, 4));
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

/// `img` (a vector image) rendered at `w × h`, as the rasterizer does.
fn render(img: &DecodedImage, w: u32, h: u32) -> DecodedImage {
    let vector = img.vector.as_ref().expect("SVG decodes to a vector image");
    DecodedImage::raster(w, h, vector.render(w, h).expect("renders"))
}

#[test]
fn svg_keeps_intrinsic_size_and_renders_at_any_size() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10">
        <rect width="10" height="10" fill="#f00"/>
        <rect x="10" width="10" height="10" fill="#00f" fill-opacity="0.5"/>
    </svg>"##;
    let img = decode(svg).unwrap();
    assert_eq!((img.width, img.height), (20, 10));
    assert!(img.pixels.is_empty(), "no bitmap until painted");
    assert_eq!(img.byte_size(), svg.len());
    let at_size = render(&img, 20, 10);
    assert_eq!(px(&at_size, 5, 5), [255, 0, 0, 255]);
    // Premultiplied like every other decoded image.
    assert_px_close(px(&at_size, 15, 5), [0, 0, 128, 128], 1);
    // Twice the size (e.g. a 2× display): still crisp halves.
    let double = render(&img, 40, 20);
    assert_eq!(px(&double, 19, 10), [255, 0, 0, 255]);
    assert_px_close(px(&double, 20, 10), [0, 0, 128, 128], 1);
}

/// An `<image>` with a `data:` raster (neal.fun's card art is a WebP
/// inside an SVG) is drawn, not left blank.
#[test]
fn svg_embedded_raster_image_renders() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 20 20">
        <image width="20" height="20" preserveAspectRatio="none" xlink:href="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAEElEQVR4nGP8zwACTGCSAQANHQEDgslx/wAAAABJRU5ErkJggg=="/>
    </svg>"##;
    let img = render(&decode(svg).unwrap(), 20, 20);
    let [r, g, b, a] = px(&img, 10, 10);
    assert!(
        a == 255 && r > 200 && g < 50 && b < 50,
        "{:?}",
        [r, g, b, a]
    );
}

/// A Codex icon as Wikipedia ships it (XML prolog, viewBox, one path) is
/// sniffed without a content type; its alpha is the mask shape.
#[test]
fn svg_icon_with_prolog_and_viewbox_is_sniffed() {
    let svg = "\u{feff}<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
        <svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 20 20\" fill=\"#000\">\
        <path d=\"M0 0h10v20H0z\"/></svg>";
    let img = decode(svg.as_bytes()).unwrap();
    assert_eq!((img.width, img.height), (20, 20));
    let img = render(&img, 20, 20);
    assert_eq!(px(&img, 2, 10)[3], 255, "inside the path");
    assert_eq!(px(&img, 17, 10)[3], 0, "outside the path");
    // Without `width`/`height`/`viewBox`: the 100×100 default.
    let img = ImageCodec::new()
        .decode(
            b"<svg xmlns='http://www.w3.org/2000/svg'/>",
            Some("image/svg+xml; charset=utf-8"),
        )
        .unwrap();
    assert_eq!((img.width, img.height), (100, 100));
}

/// A huge intrinsic size costs nothing at decode time (Wikipedia's 595×945
/// lock icon is drawn at 10×16); renders beyond the budget are refused.
#[test]
fn huge_svg_costs_nothing_until_drawn() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="100000" height="50000">
        <rect width="100%" height="100%" fill="#0f0"/></svg>"##;
    let img = decode(svg).unwrap();
    assert_eq!((img.width, img.height), (100_000, 50_000));
    assert!(img.byte_size() < 1024);
    let small = render(&img, 10, 5);
    assert_eq!(px(&small, 9, 4), [0, 255, 0, 255]);
    let vector = img.vector.as_ref().unwrap();
    assert!(
        vector.render(4096, 2048).is_none(),
        "8 Mpx > MAX_SVG_PIXELS"
    );
}

#[test]
fn broken_or_non_svg_markup_is_a_decode_error() {
    assert_decode_error(
        b"<svg xmlns='http://www.w3.org/2000/svg'><rect",
        "truncated SVG",
    );
    assert!(matches!(
        ImageCodec::new().decode(b"<svg", Some("image/svg+xml")),
        Err(Error::Decode(_))
    ));
    assert!(matches!(
        decode(b"<!DOCTYPE html><html><body>not an image</body></html>"),
        Err(Error::Decode(_))
    ));
}

/// An SVG with only a `viewBox` has a ratio, not a natural size; `width`
/// (or `height`) in absolute units gives one, a percentage does not.
#[test]
fn svg_natural_size_needs_absolute_width_or_height() {
    let svg = |attrs: &str| {
        decode(
            format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 150" {attrs}><rect width="10" height="10"/></svg>"#)
                .as_bytes(),
        )
        .unwrap()
    };
    let bare = svg("");
    assert!(!bare.natural_size);
    assert_eq!((bare.width, bare.height), (300, 150), "the ratio");
    assert!(svg(r#"width="40""#).natural_size);
    assert!(!svg(r#"width="100%" height="100%""#).natural_size);
}

/// Hit testing inside an SVG follows the painted geometry: the topmost
/// shape under the point (fill by winding rule, stroke by its width), in
/// the viewport mapping `render` uses, with the ids of its groups.
#[test]
fn svg_hit_test_finds_the_topmost_painted_shape() {
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 10">
        <rect id="back" width="20" height="10" fill="#eee"/>
        <g id="grp"><circle id="dot" cx="5" cy="5" r="3" fill="#f00"/></g>
        <path id="line" d="M12 1 L18 9" fill="none" stroke="#000" stroke-width="2"/>
        <path id="ring" d="M0 0h4v4H0z M1 1h2v2H1z" fill-rule="evenodd" fill="#0f0"/>
        <rect id="ghost" x="15" width="5" height="5" fill="none"/>
    </svg>"##;
    let img = decode(svg).unwrap();
    let v = img.vector.as_ref().unwrap();
    // Drawn at 40×20: twice the viewBox.
    // (Which of fill and stroke is painted is for the page to say.)
    let hit = |x: f32, y: f32| -> Vec<String> {
        let shapes = v.hit_test(40.0, 20.0, x, y).into_iter();
        let mut painted = shapes.filter(|s| match &*s.ids[0] {
            "ghost" => false,
            "line" => s.stroke,
            _ => s.fill,
        });
        painted.next().map(|s| s.ids).unwrap_or_default()
    };
    assert_eq!(hit(10.0, 10.0)[..2], ["dot", "grp"]);
    // Next to the circle: the background rect.
    assert_eq!(hit(16.0, 2.0)[0], "back");
    // On the stroked line (no fill), and just off it.
    assert_eq!(hit(30.0, 10.0)[0], "line");
    assert_eq!(hit(34.0, 4.0)[0], "back");
    // The even-odd hole shows the background.
    assert_eq!(hit(1.0, 1.0)[0], "ring");
    assert_eq!(hit(4.0, 4.0)[0], "back");
    // Unpainted shapes are not hit; outside the drawing nothing is.
    assert_eq!(hit(36.0, 2.0)[0], "back");
    assert!(hit(50.0, 50.0).is_empty());
}

/// Sizes that do not fit the numbers of the SVG libraries, and patterns whose
/// tiles would be gigabytes.
#[test]
fn impossible_svg_sizes_are_survived() {
    let gif = "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";
    let svg = |inside: &str| {
        let text = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='40' height='30' viewBox='0 0 40 30'>{inside}</svg>"
        );
        ImageCodec::new().decode(text.as_bytes(), None)
    };
    for size in ["width='1e38' height='4'", "width='4' height='.0000001'"] {
        if let Ok(image) = svg(&format!("<image {size} href='{gif}'/>")) {
            image.vector.unwrap().render(40, 30);
        }
    }
    let image = svg(
        "<pattern id='p' width='4' height='4' patternUnits='userSpaceOnUse'><rect width='4' height='4' fill='red'/></pattern>\
         <rect width='40' height='30' fill='url(#p)'/>",
    )
    .unwrap();
    // A tile would be 40,000 px wide.
    let part = image
        .vector
        .unwrap()
        .render_part(400_000, 300_000, [100_000, 100_000, 8, 8])
        .unwrap();
    assert_eq!(part[4 * 27..][..4], [255, 0, 0, 255]);
}
