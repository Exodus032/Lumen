//! The picture decoders and the canvas command reader over damaged input.

use std::borrow::Cow;
use std::time::{Duration, Instant};

use lumen_common::canvas::{CanvasImage, CanvasService, CanvasSources, ElementImage, HitTest};
use lumen_common::fakes::FixedWidthText;
use lumen_common::image::ImageDecoder;
use lumen_damage::{Check, Meter, shape};
use lumen_paint::{ImageCodec, PaintCanvas};

#[global_allocator]
static METER: Meter = Meter;

/// Decodes a picture and looks at it as a page does.
fn decode(bytes: &[u8]) {
    let Ok(image) = ImageCodec::new().decode(bytes, None) else {
        return;
    };
    if let Some(animation) = &image.animation {
        let start = Instant::now();
        for step in [0, 90, 250, 100_000, 10] {
            let now = start + Duration::from_millis(step);
            animation.frame_pixels_at(now);
            animation.next_change(now);
        }
    }
    match &image.vector {
        Some(vector) => {
            vector.render(48, 48);
            vector.render_part(4000, 3000, [1000, 1000, 32, 32]);
            vector.hit_test(48.0, 48.0, 20.0, 20.0);
        }
        None => {
            let size = image.width as usize * image.height as usize * 4;
            assert_eq!(image.pixels.len(), size);
        }
    }
}

fn png_file(color: png::ColorType, depth: png::BitDepth, frames: u32) -> Vec<u8> {
    let (width, height) = (13u32, 11u32);
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(color);
    encoder.set_depth(depth);
    if color == png::ColorType::Indexed {
        encoder.set_palette((0..48).map(|i| i * 5).collect::<Vec<u8>>());
        encoder.set_trns(vec![0, 90, 200]);
    }
    if frames > 1 {
        encoder.set_animated(frames, 0).expect("animated");
    }
    let line = (width as usize * color.samples() * depth as usize).div_ceil(8);
    let data: Vec<u8> = (0..line * height as usize)
        .map(|i| (i * i / 7) as u8)
        .collect();
    let mut writer = encoder.write_header().expect("header");
    for _ in 0..frames {
        writer.write_image_data(&data).expect("data");
    }
    writer.finish().expect("end");
    out
}

fn gif_file() -> Vec<u8> {
    let mut out = Vec::new();
    let palette = [0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255];
    let mut encoder = gif::Encoder::new(&mut out, 12, 9, &palette).expect("header");
    encoder.set_repeat(gif::Repeat::Finite(2)).expect("repeat");
    for (index, dispose) in [
        gif::DisposalMethod::Keep,
        gif::DisposalMethod::Previous,
        gif::DisposalMethod::Background,
        gif::DisposalMethod::Any,
    ]
    .into_iter()
    .enumerate()
    {
        let index = index as u16;
        encoder
            .write_frame(&gif::Frame {
                delay: index * 4,
                dispose,
                transparent: Some(0),
                left: index,
                top: index,
                width: 8,
                height: 5,
                interlaced: index % 2 == 1,
                buffer: Cow::Owned((0..40).map(|i| (i / 3 % 4) as u8).collect()),
                ..gif::Frame::default()
            })
            .expect("frame");
    }
    drop(encoder);
    out
}

/// An icon with a bitmap of each depth and a PNG.
fn ico_file(depth: u16) -> Vec<u8> {
    let mut data = Vec::new();
    for word in [40u32, 8, 16, 1 | u32::from(depth) << 16, 0, 0, 0, 0, 0, 0] {
        data.extend(word.to_le_bytes());
    }
    let colors = if depth <= 8 { 4 << depth } else { 0 };
    let line = usize::from(8 * depth).div_ceil(32) * 4;
    data.extend((0..colors + 8 * line + 32).map(|i| (i * 37 / 11) as u8));
    let mut out = vec![0, 0, 1, 0, 2, 0];
    let small = png_file(png::ColorType::Rgba, png::BitDepth::Eight, 1);
    let mut at = 6 + 2 * 16;
    for (side, body) in [(if depth == 24 { 4 } else { 8 }, &data), (6, &small)] {
        out.extend([side, side, 0, 0, 1, 0]);
        out.extend(depth.to_le_bytes());
        out.extend((body.len() as u32).to_le_bytes());
        out.extend((at as u32).to_le_bytes());
        at += body.len();
    }
    out.extend(data);
    out.extend(small);
    out
}

/// The lossless fixture as two frames of an animation.
fn moving_webp() -> Vec<u8> {
    let still = include_bytes!("fixtures/alpha_4x2_lossless.webp");
    let chunk = |kind: &[u8; 4], body: &[u8]| {
        let mut out = kind.to_vec();
        out.extend((body.len() as u32).to_le_bytes());
        out.extend(body);
        out.resize(out.len().next_multiple_of(2), 0);
        out
    };
    let mut body = b"WEBP".to_vec();
    body.extend(chunk(b"VP8X", &[0x12, 0, 0, 0, 3, 0, 0, 1, 0, 0]));
    body.extend(chunk(b"ANIM", &[0, 0, 0, 0, 0, 0]));
    for flags in [0, 3] {
        // Place 0, 0; 4x2 pixels; 50 ms.
        let mut frame = vec![0, 0, 0, 0, 0, 0, 3, 0, 0, 1, 0, 0, 50, 0, 0, flags];
        frame.extend(&still[12..]);
        body.extend(chunk(b"ANMF", &frame));
    }
    chunk(b"RIFF", &body)
}

const SVG: &str = r##"<?xml version="1.0"?><!DOCTYPE svg [<!ENTITY c "red"><!ENTITY d "&c;">]>
<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="40" height="30" viewBox="0 0 20 15" preserveAspectRatio="xMinYMid slice">
<style>.a{fill:&d;stroke:#00f8;stroke-width:2} g > #p{opacity:.5}</style>
<defs><linearGradient id="g" gradientUnits="userSpaceOnUse" x2="20"><stop offset="0" stop-color="red"/><stop offset="50%" stop-color="hsl(120,50%,50%)"/></linearGradient>
<radialGradient id="r" xlink:href="#g" cx=".5" cy=".5" r=".5" fx=".2" spreadMethod="reflect"/>
<pattern id="t" width="4" height="4" patternUnits="userSpaceOnUse" patternTransform="rotate(30)"><rect width="2" height="2"/></pattern>
<clipPath id="c"><circle cx="8" cy="8" r="6"/></clipPath><mask id="m"><rect width="20" height="9" fill="#888"/></mask>
<marker id="k" markerWidth="3" markerHeight="3" refX="1" orient="auto"><path d="M0 0L3 1.5L0 3z"/></marker>
<filter id="f" x="-10%" width="120%"><feGaussianBlur stdDeviation="1 2" result="b"/><feOffset dx="1" in="b"/><feTurbulence baseFrequency=".1" numOctaves="2"/><feMorphology radius="1"/><feColorMatrix values="1 0 0 0 0 0 1 0 0 0 0 0 1 0 0 0 0 0 1 0"/><feConvolveMatrix kernelMatrix="1 0 0 0 1 0 0 0 1"/><feDropShadow dx="1"/><feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge></filter></defs>
<g clip-path="url(#c)" transform="translate(1,2) scale(1.5) skewX(3)"><path id="p" class="a" d="M1 1h8v8q-3 3-6 0c1 1 2 2-3 4s1-1 2 2t3 3A5 4 30 1 0 9 9z" marker-end="url(#k)" stroke-dasharray="1 2"/></g>
<rect width="9" height="9" rx="2" fill="url(#t)" mask="url(#m)"/><use xlink:href="#p" x="3" fill="url(#r)"/><ellipse cx="9" cy="9" rx="3" ry="2" filter="url(#f)"/>
<text x="1 3" y="9" font-size="4" text-anchor="middle">a<tspan dy="1" rotate="20">b</tspan></text><polygon points="1,1 3,4 5,1"/>
<image width="4" height="4" href="data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7"/></svg>"##;

const SVG_WORDS: &[&str] = &[
    "<g>",
    "</g>",
    "<use href=\"#p\"/>",
    "<use xlink:href=\"#q\"/>",
    " id=\"p\"",
    " id=\"q\"",
    "url(#c)",
    "url(#f)",
    "url(#m)",
    "url(#g)",
    " filter=\"url(#f)\"",
    " mask=\"url(#m)\"",
    "&d;",
    "<!ENTITY e \"&d;&d;\">",
    "&e;",
    "<svg>",
    "</svg>",
    " transform=\"scale(1e9)\"",
    "NaN",
    "inf",
    "%",
    "-",
    "e",
    "<pattern id=\"t\" fill=\"url(#t)\">",
    "<tspan>",
    "<![CDATA[",
    "<switch>",
    " stroke-dasharray=\"0.00001\"",
    "M",
    "A",
    "h1e9",
    "z",
    ":not(",
    "{",
    "}",
];

struct NoSources;

impl CanvasSources for NoSources {
    fn element(&mut self, node: u32) -> Option<ElementImage> {
        let image = CanvasImage {
            width: 3,
            height: node.min(3) + 1,
            pixels: vec![200; 12 * (node.min(3) as usize + 1)],
            origin_clean: true,
        };
        (node < 4).then(|| image.into())
    }

    fn surface(&mut self, _handle: u32) -> bool {
        true
    }
}

/// One drawing command of each kind; the format is in `script/src/canvas.js`.
#[derive(Default)]
struct Commands(Vec<u8>);

impl Commands {
    fn bytes(&mut self, bytes: &[u8]) -> &mut Commands {
        self.0.extend(bytes);
        self
    }

    fn numbers(&mut self, numbers: &[f32]) -> &mut Commands {
        for number in numbers {
            self.0.extend(number.to_le_bytes());
        }
        self
    }

    fn word(&mut self, word: u32) -> &mut Commands {
        self.bytes(&word.to_le_bytes())
    }

    fn start(&mut self, code: u8) -> &mut Commands {
        self.bytes(&[code]).numbers(&[1.1, 0.1, 0.0, 0.9, 2.0, 1.0])
    }

    fn style(&mut self, kind: u8) -> &mut Commands {
        self.bytes(&[kind]);
        match kind {
            0 => return self.bytes(&[200, 100, 0, 180]),
            1 => self.numbers(&[0.0, 1.0, 20.0, 9.0]),
            2 => self.numbers(&[9.0, 9.0, 1.0, 12.0, 9.0, 8.0]),
            3 => self.numbers(&[9.0, 9.0, 0.5]),
            // An element, repeated across, moved.
            _ => {
                self.bytes(&[0]).word(2);
                self.bytes(&[1, 1]);
                return self.numbers(&[1.0, 0.0, 0.0, 1.0, 3.0, 2.0]);
            }
        };
        self.word(2).numbers(&[0.2]).bytes(&[255, 0, 0, 255]);
        self.numbers(&[0.9]).bytes(&[0, 0, 255, 100])
    }

    fn line(&mut self) -> &mut Commands {
        self.numbers(&[2.5]).bytes(&[1, 0]).numbers(&[10.0, 0.5]);
        self.word(2).numbers(&[2.0, 1.0])
    }

    /// Shadow, alpha, blend mode and filters.
    fn common(&mut self, blend: u8, full: bool) -> &mut Commands {
        if full {
            self.bytes(&[1, 9, 9, 9, 200]).numbers(&[3.0, 1.0, 2.0]);
        } else {
            self.bytes(&[0]);
        }
        self.numbers(&[0.8]).bytes(&[blend, 2 * u8::from(full)]);
        if full {
            self.numbers(&[8.0, 1.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
            self.numbers(&[9.0, 1.0, 2.0, 1.0, 9.0, 9.0, 9.0, 255.0]);
        }
        self
    }

    fn path(&mut self) -> &mut Commands {
        let mut path = Commands::default();
        path.bytes(&[1]).numbers(&[1.0, 1.0]);
        path.bytes(&[2]).numbers(&[20.0, 3.0]);
        path.bytes(&[3]).numbers(&[25.0, 9.0, 12.0, 20.0]);
        path.bytes(&[4]).numbers(&[9.0, 25.0, 3.0, 15.0, 2.0, 9.0]);
        path.bytes(&[5]);
        self.word(path.0.len() as u32).bytes(&path.0)
    }
}

const STRINGS: [&str; 5] = [
    "bold 12px sans-serif",
    "ab \u{5d0}\u{5d1} c",
    "italic 400px serif\nsmall-caps\nnormal\nauto\ncondensed\n3\n1e30\nde",
    "",
    "e\u{301}\t.",
];

fn commands() -> Vec<Vec<u8>> {
    let mut all = Vec::new();
    for kind in 0..5 {
        let mut c = Commands::default();
        c.bytes(&[1]).start(3).bytes(&[1]).path();
        c.start(4)
            .bytes(&[0])
            .style(kind)
            .common(0, kind == 0)
            .path();
        c.start(5)
            .style(kind)
            .line()
            .common(9 * (kind & 1), false)
            .path();
        c.start(6)
            .style(kind)
            .common(kind, false)
            .numbers(&[1.0, 2.0, 9.0, -5.0]);
        c.start(7)
            .style(kind)
            .line()
            .common(0, false)
            .numbers(&[1.0, 2.0, 9.0, 5.0]);
        c.start(8).numbers(&[1.0, 2.0, 9.0, 5.0]).bytes(&[2]);
        c.start(9).bytes(&[kind & 1]).word(1);
        c.numbers(&[0.0, 0.0, 3.0, 2.0, 5.0, 5.0, 20.0, 9.0])
            .bytes(&[1])
            .common(0, kind == 1);
        c.bytes(&[10])
            .word(-2i32 as u32)
            .word(3)
            .word(3)
            .word(2)
            .word(24)
            .bytes(&[90; 24]);
        c.start(11).style(kind).common(0, kind == 2).word(0).word(1);
        c.numbers(&[3.0, 12.0]).bytes(&[1, 2, 0]).numbers(&[1.0]);
        c.start(12).style(kind).common(0, false).word(2).word(4);
        c.numbers(&[3.0, 12.0])
            .bytes(&[4, 4, 1])
            .numbers(&[0.7])
            .line();
        all.push(c.0);
    }
    all.push(vec![13]);
    all
}

fn draw(ops: &[u8]) -> Option<CanvasImage> {
    let canvas = PaintCanvas::new();
    let handle = canvas.create(32, 24, true)?;
    let strings = STRINGS.map(str::to_owned);
    canvas.dispatch(handle, ops, &strings, &FixedWidthText, &mut NoSources);
    let image = canvas.snapshot(handle);
    assert!(image.is_some(), "the canvas is still there");
    image
}

#[test]
fn the_samples_are_good() {
    for sample in commands().iter().take(5) {
        let cut = &sample[..sample.len() - 1];
        let image = draw(sample).expect("a picture");
        assert!(image.pixels.iter().any(|&v| v != 0));
        // Every command is read to its end: one byte less is noticed.
        assert!(draw(cut).is_some());
    }
    for bytes in [gif_file(), moving_webp()] {
        let image = ImageCodec::new().decode(&bytes, None).expect("a picture");
        assert!(image.animation.is_some());
    }
    for depth in [1, 4, 8, 24, 32] {
        ImageCodec::new()
            .decode(&ico_file(depth), None)
            .expect("an icon");
    }
    ImageCodec::new()
        .decode(SVG.as_bytes(), None)
        .expect("an SVG");
}

/// Sides that add up to infinity ended the drawing with a panic.
#[test]
fn rectangles_beyond_all_numbers_draw_nothing() {
    for code in [6, 7, 8] {
        let mut c = Commands::default();
        c.start(code);
        if code != 8 {
            c.style(0);
        }
        if code == 7 {
            c.line();
        }
        if code != 8 {
            c.common(0, false);
        }
        c.numbers(&[3e38, 0.0, 3e38, 1.0]);
        let image = draw(&c.0).expect("a picture");
        assert!(image.pixels.iter().all(|&v| v == 0));
    }
}

/// Coordinates beyond what a number holds end, too.
#[test]
fn endless_arcs_end() {
    for arc in ["M-1e39 0A5 4 30 1 0 9 9z", "M0 0A1e38 1e38 0 0 0 3e38 3e38"] {
        let svg = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' width='9' height='9'><path d='{arc}'/><circle r='1e39'/></svg>"
        );
        ImageCodec::new()
            .decode(svg.as_bytes(), None)
            .expect("an image");
    }
}

/// The pixels (RGBA) of a 40×40 image, drawn by a thread that decodes pictures.
fn drawn_svg(content: String) -> Vec<u8> {
    let svg =
        format!("<svg xmlns='http://www.w3.org/2000/svg' width='40' height='40'>{content}</svg>");
    std::thread::Builder::new()
        .stack_size(4 << 20)
        .spawn(move || {
            let image = ImageCodec::new().decode(svg.as_bytes(), None);
            let vector = image.expect("an image").vector.expect("a vector image");
            vector.render(40, 40).expect("pixels")
        })
        .unwrap()
        .join()
        .unwrap()
}

/// References that lead to references: each was a call in the one before, and
/// what two of them use is drawn twice.
#[test]
fn references_come_to_an_end() {
    let square = "<rect width='40' height='40'";
    let links = |kind: &str, attributes: &str, content: &dyn Fn(usize) -> String, n: usize| {
        (1..=n)
            .map(|i| {
                let attributes = attributes.replace('#', &format!("#r{}", i + 1));
                format!("<{kind} id='r{i}' {attributes}>{}</{kind}>", content(i + 1))
            })
            .collect::<String>()
    };
    let plain = |_: usize| format!("{square} fill='#fff'/>");
    let size = "width='40' height='40' patternUnits='userSpaceOnUse'";
    let filled = |i: usize| format!("{square} fill='url(#r{i})'/>");
    let twice = |i: usize| filled(i).repeat(2);
    for (content, used) in [
        (links("mask", "mask='url(#)'", &plain, 20_000), "mask"),
        (
            links("clipPath", "clip-path='url(#)'", &plain, 20_000),
            "clip-path",
        ),
        (links("pattern", size, &filled, 20_000), "fill"),
        (links("pattern", size, &twice, 64), "fill"),
    ] {
        drawn_svg(format!("{content}{square} {used}='url(#r1)'/>"));
    }
    // (A short chain is drawn to its end.)
    let content = links("pattern", size, &filled, 20) + &links("pattern", size, &plain, 0);
    let last = format!("<pattern id='r21' {size}>{}</pattern>", plain(0));
    let pixels = drawn_svg(format!("{content}{last}{square} fill='url(#r1)'/>"));
    assert_eq!(pixels, [255; 40 * 40 * 4]);
}

/// Filters whose numbers only make them take longer.
#[test]
fn filters_with_large_numbers_end() {
    let filtered = |filter: &str| {
        drawn_svg(format!(
            "<filter id='f' x='0' y='0' width='40' height='40' filterUnits='userSpaceOnUse' color-interpolation-filters='sRGB'>{filter}</filter>\
             <g filter='url(#f)'><path d='M0 0H40V40H0z' fill='none'/><rect x='10' y='20' width='1' height='1'/></g>"
        ))
    };
    let noise = |n| {
        filtered(&format!(
            "<feTurbulence baseFrequency='.1' numOctaves='{n}'/>"
        ))
    };
    assert_eq!(noise("2000000000"), noise("24"));
    let black = |filter: &str| {
        let pixels = filtered(filter);
        let at = |(x, y): &(usize, usize)| pixels[(y * 40 + x) * 4 + 3] == 255;
        let all = (0..40).flat_map(|y| (0..40).map(move |x| (x, y)));
        let found: Vec<_> = all.filter(at).collect();
        (found.len(), found.first().copied(), found.last().copied())
    };
    let wider = |r: &str| black(&format!("<feMorphology operator='dilate' radius='{r}'/>"));
    assert_eq!(wider("3 2"), (7 * 5, Some((7, 18)), Some((13, 22))));
    assert_eq!(wider("12 1"), (23 * 3, Some((0, 19)), Some((22, 21))));
    let back = "<feMorphology operator='dilate' radius='5'/><feMorphology radius='3'/>";
    assert_eq!(black(back), (25, Some((8, 18)), Some((12, 22))));
    let slow = "<feMorphology operator='dilate' radius='1e6'/>".repeat(2000);
    assert_eq!(black(&slow).0, 1600);
}

/// The BMP files of `fixtures/bitmaps.bin` (see `bitmaps.rs`).
fn bitmaps() -> Vec<Vec<u8>> {
    let mut rest = &include_bytes!("fixtures/bitmaps.bin")[..];
    let mut out = Vec::new();
    while let Some((&name, tail)) = rest.split_first() {
        let tail = &tail[usize::from(name)..];
        let len = usize::from(u16::from_le_bytes([tail[0], tail[1]]));
        let (file, tail) = tail[2..].split_at(len);
        let (w, h) = (usize::from(tail[0]), usize::from(tail[1]));
        if w > 0 && file.starts_with(b"BM") {
            out.push(file.to_vec());
        }
        rest = &tail[2 + w * h * 4..];
    }
    out
}

lumen_damage::checks! {
    png => Check::new([
            png_file(png::ColorType::Rgba, png::BitDepth::Eight, 1),
            png_file(png::ColorType::Indexed, png::BitDepth::Four, 1),
            png_file(png::ColorType::Grayscale, png::BitDepth::One, 1),
            png_file(png::ColorType::Rgb, png::BitDepth::Sixteen, 2),
        ])
        .shape(shape::PNG)
        .words(&["IHDR", "PLTE", "tRNS", "IDAT", "IEND", "acTL", "fdAT", "iCCP", "zTXt"])
        .time(4000)
        .memory(512)
        .run(decode);
    jpeg => Check::new([
            include_bytes!("fixtures/red_8x8.jpg").to_vec(),
            include_bytes!("fixtures/cmyk.jpg").to_vec(),
            include_bytes!("fixtures/ycck.jpg").to_vec(),
            include_bytes!("fixtures/exif6.jpg").to_vec(),
        ])
        .words(&["Exif", "JFIF", "ICC_PROFILE"])
        .time(4000)
        .memory(768)
        .run(decode);
    gif => Check::new([gif_file()]).time(4000).memory(512).run(decode);
    webp => Check::new([
            include_bytes!("fixtures/alpha_4x2_lossless.webp").to_vec(),
            include_bytes!("fixtures/green_8x8_lossy.webp").to_vec(),
            moving_webp(),
        ])
        .shape(shape::RIFF)
        .words(&["VP8X", "VP8L", "VP8 ", "ALPH", "ANMF", "ANIM"])
        .time(4000)
        .memory(512)
        .run(decode);
    avif => Check::new([
            include_bytes!("fixtures/gradient-444-10.avif").to_vec(),
            include_bytes!("fixtures/moving.avif").to_vec(),
        ])
        .shape(shape::BOXES)
        .words(&["grid", "iovl", "av01", "auxl", "dimg", "irot", "clap", "colr", "a1op", "lsel"])
        .time(4000)
        .memory(1024)
        .quick(1000)
        .run(decode);
    // (Every bitmap that is not an error in the list.)
    bmp => Check::new(bitmaps())
        .words(&["BM", "DEBM", "\0\0\u{1}\0"])
        .time(4000)
        .memory(512)
        .quick(4000)
        .run(decode);
    ico => Check::new([1, 4, 8, 24, 32].map(ico_file))
        .time(4000)
        .memory(512)
        .run(decode);
    svg => Check::texts(&[SVG])
        .words(SVG_WORDS)
        .time(4000)
        .memory(256)
        .stack(4096)
        .longest(30_000)
        .quick(400)
        .run(|bytes| {
            // (Not a part of what is measured.)
            lumen_text::system_fonts();
            decode(bytes);
        });
    canvas => Check::new(commands()).time(8000).memory(256).quick(1000).run(|ops| { draw(ops); });
    canvas_hits => Check::new([{
            let mut c = Commands::default();
            c.path();
            c.0.split_off(4)
        }])
        // (A line can have a million dashes.)
        .time(5000)
        .memory(256)
        .quick(200)
        .run(|path| {
            let canvas = PaintCanvas::new();
            for stroke in [false, true] {
                canvas.hit_test(path, &HitTest {
                    stroke,
                    x: 5.0,
                    y: 5.0,
                    rule: 0,
                    transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                    width: 3.0,
                    cap: 1,
                    join: 1,
                    miter: 10.0,
                    dash_offset: 1.0,
                    dash: vec![1.0, 2.0],
                });
            }
        });
}
