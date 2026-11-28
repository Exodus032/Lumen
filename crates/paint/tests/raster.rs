//! Rasterizer pixel tests on hand-built display lists.

use std::sync::Arc;
use std::time::Instant;

use lumen_common::display::{
    CornerRadii, DisplayItem, DisplayList, FrameBufferMut, RasterParams, Rasterizer,
};
use lumen_common::fakes::FixedWidthText;
use lumen_common::geom::{Edges, Point, Rect, Size};
use lumen_common::image::DecodedImage;
use lumen_common::layout::PositionedGlyph;
use lumen_common::style::{BorderStyle, Color};
use lumen_common::text::FontKey;
use lumen_paint::Painter;

const WHITE: u32 = 0xFF_FF_FF;
const RED: u32 = 0xFF_00_00;
const SENTINEL: u32 = 0x12_34_56;

fn list(items: Vec<DisplayItem>) -> DisplayList {
    DisplayList {
        items,
        size: Size::new(100.0, 100.0),
        background: Color::WHITE,
    }
}

fn rect(x: f32, y: f32, w: f32, h: f32, color: Color) -> DisplayItem {
    DisplayItem::Rect {
        rect: Rect::new(x, y, w, h),
        color,
        radii: CornerRadii::ZERO,
    }
}

fn params(w: f32, h: f32) -> RasterParams {
    RasterParams {
        dest: Rect::new(0.0, 0.0, w, h),
        scroll: Point::ZERO,
        scale: 1.0,
    }
}

struct Buf {
    width: u32,
    height: u32,
    pixels: Vec<u32>,
}

impl Buf {
    fn new(width: u32, height: u32) -> Buf {
        Buf {
            width,
            height,
            pixels: vec![SENTINEL; (width * height) as usize],
        }
    }

    fn draw(&mut self, painter: &Painter, list: &DisplayList, params: &RasterParams) {
        let mut fb = FrameBufferMut {
            width: self.width,
            height: self.height,
            pixels: &mut self.pixels,
        };
        painter.rasterize(list, &FixedWidthText, &mut fb, params);
    }

    fn at(&self, x: u32, y: u32) -> u32 {
        self.pixels[(y * self.width + x) as usize]
    }
}

fn render(items: Vec<DisplayItem>, w: u32, h: u32) -> Buf {
    let mut buf = Buf::new(w, h);
    buf.draw(&Painter::new(), &list(items), &params(w as f32, h as f32));
    buf
}

fn channels(px: u32) -> [i32; 3] {
    [
        (px >> 16) as i32 & 0xFF,
        (px >> 8) as i32 & 0xFF,
        px as i32 & 0xFF,
    ]
}

fn assert_close(px: u32, expected: [i32; 3], tolerance: i32) {
    let got = channels(px);
    assert!(
        got.iter()
            .zip(expected)
            .all(|(g, e)| (g - e).abs() <= tolerance),
        "pixel {got:?} not within {tolerance} of {expected:?}"
    );
}

#[test]
fn background_fills_dest() {
    let mut l = list(vec![]);
    l.background = Color::rgb(1, 2, 3);
    let mut buf = Buf::new(4, 4);
    buf.draw(&Painter::new(), &l, &params(4.0, 4.0));
    assert!(buf.pixels.iter().all(|&p| p == 0x01_02_03));
}

#[test]
fn translucent_canvas_background_composites_over_white() {
    let mut l = list(vec![]);
    l.background = Color::TRANSPARENT;
    let mut buf = Buf::new(2, 2);
    buf.draw(&Painter::new(), &l, &params(2.0, 2.0));
    assert!(buf.pixels.iter().all(|&p| p == WHITE));
}

#[test]
fn solid_rect_color() {
    let buf = render(
        vec![rect(2.0, 2.0, 4.0, 4.0, Color::rgb(255, 0, 0))],
        10,
        10,
    );
    assert_eq!(buf.at(2, 2), RED);
    assert_eq!(buf.at(5, 5), RED);
    assert_eq!(buf.at(6, 6), WHITE, "right/bottom edges are exclusive");
    assert_eq!(buf.at(1, 2), WHITE);
}

#[test]
fn alpha_blends_over_background() {
    let buf = render(
        vec![rect(0.0, 0.0, 4.0, 4.0, Color::rgba(0, 0, 255, 128))],
        4,
        4,
    );
    assert_close(buf.at(1, 1), [127, 127, 255], 2);
    let buf = render(
        vec![
            rect(0.0, 0.0, 4.0, 4.0, Color::rgb(0, 0, 0)),
            rect(0.0, 0.0, 4.0, 4.0, Color::rgba(255, 255, 255, 64)),
        ],
        4,
        4,
    );
    assert_close(buf.at(2, 2), [64, 64, 64], 2);
}

#[test]
fn clip_limits_drawing_and_pops() {
    let items = vec![
        DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 5.0, 10.0),
            radii: CornerRadii::ZERO,
        },
        DisplayItem::PushClip {
            rect: Rect::new(2.0, 0.0, 10.0, 3.0),
            radii: CornerRadii::ZERO,
        },
        rect(0.0, 0.0, 10.0, 10.0, Color::rgb(255, 0, 0)),
        DisplayItem::PopClip,
        rect(0.0, 5.0, 10.0, 1.0, Color::rgb(0, 255, 0)),
        DisplayItem::PopClip,
        rect(0.0, 8.0, 10.0, 1.0, Color::rgb(0, 0, 255)),
    ];
    let buf = render(items, 10, 10);
    // Nested clips intersect: x in [2,5), y in [0,3).
    assert_eq!(buf.at(2, 0), RED);
    assert_eq!(buf.at(4, 2), RED);
    assert_eq!(buf.at(1, 1), WHITE);
    assert_eq!(buf.at(5, 1), WHITE);
    assert_eq!(buf.at(3, 3), WHITE);
    // Outer clip only.
    assert_eq!(buf.at(4, 5), 0x00_FF_00);
    assert_eq!(buf.at(5, 5), WHITE);
    // No clip.
    assert_eq!(buf.at(9, 8), 0x00_00_FF);
}

#[test]
fn scroll_offsets_content() {
    let mut buf = Buf::new(10, 10);
    let p = RasterParams {
        dest: Rect::new(0.0, 0.0, 10.0, 10.0),
        scroll: Point::new(10.0, 20.0),
        scale: 1.0,
    };
    buf.draw(
        &Painter::new(),
        &list(vec![rect(10.0, 20.0, 2.0, 2.0, Color::rgb(255, 0, 0))]),
        &p,
    );
    assert_eq!(buf.at(0, 0), RED);
    assert_eq!(buf.at(1, 1), RED);
    assert_eq!(buf.at(2, 2), WHITE);
}

#[test]
fn scale_doubles_extents() {
    let mut buf = Buf::new(10, 10);
    let p = RasterParams {
        dest: Rect::new(0.0, 0.0, 10.0, 10.0),
        scroll: Point::new(0.5, 0.0),
        scale: 2.0,
    };
    buf.draw(
        &Painter::new(),
        &list(vec![rect(1.5, 1.0, 2.0, 2.0, Color::rgb(255, 0, 0))]),
        &p,
    );
    // x: (1.5 - 0.5) * 2 = 2 .. 6; y: 2 .. 6.
    assert_eq!(buf.at(2, 2), RED);
    assert_eq!(buf.at(5, 5), RED);
    assert_eq!(buf.at(6, 5), WHITE);
    assert_eq!(buf.at(1, 2), WHITE);
    assert_eq!(buf.at(5, 6), WHITE);
}

#[test]
fn dest_subrect_leaves_other_pixels_untouched() {
    let mut buf = Buf::new(10, 10);
    let p = RasterParams {
        dest: Rect::new(2.0, 3.0, 4.0, 5.0),
        scroll: Point::ZERO,
        scale: 1.0,
    };
    // Content far larger than dest, and an item at the content origin.
    let items = vec![
        rect(-50.0, -50.0, 500.0, 500.0, Color::rgb(0, 0, 255)),
        rect(0.0, 0.0, 1.0, 1.0, Color::rgb(255, 0, 0)),
    ];
    buf.draw(&Painter::new(), &list(items), &p);
    for y in 0..10 {
        for x in 0..10 {
            let inside = (2..6).contains(&x) && (3..8).contains(&y);
            let expected = match (inside, x, y) {
                (false, _, _) => SENTINEL,
                (true, 2, 3) => RED,
                (true, _, _) => 0x00_00_FF,
            };
            assert_eq!(buf.at(x, y), expected, "pixel ({x}, {y})");
        }
    }
}

#[test]
fn dest_outside_target_is_clamped() {
    let mut buf = Buf::new(4, 4);
    let p = RasterParams {
        dest: Rect::new(2.0, 2.0, 100.0, 100.0),
        scroll: Point::ZERO,
        scale: 1.0,
    };
    buf.draw(&Painter::new(), &list(vec![]), &p);
    assert_eq!(buf.at(1, 1), SENTINEL);
    assert_eq!(buf.at(3, 3), WHITE);
    let p = RasterParams {
        dest: Rect::new(-5.0, -5.0, 3.0, 3.0),
        scroll: Point::ZERO,
        scale: 1.0,
    };
    let mut buf = Buf::new(4, 4);
    buf.draw(&Painter::new(), &list(vec![]), &p);
    assert!(buf.pixels.iter().all(|&px| px == SENTINEL));
}

#[test]
fn glyph_run_paints_boxes_in_text_color() {
    // FixedWidthText at 10 px: each non-space glyph is a 5×8 box on the baseline.
    let glyph = |ch: char, x: f32| PositionedGlyph {
        font: FontKey(0),
        glyph_id: ch as u16,
        x,
        y: 10.0,
    };
    let items = vec![DisplayItem::Glyphs {
        color: Color::rgb(0, 128, 0),
        font_size: 10.0,
        glyphs: vec![glyph('A', 2.0), glyph(' ', 7.0), glyph('B', 12.0)],
    }];
    let buf = render(items, 20, 12);
    let green = 0x00_80_00;
    for (x, y) in [(2, 2), (6, 9), (12, 2), (16, 9)] {
        assert_eq!(buf.at(x, y), green, "inside glyph at ({x}, {y})");
    }
    for (x, y) in [(1, 5), (7, 5), (9, 5), (11, 5), (17, 5), (4, 1), (4, 10)] {
        assert_eq!(buf.at(x, y), WHITE, "outside glyph at ({x}, {y})");
    }
}

#[test]
fn glyphs_scale_and_clip() {
    let items = vec![
        DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 4.0, 20.0),
            radii: CornerRadii::ZERO,
        },
        DisplayItem::Glyphs {
            color: Color::BLACK,
            font_size: 10.0,
            glyphs: vec![PositionedGlyph {
                font: FontKey(0),
                glyph_id: 'X' as u16,
                x: 0.0,
                y: 10.0,
            }],
        },
        DisplayItem::PopClip,
    ];
    let mut buf = Buf::new(20, 20);
    let p = RasterParams {
        dest: Rect::new(0.0, 0.0, 20.0, 20.0),
        scroll: Point::ZERO,
        scale: 2.0,
    };
    buf.draw(&Painter::new(), &list(items), &p);
    // At scale 2 the glyph is 10×16 with its baseline at y = 20; clipped to x < 8.
    assert_eq!(buf.at(0, 4), 0);
    assert_eq!(buf.at(7, 19), 0);
    assert_eq!(buf.at(8, 10), WHITE);
    assert_eq!(buf.at(3, 3), WHITE);
}

fn image_2x2() -> Arc<DecodedImage> {
    #[rustfmt::skip]
    let pixels = vec![
        255, 0, 0, 255,   0, 255, 0, 255,
        0, 0, 255, 255,   255, 255, 255, 255,
    ];
    Arc::new(DecodedImage {
        width: 2,
        height: 2,
        pixels,
    })
}

#[test]
fn image_is_scaled_to_rect() {
    let items = vec![DisplayItem::Image {
        rect: Rect::new(1.0, 1.0, 8.0, 8.0),
        image: image_2x2(),
        opacity: 1.0,
    }];
    let buf = render(items, 10, 10);
    assert_eq!(buf.at(0, 0), WHITE);
    assert_eq!(buf.at(9, 9), WHITE);
    assert_close(buf.at(2, 2), [255, 0, 0], 1);
    assert_close(buf.at(7, 2), [0, 255, 0], 1);
    assert_close(buf.at(2, 7), [0, 0, 255], 1);
    assert_close(buf.at(7, 7), [255, 255, 255], 1);
    // Bilinear: the middle is a blend of all four texels.
    let mid = channels(buf.at(5, 5));
    assert!(
        mid.iter().all(|&c| (60..=230).contains(&c)),
        "blended {mid:?}"
    );
}

#[test]
fn image_unscaled_and_clipped() {
    let items = vec![
        DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 4.0, 3.0),
            radii: CornerRadii::ZERO,
        },
        DisplayItem::Image {
            rect: Rect::new(2.0, 2.0, 2.0, 2.0),
            image: image_2x2(),
            opacity: 1.0,
        },
        DisplayItem::PopClip,
    ];
    let buf = render(items, 6, 6);
    assert_eq!(buf.at(2, 2), RED);
    assert_eq!(buf.at(3, 2), 0x00_FF_00);
    assert_eq!(buf.at(2, 3), WHITE, "clipped");
}

#[test]
fn translucent_image_pixels_blend() {
    let image = Arc::new(DecodedImage {
        width: 1,
        height: 1,
        pixels: vec![0, 0, 128, 128],
    });
    let buf = render(
        vec![DisplayItem::Image {
            rect: Rect::new(0.0, 0.0, 2.0, 2.0),
            image,
            opacity: 1.0,
        }],
        2,
        2,
    );
    assert_close(buf.at(0, 0), [127, 127, 255], 2);
}

#[test]
fn half_opacity_image_blends_over_background() {
    let items = vec![
        rect(0.0, 0.0, 8.0, 8.0, Color::rgb(0, 0, 0)),
        DisplayItem::Image {
            rect: Rect::new(0.0, 0.0, 8.0, 4.0),
            image: image_2x2(),
            opacity: 0.5,
        },
        // Translucent pixels compound: 0.5 × (128 / 255) over black.
        DisplayItem::Image {
            rect: Rect::new(0.0, 4.0, 4.0, 4.0),
            image: Arc::new(DecodedImage {
                width: 1,
                height: 1,
                pixels: vec![128, 128, 128, 128],
            }),
            opacity: 0.5,
        },
    ];
    let buf = render(items, 8, 8);
    assert_close(buf.at(1, 0), [128, 0, 0], 2);
    assert_close(buf.at(6, 0), [0, 128, 0], 2);
    assert_close(buf.at(1, 3), [0, 0, 128], 2);
    assert_close(buf.at(6, 3), [128, 128, 128], 2);
    assert_close(buf.at(1, 6), [64, 64, 64], 2);
    assert_eq!(buf.at(6, 6), 0, "outside the images");
}

#[test]
fn rounded_rect_leaves_corners() {
    let items = vec![DisplayItem::Rect {
        rect: Rect::new(0.0, 0.0, 20.0, 20.0),
        color: Color::rgb(255, 0, 0),
        radii: CornerRadii::uniform(8.0),
    }];
    let buf = render(items, 20, 20);
    assert_eq!(buf.at(0, 0), WHITE);
    assert_eq!(buf.at(19, 19), WHITE);
    assert_eq!(buf.at(10, 10), RED);
    assert_eq!(buf.at(10, 0), RED);
    assert_eq!(buf.at(0, 10), RED);
}

#[test]
fn rounded_rect_crossing_clip_uses_mask() {
    let items = vec![
        DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 10.0, 20.0),
            radii: CornerRadii::ZERO,
        },
        DisplayItem::Rect {
            rect: Rect::new(0.0, 0.0, 20.0, 20.0),
            color: Color::rgb(255, 0, 0),
            radii: CornerRadii::uniform(4.0),
        },
        DisplayItem::PopClip,
        DisplayItem::Rect {
            rect: Rect::new(15.0, 5.0, 4.0, 4.0),
            color: Color::rgb(0, 0, 255),
            radii: CornerRadii::uniform(1.0),
        },
    ];
    let buf = render(items, 20, 20);
    assert_eq!(buf.at(9, 10), RED);
    assert_eq!(buf.at(10, 10), WHITE);
    assert_eq!(buf.at(0, 0), WHITE);
    assert_eq!(buf.at(17, 7), 0x00_00_FF, "unclipped path after pop");
}

fn border(widths: f32, style: BorderStyle, radii: [f32; 4]) -> DisplayItem {
    DisplayItem::Border {
        rect: Rect::new(2.0, 2.0, 30.0, 20.0),
        widths: Edges::all(widths),
        colors: Edges::new(
            Color::rgb(255, 0, 0),
            Color::rgb(0, 255, 0),
            Color::rgb(0, 0, 255),
            Color::BLACK,
        ),
        styles: Edges::all(style),
        radii: CornerRadii::circular(radii),
    }
}

#[test]
fn solid_border_sides() {
    let buf = render(vec![border(2.0, BorderStyle::Solid, [0.0; 4])], 40, 30);
    assert_eq!(buf.at(10, 2), RED);
    assert_eq!(buf.at(10, 3), RED);
    assert_eq!(buf.at(10, 4), WHITE, "interior");
    assert_eq!(buf.at(31, 10), 0x00_FF_00);
    assert_eq!(buf.at(10, 21), 0x00_00_FF);
    assert_eq!(buf.at(2, 10), 0);
    assert_eq!(buf.at(1, 10), WHITE);
    assert_eq!(buf.at(32, 10), WHITE);
}

#[test]
fn hidden_and_none_sides_are_not_drawn() {
    let item = DisplayItem::Border {
        rect: Rect::new(0.0, 0.0, 10.0, 10.0),
        widths: Edges::all(2.0),
        colors: Edges::all(Color::BLACK),
        styles: Edges::new(
            BorderStyle::None,
            BorderStyle::Hidden,
            BorderStyle::Solid,
            BorderStyle::Groove,
        ),
        radii: CornerRadii::ZERO,
    };
    let buf = render(vec![item], 10, 10);
    assert_eq!(buf.at(5, 0), WHITE);
    assert_eq!(buf.at(9, 5), WHITE);
    assert_eq!(buf.at(5, 9), 0);
    assert_eq!(buf.at(0, 5), 0, "groove drawn solid");
}

#[test]
fn dashed_and_dotted_borders_have_gaps() {
    for style in [BorderStyle::Dashed, BorderStyle::Dotted] {
        let buf = render(vec![border(2.0, style, [0.0; 4])], 40, 30);
        let top: Vec<u32> = (2..32).map(|x| buf.at(x, 2)).collect();
        assert_eq!(top[0], RED, "{style:?} starts with ink");
        assert!(top.contains(&WHITE), "{style:?} has gaps");
        assert!(
            top.iter().filter(|&&p| p == RED).count() >= 8,
            "{style:?} has ink"
        );
    }
}

#[test]
fn double_border_has_two_stripes() {
    let buf = render(vec![border(6.0, BorderStyle::Double, [0.0; 4])], 40, 30);
    assert_eq!(buf.at(15, 2), RED);
    assert_eq!(buf.at(15, 3), RED);
    assert_eq!(buf.at(15, 5), WHITE, "gap");
    assert_eq!(buf.at(15, 6), RED);
    assert_eq!(buf.at(15, 7), RED);
    assert_eq!(buf.at(15, 8), WHITE, "interior");
}

#[test]
fn rounded_border_ring() {
    let buf = render(vec![border(3.0, BorderStyle::Solid, [8.0; 4])], 40, 30);
    assert_eq!(buf.at(2, 2), WHITE, "outside the rounded corner");
    assert_eq!(buf.at(16, 3), RED, "ring");
    assert_eq!(buf.at(16, 12), WHITE, "interior");
}

#[test]
fn offscreen_and_degenerate_items_are_harmless() {
    let items = vec![
        rect(-1e9, -1e9, 1.0, 1.0, Color::BLACK),
        rect(1e9, 1e9, 1e9, 1e9, Color::BLACK),
        rect(0.0, 0.0, f32::NAN, 5.0, Color::BLACK),
        rect(0.0, 0.0, -5.0, 5.0, Color::BLACK),
        DisplayItem::Image {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            image: Arc::new(DecodedImage {
                width: 3,
                height: 3,
                pixels: vec![0; 4],
            }),
            opacity: 1.0,
        },
        DisplayItem::Image {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            image: image_2x2(),
            opacity: 0.0,
        },
        DisplayItem::Image {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            image: image_2x2(),
            opacity: f32::NAN,
        },
        DisplayItem::PopClip,
        DisplayItem::PushClip {
            rect: Rect::new(50.0, 50.0, 1.0, 1.0),
            radii: CornerRadii::ZERO,
        },
        rect(0.0, 0.0, 10.0, 10.0, Color::BLACK),
        DisplayItem::Glyphs {
            color: Color::BLACK,
            font_size: 10.0,
            glyphs: vec![PositionedGlyph {
                font: FontKey(0),
                glyph_id: 'A' as u16,
                x: 1.0,
                y: 9.0,
            }],
        },
        DisplayItem::Image {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            image: image_2x2(),
            opacity: 1.0,
        },
    ];
    let buf = render(items, 10, 10);
    assert!(buf.pixels.iter().all(|&p| p == WHITE));
}

#[test]
fn scratch_is_reused_across_sizes() {
    let painter = Painter::new();
    let l = list(vec![rect(0.0, 0.0, 3.0, 3.0, Color::rgb(255, 0, 0))]);
    for (w, h) in [(8, 8), (8, 8), (4, 6), (12, 3)] {
        let mut buf = Buf::new(w, h);
        buf.draw(&painter, &l, &params(w as f32, h as f32));
        assert_eq!(buf.at(2, 2), RED);
        assert_eq!(buf.at(3, 2), WHITE);
        assert_eq!(buf.at(w - 1, h - 1), WHITE);
    }
}

/// Acceptance: a 1920×1080 viewport full of text rasterizes in < 30 ms
/// (release). Run with `cargo test -p lumen-paint --release -- --ignored`.
#[test]
#[ignore]
fn bench_full_hd_text_page() {
    let (w, h) = (1920u32, 1080u32);
    let mut items = vec![rect(
        0.0,
        0.0,
        w as f32,
        h as f32,
        Color::rgb(250, 250, 250),
    )];
    let mut y = 16.0;
    while y < h as f32 + 20.0 {
        let glyphs = (0..240)
            .map(|i| PositionedGlyph {
                font: FontKey(0),
                glyph_id: if i % 6 == 5 {
                    ' ' as u16
                } else {
                    b'a' as u16 + (i % 26) as u16
                },
                x: i as f32 * 8.0,
                y,
            })
            .collect();
        items.push(DisplayItem::Glyphs {
            color: Color::rgb(20, 20, 20),
            font_size: 16.0,
            glyphs,
        });
        y += 20.0;
    }
    let l = DisplayList {
        items,
        size: Size::new(w as f32, 5000.0),
        background: Color::WHITE,
    };
    let painter = Painter::new();
    let mut buf = Buf::new(w, h);
    let p = params(w as f32, h as f32);
    buf.draw(&painter, &l, &p); // warm-up (scratch allocation)
    let runs = 10;
    let start = Instant::now();
    for _ in 0..runs {
        buf.draw(&painter, &l, &p);
    }
    let per_frame = start.elapsed() / runs;
    println!("1920x1080 text frame: {per_frame:?}");
    assert!(per_frame.as_millis() < 30, "took {per_frame:?}");
}
