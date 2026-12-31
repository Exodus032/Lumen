//! Rasterizer pixel tests on hand-built display lists.

use std::sync::Arc;
use std::time::Instant;

use lumen_common::display::{
    CornerRadii, DecorationLine, DecorationRun, DisplayItem, DisplayList, FrameBufferMut, GlyphRun,
    ImageTiling, RasterParams, Rasterizer,
};
use lumen_common::fakes::FixedWidthText;
use lumen_common::geom::{Edges, Point, Rect, Size};
use lumen_common::image::DecodedImage;
use lumen_common::layout::PositionedGlyph;
use lumen_common::style::{
    AppliedDecoration, BorderStyle, Color, ColorStop, DecorationThickness, Gradient, GradientKind,
    GradientLayer, LayerGeometry, LengthPercentage, LinearDirection, TextDecorationLine,
    TextDecorationStyle, UnderlinePosition,
};
use lumen_common::text::{FontKey, FontMetrics};
use lumen_paint::Painter;

const WHITE: u32 = 0xFF_FF_FF;
const RED: u32 = 0xFF_00_00;
const SENTINEL: u32 = 0x12_34_56;

fn list(items: Vec<DisplayItem>) -> DisplayList {
    DisplayList {
        remote: None,
        gap: None,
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
        fixed_offset: Point::ZERO,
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

/// A filter layer transforms only what is painted inside it: the backdrop
/// under it keeps its colors, and the layer composites over it.
#[test]
fn filter_layer_applies_to_its_content_only() {
    use lumen_common::style::FilterOp;
    let layer = |ops: Vec<FilterOp>| DisplayItem::PushFilter {
        ops: ops.into(),
        bounds: Rect::new(0.0, 0.0, 10.0, 10.0),
    };
    let items = vec![
        rect(0.0, 0.0, 10.0, 10.0, Color::rgb(0, 0, 255)),
        layer(vec![FilterOp::Invert(1.0)]),
        rect(0.0, 0.0, 5.0, 10.0, Color::rgb(255, 0, 0)),
        DisplayItem::PopClip,
        layer(vec![FilterOp::Grayscale(1.0), FilterOp::Opacity(0.5)]),
        rect(0.0, 8.0, 10.0, 2.0, Color::rgb(255, 255, 255)),
        DisplayItem::PopClip,
        rect(9.0, 0.0, 1.0, 1.0, Color::rgb(0, 255, 0)),
    ];
    let buf = render(items, 10, 10);
    // Red inverted to cyan; the blue backdrop untouched beside it.
    assert_eq!(buf.at(2, 2), 0x00_FF_FF);
    assert_eq!(buf.at(7, 2), 0x00_00_FF);
    // Half-transparent white over blue.
    assert_close(buf.at(7, 9), [128, 128, 255], 2);
    // Painting after the layers is unaffected.
    assert_eq!(buf.at(9, 0), 0x00_FF_00);
}

/// `mix-blend-mode` layers blend with the backdrop instead of covering it.
#[test]
fn blend_layers_mix_with_the_backdrop() {
    use lumen_common::style::{BlendMode, FilterOp};
    let layer = |mode, x: f32| DisplayItem::PushFilter {
        ops: vec![FilterOp::Blend(mode)].into(),
        bounds: Rect::new(x, 0.0, 10.0, 10.0),
    };
    let items = vec![
        rect(0.0, 0.0, 50.0, 10.0, Color::rgb(200, 100, 0)),
        layer(BlendMode::Multiply, 0.0),
        rect(0.0, 0.0, 10.0, 10.0, Color::rgb(128, 255, 255)),
        DisplayItem::PopClip,
        layer(BlendMode::Screen, 10.0),
        rect(10.0, 0.0, 10.0, 10.0, Color::rgb(0, 255, 0)),
        DisplayItem::PopClip,
        layer(BlendMode::Luminosity, 20.0),
        rect(20.0, 0.0, 10.0, 10.0, Color::rgb(0, 0, 0)),
        DisplayItem::PopClip,
        layer(BlendMode::PlusLighter, 30.0),
        rect(30.0, 0.0, 10.0, 10.0, Color::rgb(100, 100, 100)),
        DisplayItem::PopClip,
    ];
    let buf = render(items, 50, 10);
    assert_close(buf.at(5, 5), [100, 100, 0], 2);
    assert_close(buf.at(15, 5), [200, 255, 0], 2);
    // Black luminosity keeps no light.
    assert_close(buf.at(25, 5), [0, 0, 0], 2);
    assert_close(buf.at(35, 5), [255, 200, 100], 0);
    // Outside the layers the backdrop stays.
    assert_close(buf.at(45, 5), [200, 100, 0], 0);
}

/// A 0×0 box with a colored top border and transparent side borders paints
/// a downward triangle (the sides join on the corner diagonals).
#[test]
fn css_triangles_from_transparent_side_borders() {
    let items = vec![
        rect(0.0, 0.0, 20.0, 20.0, Color::rgb(255, 255, 255)),
        DisplayItem::Border {
            rect: Rect::new(0.0, 0.0, 20.0, 10.0),
            widths: Edges::new(10.0, 10.0, 0.0, 10.0),
            colors: Edges::new(
                Color::rgb(200, 0, 0),
                Color::TRANSPARENT,
                Color::TRANSPARENT,
                Color::TRANSPARENT,
            ),
            styles: Edges::all(BorderStyle::Solid),
            radii: CornerRadii::ZERO,
        },
    ];
    let buf = render(items, 20, 20);
    // Wide at the top, a point at the bottom middle.
    assert_close(buf.at(10, 1), [200, 0, 0], 2);
    assert_close(buf.at(4, 1), [200, 0, 0], 2);
    assert_close(buf.at(10, 8), [200, 0, 0], 2);
    assert_close(buf.at(2, 8), [255, 255, 255], 0);
    assert_close(buf.at(17, 8), [255, 255, 255], 0);
}

/// A layer drawn through a rotation: a horizontal bar turned a quarter
/// turn about its center paints vertically, outside its own bounds.
#[test]
fn affine_layers_rotate_their_content() {
    use lumen_common::geom::Affine;
    use lumen_common::matrix::Projective;
    use lumen_common::style::FilterOp;
    // A quarter turn clockwise about (20, 20).
    let m = Affine::translate(20.0, 20.0)
        .after(&Affine([0.0, 1.0, -1.0, 0.0, 0.0, 0.0]))
        .after(&Affine::translate(-20.0, -20.0));
    let items = vec![
        rect(0.0, 0.0, 40.0, 40.0, Color::rgb(255, 255, 255)),
        DisplayItem::PushFilter {
            ops: vec![FilterOp::Map(Projective::of_affine(&m))].into(),
            bounds: Rect::new(10.0, 18.0, 20.0, 4.0),
        },
        rect(10.0, 18.0, 20.0, 4.0, Color::rgb(0, 0, 200)),
        DisplayItem::PopClip,
    ];
    let buf = render(items, 40, 40);
    assert_close(buf.at(20, 12), [0, 0, 200], 2);
    assert_close(buf.at(20, 28), [0, 0, 200], 2);
    // The unrotated bar's ends are backdrop again.
    assert_close(buf.at(12, 20), [255, 255, 255], 0);
    assert_close(buf.at(28, 20), [255, 255, 255], 0);
}

/// A layer seen in perspective: the side turned away is narrower, what lies
/// behind the viewer is not drawn, and content outside the target counts
/// when the map brings it in.
#[test]
fn projected_layers_shrink_with_distance() {
    use lumen_common::matrix::Mat4;
    use lumen_common::style::FilterOp;
    let turn = |deg: f64| {
        Mat4::perspective(100.0)
            .after(&Mat4::rotate([0.0, 1.0, 0.0], deg))
            .about(50.0, 50.0, 0.0)
            .plane()
    };
    let draw = |map, bounds: Rect| {
        let items = vec![
            DisplayItem::PushFilter {
                ops: vec![FilterOp::Map(map)].into(),
                bounds,
            },
            rect(
                bounds.x,
                bounds.y,
                bounds.width,
                bounds.height,
                Color::rgb(0, 0, 200),
            ),
            DisplayItem::PopClip,
        ];
        render(items, 100, 100)
    };
    let filled = |buf: &Buf, x: u32| {
        (0..100)
            .filter(|&y| channels(buf.at(x, y))[0] < 128)
            .count()
    };
    let buf = draw(turn(45.0), Rect::new(20.0, 20.0, 60.0, 60.0));
    // The right edge at x = 30·cos 45° goes back: 60 / (1 + 0.212) tall.
    let left = filled(&buf, 25);
    let right = filled(&buf, 66);
    assert!((72..=77).contains(&left), "near side {left}");
    assert!((48..=52).contains(&right), "far side {right}");
    assert_eq!(
        channels(buf.at(69, 50))[0],
        255,
        "ends at 50 + 21.2 / 1.212"
    );
    // Moved in from far outside the target.
    let far = Mat4::translate(-1000.0, 0.0, 0.0)
        .after(&Mat4::rotate([1.0, 0.0, 0.0], 0.0))
        .plane();
    let buf = draw(far, Rect::new(1010.0, 10.0, 20.0, 20.0));
    assert_close(buf.at(20, 20), [0, 0, 200], 0);
    // Turned past the viewer: only the part in front shows, none mirrored.
    let buf = draw(turn(-89.0), Rect::new(50.0, 40.0, 400.0, 20.0));
    assert!(filled(&buf, 20) == 0, "nothing on the other side");
}

/// Mask layers combine by `mask-composite`: `exclude` of a box and the one
/// inside it leaves the frame between them.
#[test]
fn mask_layers_are_composited() {
    use lumen_common::display::{MaskPaint, MaskSource};
    use lumen_common::style::{ColorStop, Gradient, GradientKind, LinearDirection, MaskComposite};
    let layer = |area: Rect, composite| MaskPaint {
        source: MaskSource::Gradient(Arc::new(solid_gradient())),
        tiling: ImageTiling {
            area,
            tile: area,
            repeat_x: true,
            repeat_y: true,
        },
        radii: CornerRadii::ZERO,
        composite,
    };
    fn solid_gradient() -> Gradient {
        let stop = || ColorStop {
            color: Color::BLACK,
            position: None,
        };
        Gradient {
            kind: GradientKind::Linear(LinearDirection::Angle(180.0)),
            stops: vec![stop(), stop()],
            repeating: false,
            hints: Vec::new(),
            interpolation: None,
        }
    }
    let draw = |composite| {
        let layers = [
            layer(Rect::new(20.0, 20.0, 10.0, 10.0), composite),
            layer(Rect::new(10.0, 10.0, 30.0, 30.0), MaskComposite::Add),
        ];
        let buf = render(
            vec![
                DisplayItem::PushMaskLayers {
                    layers: layers.into(),
                },
                rect(0.0, 0.0, 50.0, 50.0, Color::rgb(200, 0, 0)),
                DisplayItem::PopClip,
            ],
            50,
            50,
        );
        [(5, 5), (15, 25), (25, 25)].map(|(x, y)| channels(buf.at(x, y))[1] < 128)
    };
    assert_eq!(draw(MaskComposite::Exclude), [false, true, false]);
    assert_eq!(draw(MaskComposite::Add), [false, true, true]);
    assert_eq!(draw(MaskComposite::Intersect), [false, false, true]);
    assert_eq!(draw(MaskComposite::Subtract), [false, false, false]);

    // The frame of a round box is round inside, too.
    let mut layers = [
        layer(Rect::new(12.0, 12.0, 26.0, 26.0), MaskComposite::Exclude),
        layer(Rect::new(10.0, 10.0, 30.0, 30.0), MaskComposite::Add),
    ];
    layers[0].radii = CornerRadii::uniform(13.0);
    layers[1].radii = CornerRadii::uniform(15.0);
    let buf = render(
        vec![
            DisplayItem::PushMaskLayers {
                layers: layers.into(),
            },
            rect(0.0, 0.0, 50.0, 50.0, Color::rgb(200, 0, 0)),
            DisplayItem::PopClip,
        ],
        50,
        50,
    );
    let red = [(11, 11), (25, 11), (15, 15), (18, 18)];
    let red = red.map(|(x, y)| channels(buf.at(x, y))[1] < 128);
    assert_eq!(red, [false, true, true, false]);
}

/// An SVG filter draws in its region around the box, in the page's px at
/// any scale; a missing one leaves the box as it is.
#[test]
fn svg_filters_run_on_layers() {
    use lumen_common::dom::{Attribute, Document, ElementData, Namespace, NodeData};
    use lumen_common::filter::SvgFilter;
    use lumen_common::style::FilterOp;
    let mut doc = Document::new(lumen_common::Url::parse("https://example.com/").unwrap());
    let mut add = |parent, name: &str, attrs: &[(&str, &str)]| {
        let attrs = attrs.iter().map(|&(n, v)| Attribute::new(n, v)).collect();
        let mut e = ElementData::new(name, attrs);
        e.namespace = Namespace::Svg;
        let n = doc.create_node(NodeData::Element(e));
        doc.append_child(parent, n);
        n
    };
    let region = [("x", "0"), ("y", "0"), ("width", "1.5"), ("height", "1")];
    let f = add(
        lumen_common::dom::NodeId::from_index(0),
        "filter",
        &[&[("id", "f")][..], &region].concat(),
    );
    add(f, "feOffset", &[("dx", "15"), ("dy", "5")]);
    let swap = "0 0 1 0 0  0 1 0 0 0  1 0 0 0 0  0 0 0 1 0";
    add(f, "feColorMatrix", &[("values", swap)]);
    let filter = |url: &str| SvgFilter::find(&doc, &url.into());
    let area = Rect::new(10.0, 10.0, 20.0, 20.0);
    assert!(filter("#g").place(&area, &area).is_none());

    let (placed, drawn) = filter("#f").place(&area, &area).unwrap();
    assert_eq!(drawn, Rect::new(10.0, 10.0, 30.0, 20.0));
    let items = vec![
        DisplayItem::PushFilter {
            ops: vec![FilterOp::Svg(Arc::new(placed))].into(),
            bounds: drawn,
        },
        rect(10.0, 10.0, 20.0, 20.0, Color::rgb(200, 0, 0)),
        DisplayItem::PopClip,
    ];
    let buf = render(items, 50, 50);
    // Moved by (15, 5), cut at the region's right and bottom edges.
    for (x, y, on) in [
        (12, 12, false),
        (24, 20, false),
        (26, 14, false),
        (26, 16, true),
        (39, 29, true),
        (41, 20, false),
        (30, 31, false),
    ] {
        let want = if on { [0, 0, 200] } else { [255; 3] };
        assert_close(buf.at(x, y), want, 1);
    }
}

/// `blur()` spreads the content past its edge; `drop-shadow()` paints a
/// tinted, offset copy of the content's alpha beneath it.
#[test]
fn blur_and_drop_shadow_filters() {
    use lumen_common::style::FilterOp;
    let items = vec![
        DisplayItem::PushFilter {
            ops: vec![FilterOp::Blur(2.0)].into(),
            bounds: Rect::new(0.0, 0.0, 20.0, 20.0),
        },
        rect(5.0, 5.0, 10.0, 10.0, Color::rgb(0, 0, 0)),
        DisplayItem::PopClip,
        DisplayItem::PushFilter {
            ops: vec![FilterOp::DropShadow {
                x: 4.0,
                y: 0.0,
                blur: 0.0,
                color: Color::rgb(255, 0, 0),
            }]
            .into(),
            bounds: Rect::new(20.0, 0.0, 20.0, 20.0),
        },
        rect(22.0, 5.0, 4.0, 4.0, Color::rgb(0, 0, 255)),
        DisplayItem::PopClip,
    ];
    let buf = render(items, 40, 20);
    // Inside stays dark, the edge is gray, far outside stays white.
    assert!(channels(buf.at(10, 10))[0] < 40);
    let edge = channels(buf.at(4, 10))[0];
    assert!(edge > 60 && edge < 230, "blurred edge: {edge}");
    assert_eq!(buf.at(0, 0), WHITE);
    // Content, then its shadow 4px to the right.
    assert_eq!(buf.at(23, 6), 0x00_00_FF);
    assert_eq!(buf.at(28, 6), RED);
    assert_eq!(buf.at(31, 6), WHITE);
}

/// A damage redraw of a sub-rectangle paints viewport-fixed content where
/// a full redraw does (the shell moves `scroll` and `fixed_offset` with
/// the destination).
#[test]
fn partial_redraw_keeps_fixed_content_in_place() {
    let items = vec![
        rect(0.0, 0.0, 100.0, 300.0, Color::rgb(0, 0, 255)),
        DisplayItem::PushFixed,
        rect(10.0, 10.0, 20.0, 20.0, Color::rgb(255, 0, 0)),
        DisplayItem::PopFixed,
    ];
    let scroll = Point::new(0.0, 50.0);
    let painter = Painter::new();
    let mut full = Buf::new(60, 60);
    full.draw(
        &painter,
        &list(items.clone()),
        &RasterParams {
            dest: Rect::new(0.0, 0.0, 60.0, 60.0),
            scroll,
            scale: 1.0,
            fixed_offset: Point::ZERO,
        },
    );
    let mut part = Buf::new(60, 60);
    part.draw(
        &painter,
        &list(items),
        &RasterParams {
            dest: Rect::new(5.0, 5.0, 30.0, 30.0),
            scroll: Point::new(scroll.x + 5.0, scroll.y + 5.0),
            scale: 1.0,
            fixed_offset: Point::new(5.0, 5.0),
        },
    );
    assert_eq!(full.at(15, 15), RED);
    for y in 5..35 {
        for x in 5..35 {
            assert_eq!(part.at(x, y), full.at(x, y), "({x}, {y})");
        }
    }
}

/// `backdrop-filter` blurs what is already painted inside its rect only.
#[test]
fn backdrop_filter_blurs_the_backdrop_in_its_rect() {
    use lumen_common::style::FilterOp;
    let items = vec![
        rect(0.0, 0.0, 20.0, 20.0, Color::rgb(255, 0, 0)),
        rect(20.0, 0.0, 20.0, 20.0, Color::rgb(0, 0, 255)),
        DisplayItem::BackdropFilter {
            rect: Rect::new(10.0, 0.0, 20.0, 10.0),
            radii: CornerRadii::ZERO,
            ops: vec![FilterOp::Blur(3.0)].into(),
        },
    ];
    let buf = render(items, 40, 20);
    // At the color edge inside the rect: mixed.
    let [r, _, b] = channels(buf.at(20, 5));
    assert!(
        r > 40 && b > 40,
        "blurred edge: {:?}",
        channels(buf.at(20, 5))
    );
    // Below the rect: untouched.
    assert_eq!(buf.at(20, 15), 0x00_00_FF);
    assert_eq!(buf.at(19, 15), RED);
}

/// A polygon clip keeps drawing inside the triangle only.
#[test]
fn polygon_clip_limits_drawing() {
    let items = vec![
        DisplayItem::PushClipPolygon {
            points: vec![
                Point::new(0.0, 0.0),
                Point::new(20.0, 0.0),
                Point::new(0.0, 20.0),
            ]
            .into(),
        },
        rect(0.0, 0.0, 20.0, 20.0, Color::rgb(255, 0, 0)),
        DisplayItem::PopClip,
    ];
    let buf = render(items, 20, 20);
    assert_eq!(buf.at(3, 3), RED);
    assert_eq!(buf.at(16, 16), WHITE);
}

/// A gradient mask fades the masked drawing with the gradient's alpha and
/// hides everything outside its tile (a box placed away from the origin, so
/// a misplaced mask shows).
#[test]
fn gradient_mask_fades_and_clips() {
    use lumen_common::style::{ColorStop, Gradient, GradientKind, LinearDirection};
    let tile = Rect::new(10.0, 10.0, 10.0, 20.0);
    let gradient = Gradient {
        kind: GradientKind::Linear(LinearDirection::Angle(180.0)),
        stops: vec![
            ColorStop {
                color: Color::BLACK,
                position: Some(LengthPercentage::Percent(0.5)),
            },
            ColorStop {
                color: Color::TRANSPARENT,
                position: None,
            },
        ],
        repeating: false,
        hints: Vec::new(),
        interpolation: None,
    };
    let items = vec![
        DisplayItem::PushGradientMask {
            gradient: Arc::new(gradient),
            tiling: ImageTiling {
                area: tile,
                tile,
                repeat_x: false,
                repeat_y: false,
            },
        },
        rect(0.0, 0.0, 40.0, 40.0, Color::rgb(255, 0, 0)),
        DisplayItem::PopClip,
    ];
    let buf = render(items, 40, 40);
    assert_eq!(buf.at(15, 12), RED, "opaque half");
    assert_close(buf.at(15, 29), [255, 255, 255], 30);
    assert_eq!(buf.at(5, 12), WHITE, "outside the tile");
    assert_eq!(buf.at(15, 35), WHITE, "below the tile");
}

#[test]
fn scroll_offsets_content() {
    let mut buf = Buf::new(10, 10);
    let p = RasterParams {
        dest: Rect::new(0.0, 0.0, 10.0, 10.0),
        scroll: Point::new(10.0, 20.0),
        scale: 1.0,
        fixed_offset: Point::ZERO,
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
        fixed_offset: Point::ZERO,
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
        fixed_offset: Point::ZERO,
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
        fixed_offset: Point::ZERO,
    };
    buf.draw(&Painter::new(), &list(vec![]), &p);
    assert_eq!(buf.at(1, 1), SENTINEL);
    assert_eq!(buf.at(3, 3), WHITE);
    let p = RasterParams {
        dest: Rect::new(-5.0, -5.0, 3.0, 3.0),
        scroll: Point::ZERO,
        scale: 1.0,
        fixed_offset: Point::ZERO,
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
        cluster: 0,
        x,
        y: 10.0,
    };
    let items = vec![DisplayItem::Glyphs {
        color: Color::rgb(0, 128, 0),
        font_size: 10.0,
        glyphs: vec![glyph('A', 2.0), glyph(' ', 7.0), glyph('B', 12.0)].into(),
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
                cluster: 0,
                x: 0.0,
                y: 10.0,
            }]
            .into(),
        },
        DisplayItem::PopClip,
    ];
    let mut buf = Buf::new(20, 20);
    let p = RasterParams {
        dest: Rect::new(0.0, 0.0, 20.0, 20.0),
        scroll: Point::ZERO,
        scale: 2.0,
        fixed_offset: Point::ZERO,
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
    Arc::new(DecodedImage::raster(2, 2, pixels))
}

#[test]
fn image_is_scaled_to_rect() {
    let items = vec![DisplayItem::Image {
        rect: Rect::new(1.0, 1.0, 8.0, 8.0),
        image: image_2x2(),
        fit: ObjectFit::Fill,
        position: (
            LengthPercentage::Percent(0.5),
            LengthPercentage::Percent(0.5),
        ),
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
            fit: ObjectFit::Fill,
            position: (
                LengthPercentage::Percent(0.5),
                LengthPercentage::Percent(0.5),
            ),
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
    let image = Arc::new(DecodedImage::raster(1, 1, vec![0, 0, 128, 128]));
    let buf = render(
        vec![DisplayItem::Image {
            rect: Rect::new(0.0, 0.0, 2.0, 2.0),
            image,
            fit: ObjectFit::Fill,
            position: (
                LengthPercentage::Percent(0.5),
                LengthPercentage::Percent(0.5),
            ),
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
            fit: ObjectFit::Fill,
            position: (
                LengthPercentage::Percent(0.5),
                LengthPercentage::Percent(0.5),
            ),
            opacity: 0.5,
        },
        // Translucent pixels compound: 0.5 × (128 / 255) over black.
        DisplayItem::Image {
            rect: Rect::new(0.0, 4.0, 4.0, 4.0),
            image: Arc::new(DecodedImage::raster(1, 1, vec![128, 128, 128, 128])),
            fit: ObjectFit::Fill,
            position: (
                LengthPercentage::Percent(0.5),
                LengthPercentage::Percent(0.5),
            ),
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
    assert_eq!(buf.at(0, 5), 0, "the outer half of the groove");
    assert_eq!(buf.at(1, 5), 0x54_54_54, "its inner half");
}

#[test]
fn dashed_and_dotted_borders_have_gaps() {
    for style in [BorderStyle::Dashed, BorderStyle::Dotted] {
        let buf = render(vec![border(2.0, style, [0.0; 4])], 40, 30);
        let top: Vec<u32> = (2..32).map(|x| buf.at(x, 2)).collect();
        // (Its corner is half the left side's, which is black.)
        assert!(![RED, WHITE, 0].contains(&top[0]), "{style:?} mitres");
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

/// Uniform dashed/dotted rounded borders keep their gaps (stroked along
/// the ring's middle) and the rounded corner.
#[test]
fn rounded_dashed_and_dotted_borders_have_gaps() {
    for style in [BorderStyle::Dashed, BorderStyle::Dotted] {
        let buf = render(vec![border(2.0, style, [8.0; 4])], 40, 30);
        assert_eq!(buf.at(2, 2), WHITE, "{style:?} outside the rounded corner");
        let top: Vec<[i32; 3]> = (10..24).map(|x| channels(buf.at(x, 3))).collect();
        assert!(
            top.iter().any(|p| p[0] > 200 && p[1] < 60),
            "{style:?} has ink: {top:?}"
        );
        assert!(
            top.iter().any(|p| p[1] > 200),
            "{style:?} has gaps: {top:?}"
        );
    }
}

fn elliptical(rx: f32, ry: f32) -> CornerRadii {
    CornerRadii([Size::new(rx, ry); 4])
}

#[test]
fn elliptical_corners_follow_the_ellipse() {
    // `border-radius: 20px / 10px` on a 100×50 box.
    let items = vec![DisplayItem::Rect {
        rect: Rect::new(0.0, 0.0, 100.0, 50.0),
        color: Color::rgb(255, 0, 0),
        radii: elliptical(20.0, 10.0),
    }];
    let buf = render(items, 100, 50);
    for x in 0..20u32 {
        // Top edge of the ellipse centred at (20, 10); over one pixel column
        // it runs from `edge(x)` (higher) down to `edge(x + 1)`.
        let edge = |px: f32| {
            let dx = ((20.0 - px) / 20.0).clamp(0.0, 1.0);
            10.0 - 10.0 * (1.0 - dx * dx).sqrt()
        };
        let (lo, hi) = (edge(x as f32 + 1.0), edge(x as f32));
        let above = (lo - 0.25).floor() - 1.0;
        if above >= 0.0 {
            let above = above as u32;
            assert_eq!(
                buf.at(x, above),
                WHITE,
                "unpainted above the curve at ({x}, {above})"
            );
            assert_eq!(
                buf.at(99 - x, 49 - above),
                WHITE,
                "mirrored bottom-right corner"
            );
        }
        let below = ((hi + 0.25).ceil() as u32).min(49);
        assert_eq!(
            buf.at(x, below),
            RED,
            "painted below the curve at ({x}, {below})"
        );
    }
    // A circular 20 px corner would leave these unpainted; the ellipse doesn't.
    assert_eq!(buf.at(6, 4), RED);
    assert_eq!(buf.at(0, 12), RED);
    assert_eq!(buf.at(2, 2), WHITE);
    assert_eq!(buf.at(50, 25), RED);
}

#[test]
fn elliptical_border_ring() {
    let item = DisplayItem::Border {
        rect: Rect::new(0.0, 0.0, 100.0, 50.0),
        widths: Edges::all(4.0),
        colors: Edges::all(Color::rgb(255, 0, 0)),
        styles: Edges::all(BorderStyle::Solid),
        radii: elliptical(40.0, 20.0),
    };
    let buf = render(vec![item], 100, 50);
    assert_eq!(buf.at(1, 1), WHITE, "outside the outer curve");
    assert_eq!(buf.at(50, 1), RED, "top side");
    assert_eq!(buf.at(1, 25), RED, "left side");
    assert_eq!(buf.at(50, 25), WHITE, "interior");
    assert_eq!(buf.at(12, 10), WHITE, "inside the inner curve");
}

fn solid_image(r: u8, g: u8, b: u8) -> Arc<DecodedImage> {
    Arc::new(DecodedImage::raster(1, 1, vec![r, g, b, 255]))
}

#[test]
fn rounded_clip_clips_image_corners() {
    let items = vec![
        DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 40.0, 40.0),
            radii: CornerRadii::uniform(12.0),
        },
        DisplayItem::Image {
            rect: Rect::new(0.0, 0.0, 40.0, 40.0),
            image: solid_image(0, 255, 0),
            fit: ObjectFit::Fill,
            position: (
                LengthPercentage::Percent(0.5),
                LengthPercentage::Percent(0.5),
            ),
            opacity: 1.0,
        },
        DisplayItem::PopClip,
        DisplayItem::Image {
            rect: Rect::new(40.0, 0.0, 10.0, 10.0),
            image: solid_image(0, 0, 255),
            fit: ObjectFit::Fill,
            position: (
                LengthPercentage::Percent(0.5),
                LengthPercentage::Percent(0.5),
            ),
            opacity: 1.0,
        },
    ];
    let buf = render(items, 50, 40);
    let green = 0x00_FF_00;
    for (x, y) in [(0, 0), (1, 1), (39, 0), (38, 38), (0, 39), (2, 1)] {
        assert_eq!(buf.at(x, y), WHITE, "corner pixel ({x}, {y}) clipped");
    }
    for (x, y) in [(20, 20), (20, 0), (0, 20), (39, 20), (20, 39), (5, 5)] {
        assert_eq!(buf.at(x, y), green, "inside ({x}, {y})");
    }
    // Anti-aliased: some edge pixel is a green/white mix.
    let mixed = (0..12).any(|i| {
        let [r, g, b] = channels(buf.at(i, 3));
        g == 255 && r > 0 && r < 255 && r == b
    });
    assert!(mixed, "anti-aliased curve");
    assert_eq!(
        buf.at(40, 0),
        0x00_00_FF,
        "after pop the corner is unclipped"
    );
}

#[test]
fn nested_rounded_and_rectangular_clips() {
    let items = vec![
        DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 40.0, 40.0),
            radii: CornerRadii::uniform(12.0),
        },
        DisplayItem::PushClip {
            rect: Rect::new(20.0, 0.0, 30.0, 40.0),
            radii: CornerRadii::ZERO,
        },
        rect(0.0, 0.0, 50.0, 50.0, Color::rgb(255, 0, 0)),
        // A glyph box (FixedWidthText: 5×8 at 10 px) over the top-right corner.
        DisplayItem::Glyphs {
            color: Color::BLACK,
            font_size: 10.0,
            glyphs: vec![PositionedGlyph {
                font: FontKey(0),
                glyph_id: 'X' as u16,
                cluster: 0,
                x: 35.0,
                y: 8.0,
            }]
            .into(),
        },
        DisplayItem::PopClip,
        // Only the rounded clip again.
        rect(0.0, 45.0, 5.0, 5.0, Color::BLACK),
        DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 20.0, 20.0),
            radii: CornerRadii::uniform(4.0),
        },
        rect(0.0, 0.0, 20.0, 20.0, Color::rgb(0, 0, 255)),
        DisplayItem::PopClip,
        DisplayItem::PopClip,
        rect(45.0, 45.0, 5.0, 5.0, Color::rgb(0, 0, 255)),
    ];
    let buf = render(items, 50, 50);
    assert_eq!(buf.at(10, 20), WHITE, "left of the rectangular clip");
    assert_eq!(buf.at(30, 20), RED, "inside both clips");
    assert_eq!(buf.at(45, 20), WHITE, "right of the rounded clip");
    assert_eq!(buf.at(39, 39), WHITE, "rounded corner");
    assert_eq!(buf.at(39, 0), WHITE, "glyph clipped by the rounded corner");
    assert_eq!(buf.at(36, 4), 0, "glyph inside the clips");
    assert_eq!(buf.at(2, 46), WHITE, "outside the outer rounded clip");
    // Nested rounded clip inside the outer rounded clip: both curves apply.
    assert_eq!(buf.at(2, 2), WHITE, "outer curve cuts the inner clip");
    assert_eq!(buf.at(10, 10), 0x00_00_FF);
    assert_eq!(buf.at(12, 0), 0x00_00_FF, "inside both");
    assert_eq!(buf.at(19, 0), WHITE, "inner curve");
    assert_eq!(buf.at(47, 47), 0x00_00_FF, "all clips popped");
}

#[test]
fn rounded_clip_with_scroll_and_scale() {
    let items = vec![
        DisplayItem::PushClip {
            rect: Rect::new(10.0, 110.0, 20.0, 20.0),
            radii: CornerRadii::uniform(10.0),
        },
        rect(0.0, 100.0, 100.0, 100.0, Color::rgb(255, 0, 0)),
        DisplayItem::PopClip,
    ];
    let mut buf = Buf::new(80, 80);
    let p = RasterParams {
        dest: Rect::new(0.0, 0.0, 80.0, 80.0),
        scroll: Point::new(0.0, 100.0),
        scale: 2.0,
        fixed_offset: Point::ZERO,
    };
    buf.draw(&Painter::new(), &list(items), &p);
    // Device circle: center (40, 40), radius 20.
    assert_eq!(buf.at(40, 40), RED);
    assert_eq!(buf.at(21, 21), WHITE);
    assert_eq!(buf.at(40, 21), RED);
    assert_eq!(buf.at(19, 40), WHITE);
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
            image: Arc::new(DecodedImage::raster(3, 3, vec![0; 4])),
            fit: ObjectFit::Fill,
            position: (
                LengthPercentage::Percent(0.5),
                LengthPercentage::Percent(0.5),
            ),
            opacity: 1.0,
        },
        DisplayItem::Image {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            image: image_2x2(),
            fit: ObjectFit::Fill,
            position: (
                LengthPercentage::Percent(0.5),
                LengthPercentage::Percent(0.5),
            ),
            opacity: 0.0,
        },
        DisplayItem::Image {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            image: image_2x2(),
            fit: ObjectFit::Fill,
            position: (
                LengthPercentage::Percent(0.5),
                LengthPercentage::Percent(0.5),
            ),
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
                cluster: 0,
                x: 1.0,
                y: 9.0,
            }]
            .into(),
        },
        DisplayItem::Image {
            rect: Rect::new(0.0, 0.0, 10.0, 10.0),
            image: image_2x2(),
            fit: ObjectFit::Fill,
            position: (
                LengthPercentage::Percent(0.5),
                LengthPercentage::Percent(0.5),
            ),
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
    // Alternating larger and smaller destinations draw into one buffer.
    for (w, h) in [(8, 8), (8, 8), (4, 6), (12, 3), (8, 8), (3, 12)] {
        let mut buf = Buf::new(w, h);
        buf.draw(&painter, &l, &params(w as f32, h as f32));
        assert_eq!(buf.at(2, 2), RED);
        if w > 3 {
            assert_eq!(buf.at(w - 1, 2), WHITE);
        }
        assert_eq!(buf.at(w - 1, h - 1), WHITE);
    }
    // Many calls at a smaller size trigger the trim and keep working.
    for _ in 0..600 {
        let mut buf = Buf::new(4, 4);
        buf.draw(&painter, &l, &params(4.0, 4.0));
        assert_eq!(buf.at(3, 3), WHITE);
    }
}

#[test]
fn one_painter_for_page_and_chrome_sub_rects() {
    // The shell draws the chrome strip and the page viewport into one window
    // buffer with the same Painter.
    let painter = Painter::new();
    let mut window = Buf::new(30, 30);
    let chrome = list(vec![rect(0.0, 0.0, 30.0, 5.0, Color::rgb(0, 0, 255))]);
    let page = list(vec![
        DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 30.0, 25.0),
            radii: CornerRadii::uniform(6.0),
        },
        rect(0.0, 0.0, 30.0, 25.0, Color::rgb(255, 0, 0)),
        DisplayItem::PopClip,
    ]);
    for _ in 0..3 {
        window.draw(&painter, &chrome, &params(30.0, 5.0));
        window.draw(
            &painter,
            &page,
            &RasterParams {
                dest: Rect::new(0.0, 5.0, 30.0, 25.0),
                scroll: Point::ZERO,
                scale: 1.0,
                fixed_offset: Point::ZERO,
            },
        );
        assert_eq!(window.at(0, 0), 0x00_00_FF);
        assert_eq!(window.at(0, 5), WHITE, "rounded page corner");
        assert_eq!(window.at(15, 15), RED);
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
                cluster: 0,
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
        remote: None,
        gap: None,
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

/// `w × h` alpha-only mask image (premultiplied black) from `alpha(x, y)`.
fn alpha_image(w: u32, h: u32, alpha: impl Fn(u32, u32) -> u8) -> Arc<DecodedImage> {
    let mut pixels = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            pixels.extend_from_slice(&[0, 0, 0, alpha(x, y)]);
        }
    }
    Arc::new(DecodedImage::raster(w, h, pixels))
}

fn tiling(area: Rect, tile: Rect, repeat: bool) -> ImageTiling {
    ImageTiling {
        area,
        tile,
        repeat_x: repeat,
        repeat_y: repeat,
    }
}

#[test]
fn masked_rect_paints_only_where_the_mask_is_opaque() {
    // A 4×4 mask, left half opaque, stretched over a 20×20 solid red box
    // (the Wikipedia icon pattern: `background-color` + `mask-image`).
    let mask = alpha_image(4, 4, |x, _| if x < 2 { 255 } else { 0 });
    let bounds = Rect::new(10.0, 10.0, 20.0, 20.0);
    let items = vec![
        DisplayItem::PushMask {
            image: mask,
            tiling: tiling(bounds, bounds, false),
        },
        rect(10.0, 10.0, 20.0, 20.0, Color::rgb(255, 0, 0)),
        DisplayItem::PopClip,
        rect(40.0, 10.0, 5.0, 5.0, Color::rgb(255, 0, 0)),
    ];
    let buf = render(items, 50, 40);
    for (x, y) in [(10, 10), (14, 20), (17, 29)] {
        assert_eq!(buf.at(x, y), RED, "opaque mask half ({x}, {y})");
    }
    for (x, y) in [(23, 10), (25, 20), (29, 29)] {
        assert_eq!(buf.at(x, y), WHITE, "transparent mask half ({x}, {y})");
    }
    // The bilinear transition stays within the two middle pixels.
    let [_, g, _] = channels(buf.at(20, 20));
    assert!(g > 0 && g < 255, "soft edge at the boundary, got {g}");
    assert_eq!(buf.at(5, 5), WHITE, "outside the masked box");
    assert_eq!(buf.at(42, 12), RED, "after the pop nothing is masked");
}

#[test]
fn mask_no_repeat_limits_to_tile_and_nested_clips_intersect() {
    // A fully opaque 2×2 mask placed as one 10×10 tile in the middle of a
    // 30×30 box, inside a rectangular clip that cuts its right half.
    let mask = alpha_image(2, 2, |_, _| 255);
    let items = vec![
        DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 15.0, 40.0),
            radii: CornerRadii::ZERO,
        },
        DisplayItem::PushMask {
            image: mask,
            tiling: tiling(
                Rect::new(0.0, 0.0, 30.0, 30.0),
                Rect::new(10.0, 10.0, 10.0, 10.0),
                false,
            ),
        },
        rect(0.0, 0.0, 30.0, 30.0, Color::rgb(255, 0, 0)),
        DisplayItem::PopClip,
        DisplayItem::PopClip,
    ];
    let buf = render(items, 30, 30);
    assert_eq!(buf.at(12, 15), RED, "inside tile and clip");
    assert_eq!(buf.at(17, 15), WHITE, "inside tile, outside the clip");
    assert_eq!(buf.at(5, 15), WHITE, "outside the non-repeated tile");
    assert_eq!(buf.at(12, 25), WHITE, "below the tile");
}

#[test]
fn repeated_mask_tiles_and_empty_mask_hides_everything() {
    // 4×1 mask (opaque, opaque, clear, clear) tiled at its own size over
    // 16 px: 2 px stripes, pixel-exact at scale 1.
    let stripes = alpha_image(4, 1, |x, _| if x < 2 { 255 } else { 0 });
    let area = Rect::new(0.0, 0.0, 16.0, 4.0);
    let items = vec![
        DisplayItem::PushMask {
            image: stripes,
            tiling: tiling(area, Rect::new(0.0, 0.0, 4.0, 4.0), true),
        },
        rect(0.0, 0.0, 16.0, 4.0, Color::rgb(255, 0, 0)),
        DisplayItem::PopClip,
        DisplayItem::PushMask {
            image: alpha_image(1, 1, |_, _| 255),
            tiling: tiling(Rect::new(0.0, 5.0, 16.0, 4.0), Rect::ZERO, false),
        },
        rect(0.0, 5.0, 16.0, 4.0, Color::rgb(255, 0, 0)),
        DisplayItem::PopClip,
    ];
    let buf = render(items, 16, 10);
    for k in 0..4 {
        assert_eq!(buf.at(4 * k, 2), RED, "opaque stripe {k}");
        assert_eq!(buf.at(4 * k + 3, 2), WHITE, "transparent stripe {k}");
    }
    assert_eq!(buf.at(8, 7), WHITE, "a mask with an empty tile hides all");
}

#[test]
fn tiled_image_repeats_inside_area() {
    // The 2×2 red/green/blue/white image tiled at its own size over 8×4,
    // and a no-repeat copy drawn once.
    let items = vec![
        DisplayItem::TiledImage {
            image: image_2x2(),
            tiling: tiling(
                Rect::new(0.0, 0.0, 8.0, 4.0),
                Rect::new(0.0, 0.0, 2.0, 2.0),
                true,
            ),
            opacity: 1.0,
        },
        DisplayItem::TiledImage {
            image: image_2x2(),
            tiling: tiling(
                Rect::new(0.0, 6.0, 8.0, 4.0),
                Rect::new(4.0, 6.0, 2.0, 2.0),
                false,
            ),
            opacity: 1.0,
        },
    ];
    let buf = render(items, 8, 10);
    for (x, y) in [(0, 0), (2, 0), (6, 2), (4, 2)] {
        assert_eq!(buf.at(x, y), RED, "tile origin ({x}, {y})");
    }
    assert_eq!(buf.at(3, 1), WHITE);
    assert_eq!(buf.at(7, 2), 0x00_FF_00);
    assert_eq!(buf.at(4, 6), RED, "single tile");
    assert_eq!(buf.at(5, 7), WHITE);
    assert_eq!(buf.at(2, 6), WHITE, "no repeat to the left");
    assert_eq!(buf.at(6, 6), WHITE, "no repeat to the right");
    assert_eq!(buf.at(4, 8), WHITE, "no repeat below");
}

// --- form-control icons (phase 3) -----------------------------------------------

fn icon(x: f32, y: f32, w: f32, h: f32, icon: lumen_common::display::Icon) -> DisplayItem {
    DisplayItem::Icon {
        rect: Rect::new(x, y, w, h),
        icon,
        color: Color::rgb(255, 0, 0),
    }
}

fn scaled(items: Vec<DisplayItem>, w: u32, h: u32, scale: f32) -> Buf {
    let mut buf = Buf::new(w, h);
    let p = RasterParams {
        dest: Rect::new(0.0, 0.0, w as f32, h as f32),
        scroll: Point::ZERO,
        scale,
        fixed_offset: Point::ZERO,
    };
    buf.draw(&Painter::new(), &list(items), &p);
    buf
}

/// Whether `px` is tinted towards red (any coverage of the red icon).
fn reddish(px: u32) -> bool {
    let [r, g, b] = channels(px);
    r > 200 && g < 230 && b < 230
}

#[test]
fn check_icon_covers_the_diagonal_not_the_corner() {
    use lumen_common::display::Icon;
    // A 13 px box at scale 2: a 26 × 26 device-px icon.
    let buf = scaled(vec![icon(0.0, 0.0, 13.0, 13.0, Icon::Check)], 26, 26, 2.0);
    // Pixels centred on the anti-diagonal under the long arm are colored,
    // those just inside the arm fully.
    for x in [12u32, 14, 16, 18] {
        assert!(reddish(buf.at(x, 25 - x)), "({x}, {})", 25 - x);
        assert_close(buf.at(x, 26 - x), [255, 0, 0], 10);
    }
    // The top-left corner stays background.
    for y in 0..7 {
        for x in 0..7 {
            assert_eq!(buf.at(x, y), WHITE, "({x}, {y})");
        }
    }
    // Anti-aliased: some pixels are partially covered.
    assert!(
        buf.pixels
            .iter()
            .any(|&p| reddish(p) && p != RED && p != WHITE),
        "edge pixels blend"
    );
    // Outside the rect nothing is drawn.
    let buf = scaled(vec![icon(2.0, 2.0, 6.0, 6.0, Icon::Check)], 20, 20, 1.0);
    for i in 0..20 {
        assert_eq!(buf.at(i, 0), WHITE);
        assert_eq!(buf.at(0, i), WHITE);
        assert_eq!(buf.at(i, 9), WHITE);
        assert_eq!(buf.at(9, i), WHITE);
    }
}

#[test]
fn dash_icon_is_a_centred_bar() {
    use lumen_common::display::Icon;
    let buf = render(vec![icon(0.0, 0.0, 24.0, 24.0, Icon::Dash)], 24, 24);
    // Bar from x 4.8 to 19.2, y 10 to 14.
    for x in 6..18 {
        assert_eq!(buf.at(x, 11), RED);
        assert_eq!(buf.at(x, 12), RED);
        assert_eq!(buf.at(x, 8), WHITE);
        assert_eq!(buf.at(x, 15), WHITE);
    }
    assert_eq!(buf.at(2, 12), WHITE);
    assert_eq!(buf.at(21, 12), WHITE);
}

#[test]
fn chevron_icon_keeps_aspect_and_centres() {
    use lumen_common::display::Icon;
    // A wide rect: the icon is the centred 16 × 16 square at x 12..28.
    let buf = render(vec![icon(0.0, 0.0, 40.0, 16.0, Icon::ChevronDown)], 40, 16);
    // Apex at (20, 10) in the square's centre column.
    assert!(reddish(buf.at(20, 9)), "apex");
    assert_eq!(buf.at(20, 4), WHITE, "open top");
    // Arms reach up to the square's quarter points.
    assert!(reddish(buf.at(16, 6)) || reddish(buf.at(16, 7)), "left arm");
    assert!(
        reddish(buf.at(24, 6)) || reddish(buf.at(24, 7)),
        "right arm"
    );
    // Nothing outside the square.
    for y in 0..16 {
        for x in (0..11).chain(29..40) {
            assert_eq!(buf.at(x, y), WHITE, "({x}, {y})");
        }
    }
}

#[test]
fn close_icon_is_an_antialiased_x_inside_its_square() {
    use lumen_common::display::Icon;
    // A 20 × 20 square centred in a wide rect: x 10..30.
    let buf = render(vec![icon(0.0, 0.0, 40.0, 20.0, Icon::Close)], 40, 20);
    // Both diagonals are drawn, through the centre and near every corner.
    for (x, y) in [(20, 10), (19, 9), (12, 2), (27, 2), (12, 17), (27, 17)] {
        assert!(reddish(buf.at(x, y)), "({x}, {y})");
    }
    // Open between the arms (top, bottom, left and right middles).
    for (x, y) in [(20, 2), (20, 17), (12, 10), (27, 10)] {
        assert_eq!(buf.at(x, y), WHITE, "({x}, {y})");
    }
    // Anti-aliased diagonals, nothing outside the square.
    assert!(
        buf.pixels
            .iter()
            .any(|&p| reddish(p) && p != RED && p != WHITE),
        "edge pixels blend"
    );
    for y in 0..20 {
        for x in (0..10).chain(30..40) {
            assert_eq!(buf.at(x, y), WHITE, "({x}, {y})");
        }
    }
}

#[test]
fn icon_respects_clip() {
    use lumen_common::display::Icon;
    let items = vec![
        DisplayItem::PushClip {
            rect: Rect::new(0.0, 0.0, 12.0, 24.0),
            radii: CornerRadii::ZERO,
        },
        icon(0.0, 0.0, 24.0, 24.0, Icon::Dash),
        DisplayItem::PopClip,
    ];
    let buf = render(items, 24, 24);
    assert_eq!(buf.at(8, 12), RED);
    assert_eq!(buf.at(16, 12), WHITE);
}

// --- damage redraws ------------------------------------------------------------------

/// The shell redraws only the damaged part of the page (`dest` = the damage
/// rectangle, `scroll` moved with it). Those pixels must equal a full
/// redraw's exactly, also for anti-aliased shapes the damage rectangle cuts
/// (rounded rects, rounded and square borders, rounded and rectangular
/// clips, icons, glyphs) and at fractional scales; nothing outside the
/// damage rectangle may change.
#[test]
fn damage_redraw_matches_full_redraw_exactly() {
    use lumen_common::display::Icon;
    let blue = Color::rgb(20, 90, 200);
    let glyph = |ch: char, x: f32| PositionedGlyph {
        font: FontKey(0),
        glyph_id: ch as u16,
        cluster: 0,
        x,
        y: 40.0,
    };
    let items = vec![
        DisplayItem::Rect {
            rect: Rect::new(6.3, 9.7, 70.4, 30.2),
            color: Color::rgb(230, 240, 250),
            radii: CornerRadii::uniform(13.6),
        },
        DisplayItem::Border {
            rect: Rect::new(6.3, 9.7, 70.4, 30.2),
            widths: Edges::all(0.8),
            colors: Edges::all(blue),
            styles: Edges::all(BorderStyle::Solid),
            radii: CornerRadii::uniform(15.1),
        },
        DisplayItem::Border {
            rect: Rect::new(80.5, 4.25, 30.0, 20.0),
            widths: Edges::all(1.6),
            colors: Edges::all(Color::rgb(200, 40, 40)),
            styles: Edges::all(BorderStyle::Solid),
            radii: CornerRadii::ZERO,
        },
        DisplayItem::PushClip {
            rect: Rect::new(10.5, 45.3, 60.0, 30.0),
            radii: CornerRadii::uniform(9.0),
        },
        DisplayItem::Rect {
            rect: Rect::new(0.0, 40.0, 90.0, 40.0),
            color: Color::rgb(250, 200, 120),
            radii: CornerRadii::uniform(6.5),
        },
        DisplayItem::Glyphs {
            color: Color::rgb(0, 100, 0),
            font_size: 11.0,
            glyphs: vec![glyph('A', 12.3), glyph('B', 19.9), glyph('C', 27.6)].into(),
        },
        DisplayItem::PopClip,
        DisplayItem::PushClip {
            rect: Rect::new(75.0, 30.0, 30.0, 25.0),
            radii: CornerRadii::ZERO,
        },
        DisplayItem::Rect {
            rect: Rect::new(70.2, 35.7, 40.0, 30.0),
            color: blue,
            radii: CornerRadii::uniform(20.0),
        },
        DisplayItem::PopClip,
        DisplayItem::Icon {
            rect: Rect::new(85.3, 58.6, 11.0, 11.0),
            icon: Icon::Close,
            color: Color::rgb(30, 30, 30),
        },
        DisplayItem::BoxShadow {
            rect: Rect::new(20.5, 60.0, 50.0, 20.0),
            radii: CornerRadii::uniform(4.0),
            color: Color::rgba(0, 0, 0, 160),
            offset: Point::new(1.0, 2.0),
            blur: 9.0,
            spread: 1.0,
            inset: false,
        },
    ];
    let list = DisplayList {
        remote: None,
        gap: None,
        items,
        size: Size::new(120.0, 100.0),
        background: Color::WHITE,
    };
    let painter = Painter::new();
    let (w, h) = (200u32, 150u32);
    for scale in [1.0, 1.25, 1.5, 1.75] {
        // The page below a 20-px chrome band, scrolled by a fractional offset.
        let page = Rect::new(0.0, 20.0, w as f32, (h - 20) as f32);
        let scroll = Point::new(0.0, 3.3);
        let mut full = Buf::new(w, h);
        full.draw(
            &painter,
            &list,
            &RasterParams {
                dest: page,
                scroll,
                scale,
                fixed_offset: Point::ZERO,
            },
        );
        for (x, y, dw, dh) in [
            (10, 25, 40, 12),
            (31, 20, 7, 60),
            (0, 40, 200, 3),
            (95, 50, 50, 50),
            (20, 60, 33, 21),
            (100, 21, 13, 37),
            (140, 70, 30, 30),
        ] {
            let mut part = Buf {
                width: w,
                height: h,
                pixels: full.pixels.clone(),
            };
            for yy in y..y + dh {
                for xx in x..x + dw {
                    part.pixels[(yy * w + xx) as usize] = SENTINEL;
                }
            }
            part.draw(
                &painter,
                &list,
                &RasterParams {
                    dest: Rect::new(x as f32, y as f32, dw as f32, dh as f32),
                    scroll: Point::new(
                        scroll.x + (x as f32 - page.x) / scale,
                        scroll.y + (y as f32 - page.y) / scale,
                    ),
                    scale,
                    fixed_offset: Point::ZERO,
                },
            );
            let diffs: Vec<(u32, u32, u32, u32)> = (0..h)
                .flat_map(|py| (0..w).map(move |px| (px, py)))
                .filter(|&(px, py)| part.at(px, py) != full.at(px, py))
                .map(|(px, py)| (px, py, full.at(px, py), part.at(px, py)))
                .take(8)
                .collect();
            assert!(
                diffs.is_empty(),
                "scale {scale}, damage ({x}, {y}, {dw}×{dh}): (x, y, full, part) {diffs:x?}"
            );
        }
    }
}

#[test]
fn fixed_content_ignores_the_scroll_offset() {
    let mut buf = Buf::new(10, 10);
    let p = RasterParams {
        dest: Rect::new(0.0, 0.0, 10.0, 10.0),
        scroll: Point::new(0.0, 20.0),
        scale: 1.0,
        fixed_offset: Point::ZERO,
    };
    buf.draw(
        &Painter::new(),
        &list(vec![
            // Fixed at viewport (5, 0): without the marker the scroll would
            // move it off the top (y = -20).
            DisplayItem::PushFixed,
            rect(5.0, 0.0, 2.0, 2.0, Color::rgb(255, 0, 0)),
            DisplayItem::PopFixed,
            // In flow at content (0, 20), i.e. viewport (0, 0) after scroll.
            rect(0.0, 20.0, 2.0, 2.0, Color::rgb(0, 0, 255)),
        ]),
        &p,
    );
    assert_eq!(buf.at(5, 0), RED, "fixed content stays at the viewport");
    assert_eq!(buf.at(6, 1), RED);
    assert_eq!(buf.at(0, 0), 0x00_00_FF, "other content scrolls");
    assert_eq!(buf.at(7, 2), WHITE);
}

#[test]
fn outer_shadow_paints_below_the_background() {
    let buf = render(
        vec![
            DisplayItem::BoxShadow {
                rect: Rect::new(20.0, 20.0, 40.0, 40.0),
                radii: CornerRadii::ZERO,
                color: Color::rgba(0, 0, 0, 128),
                offset: Point::new(10.0, 0.0),
                blur: 0.0,
                spread: 0.0,
                inset: false,
            },
            rect(20.0, 20.0, 40.0, 40.0, Color::WHITE),
        ],
        100,
        100,
    );
    assert_eq!(buf.at(30, 40), WHITE, "background covers the shadow");
    let outside = channels(buf.at(65, 40));
    assert!(
        outside.iter().all(|&c| (100..250).contains(&c)),
        "the half-transparent shadow shows beside the box: {outside:?}"
    );
}

#[test]
fn outer_shadow_is_clipped_to_outside_the_border_box() {
    // A transparent element with `box-shadow: -2px 0 0` shows only the 2 px
    // strip left of its border box (Chrome clips the shadow under it).
    let buf = render(
        vec![DisplayItem::BoxShadow {
            rect: Rect::new(20.0, 20.0, 40.0, 40.0),
            radii: CornerRadii::ZERO,
            color: Color::BLACK,
            offset: Point::new(-2.0, 0.0),
            blur: 0.0,
            spread: 0.0,
            inset: false,
        }],
        100,
        100,
    );
    assert_eq!(buf.at(19, 40), 0x00_00_00, "the shadow strip is visible");
    assert_eq!(buf.at(40, 40), WHITE, "nothing shows under the border box");
    assert_eq!(buf.at(62, 40), WHITE, "and nothing outside the shadow");
}

#[test]
fn inset_shadow_paints_above_the_background() {
    let buf = render(
        vec![
            rect(20.0, 20.0, 40.0, 40.0, Color::WHITE),
            DisplayItem::BoxShadow {
                rect: Rect::new(20.0, 20.0, 40.0, 40.0),
                radii: CornerRadii::ZERO,
                color: Color::BLACK,
                offset: Point::ZERO,
                blur: 0.0,
                spread: 8.0,
                inset: true,
            },
        ],
        100,
        100,
    );
    assert_eq!(buf.at(22, 40), 0x00_00_00, "inset shadow ring is inside");
    assert_eq!(buf.at(40, 40), WHITE, "the hole stays background");
}

#[test]
fn shadow_blur_fades_out() {
    let buf = render(
        vec![DisplayItem::BoxShadow {
            rect: Rect::new(30.0, 30.0, 40.0, 40.0),
            radii: CornerRadii::ZERO,
            color: Color::BLACK,
            offset: Point::ZERO,
            blur: 10.0,
            spread: 0.0,
            inset: false,
        }],
        100,
        100,
    );
    assert_eq!(
        buf.at(50, 50),
        WHITE,
        "an outer shadow is clipped under the border box"
    );
    assert_eq!(buf.at(95, 95), WHITE, "blur fades to the canvas");
    let edge = channels(buf.at(26, 50));
    assert!(
        edge.iter().all(|&c| (40..240).contains(&c)),
        "the blurred edge is a partial coverage: {edge:?}"
    );
}

fn gradient_layer(kind: GradientKind) -> Arc<GradientLayer> {
    Arc::new(GradientLayer {
        gradient: Gradient {
            kind,
            stops: vec![
                ColorStop {
                    color: Color::rgb(255, 0, 0),
                    position: None,
                },
                ColorStop {
                    color: Color::rgb(0, 0, 255),
                    position: None,
                },
            ],
            repeating: false,
            hints: Vec::new(),
            interpolation: None,
        },
        geometry: LayerGeometry::INITIAL,
        urls_above: 0,
    })
}

#[test]
fn linear_gradient_interpolates_across_the_box() {
    let tile = Rect::new(20.0, 20.0, 60.0, 40.0);
    let buf = render(
        vec![DisplayItem::Gradient {
            tiling: ImageTiling {
                area: tile,
                tile,
                repeat_x: false,
                repeat_y: false,
            },
            layer: gradient_layer(GradientKind::Linear(LinearDirection::Angle(90.0))),
            opacity: 1.0,
        }],
        100,
        100,
    );
    let left = channels(buf.at(22, 40));
    let right = channels(buf.at(78, 40));
    assert!(left[0] > 200 && left[2] < 60, "left is red: {left:?}");
    assert!(right[2] > 200 && right[0] < 60, "right is blue: {right:?}");
    assert_eq!(buf.at(5, 5), WHITE, "outside the layer is untouched");
}

/// `conic-gradient()` turns clockwise from the top; a tile smaller than the
/// area repeats (the checkerboard idiom) with hard stops kept sharp.
#[test]
fn conic_gradients_sweep_and_tile() {
    const BLUE: u32 = 0x00_00_FF;
    let stop = |color, turn: f32| ColorStop {
        color,
        position: Some(LengthPercentage::Percent(turn)),
    };
    let (red, blue) = (Color::rgb(255, 0, 0), Color::rgb(0, 0, 255));
    let conic = |from: f32, tile: f32| DisplayItem::Gradient {
        tiling: ImageTiling {
            area: Rect::new(0.0, 0.0, 40.0, 40.0),
            tile: Rect::new(0.0, 0.0, tile, tile),
            repeat_x: true,
            repeat_y: true,
        },
        layer: Arc::new(GradientLayer {
            gradient: Gradient {
                kind: GradientKind::Conic {
                    from,
                    position_x: LengthPercentage::Percent(0.5),
                    position_y: LengthPercentage::Percent(0.5),
                },
                stops: vec![
                    stop(red, 0.0),
                    stop(red, 0.25),
                    stop(blue, 0.25),
                    stop(blue, 0.5),
                ],
                repeating: true,
                hints: Vec::new(),
                interpolation: None,
            },
            geometry: LayerGeometry::INITIAL,
            urls_above: 0,
        }),
        opacity: 1.0,
    };
    // The four quadrants of a tile, clockwise from the top right.
    let quadrants = |buf: &Buf, x: u32, y: u32, d: u32| {
        [(x + d, y), (x + d, y + d), (x, y + d), (x, y)].map(|(x, y)| buf.at(x, y))
    };
    let buf = render(vec![conic(0.0, 40.0)], 40, 40);
    assert_eq!(quadrants(&buf, 8, 8, 24), [RED, BLUE, RED, BLUE]);
    let buf = render(vec![conic(90.0, 40.0)], 40, 40);
    assert_eq!(quadrants(&buf, 8, 8, 24), [BLUE, RED, BLUE, RED]);
    let buf = render(vec![conic(0.0, 20.0)], 40, 40);
    for (x, y) in [(5, 5), (25, 5), (5, 25), (25, 25)] {
        assert_eq!(quadrants(&buf, x, y, 10), [RED, BLUE, RED, BLUE]);
    }
}

/// The default ending ellipse passes through the farthest corner: its radii
/// are √2 times the half sizes of the box.
#[test]
fn radial_ellipse_reaches_the_corner() {
    let r = Rect::new(0.0, 0.0, 100.0, 50.0);
    let layer = gradient_layer(GradientKind::Radial {
        shape: lumen_common::style::RadialShape::Ellipse,
        size: lumen_common::style::RadialSize::FarthestCorner,
        position_x: LengthPercentage::Percent(0.5),
        position_y: LengthPercentage::Percent(0.5),
    });
    let item = DisplayItem::Gradient {
        tiling: ImageTiling {
            area: r,
            tile: r,
            repeat_x: false,
            repeat_y: false,
        },
        layer,
        opacity: 1.0,
    };
    let buf = render(vec![item], 100, 50);
    // 1/√2 of the way at the middle of each side, all of it in the corners.
    for (x, y) in [(99, 25), (0, 25), (50, 0), (50, 49)] {
        assert_close(buf.at(x, y), [75, 0, 180], 4);
    }
    assert_close(buf.at(99, 49), [3, 0, 252], 4);
}

/// A gradient with a size of its own is stretched into its tile as an image
/// (`border-image` parts): a conic boundary at 45° follows the diagonal.
#[test]
fn sized_gradient_stretches_into_its_tile() {
    let stop = |color, turn: f32| ColorStop {
        color,
        position: Some(LengthPercentage::Percent(turn)),
    };
    let (red, blue) = (Color::rgb(255, 0, 0), Color::rgb(0, 0, 255));
    let px = lumen_common::style::LengthPercentageAuto::Px;
    let layer = Arc::new(GradientLayer {
        gradient: Gradient {
            kind: GradientKind::Conic {
                from: 0.0,
                position_x: LengthPercentage::Percent(0.0),
                position_y: LengthPercentage::Percent(1.0),
            },
            stops: vec![stop(red, 0.125), stop(blue, 0.125)],
            repeating: false,
            hints: Vec::new(),
            interpolation: None,
        },
        geometry: LayerGeometry {
            size: lumen_common::style::LayerSize::Explicit(px(20.0), px(20.0)),
            ..LayerGeometry::INITIAL
        },
        urls_above: 0,
    });
    let r = Rect::new(0.0, 0.0, 80.0, 20.0);
    let item = DisplayItem::Gradient {
        tiling: ImageTiling {
            area: r,
            tile: r,
            repeat_x: false,
            repeat_y: false,
        },
        layer,
        opacity: 1.0,
    };
    let buf = render(vec![item], 80, 20);
    assert_eq!(buf.at(30, 10), RED, "above the diagonal");
    assert_eq!(buf.at(50, 10), 0x00_00_FF, "below the diagonal");
}

/// An underline of `style` for a 20px run at x 10..50 with its baseline at 30.
fn decoration(style: TextDecorationStyle, tweak: impl FnOnce(&mut DecorationRun)) -> DisplayItem {
    let mut run = DecorationRun {
        line: DecorationLine::Underline,
        deco: AppliedDecoration {
            line: TextDecorationLine {
                underline: true,
                overline: false,
                line_through: false,
            },
            style,
            color: Color::BLACK,
            thickness: DecorationThickness::Auto,
            underline_offset: None,
            underline_position: UnderlinePosition::Auto,
            skip_ink: false,
            font_size: 20.0,
        },
        color: Color::BLACK,
        x: 10.0,
        width: 40.0,
        baseline: 30.0,
        metrics: FontMetrics {
            ascent: 18.0,
            descent: 4.0,
            line_gap: 0.0,
            x_height: 10.0,
            cap_height: 14.0,
            underline_offset: 2.0,
            underline_thickness: 1.0,
        },
        skip: None,
    };
    tweak(&mut run);
    DisplayItem::Decoration(Arc::new(run))
}

/// Rows of column `x` with ink.
fn ink_rows(buf: &Buf, x: u32) -> Vec<u32> {
    (0..buf.height).filter(|&y| buf.at(x, y) != WHITE).collect()
}

/// Columns of row `y` with ink, as `start..end` runs.
fn ink_columns(buf: &Buf, y: u32) -> Vec<(u32, u32)> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for x in (0..buf.width).filter(|&x| buf.at(x, y) != WHITE) {
        match runs.last_mut() {
            Some(last) if last.1 == x => last.1 = x + 1,
            _ => runs.push((x, x + 1)),
        }
    }
    runs
}

/// The pixel rows Chrome paints for 20px text: a tenth of the font size
/// thick, half of that below the baseline, double lines a pixel apart.
#[test]
fn decoration_lines_land_on_chromes_rows() {
    use TextDecorationStyle::{Double, Solid};
    let rows = |style, tweak: &dyn Fn(&mut DecorationRun)| {
        ink_rows(&render(vec![decoration(style, tweak)], 60, 50), 30)
    };
    assert_eq!(rows(Solid, &|_| {}), [31, 32]);
    assert_eq!(rows(Double, &|_| {}), [31, 32, 34, 35]);
    let offset_and_thickness = |r: &mut DecorationRun| {
        r.deco.underline_offset = Some(LengthPercentage::Px(5.0));
        r.deco.thickness = DecorationThickness::Length(LengthPercentage::Px(3.0));
    };
    assert_eq!(rows(Solid, &offset_and_thickness), [35, 36, 37]);
    let under = |r: &mut DecorationRun| r.deco.underline_position = UnderlinePosition::Under;
    assert_eq!(rows(Solid, &under), [35, 36], "below the descent");
    let over = |r: &mut DecorationRun| r.line = DecorationLine::Overline;
    assert_eq!(rows(Solid, &over), [10, 11]);
    let through = |r: &mut DecorationRun| r.line = DecorationLine::LineThrough;
    assert_eq!(rows(Solid, &through), [23, 24]);
}

/// Dashes start and end with a whole one; waves repeat with their period.
#[test]
fn patterned_decorations_repeat_along_the_line() {
    let draw = |style| render(vec![decoration(style, |_| {})], 60, 50);
    let dashes = ink_columns(&draw(TextDecorationStyle::Dashed), 31);
    assert!(dashes.len() > 2, "{dashes:?}");
    assert_eq!((dashes[0].0, dashes.last().unwrap().1), (10, 50));
    // Dots as wide as their gaps, on whole pixels.
    let dots = ink_columns(&draw(TextDecorationStyle::Dotted), 31);
    let expected: Vec<_> = (10..50).step_by(4).map(|x| (x, x + 2)).collect();
    assert_eq!(dots, expected);

    let wave = draw(TextDecorationStyle::Wavy);
    let tops: Vec<u32> = (10..50).map(|x| ink_rows(&wave, x)[0]).collect();
    // The period at thickness 2 is 11px; its ends are half a wave apart.
    assert_eq!(tops[2..13], tops[13..24], "{tops:?}");
    assert_eq!((tops[13], tops[18]), (35, 31), "{tops:?}");
}

/// `text-decoration-skip-ink`: the line breaks around ink it crosses.
#[test]
fn underline_skips_the_ink_it_crosses() {
    let draw = |offset: f32| {
        // A solid 10px wide glyph standing on the baseline.
        let item = decoration(TextDecorationStyle::Solid, |r| {
            r.deco.underline_offset = Some(LengthPercentage::Px(offset));
            r.skip = Some(GlyphRun {
                font_size: 20.0,
                glyphs: vec![PositionedGlyph {
                    font: FontKey(0),
                    glyph_id: 'a' as u16,
                    cluster: 0,
                    x: 26.0,
                    y: 30.0,
                }],
            });
        });
        ink_columns(&render(vec![item], 60, 50), (30.0 + offset) as u32)
    };
    // One line thickness of space on both sides of the ink.
    assert_eq!(draw(-5.0), [(10, 24), (38, 50)]);
    assert_eq!(draw(3.0), [(10, 50)], "nothing to skip below the ink");
}

#[test]
fn radial_gradient_paints_a_center() {
    let tile = Rect::new(20.0, 20.0, 60.0, 60.0);
    let buf = render(
        vec![DisplayItem::Gradient {
            tiling: ImageTiling {
                area: tile,
                tile,
                repeat_x: false,
                repeat_y: false,
            },
            layer: gradient_layer(GradientKind::Radial {
                shape: lumen_common::style::RadialShape::Circle,
                size: lumen_common::style::RadialSize::FarthestCorner,
                position_x: lumen_common::style::LengthPercentage::Percent(0.5),
                position_y: lumen_common::style::LengthPercentage::Percent(0.5),
            }),
            opacity: 1.0,
        }],
        100,
        100,
    );
    let center = channels(buf.at(50, 50));
    let corner = channels(buf.at(78, 78));
    assert!(
        center[0] > 200 && center[2] < 80,
        "center is red: {center:?}"
    );
    assert!(
        corner[2] > 200 && corner[0] < 80,
        "corner is blue: {corner:?}"
    );
}

// --- media (video) items ---------------------------------------------------

use lumen_common::fakes::StillSurface;
use lumen_common::media::{ControlsBar, ControlsState, MediaPart, VideoSurfaceRef};
use lumen_common::style::ObjectFit;

fn video(
    rect: Rect,
    surface: VideoSurfaceRef,
    poster: Option<Arc<DecodedImage>>,
    fit: ObjectFit,
    controls: ControlsBar,
) -> DisplayItem {
    DisplayItem::Video {
        rect,
        surface,
        poster,
        fit,
        position: (
            LengthPercentage::Percent(0.5),
            LengthPercentage::Percent(0.5),
        ),
        opacity: 1.0,
        controls,
    }
}

/// Asking wakes the decoder of a video.
#[test]
fn videos_outside_the_drawn_area_are_not_asked_for_their_frame() {
    let frame = Arc::new(DecodedImage::raster(1, 1, vec![255, 0, 0, 255]));
    let surface = || Arc::new(StillSurface::new(Some(frame.clone()), Some((1, 1))));
    let (seen, below) = (surface(), surface());
    let at = |y: f32, surface: &Arc<StillSurface>| {
        video(
            Rect::new(0.0, y, 4.0, 4.0),
            VideoSurfaceRef(surface.clone()),
            None,
            ObjectFit::Contain,
            ControlsBar::None,
        )
    };
    render(vec![at(0.0, &seen), at(5000.0, &below)], 8, 8);
    let asked = |s: &StillSurface| s.asked.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!((asked(&seen), asked(&below)), (1, 0));
}

#[test]
fn video_contain_letterboxes_the_frame() {
    let frame = Arc::new(DecodedImage::raster(
        2,
        1,
        vec![255, 0, 0, 255, 0, 0, 255, 255],
    ));
    let surface = StillSurface::new(Some(frame), Some((2, 1))).shared();
    let buf = render(
        vec![video(
            Rect::new(0.0, 0.0, 100.0, 100.0),
            surface,
            None,
            ObjectFit::Contain,
            ControlsBar::None,
        )],
        100,
        100,
    );
    // 2:1 into 100×100 → 100×50 centred: rows 25..75.
    assert_eq!(buf.at(10, 10), WHITE, "top letterbox");
    assert_eq!(buf.at(90, 90), WHITE, "bottom letterbox");
    assert_close(buf.at(10, 50), [255, 0, 0], 2);
    assert_close(buf.at(90, 50), [0, 0, 255], 2);
    assert_close(buf.at(10, 27), [255, 0, 0], 2);
}

/// A decoded first frame does not take the poster away; playing does.
#[test]
fn the_poster_covers_the_frames_of_an_untouched_video() {
    let shown = |untouched| {
        let mut still = StillSurface::new(Some(solid_image(0, 0, 200)), Some((100, 100)));
        still.untouched = untouched;
        let item = video(
            Rect::new(0.0, 0.0, 100.0, 100.0),
            still.shared(),
            Some(solid_image(0, 200, 0)),
            ObjectFit::Fill,
            ControlsBar::None,
        );
        render(vec![item], 100, 100).at(50, 50)
    };
    assert_close(shown(true), [0, 200, 0], 2);
    assert_close(shown(false), [0, 0, 200], 2);
}

#[test]
fn video_uses_the_poster_before_the_first_frame() {
    let poster = solid_image(0, 200, 0);
    let surface = StillSurface::new(None, Some((100, 100))).shared();
    let buf = render(
        vec![video(
            Rect::new(0.0, 0.0, 100.0, 100.0),
            surface,
            Some(poster),
            ObjectFit::Contain,
            ControlsBar::None,
        )],
        100,
        100,
    );
    assert_close(buf.at(50, 50), [0, 200, 0], 2);
    assert_close(buf.at(2, 2), [0, 200, 0], 2);
}

#[test]
fn video_without_frame_or_poster_draws_nothing() {
    let surface = StillSurface::new(None, None).shared();
    let buf = render(
        vec![video(
            Rect::new(0.0, 0.0, 100.0, 100.0),
            surface,
            None,
            ObjectFit::Contain,
            ControlsBar::None,
        )],
        100,
        100,
    );
    assert_eq!(buf.at(50, 50), WHITE);
}

#[test]
fn video_controls_draw_the_bottom_bar() {
    let mut still = StillSurface::new(None, Some((2, 1)));
    still.state = ControlsState {
        paused: true,
        muted: false,
        position: 1.0,
        duration: 4.0,
        ..ControlsState::default()
    };
    let surface = still.shared();
    let buf = render(
        vec![video(
            Rect::new(0.0, 0.0, 100.0, 100.0),
            surface,
            None,
            ObjectFit::Contain,
            ControlsBar::VIDEO,
        )],
        100,
        100,
    );
    // The bar covers the bottom CONTROLS_HEIGHT (36) px with 50% black over
    // white: about (105, 105, 105).
    assert_eq!(buf.at(5, 5), WHITE, "above the bar");
    let bar = channels(buf.at(50, 95));
    assert!(
        bar.iter().all(|&c| (90..=130).contains(&c)),
        "bar is a translucent black: {bar:?}"
    );
    // The progress track is painted brighter inside the bar.
    let track = channels(buf.at(48, 82));
    assert!(
        track.iter().all(|&c| c > 130),
        "played part of the track is lighter: {track:?}"
    );
}

/// The control with the keyboard focus has a ring, the others none.
#[test]
fn video_controls_ring_the_focused_part() {
    let bar = |focused| {
        let mut still = StillSurface::new(None, None);
        still.state = ControlsState {
            focused,
            ..ControlsState::default()
        };
        let rect = Rect::new(0.0, 0.0, 300.0, 36.0);
        let item = video(
            rect,
            still.shared(),
            None,
            ObjectFit::Contain,
            ControlsBar::VIDEO,
        );
        render(vec![item], 300, 36)
    };
    // Just inside the top left corners of the play and mute buttons.
    let (plain, play, mute) = (
        bar(None),
        bar(Some(MediaPart::Play)),
        bar(Some(MediaPart::Mute)),
    );
    let bright = |c: u32| channels(c).iter().all(|&c| c > 200);
    assert!(!bright(plain.at(3, 3)) && !bright(plain.at(231, 3)));
    assert!(bright(play.at(3, 3)) && !bright(play.at(231, 3)));
    assert!(!bright(mute.at(3, 3)) && bright(mute.at(231, 3)));
}

// --- image object-fit ------------------------------------------------------

fn fit_image(
    rect: Rect,
    image: Arc<DecodedImage>,
    fit: ObjectFit,
    position: (f32, f32),
) -> DisplayItem {
    DisplayItem::Image {
        rect,
        image,
        fit,
        position: (
            LengthPercentage::Percent(position.0),
            LengthPercentage::Percent(position.1),
        ),
        opacity: 1.0,
    }
}

#[test]
fn image_object_fit_contain_letterboxes() {
    let buf = render(
        vec![fit_image(
            Rect::new(0.0, 0.0, 100.0, 50.0),
            image_2x2(),
            ObjectFit::Contain,
            (0.5, 0.5),
        )],
        100,
        50,
    );
    // Square image in a 2:1 box → 50×50 centred; sides stay canvas white.
    assert_eq!(buf.at(10, 25), WHITE);
    assert_eq!(buf.at(90, 25), WHITE);
    assert_ne!(buf.at(50, 25), WHITE);
    assert_ne!(buf.at(28, 25), WHITE);
}

#[test]
fn image_object_fit_cover_crops() {
    let buf = render(
        vec![fit_image(
            Rect::new(0.0, 0.0, 100.0, 50.0),
            image_2x2(),
            ObjectFit::Cover,
            (0.5, 0.5),
        )],
        100,
        50,
    );
    // 100×100 scaled image centred vertically: no letterbox remains.
    for (x, y) in [(2, 2), (97, 2), (2, 47), (97, 47), (50, 25)] {
        assert_ne!(buf.at(x, y), WHITE, "cover fills ({x}, {y})");
    }
}

#[test]
fn image_object_fit_none_is_centred_at_natural_size() {
    let buf = render(
        vec![fit_image(
            Rect::new(0.0, 0.0, 100.0, 100.0),
            image_2x2(),
            ObjectFit::None,
            (0.5, 0.5),
        )],
        100,
        100,
    );
    assert_eq!(buf.at(10, 10), WHITE);
    assert_eq!(buf.at(90, 90), WHITE);
    assert_ne!(buf.at(49, 49), WHITE);
    assert_ne!(buf.at(50, 49), WHITE);
}

#[test]
fn image_object_position_percentages_place_the_fitted_box() {
    let rect = Rect::new(0.0, 0.0, 100.0, 50.0);
    let left = render(
        vec![fit_image(rect, image_2x2(), ObjectFit::Contain, (0.0, 0.0))],
        100,
        50,
    );
    assert_ne!(left.at(10, 25), WHITE, "0% anchors the tile left");
    assert_eq!(left.at(60, 25), WHITE);

    let right = render(
        vec![fit_image(rect, image_2x2(), ObjectFit::Contain, (1.0, 1.0))],
        100,
        50,
    );
    assert_eq!(right.at(10, 25), WHITE);
    assert_ne!(right.at(90, 25), WHITE, "100% anchors the tile right");
}

// --- videos drawn by their surface -----------------------------------------------------

/// A surface that draws its picture itself, a color that depends on where in
/// the picture a pixel is; it also makes an image of that.
struct Straight {
    size: (u32, u32),
    /// Its last `draw` was in the order of the window.
    window: std::sync::atomic::AtomicBool,
    drawn: std::sync::atomic::AtomicU64,
    /// Images it had to make.
    images: std::sync::atomic::AtomicU64,
}

impl Straight {
    fn new(width: u32, height: u32) -> Arc<Straight> {
        Arc::new(Straight {
            size: (width, height),
            window: Default::default(),
            drawn: Default::default(),
            images: Default::default(),
        })
    }

    fn color(&self, x: f32, y: f32) -> [u8; 3] {
        let part = |v: f32, n: u32| (v / n as f32 * 200.0).clamp(0.0, 200.0) as u8;
        [30 + part(x, self.size.0), 20 + part(y, self.size.1), 90]
    }

    /// The pixels drawn and whether straight into the window, since the last
    /// call.
    fn take(&self) -> (u64, bool) {
        use std::sync::atomic::Ordering::Relaxed;
        (
            self.drawn.swap(0, Relaxed),
            self.window.swap(false, Relaxed),
        )
    }
}

impl lumen_common::media::VideoSurface for Straight {
    fn current_frame(&self) -> Option<lumen_common::image::ImageRef> {
        (self.images).fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (w, h) = self.size;
        let at = |i: u32| self.color((i % w) as f32 + 0.5, (i / w) as f32 + 0.5);
        let pixels = (0..w * h).flat_map(|i| {
            let [r, g, b] = at(i);
            [r, g, b, 255]
        });
        Some(Arc::new(DecodedImage::raster(w, h, pixels.collect())))
    }

    fn has_frame(&self) -> bool {
        true
    }

    fn draw(&self, to: &mut lumen_common::media::PictureTarget<'_>) -> bool {
        use lumen_common::media::PixelOrder;
        use std::sync::atomic::Ordering::Relaxed;
        for (y, x) in to.y.clone().flat_map(|y| to.x.clone().map(move |x| (y, x))) {
            let sx = (x as f32 + 0.5 - to.place.x) / to.place.width * self.size.0 as f32;
            let sy = (y as f32 + 0.5 - to.place.y) / to.place.height * self.size.1 as f32;
            let [r, g, b] = self.color(sx, sy);
            let at = ((y - to.origin.1) * to.stride + x - to.origin.0) * 4;
            to.bytes[at..at + 4].copy_from_slice(&match to.order {
                PixelOrder::Rgba => [r, g, b, 255],
                PixelOrder::Window => [b, g, r, 0],
            });
        }
        let pixels = (to.x.len() * to.y.len()) as u64;
        self.drawn.fetch_add(pixels, Relaxed);
        self.window.store(to.order == PixelOrder::Window, Relaxed);
        true
    }

    fn serial(&self) -> u64 {
        0
    }

    fn video_size(&self) -> Option<(u32, u32)> {
        Some(self.size)
    }

    fn controls(&self) -> ControlsState {
        ControlsState::default()
    }
}

/// `items(video)` drawn with a surface that draws and with one that gives an
/// image: the same picture. Returns what the first drew.
fn both_ways(
    items: impl Fn(DisplayItem) -> Vec<DisplayItem>,
    area: Rect,
    controls: ControlsBar,
) -> (u64, bool) {
    let straight = Straight::new(160, 90);
    let image = lumen_common::media::VideoSurface::current_frame(&*straight);
    let still = StillSurface::new(image, Some((160, 90))).shared();
    let shown = |surface: VideoSurfaceRef| {
        let item = video(area, surface, None, ObjectFit::Contain, controls);
        render(items(item), 200, 120)
    };
    let (ours, theirs) = (shown(VideoSurfaceRef(straight.clone())), shown(still));
    for y in 0..120 {
        for x in 0..200 {
            let (a, b) = (channels(ours.at(x, y)), channels(theirs.at(x, y)));
            let near = a.iter().zip(b).all(|(a, b)| (a - b).abs() <= 3);
            assert!(near, "{a:?} for {b:?} at {x}, {y}");
        }
    }
    // (One was asked for above.)
    let images = &straight.images;
    assert_eq!(images.load(std::sync::atomic::Ordering::Relaxed), 1);
    straight.take()
}

#[test]
fn a_video_draws_itself_like_its_image() {
    let whole = Rect::new(0.0, 0.0, 200.0, 120.0);
    let none = ControlsBar::None;
    // Letterboxed: 200 × 112 of it, and into the window at once.
    let (pixels, window) = both_ways(|v| vec![v], whole, none);
    assert_eq!((pixels, window), (200 * 112, true));
    // What it hides is not needed for that.
    let page = |v| vec![rect(0.0, 0.0, 200.0, 120.0, Color::rgb(9, 9, 9)), v];
    let filled = Rect::new(-10.0, -3.0, 224.0, 126.0);
    assert_eq!(both_ways(page, filled, none), (200 * 120, true));
    // Something above it is drawn over it.
    let badge = |color| move |v| vec![v, rect(20.0, 20.0, 50.0, 30.0, color)];
    let red = Color::rgba(255, 0, 0, 100);
    assert_eq!(both_ways(badge(red), filled, none), (200 * 120, false));
    // What cannot be seen, or lies elsewhere, is not above it.
    let clear = badge(Color::TRANSPARENT);
    assert_eq!(both_ways(clear, filled, none), (200 * 120, true));
    let elsewhere = |v| vec![v, rect(0.0, 200.0, 50.0, 30.0, Color::BLACK)];
    assert_eq!(both_ways(elsewhere, filled, none), (200 * 120, true));
    // Native controls.
    let controls = ControlsBar::VIDEO;
    assert!(!both_ways(|v| vec![v], filled, controls).1);
    // Rounded corners, in a clip that is not at whole pixels.
    let rounded = |v| {
        let clip = DisplayItem::PushClip {
            rect: Rect::new(10.3, 6.2, 170.4, 100.0),
            radii: CornerRadii::uniform(12.0),
        };
        vec![clip, v, DisplayItem::PopClip]
    };
    both_ways(rounded, filled, none);
    // See-through, and in a layer of its own.
    let layer = |v| {
        let open = DisplayItem::PushFilter {
            ops: [lumen_common::style::FilterOp::Opacity(0.5)].into(),
            bounds: whole,
        };
        vec![open, v, DisplayItem::PopClip]
    };
    assert!(!both_ways(layer, filled, none).1);
    let faint = |mut v| {
        if let DisplayItem::Video { opacity, .. } = &mut v {
            *opacity = 0.4;
        }
        vec![v]
    };
    assert!(!both_ways(faint, filled, none).1);
}

/// In an embedded page (a player's) as in the page itself.
#[test]
fn a_video_in_a_frame_draws_itself() {
    let straight = Straight::new(160, 90);
    let surface = VideoSurfaceRef(straight.clone());
    let area = Rect::new(0.0, 40.0, 160.0, 90.0);
    let item = video(area, surface, None, ObjectFit::Fill, ControlsBar::None);
    let content = lumen_common::display::FrameContentRef::default();
    let inside = list(vec![rect(0.0, 0.0, 300.0, 300.0, Color::BLACK), item]);
    content.set(
        Some(Arc::new(inside)),
        Point::new(0.0, 40.0),
        Size::new(160.0, 90.0),
    );
    let frame = DisplayItem::Frame {
        rect: Rect::new(20.0, 10.0, 160.0, 90.0),
        content,
    };
    let page = list(vec![frame]);
    let mut buf = Buf::new(200, 120);
    let mut at = params(160.0, 90.0);
    at.dest = Rect::new(20.0, 10.0, 160.0, 90.0);
    (at.scroll, at.fixed_offset) = (Point::new(20.0, 10.0), Point::new(20.0, 10.0));
    buf.draw(&Painter::new(), &page, &at);
    assert_eq!(straight.take(), (160 * 90, true));
    let [r, g, b] = straight.color(100.5, 30.5);
    assert_eq!(buf.at(120, 40), u32::from_be_bytes([0, r, g, b]));
    assert_eq!(buf.at(19, 40), SENTINEL);
}
