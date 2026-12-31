//! Pixel-exact regression tests for the rasterizer: every scene below is
//! drawn into a window buffer and hashed. The expected hashes were recorded
//! with the phase-3 rasterizer (scratch pixmap + copy-out), so drawing
//! straight into the window buffer must reproduce it bit for bit, including
//! sub-rectangle destinations (chrome, page viewport, overlays) and the
//! pixels around them, which must stay untouched.

use std::sync::Arc;

use lumen_common::display::{
    CornerRadii, DisplayItem, DisplayList, FrameBufferMut, Icon, ImageTiling, RasterParams,
    Rasterizer,
};
use lumen_common::fakes::FixedWidthText;
use lumen_common::geom::{Edges, Point, Rect, Size};
use lumen_common::image::{DecodedImage, ImageDecoder, ImageRef};
use lumen_common::layout::PositionedGlyph;
use lumen_common::style::{BorderStyle, Color, Direction, LengthPercentage, ObjectFit};
use lumen_common::text::{
    FontDescriptor, FontKey, FontMetrics, GlyphFormat, GlyphImage, GlyphKey, ShapedText, TextSystem,
};
use lumen_paint::{ImageCodec, Painter};

const SENTINEL: u32 = 0x12_34_56;

/// Anti-aliased (gradient) alpha glyphs whose shape depends on the
/// sub-pixel bucket, and one colour (RGBA) glyph for `'E'`.
struct GradientText;

impl TextSystem for GradientText {
    fn font_metrics(&self, font: &FontDescriptor) -> FontMetrics {
        FixedWidthText.font_metrics(font)
    }

    fn shape_with_direction(
        &self,
        text: &str,
        font: &FontDescriptor,
        direction: Direction,
    ) -> ShapedText {
        FixedWidthText.shape_with_direction(text, font, direction)
    }

    fn rasterize_glyph(&self, key: &GlyphKey) -> Option<Arc<GlyphImage>> {
        let ch = char::from_u32(u32::from(key.glyph_id))?;
        if ch.is_whitespace() {
            return None;
        }
        let size = key.size_px();
        let width = (0.5 * size).round().max(1.0) as u32 + 1;
        let height = (0.8 * size).round().max(1.0) as u32;
        let seed = u32::from(key.glyph_id) * 31 + u32::from(key.subpixel_x) * 7;
        let (format, bpp) = if ch == 'E' {
            (GlyphFormat::Rgba, 4)
        } else {
            (GlyphFormat::Alpha, 1)
        };
        let mut data = Vec::with_capacity((width * height) as usize * bpp);
        for y in 0..height {
            for x in 0..width {
                let v = ((x * 53 + y * 97 + seed) % 256) as u8;
                if bpp == 1 {
                    data.push(v);
                } else {
                    // Premultiplied: colour channels ≤ alpha.
                    data.extend_from_slice(&[v / 2, v / 3, v / 4, v]);
                }
            }
        }
        Some(Arc::new(GlyphImage {
            left: -1,
            top: height as i32 - 1,
            width,
            height,
            format,
            data,
        }))
    }
}

fn rect(x: f32, y: f32, w: f32, h: f32, color: Color) -> DisplayItem {
    DisplayItem::Rect {
        rect: Rect::new(x, y, w, h),
        color,
        radii: CornerRadii::ZERO,
    }
}

fn rrect(x: f32, y: f32, w: f32, h: f32, color: Color, radii: CornerRadii) -> DisplayItem {
    DisplayItem::Rect {
        rect: Rect::new(x, y, w, h),
        color,
        radii,
    }
}

fn border(r: Rect, width: f32, style: BorderStyle, radii: CornerRadii) -> DisplayItem {
    DisplayItem::Border {
        rect: r,
        widths: Edges::new(width, width * 0.5 + 1.0, width, width * 1.5),
        colors: Edges::new(
            Color::rgb(200, 30, 30),
            Color::rgba(30, 160, 30, 200),
            Color::rgb(30, 30, 220),
            Color::rgb(20, 20, 20),
        ),
        styles: Edges::all(style),
        radii,
    }
}

fn text_run(x: f32, y: f32, size: f32, color: Color, s: &str) -> DisplayItem {
    DisplayItem::Glyphs {
        color,
        font_size: size,
        glyphs: s
            .chars()
            .enumerate()
            .map(|(i, c)| PositionedGlyph {
                font: FontKey(0),
                glyph_id: c as u16,
                cluster: 0,
                x: x + i as f32 * size * 0.53,
                y,
            })
            .collect(),
    }
}

fn decode(bytes: &[u8], ty: &str) -> ImageRef {
    Arc::new(ImageCodec.decode(bytes, Some(ty)).expect("fixture decodes"))
}

fn alpha_image(w: u32, h: u32) -> ImageRef {
    let mut px = Vec::new();
    for y in 0..h {
        for x in 0..w {
            px.extend_from_slice(&[0, 0, 0, ((x * 70 + y * 40) % 256) as u8]);
        }
    }
    Arc::new(DecodedImage::raster(w, h, px))
}

const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><circle cx="8" cy="8" r="7" fill="#c03"/><rect x="3" y="3" width="5" height="5" fill="#0a8" opacity="0.6"/></svg>"##;

/// Every item kind, clips (rectangular, rounded, elliptical, nested, mask
/// images), anti-aliased paths crossing clip edges, images from the
/// checked-in fixtures, and text.
fn kitchen_sink() -> DisplayList {
    let jpeg = decode(include_bytes!("fixtures/red_8x8.jpg"), "image/jpeg");
    let webp = decode(
        include_bytes!("fixtures/alpha_4x2_lossless.webp"),
        "image/webp",
    );
    let lossy = decode(
        include_bytes!("fixtures/green_8x8_lossy.webp"),
        "image/webp",
    );
    let svg = decode(SVG, "image/svg+xml");
    let mask = alpha_image(6, 5);
    let items = vec![
        rect(0.0, 0.0, 400.0, 24.0, Color::rgb(230, 232, 236)),
        rect(5.5, 3.25, 60.3, 14.6, Color::rgba(255, 0, 0, 128)),
        rrect(
            70.2,
            2.7,
            50.0,
            18.0,
            Color::rgb(40, 90, 200),
            CornerRadii::uniform(9.0),
        ),
        text_run(8.3, 18.0, 13.0, Color::rgb(10, 10, 10), "Tab title Ex"),
        border(
            Rect::new(130.0, 2.0, 60.0, 20.0),
            2.0,
            BorderStyle::Solid,
            CornerRadii::uniform(6.0),
        ),
        border(
            Rect::new(4.0, 30.0, 80.0, 40.0),
            3.0,
            BorderStyle::Dashed,
            CornerRadii::ZERO,
        ),
        border(
            Rect::new(90.0, 30.0, 80.0, 40.0),
            4.0,
            BorderStyle::Dotted,
            CornerRadii::ZERO,
        ),
        border(
            Rect::new(176.0, 30.0, 70.0, 40.0),
            6.0,
            BorderStyle::Double,
            CornerRadii::ZERO,
        ),
        border(
            Rect::new(250.0, 30.0, 70.0, 40.0),
            5.0,
            BorderStyle::Groove,
            CornerRadii::ZERO,
        ),
        border(
            Rect::new(324.0, 30.0, 70.0, 40.0),
            5.0,
            BorderStyle::Inset,
            CornerRadii::circular([3.0, 8.0, 0.0, 12.0]),
        ),
        rrect(
            4.0,
            76.0,
            100.0,
            50.0,
            Color::rgb(250, 180, 20),
            CornerRadii([
                Size::new(30.0, 12.0),
                Size::new(10.0, 25.0),
                Size::new(40.0, 20.0),
                Size::new(5.0, 5.0),
            ]),
        ),
        // Rounded clip with an image, glyphs and an icon crossing its curve.
        DisplayItem::PushClip {
            rect: Rect::new(110.0, 76.0, 90.0, 60.0),
            radii: CornerRadii::uniform(18.0),
        },
        DisplayItem::Image {
            rect: Rect::new(105.0, 72.0, 70.0, 40.0),
            image: jpeg.clone(),
            fit: ObjectFit::Fill,
            position: (
                LengthPercentage::Percent(0.5),
                LengthPercentage::Percent(0.5),
            ),
            opacity: 1.0,
        },
        text_run(104.0, 90.0, 17.0, Color::rgb(0, 0, 120), "corner"),
        DisplayItem::Icon {
            rect: Rect::new(185.0, 120.0, 20.0, 20.0),
            icon: Icon::Check,
            color: Color::rgb(0, 100, 0),
        },
        // Nested rectangular clip.
        DisplayItem::PushClip {
            rect: Rect::new(150.0, 70.0, 100.0, 50.5),
            radii: CornerRadii::ZERO,
        },
        rrect(
            140.0,
            100.0,
            80.0,
            40.0,
            Color::rgba(0, 0, 0, 90),
            CornerRadii::uniform(7.0),
        ),
        DisplayItem::PopClip,
        DisplayItem::PopClip,
        // Plain rectangular clip: paths crossing it need the mask.
        DisplayItem::PushClip {
            rect: Rect::new(210.5, 76.0, 60.0, 40.0),
            radii: CornerRadii::ZERO,
        },
        rrect(
            200.0,
            70.0,
            40.0,
            30.0,
            Color::rgb(120, 0, 160),
            CornerRadii::uniform(10.0),
        ),
        DisplayItem::Icon {
            rect: Rect::new(255.0, 100.0, 24.0, 12.0),
            icon: Icon::ChevronDown,
            color: Color::BLACK,
        },
        DisplayItem::PopClip,
        DisplayItem::Icon {
            rect: Rect::new(280.0, 80.0, 14.0, 14.0),
            icon: Icon::Dash,
            color: Color::rgb(60, 60, 60),
        },
        DisplayItem::Image {
            rect: Rect::new(300.0, 76.0, 33.3, 21.7),
            image: webp,
            fit: ObjectFit::Fill,
            position: (
                LengthPercentage::Percent(0.5),
                LengthPercentage::Percent(0.5),
            ),
            opacity: 0.6,
        },
        DisplayItem::Image {
            rect: Rect::new(340.0, 76.0, 8.0, 8.0),
            image: lossy.clone(),
            fit: ObjectFit::Fill,
            position: (
                LengthPercentage::Percent(0.5),
                LengthPercentage::Percent(0.5),
            ),
            opacity: 1.0,
        },
        DisplayItem::Image {
            rect: Rect::new(352.0, 76.0, 24.0, 24.0),
            image: svg,
            fit: ObjectFit::Fill,
            position: (
                LengthPercentage::Percent(0.5),
                LengthPercentage::Percent(0.5),
            ),
            opacity: 1.0,
        },
        DisplayItem::TiledImage {
            image: lossy,
            tiling: ImageTiling {
                area: Rect::new(4.0, 140.0, 150.0, 30.0),
                tile: Rect::new(10.5, 141.0, 12.0, 9.0),
                repeat_x: true,
                repeat_y: true,
            },
            opacity: 1.0,
        },
        DisplayItem::PushMask {
            image: mask,
            tiling: ImageTiling {
                area: Rect::new(160.0, 140.0, 120.0, 40.0),
                tile: Rect::new(160.0, 140.0, 18.0, 15.0),
                repeat_x: true,
                repeat_y: false,
            },
        },
        rect(150.0, 130.0, 140.0, 60.0, Color::rgb(0, 120, 220)),
        text_run(162.0, 152.0, 12.0, Color::WHITE, "masked E"),
        DisplayItem::PopClip,
        DisplayItem::TiledImage {
            image: jpeg,
            tiling: ImageTiling {
                area: Rect::new(290.0, 140.0, 100.0, 40.0),
                tile: Rect::new(292.0, 142.0, 16.0, 16.0),
                repeat_x: true,
                repeat_y: false,
            },
            opacity: 0.75,
        },
        text_run(4.0, 200.0, 21.0, Color::rgba(200, 0, 100, 180), "Big Ead"),
        rect(0.0, 230.0, 400.0, 1.0, Color::rgb(200, 200, 200)),
        text_run(3.75, 260.0, 9.5, Color::BLACK, "small text at a quarter"),
    ];
    DisplayList {
        remote: None,
        gap: None,
        items,
        size: Size::new(400.0, 300.0),
        background: Color::rgba(250, 248, 240, 230),
    }
}

/// A small overlay (validation bubble style).
fn overlay() -> DisplayList {
    DisplayList {
        remote: None,
        gap: None,
        items: vec![
            rrect(
                0.0,
                0.0,
                60.0,
                22.0,
                Color::rgb(255, 255, 225),
                CornerRadii::uniform(4.0),
            ),
            border(
                Rect::new(0.0, 0.0, 60.0, 22.0),
                1.0,
                BorderStyle::Solid,
                CornerRadii::uniform(4.0),
            ),
            text_run(5.0, 15.0, 11.0, Color::BLACK, "Fill out E"),
        ],
        size: Size::new(60.0, 22.0),
        background: Color::WHITE,
    }
}

fn params(x: f32, y: f32, w: f32, h: f32, scroll: Point, scale: f32) -> RasterParams {
    RasterParams {
        dest: Rect::new(x, y, w, h),
        scroll,
        scale,
        fixed_offset: Point::ZERO,
    }
}

fn fnv(pixels: &[u32]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in pixels {
        for b in p.to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    }
    h
}

/// Draw `steps` in order into one `w × h` window and hash it.
fn window_hash(w: u32, h: u32, steps: &[(&DisplayList, RasterParams)]) -> u64 {
    let painter = Painter::new();
    let mut pixels = vec![SENTINEL; (w * h) as usize];
    for (list, p) in steps {
        let mut fb = FrameBufferMut {
            width: w,
            height: h,
            pixels: &mut pixels,
        };
        painter.rasterize(list, &GradientText, &mut fb, p);
    }
    fnv(&pixels)
}

fn scenes() -> Vec<(&'static str, u64)> {
    let sink = kitchen_sink();
    let bubble = overlay();
    let z = Point::ZERO;
    vec![
        (
            "full window, scale 1",
            window_hash(400, 300, &[(&sink, params(0.0, 0.0, 400.0, 300.0, z, 1.0))]),
        ),
        (
            "full window, scale 1.25, fractional scroll",
            window_hash(
                420,
                330,
                &[(
                    &sink,
                    params(0.0, 0.0, 420.0, 330.0, Point::new(1.5, 7.25), 1.25),
                )],
            ),
        ),
        (
            "chrome strip + page viewport",
            window_hash(
                400,
                300,
                &[
                    (&sink, params(0.0, 0.0, 400.0, 24.0, z, 1.0)),
                    (
                        &sink,
                        params(0.0, 24.0, 400.0, 276.0, Point::new(0.0, 30.0), 1.0),
                    ),
                ],
            ),
        ),
        (
            "page + overlays at offsets, scale 1.5",
            window_hash(
                600,
                450,
                &[
                    (
                        &sink,
                        params(0.0, 36.0, 600.0, 414.0, Point::new(0.0, 12.0), 1.5),
                    ),
                    (&bubble, params(150.0, 200.0, 90.0, 33.0, z, 1.5)),
                    (&bubble, params(510.0, 417.0, 90.0, 33.0, z, 1.5)),
                ],
            ),
        ),
        (
            "inset destination, scale 2",
            window_hash(
                300,
                200,
                &[(
                    &sink,
                    params(37.0, 21.0, 180.0, 150.0, Point::new(100.0, 60.0), 2.0),
                )],
            ),
        ),
        (
            "fractional destination clamped at the edges",
            window_hash(
                200,
                160,
                &[
                    (&sink, params(-10.4, 5.6, 150.3, 300.0, z, 1.0)),
                    (
                        &sink,
                        params(120.6, -3.0, 500.0, 40.2, Point::new(200.0, 0.0), 0.75),
                    ),
                ],
            ),
        ),
        (
            "same painter, alternating destination sizes",
            window_hash(
                400,
                300,
                &[
                    (&sink, params(0.0, 0.0, 400.0, 300.0, z, 1.0)),
                    (&bubble, params(10.0, 10.0, 60.0, 22.0, z, 1.0)),
                    (
                        &sink,
                        params(50.0, 100.0, 300.0, 120.0, Point::new(40.0, 40.0), 1.0),
                    ),
                    (&bubble, params(340.0, 278.0, 60.0, 22.0, z, 1.0)),
                ],
            ),
        ),
    ]
}

/// Hashes recorded with the phase-3 scratch-pixmap rasterizer, except the
/// scenes whose destination is smaller than the window ("page + overlays",
/// "inset destination", "fractional destination"): since damage redraws must
/// match full redraws, an anti-aliased path crossing a destination edge is
/// cut where the window (not the destination) cuts it, which moves a few
/// edge pixels there by ±1. (Recorded again when dashed, dotted, double and
/// 3D borders became Chrome's; with solid ones in their place the scenes
/// had stayed the same. And when images came to be scaled in integers: with
/// tiny-skia scaling them the scenes had stayed the same; 1 670 of the 3.4
/// million channels moved, by at most 3, and one pixel of an unsmoothed image
/// took its neighbour, both being equally near. And with the shades of
/// Chromium 150 for 3D borders: with the ones before in their place the
/// scenes had stayed the same. And when images in rounded clips were scaled
/// that way too, and gradients along an axis drawn from one line: 38 of the
/// 3.4 million channels moved, by 1. And when the weights between two pixels
/// got 15 bits instead of 7: 570 channels moved, by 1.)
const EXPECTED: &[u64] = &[
    0x6b1c_13c7_8df9_7a3b,
    0xa3a8_e878_025a_a0c0,
    0x750e_1af0_b741_8dbb,
    0xb056_823c_758a_5965,
    0xb889_068e_e759_0248,
    0x8491_4387_5d74_1cab,
    0xc738_7808_8ed0_38f9,
];

#[test]
fn raster_matches_the_scratch_path_pixel_exactly() {
    let got = scenes();
    assert_eq!(got.len(), EXPECTED.len());
    let wrong: Vec<String> = got
        .iter()
        .zip(EXPECTED)
        .filter(|((_, h), want)| h != *want)
        .map(|((name, h), want)| format!("{name}: {h:#018x} != {want:#018x}"))
        .collect();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Drawing into a sub-rectangle of a window changes no pixel outside the
/// destination (overlays, chrome and page share one buffer), also where
/// anti-aliased paths and clip masks cross its edges.
#[test]
fn sub_rect_leaves_the_rest_of_the_window() {
    let sink = kitchen_sink();
    let bubble = overlay();
    let z = Point::ZERO;
    let (ww, wh) = (400usize, 300usize);
    let cases = [
        (&bubble, params(10.0, 10.0, 60.0, 22.0, z, 1.0)),
        (
            &sink,
            params(50.0, 100.0, 300.0, 120.0, Point::new(40.0, 40.0), 1.0),
        ),
        (&bubble, params(340.0, 278.0, 60.0, 22.0, z, 1.0)),
        (
            &sink,
            params(37.0, 21.0, 180.0, 150.0, Point::new(100.0, 60.0), 2.0),
        ),
    ];
    for (list, p) in cases {
        let painter = Painter::new();
        let (w, h) = (p.dest.width as usize, p.dest.height as usize);
        let (dx, dy) = (p.dest.x as usize, p.dest.y as usize);
        let mut window = vec![SENTINEL; ww * wh];
        let mut fb = FrameBufferMut {
            width: ww as u32,
            height: wh as u32,
            pixels: &mut window,
        };
        painter.rasterize(list, &GradientText, &mut fb, &p);
        for y in 0..wh {
            for x in 0..ww {
                let inside = (dx..dx + w).contains(&x) && (dy..dy + h).contains(&y);
                let got = window[y * ww + x];
                if inside {
                    assert_ne!(got, SENTINEL, "{:?}: ({x}, {y}) not drawn", p.dest);
                } else {
                    assert_eq!(got, SENTINEL, "{:?}: ({x}, {y}) outside", p.dest);
                }
            }
        }
    }
}
