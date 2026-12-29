//! Canvas 2D draw-command tests: pixels asserted on the bitmap.
//!
//! The byte format here mirrors the one script writes (see
//! `crates/script/src/lazy.js`, chunk `canvas`): little-endian opcodes with
//! fixed parameters, a string table, and path bytes shared by `fill`,
//! `stroke` and `clip`.

use lumen_common::canvas::{
    CanvasService, CanvasSources, ElementImage, ElementPixels, HitTest, PictureFormat, TextPlace,
};
use lumen_common::fakes::FixedWidthText;
use lumen_common::image::ImageDecoder;
use lumen_common::style::Direction;
use lumen_common::text::{
    FontDescriptor, FontKey, FontMetrics, GlyphImage, GlyphKey, GlyphOutline, OutlineVerb,
    ShapedText, TextSystem,
};
use lumen_paint::{ImageCodec, PaintCanvas};

#[derive(Default)]
struct Ops {
    data: Vec<u8>,
    strings: Vec<String>,
}

impl Ops {
    fn u8(&mut self, v: u8) {
        self.data.push(v);
    }

    fn u32(&mut self, v: u32) {
        self.data.extend_from_slice(&v.to_le_bytes());
    }

    fn i32(&mut self, v: i32) {
        self.u32(v as u32);
    }

    fn f32(&mut self, v: f32) {
        self.u32(v.to_bits());
    }

    fn str(&mut self, s: &str) {
        self.u32(self.strings.len() as u32);
        self.strings.push(s.to_owned());
    }

    fn transform(&mut self, m: [f32; 6]) {
        for v in m {
            self.f32(v);
        }
    }

    fn color(&mut self, c: [u8; 4]) {
        self.data.extend_from_slice(&c);
    }

    fn shadow(&mut self, shadow: Option<([u8; 4], f32, f32, f32)>) {
        match shadow {
            None => self.u8(0),
            Some((color, blur, dx, dy)) => {
                self.u8(1);
                self.color(color);
                self.f32(blur);
                self.f32(dx);
                self.f32(dy);
            }
        }
    }

    fn line(&mut self, width: f32, cap: u8, join: u8, miter: f32, dash: &[f32]) {
        self.f32(width);
        self.u8(cap);
        self.u8(join);
        self.f32(miter);
        self.f32(0.0);
        self.u32(dash.len() as u32);
        for d in dash {
            self.f32(*d);
        }
    }

    fn path(&mut self, path: &PathData) {
        self.u32(path.0.len() as u32);
        self.data.extend_from_slice(&path.0);
    }

    fn solid(&mut self, c: [u8; 4]) {
        self.u8(0);
        self.color(c);
    }

    fn fill_rect(&mut self, color: [u8; 4], rect: [f32; 4]) {
        self.u8(6);
        self.transform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        self.solid(color);
        self.shadow(None);
        self.f32(1.0);
        self.u8(0);
        self.u8(0);
        for v in rect {
            self.f32(v);
        }
    }

    fn clear_rect(&mut self, rect: [f32; 4]) {
        self.u8(8);
        self.transform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        for v in rect {
            self.f32(v);
        }
    }
}

#[derive(Default, Clone)]
struct PathData(Vec<u8>);

impl PathData {
    fn f32(&mut self, v: f32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    fn move_to(&mut self, x: f32, y: f32) -> &mut PathData {
        self.0.push(1);
        self.f32(x);
        self.f32(y);
        self
    }

    fn line_to(&mut self, x: f32, y: f32) -> &mut PathData {
        self.0.push(2);
        self.f32(x);
        self.f32(y);
        self
    }

    fn close(&mut self) -> &mut PathData {
        self.0.push(5);
        self
    }

    fn rect(x: f32, y: f32, w: f32, h: f32) -> PathData {
        let mut p = PathData::default();
        p.move_to(x, y)
            .line_to(x + w, y)
            .line_to(x + w, y + h)
            .line_to(x, y + h)
            .close();
        p
    }
}

/// Sources of a realm that may name every surface but `foreign`; its only
/// element (node 7) is an unclean 4×4 image.
#[derive(Default)]
struct Sources {
    foreign: Option<u32>,
}

impl CanvasSources for Sources {
    fn element(&mut self, node: u32) -> Option<ElementImage> {
        (node == 7).then(|| ElementImage {
            width: 4,
            height: 4,
            pixels: ElementPixels::Own([9, 8, 7, 255].repeat(16)),
            origin_clean: false,
        })
    }

    fn surface(&mut self, handle: u32) -> bool {
        self.foreign != Some(handle)
    }
}

fn run(canvas: &PaintCanvas, handle: u32, ops: Ops) {
    run_with(canvas, handle, ops, &FixedWidthText);
}

fn pixel(canvas: &PaintCanvas, handle: u32, x: u32, y: u32) -> [u8; 4] {
    let img = canvas.image_data(handle).expect("pixels");
    let i = ((y * img.width + x) * 4) as usize;
    [
        img.pixels[i],
        img.pixels[i + 1],
        img.pixels[i + 2],
        img.pixels[i + 3],
    ]
}

#[test]
fn fill_rect_writes_pixels() {
    let canvas = PaintCanvas::new();
    let h = canvas.create(10, 10, true).unwrap();
    let mut ops = Ops::default();
    ops.fill_rect([255, 0, 0, 255], [2.0, 2.0, 6.0, 6.0]);
    run(&canvas, h, ops);
    assert_eq!(pixel(&canvas, h, 0, 0), [0, 0, 0, 0]);
    assert_eq!(pixel(&canvas, h, 4, 4), [255, 0, 0, 255]);
    assert_eq!(pixel(&canvas, h, 2, 2), [255, 0, 0, 255]);
    assert_eq!(pixel(&canvas, h, 8, 8), [0, 0, 0, 0]);
}

#[test]
fn clip_intersects_and_restore_undoes_it() {
    let canvas = PaintCanvas::new();
    let h = canvas.create(10, 10, true).unwrap();
    let mut ops = Ops::default();
    ops.fill_rect([255, 0, 0, 255], [0.0, 0.0, 10.0, 10.0]);
    ops.u8(1); // save
    ops.u8(3); // clip
    ops.transform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    ops.u8(0);
    ops.path(&PathData::rect(0.0, 0.0, 5.0, 10.0));
    ops.fill_rect([0, 0, 255, 255], [0.0, 0.0, 10.0, 10.0]);
    ops.u8(2); // restore
    ops.fill_rect([0, 255, 0, 255], [0.0, 0.0, 2.0, 2.0]);
    run(&canvas, h, ops);
    assert_eq!(pixel(&canvas, h, 1, 5), [0, 0, 255, 255]);
    assert_eq!(pixel(&canvas, h, 8, 5), [255, 0, 0, 255]);
    // The post-restore fill is no longer clipped to the left half.
    assert_eq!(pixel(&canvas, h, 1, 1), [0, 255, 0, 255]);
}

#[test]
fn linear_gradient_varies_across_the_rect() {
    let canvas = PaintCanvas::new();
    let h = canvas.create(20, 4, true).unwrap();
    let mut ops = Ops::default();
    ops.u8(6);
    ops.transform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    ops.u8(1); // linear gradient
    ops.f32(0.0);
    ops.f32(0.0);
    ops.f32(20.0);
    ops.f32(0.0);
    ops.u32(2);
    ops.f32(0.0);
    ops.color([255, 0, 0, 255]);
    ops.f32(1.0);
    ops.color([0, 0, 255, 255]);
    ops.shadow(None);
    ops.f32(1.0);
    ops.u8(0);
    ops.u8(0);
    for v in [0.0, 0.0, 20.0, 4.0] {
        ops.f32(v);
    }
    run(&canvas, h, ops);
    let left = pixel(&canvas, h, 0, 2);
    let right = pixel(&canvas, h, 19, 2);
    assert!(left[0] > 220 && left[2] < 35, "left {left:?}");
    assert!(right[2] > 220 && right[0] < 35, "right {right:?}");
    let mid = pixel(&canvas, h, 10, 2);
    assert!(mid[0] > 100 && mid[2] > 100, "mid {mid:?}");
}

#[test]
fn clear_rect_only_clears_inside() {
    let canvas = PaintCanvas::new();
    let h = canvas.create(6, 6, true).unwrap();
    let mut ops = Ops::default();
    ops.fill_rect([10, 20, 30, 255], [0.0, 0.0, 6.0, 6.0]);
    ops.clear_rect([1.0, 1.0, 2.0, 2.0]);
    run(&canvas, h, ops);
    assert_eq!(pixel(&canvas, h, 1, 1), [0, 0, 0, 0]);
    assert_eq!(pixel(&canvas, h, 4, 4), [10, 20, 30, 255]);
}

#[test]
fn put_and_get_image_data_roundtrip_straight_alpha() {
    let canvas = PaintCanvas::new();
    let h = canvas.create(4, 2, true).unwrap();
    let data: Vec<u8> = [
        [10, 20, 30, 255],
        [200, 100, 50, 128],
        [0, 0, 0, 0],
        [255, 255, 255, 255],
        [1, 2, 3, 4],
        [50, 60, 70, 200],
        [90, 80, 70, 60],
        [255, 0, 255, 1],
    ]
    .concat();
    let mut ops = Ops::default();
    ops.u8(10);
    ops.i32(0);
    ops.i32(0);
    ops.u32(4);
    ops.u32(2);
    ops.u32(data.len() as u32);
    ops.data.extend_from_slice(&data);
    run(&canvas, h, ops);
    let got = canvas.image_data(h).unwrap();
    assert_eq!(got.width, 4);
    assert_eq!(got.height, 2);
    // Straight alpha survives the premultiply/unpremultiply round trip
    // within the precision the (premultiplied) backing store allows: the
    // error grows as alpha shrinks.
    for (i, (want, got)) in data
        .chunks_exact(4)
        .zip(got.pixels.chunks_exact(4))
        .enumerate()
    {
        let alpha = i32::from(want[3]);
        assert_eq!(got[3], want[3], "alpha of pixel {i}");
        let tolerance = if alpha == 0 { 0 } else { 255 / alpha + 2 };
        for channel in 0..3 {
            assert!(
                (i32::from(want[channel]) - i32::from(got[channel])).abs() <= tolerance,
                "pixel {i}: expected {want:?}, got {got:?}"
            );
        }
    }
}

#[test]
fn stroke_draws_on_the_line_only() {
    let canvas = PaintCanvas::new();
    let h = canvas.create(10, 10, true).unwrap();
    let mut ops = Ops::default();
    ops.u8(5);
    ops.transform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    ops.solid([0, 0, 0, 255]);
    ops.line(2.0, 0, 0, 10.0, &[]);
    ops.shadow(None);
    ops.f32(1.0);
    ops.u8(0);
    ops.u8(0);
    let mut path = PathData::default();
    path.move_to(0.0, 5.0).line_to(10.0, 5.0);
    ops.path(&path);
    run(&canvas, h, ops);
    assert_eq!(pixel(&canvas, h, 5, 5), [0, 0, 0, 255]);
    assert_eq!(pixel(&canvas, h, 5, 1), [0, 0, 0, 0]);
}

#[test]
fn lighter_composite_adds_colors() {
    let canvas = PaintCanvas::new();
    let h = canvas.create(4, 4, true).unwrap();
    let mut ops = Ops::default();
    ops.fill_rect([255, 0, 0, 255], [0.0, 0.0, 4.0, 4.0]);
    // `lighter` = Plus.
    ops.u8(6);
    ops.transform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    ops.solid([0, 255, 0, 255]);
    ops.shadow(None);
    ops.f32(1.0);
    ops.u8(8);
    ops.u8(0);
    for v in [0.0, 0.0, 4.0, 4.0] {
        ops.f32(v);
    }
    run(&canvas, h, ops);
    assert_eq!(pixel(&canvas, h, 2, 2), [255, 255, 0, 255]);
}

#[test]
fn shadow_paints_a_shifted_silhouette() {
    let canvas = PaintCanvas::new();
    let h = canvas.create(20, 20, true).unwrap();
    let mut ops = Ops::default();
    ops.u8(6);
    ops.transform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    ops.solid([255, 0, 0, 255]);
    ops.shadow(Some(([0, 0, 0, 255], 0.0, 8.0, 0.0)));
    ops.f32(1.0);
    ops.u8(0);
    ops.u8(0);
    for v in [2.0, 4.0, 6.0, 6.0] {
        ops.f32(v);
    }
    run(&canvas, h, ops);
    // Shadow to the right of the shape.
    assert_eq!(pixel(&canvas, h, 12, 6), [0, 0, 0, 255]);
    // Shape on top.
    assert_eq!(pixel(&canvas, h, 4, 6), [255, 0, 0, 255]);
}

#[test]
fn text_paints_ink_on_the_baseline() {
    let canvas = PaintCanvas::new();
    let h = canvas.create(60, 30, true).unwrap();
    let mut ops = Ops::default();
    ops.u8(11);
    ops.transform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    ops.solid([0, 0, 0, 255]);
    ops.shadow(None);
    ops.f32(1.0);
    ops.u8(0);
    ops.u8(0);
    ops.str("10px monospace");
    ops.str("abc");
    ops.f32(2.0);
    ops.f32(20.0);
    ops.u8(0); // start
    ops.u8(0); // alphabetic
    ops.u8(0); // ltr
    ops.f32(1.0); // maxWidth condense
    run(&canvas, h, ops);
    let img = canvas.image_data(h).unwrap();
    let ink = img.pixels.chunks_exact(4).filter(|p| p[3] > 0).count();
    assert!(ink > 20, "only {ink} ink pixels");
    // The fixed-width fake draws `advance × ascent` boxes; 3 chars start at
    // x=2 and end at x=17, baseline 20.
    let at = |x: u32, y: u32| {
        let i = ((y * img.width + x) * 4) as usize;
        img.pixels[i + 3]
    };
    assert!(at(3, 17) > 0, "ink above the baseline");
    assert_eq!(at(40, 5), 0, "no ink far to the right");
}

#[test]
fn measure_text_reports_width_and_baselines() {
    let canvas = PaintCanvas::new();
    let measure = |font: &str, place| canvas.measure_text(font, "abcd", place, &FixedWidthText);
    let m = measure("10px monospace", TextPlace::default());
    assert_eq!(m[0], 20.0); // 4 chars × 0.5 × 10
    assert_eq!(m[3], 8.0); // ascent
    assert_eq!(m[4], 2.0); // descent
    let place = |align, baseline, rtl| TextPlace {
        align,
        baseline,
        rtl,
    };
    let (left, right) = (m[1], m[2]);
    // Centered, at the end, and at the start of text to the left.
    for (place, start) in [
        (place(4, 0, false), -10.0),
        (place(1, 0, false), -20.0),
        (place(0, 0, true), -20.0),
        (place(1, 0, true), 0.0),
    ] {
        let m = measure("10px monospace", place);
        assert_eq!((m[1], m[2]), (left - start, right + start), "{place:?}");
    }
    // The em box is 8 above and 2 below: `middle` is 3 above the baseline.
    let m = measure("10px monospace", place(0, 2, false));
    assert_eq!(m[3..5], [5.0, 5.0]);
    assert_eq!(m[7..], [5.0, 5.0, 3.4, -3.0, -5.0].map(|v: f32| v));
    // `letterSpacing` and `wordSpacing` (there is no space here).
    let spaced = "10px monospace\nnormal\nauto\nauto\nnormal\n1.5\n7\n";
    assert_eq!(measure(spaced, TextPlace::default())[0], 26.0);
}

/// Of a long dashed line only the dashes around the point are looked at.
#[test]
fn dashes_of_a_long_line_are_hit() {
    let canvas = PaintCanvas::new();
    let mut path = PathData::default();
    path.move_to(0.0, 0.0).line_to(400_000.0, 0.0);
    let hit = |x: f32| {
        let spec = HitTest {
            stroke: true,
            x,
            y: 0.5,
            rule: 0,
            transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            width: 2.0,
            cap: 0,
            join: 0,
            miter: 10.0,
            dash_offset: 0.0,
            dash: vec![4.0, 4.0],
        };
        canvas.hit_test(&path.0, &spec)
    };
    assert_eq!(
        [2.0, 6.0, 200_002.0, 200_006.0].map(hit),
        [true, false, true, false]
    );
}

#[test]
fn hit_test_inside_and_outside() {
    let canvas = PaintCanvas::new();
    let mut path = PathData::default();
    path.move_to(0.0, 0.0)
        .line_to(10.0, 0.0)
        .line_to(10.0, 10.0)
        .line_to(0.0, 10.0)
        .close();
    let spec = HitTest {
        stroke: false,
        x: 5.0,
        y: 5.0,
        rule: 0,
        transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        width: 1.0,
        cap: 0,
        join: 0,
        miter: 10.0,
        dash_offset: 0.0,
        dash: Vec::new(),
    };
    assert!(canvas.hit_test(&path.0, &spec));
    let outside = HitTest {
        x: 25.0,
        ..spec.clone()
    };
    assert!(!canvas.hit_test(&path.0, &outside));
    let stroked = HitTest {
        stroke: true,
        x: 10.0,
        y: 5.0,
        width: 2.0,
        ..spec
    };
    assert!(canvas.hit_test(&path.0, &stroked));
}

#[test]
fn png_encodes_the_bitmap() {
    let canvas = PaintCanvas::new();
    let h = canvas.create(3, 2, true).unwrap();
    let mut ops = Ops::default();
    ops.fill_rect([0, 255, 0, 255], [0.0, 0.0, 3.0, 2.0]);
    run(&canvas, h, ops);
    let png = canvas.encode(h, PictureFormat::Png, None).unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let decoder = png::Decoder::new(std::io::Cursor::new(&png));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!((info.width, info.height), (3, 2));
    assert_eq!(&buf[..4], &[0, 255, 0, 255]);
}

/// A gradient with a half transparent right part, as JPEG (on black) and as
/// WebP (without loss).
#[test]
fn pictures_are_written_in_the_format_asked_for() {
    let canvas = PaintCanvas::new();
    let h = canvas.create(35, 21, true).unwrap();
    let mut pixels = Vec::new();
    for y in 0..21u32 {
        for x in 0..35u32 {
            let a = if x < 20 { 255 } else { 128 };
            pixels.extend([(x * 7) as u8, (y * 12) as u8, 90, a]);
        }
    }
    canvas.put_image_data(h, 0, 0, 35, 21, &pixels);
    let stored = canvas.image_data(h).unwrap().pixels;
    let decode = |file: &[u8]| {
        let image = ImageCodec.decode(file, None).unwrap();
        assert_eq!((image.width, image.height), (35, 21));
        image.pixels
    };
    let webp = canvas.encode(h, PictureFormat::WebP, None).unwrap();
    assert_eq!(&webp[8..12], b"WEBP");
    let shown = canvas.snapshot(h).unwrap().pixels;
    let worst = |a: &[u8], b: &[u8]| a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
    assert!(worst(&decode(&webp), &shown) <= 1);
    let file = |quality| canvas.encode(h, PictureFormat::Jpeg, quality).unwrap();
    let (usual, best, small) = (file(None), file(Some(1.0)), file(Some(0.1)));
    assert_eq!(usual[..3], [0xff, 0xd8, 0xff]);
    assert!(best.len() > usual.len() && usual.len() > small.len());
    let on_black: Vec<u8> = (stored.chunks_exact(4))
        .flat_map(|p| {
            let over = |v: u8| (u32::from(v) * u32::from(p[3]) / 255) as u8;
            [over(p[0]), over(p[1]), over(p[2]), 255]
        })
        .collect();
    let off = worst(&decode(&best), &on_black);
    assert!(off <= 4, "{off}");
    let mean = |a: &[u8]| {
        let sum: u32 = a
            .iter()
            .zip(&on_black)
            .map(|(a, b)| u32::from(a.abs_diff(*b)))
            .sum();
        sum as f32 / a.len() as f32
    };
    assert!(mean(&decode(&usual)) < 4.0, "{}", mean(&decode(&usual)));
}

/// Points are canvas pixels, the path goes through the transform; the edge
/// counts, the gaps of a dashed line do not.
#[test]
fn hit_test_follows_transform_and_dashes() {
    let canvas = PaintCanvas::new();
    let at = |path: &PathData, stroke, x, y, scale, dash: &[f32]| {
        let spec = HitTest {
            stroke,
            x,
            y,
            rule: 0,
            transform: [scale, 0.0, 0.0, scale, 0.0, 0.0],
            width: 4.0,
            cap: 0,
            join: 0,
            miter: 10.0,
            dash_offset: 0.0,
            dash: dash.to_vec(),
        };
        canvas.hit_test(&path.0, &spec)
    };
    let square = PathData::rect(5.0, 5.0, 5.0, 5.0);
    assert!(at(&square, false, 12.0, 12.0, 2.0, &[]));
    assert!(!at(&square, false, 6.0, 6.0, 2.0, &[]));
    assert!(at(&square, false, 5.0, 5.0, 1.0, &[]));
    assert!(at(&square, false, 10.0, 10.0, 1.0, &[]));
    assert!(!at(&square, false, 4.9, 5.0, 1.0, &[]));
    let mut line = PathData::default();
    line.move_to(0.0, 10.0).line_to(50.0, 10.0);
    assert!(at(&line, true, 2.0, 10.0, 1.0, &[5.0, 5.0]));
    assert!(!at(&line, true, 7.0, 10.0, 1.0, &[5.0, 5.0]));
}

/// Shadows are offset by canvas pixels, whatever the transform, and as strong
/// as the shape; filters work on what is drawn, before its shadow (values of
/// Chromium).
#[test]
fn shadows_and_filters_match_chromium() {
    let draw = |scale: f32, color, shadow, filter: &[[f32; 8]], rect: [f32; 4]| {
        let canvas = PaintCanvas::new();
        let h = canvas.create(60, 40, true).unwrap();
        let mut ops = Ops::default();
        ops.u8(6);
        ops.transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
        ops.solid(color);
        ops.shadow(shadow);
        ops.f32(1.0);
        ops.u8(0);
        ops.u8(filter.len() as u8);
        for v in filter.iter().flatten().chain(&rect) {
            ops.f32(*v);
        }
        run(&canvas, h, ops);
        (canvas, h)
    };
    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLACK: [u8; 4] = [0, 0, 0, 255];
    let square = [0.0, 0.0, 5.0, 5.0];
    let (c, h) = draw(2.0, BLACK, Some((RED, 0.0, 20.0, 0.0)), &[], square);
    assert_eq!(pixel(&c, h, 22, 2), RED);
    assert_eq!(pixel(&c, h, 32, 2), [0; 4]);
    let (c, h) = draw(
        2.0,
        [0, 0, 0, 128],
        Some((RED, 0.0, 20.0, 0.0)),
        &[],
        square,
    );
    assert_eq!(pixel(&c, h, 25, 5)[3], 128);
    // invert(1), with a shadow it does not touch.
    let invert = [4.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    let (c, h) = draw(1.0, BLACK, Some((RED, 0.0, 20.0, 0.0)), &[invert], square);
    assert_eq!(pixel(&c, h, 2, 2), [255; 4]);
    assert_eq!(pixel(&c, h, 22, 2), RED);
    // drop-shadow(10px 0 blue) does not scale either.
    let drop = [9.0, 10.0, 0.0, 0.0, 0.0, 0.0, 255.0, 255.0];
    let (c, h) = draw(2.0, BLACK, None, &[drop], square);
    assert_eq!(pixel(&c, h, 12, 5), [0, 0, 255, 255]);
    assert_eq!(pixel(&c, h, 22, 5), [0; 4]);
    // blur(4px) of a square that touches the edge of the canvas fades there
    // as anywhere else.
    let blur = [8.0, 4.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    let (c, h) = draw(1.0, RED, None, &[blur], [20.0, 10.0, 20.0, 30.0]);
    let (inside, edge) = (pixel(&c, h, 20, 25)[3], pixel(&c, h, 30, 39)[3]);
    assert!((130..=146).contains(&inside), "{inside}");
    assert!((130..=146).contains(&edge), "{edge}");
}

/// Text on a scaled canvas is made for the size it has there, not enlarged.
#[test]
fn scaled_text_uses_glyphs_of_its_size() {
    let draw = |scale: f32, font: &str| {
        let canvas = PaintCanvas::new();
        let h = canvas.create(60, 40, true).unwrap();
        let mut ops = Ops::default();
        ops.u8(11);
        ops.transform([scale, 0.0, 0.0, scale, 0.0, 0.0]);
        ops.solid([0, 0, 0, 255]);
        ops.shadow(None);
        ops.f32(1.0);
        ops.u8(0);
        ops.u8(0);
        ops.str(font);
        ops.str("ab");
        ops.f32(4.0 / scale);
        ops.f32(30.0 / scale);
        for _ in 0..3 {
            ops.u8(0);
        }
        ops.f32(1.0);
        run(&canvas, h, ops);
        canvas.image_data(h).unwrap().pixels
    };
    let plain = draw(1.0, "20px monospace");
    assert!(plain.iter().any(|&v| v > 0));
    assert_eq!(draw(2.0, "10px monospace"), plain);
}

#[test]
fn regions_beside_the_bitmap_are_transparent() {
    let canvas = PaintCanvas::new();
    let h = canvas.create(4, 4, true).unwrap();
    let mut ops = Ops::default();
    ops.fill_rect([1, 2, 3, 255], [0.0, 0.0, 4.0, 4.0]);
    run(&canvas, h, ops);
    let p = canvas.region(h, -1, 3, 3, 2).unwrap();
    let set = [1, 2, 3, 255];
    assert_eq!(p, [[0; 4], set, set, [0; 4], [0; 4], [0; 4]].concat());
    assert_eq!(canvas.region(h, 9, -9, 1, 1), Some(vec![0; 4]));
}

#[test]
fn conic_gradient_covers_angles() {
    let canvas = PaintCanvas::new();
    let h = canvas.create(20, 20, true).unwrap();
    let mut ops = Ops::default();
    ops.u8(6);
    ops.transform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    ops.u8(3); // conic
    ops.f32(10.0);
    ops.f32(10.0);
    ops.f32(0.0);
    ops.u32(2);
    ops.f32(0.0);
    ops.color([255, 0, 0, 255]);
    ops.f32(1.0);
    ops.color([0, 0, 255, 255]);
    ops.shadow(None);
    ops.f32(1.0);
    ops.u8(0);
    ops.u8(0);
    for v in [0.0, 0.0, 20.0, 20.0] {
        ops.f32(v);
    }
    run(&canvas, h, ops);
    // Not a solid color: the two halves differ.
    let a = pixel(&canvas, h, 5, 10);
    let b = pixel(&canvas, h, 15, 10);
    assert!(a != b, "conic gradient is uniform: {a:?} {b:?}");
    assert!((a[0] as i32 - b[0] as i32).abs() > 40, "{a:?} {b:?}");
}

#[test]
fn reset_clears_and_resizes() {
    let canvas = PaintCanvas::new();
    let h = canvas.create(4, 4, true).unwrap();
    let mut ops = Ops::default();
    ops.fill_rect([255, 0, 0, 255], [0.0, 0.0, 4.0, 4.0]);
    run(&canvas, h, ops);
    let before = canvas.revision(h);
    canvas.reset(h, 8, 8, true);
    assert_ne!(canvas.revision(h), before);
    let img = canvas.image_data(h).unwrap();
    assert_eq!((img.width, img.height), (8, 8));
    assert!(
        img.pixels.chunks_exact(4).all(|p| p[3] == 0),
        "reset must clear"
    );
}

#[test]
fn opaque_canvas_starts_black() {
    let canvas = PaintCanvas::new();
    let h = canvas.create(2, 2, false).unwrap();
    let img = canvas.image_data(h).unwrap();
    assert_eq!(&img.pixels[..4], &[0, 0, 0, 255]);
}

/// Text system whose glyphs have real outlines (a square) for `strokeText`.
struct OutlineText;

impl TextSystem for OutlineText {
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

    fn rasterize_glyph(&self, key: &GlyphKey) -> Option<std::sync::Arc<GlyphImage>> {
        FixedWidthText.rasterize_glyph(key)
    }

    fn glyph_outline(&self, _font: FontKey, _glyph_id: u16) -> Option<GlyphOutline> {
        Some(GlyphOutline {
            units_per_em: 100.0,
            verbs: vec![
                OutlineVerb::Move,
                OutlineVerb::Line,
                OutlineVerb::Line,
                OutlineVerb::Line,
                OutlineVerb::Close,
            ],
            points: vec![(10.0, 0.0), (90.0, 0.0), (90.0, 80.0), (10.0, 80.0)],
        })
    }
}

fn run_with(canvas: &PaintCanvas, handle: u32, ops: Ops, text: &dyn TextSystem) {
    let mut sources = Sources::default();
    assert!(
        canvas.dispatch(handle, &ops.data, &ops.strings, text, &mut sources),
        "dispatch failed"
    );
}

#[test]
fn stroke_text_strokes_glyph_outlines() {
    let canvas = PaintCanvas::new();
    let h = canvas.create(40, 30, true).unwrap();
    let mut ops = Ops::default();
    ops.u8(12); // strokeText
    ops.transform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    ops.solid([0, 0, 0, 255]);
    ops.shadow(None);
    ops.f32(1.0);
    ops.u8(0);
    ops.u8(0);
    ops.str("10px monospace");
    ops.str("a");
    ops.f32(2.0);
    ops.f32(20.0);
    ops.u8(0); // start
    ops.u8(0); // alphabetic
    ops.u8(0); // ltr
    ops.f32(1.0); // maxWidth condense
    ops.line(2.0, 0, 0, 10.0, &[]);
    run_with(&canvas, h, ops, &OutlineText);
    let img = canvas.image_data(h).unwrap();
    let alpha = |x: u32, y: u32| img.pixels[((y * img.width + x) * 4 + 3) as usize];
    // The square outline is x 3..11, y 12..20 (pen 2, baseline 20, 10 px
    // glyph): its stroked border is inked, the interior is hollow.
    assert!(alpha(3, 16) > 0, "left edge stroked");
    assert!(alpha(11, 16) > 0, "right edge stroked");
    assert_eq!(alpha(7, 16), 0, "strokeText must not fill the glyph");
}

#[test]
fn text_max_width_condenses_horizontally() {
    let draw = |xscale: f32| {
        let canvas = PaintCanvas::new();
        let h = canvas.create(60, 20, true).unwrap();
        let mut ops = Ops::default();
        ops.u8(11);
        ops.transform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
        ops.solid([0, 0, 0, 255]);
        ops.shadow(None);
        ops.f32(1.0);
        ops.u8(0);
        ops.u8(0);
        ops.str("10px monospace");
        ops.str("aaaa");
        ops.f32(2.0);
        ops.f32(16.0);
        ops.u8(0);
        ops.u8(0);
        ops.u8(0);
        ops.f32(xscale);
        run(&canvas, h, ops);
        let img = canvas.image_data(h).unwrap();
        let mut min = u32::MAX;
        let mut max = 0;
        for (i, px) in img.pixels.chunks_exact(4).enumerate() {
            if px[3] > 0 {
                let x = i as u32 % img.width;
                min = min.min(x);
                max = max.max(x);
            }
        }
        max - min
    };
    let full = draw(1.0);
    let condensed = draw(0.5);
    assert!(
        condensed < full * 3 / 4,
        "full {full}, condensed {condensed}"
    );
}

/// `drawImage(source, sx, sy, sw, sh, dx, dy, dw, dh)`.
fn draw_image(kind: u8, id: u32, rect: [f32; 8]) -> Ops {
    let mut ops = Ops::default();
    ops.u8(9);
    ops.transform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    ops.u8(kind);
    ops.u32(id);
    for v in rect {
        ops.f32(v);
    }
    ops.u8(0);
    ops.shadow(None);
    ops.f32(1.0);
    ops.u8(0);
    ops.u8(0);
    ops
}

const WHOLE: [f32; 8] = [0.0, 0.0, 4.0, 4.0, 0.0, 0.0, 4.0, 4.0];

/// Cross-origin pixels mark every surface they reach, through images,
/// patterns, other surfaces and copies; only new dimensions clear the mark.
#[test]
fn unclean_pixels_taint_the_surfaces_they_reach() {
    let canvas = PaintCanvas::new();
    let new = || canvas.create(4, 4, true).unwrap();
    let after = |ops: Ops| {
        let h = new();
        run(&canvas, h, ops);
        canvas.origin_clean(h)
    };
    let tainted = new();
    run(&canvas, tainted, draw_image(0, 7, WHOLE));
    assert_eq!(pixel(&canvas, tainted, 1, 1), [9, 8, 7, 255]);
    assert!(!canvas.origin_clean(tainted));
    assert!(!canvas.snapshot(tainted).unwrap().origin_clean);

    let clean = canvas
        .bitmap_from_pixels(4, 4, vec![255; 64], true)
        .unwrap();
    assert!(after(draw_image(1, clean, WHOLE)), "clean surface");
    assert!(!after(draw_image(1, tainted, WHOLE)), "tainted surface");
    let far = [0.0, 0.0, 4.0, 4.0, 90.0, 90.0, 4.0, 4.0];
    assert!(!after(draw_image(0, 7, far)), "drawn outside the canvas");
    let beside = [4.0, 0.0, 4.0, 4.0, 0.0, 0.0, 4.0, 4.0];
    assert!(after(draw_image(0, 7, beside)), "source beside the image");
    let mut pattern = Ops::default();
    pattern.u8(6);
    pattern.transform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    pattern.data.extend_from_slice(&[4, 0]);
    pattern.u32(7);
    pattern.data.extend_from_slice(&[0, 0]);
    pattern.shadow(None);
    pattern.f32(1.0);
    pattern.u8(0);
    pattern.u8(0);
    for v in [0.0, 0.0, 2.0, 2.0] {
        pattern.f32(v);
    }
    assert!(!after(pattern), "pattern");

    assert!(!canvas.origin_clean(canvas.copy(tainted).unwrap()));
    assert!(canvas.origin_clean(canvas.copy(clean).unwrap()));
    let mut reset = Ops::default();
    reset.u8(13);
    run(&canvas, tainted, reset);
    assert!(!canvas.origin_clean(tainted), "ctx.reset() keeps it");
    canvas.reset(tainted, 4, 4, true);
    assert!(canvas.origin_clean(tainted), "new bitmap");
}

/// A surface the drawing realm may not name (another document's) is not a
/// source, whatever the command stream says.
#[test]
fn foreign_surfaces_are_not_drawn() {
    let canvas = PaintCanvas::new();
    let other = canvas
        .bitmap_from_pixels(4, 4, vec![255; 64], true)
        .unwrap();
    let h = canvas.create(4, 4, true).unwrap();
    let ops = draw_image(1, other, WHOLE);
    let mut sources = Sources {
        foreign: Some(other),
    };
    assert!(canvas.dispatch(h, &ops.data, &ops.strings, &FixedWidthText, &mut sources));
    assert_eq!(pixel(&canvas, h, 1, 1), [0; 4]);
}

#[test]
fn draw_image_crops_source_rect() {
    let canvas = PaintCanvas::new();
    let mut pixels = Vec::with_capacity(20 * 20 * 4);
    for _y in 0..20 {
        for x in 0..20 {
            if x < 10 {
                pixels.extend_from_slice(&[255, 0, 0, 255]);
            } else {
                pixels.extend_from_slice(&[0, 0, 255, 255]);
            }
        }
    }
    let src = canvas.bitmap_from_pixels(20, 20, pixels, true).unwrap();
    let snap = canvas.snapshot(src).unwrap();
    assert_eq!(&snap.pixels[..4], &[255, 0, 0, 255], "source pixels");
    assert_eq!(
        &snap.pixels[19 * 4..20 * 4],
        &[0, 0, 255, 255],
        "source pixels 2"
    );
    let h = canvas.create(80, 80, true).unwrap();
    let mut ops = Ops::default();
    ops.u8(9);
    ops.transform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    ops.u8(1);
    ops.u32(src);
    for v in [0.0, 0.0, 10.0, 10.0, 40.0, 5.0, 10.0, 10.0] {
        ops.f32(v);
    }
    ops.u8(1);
    ops.shadow(None);
    ops.f32(1.0);
    ops.u8(0);
    ops.u8(0);
    // Same crop scaled 2x at another destination.
    ops.u8(9);
    ops.transform([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    ops.u8(1);
    ops.u32(src);
    for v in [0.0, 0.0, 20.0, 20.0, 40.0, 20.0, 20.0, 20.0] {
        ops.f32(v);
    }
    ops.u8(1);
    ops.shadow(None);
    ops.f32(1.0);
    ops.u8(0);
    ops.u8(0);
    run(&canvas, h, ops);
    assert_eq!(pixel(&canvas, h, 45, 8), [255, 0, 0, 255], "unscaled crop");
    assert_eq!(pixel(&canvas, h, 43, 25), [255, 0, 0, 255], "scaled left");
    assert_eq!(pixel(&canvas, h, 57, 25), [0, 0, 255, 255], "scaled right");
}
