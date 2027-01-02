//! Display-list builder tests on hand-built layout trees.

use std::collections::HashMap;
use std::sync::Arc;

use lumen_common::Url;
use lumen_common::display::{
    CornerRadii, DecorationLine, DisplayItem, DisplayList, DisplayListBuilder,
};
use lumen_common::dom::NodeId;
use lumen_common::geom::{EdgeSizes, Edges, Point, Rect, Size};
use lumen_common::image::DecodedImage;
use lumen_common::layout::{
    Fragment, FragmentId, FragmentKind, LayoutTree, PositionedGlyph, ScrollState, TextFragment,
    VideoFragment,
};
use lumen_common::media::VideoSurfaceRef;
use lumen_common::style::{
    AppliedDecoration, BackgroundClip, BorderStyle, BoxShadow, Color, ColorScheme, ColorStop,
    ComputedStyle, CornerRadius, DecorationThickness, Display, FilterOp, Float, Gradient,
    GradientKind, GradientLayer, LayerGeometry, LayerSize, LengthPercentage, LengthPercentageAuto,
    LinearDirection, MaskImage, ObjectFit, Overflow, Position, TextDecorationLine,
    TextDecorationStyle, UnderlinePosition, Visibility,
};
use lumen_common::text::{FontKey, FontMetrics};
use lumen_paint::Painter;

const RED: Color = Color::rgb(255, 0, 0);
const GREEN: Color = Color::rgb(0, 255, 0);
const BLUE: Color = Color::rgb(0, 0, 255);
const YELLOW: Color = Color::rgb(255, 255, 0);
const CYAN: Color = Color::rgb(0, 255, 255);
const MAGENTA: Color = Color::rgb(255, 0, 255);

struct TreeBuilder {
    tree: LayoutTree,
}

impl TreeBuilder {
    fn new() -> TreeBuilder {
        TreeBuilder {
            tree: LayoutTree {
                document_size: Size::new(800.0, 600.0),
                ..LayoutTree::default()
            },
        }
    }

    fn add(
        &mut self,
        parent: Option<FragmentId>,
        style: ComputedStyle,
        rect: Rect,
        kind: FragmentKind,
    ) -> FragmentId {
        let id = self.tree.push(Fragment {
            node: Some(NodeId::from_index(self.tree.fragments.len() + 1)),
            style: Arc::new(style),
            rect,
            border: EdgeSizes::ZERO,
            padding: EdgeSizes::ZERO,
            kind,
            margin: EdgeSizes::ZERO,
            sub: [0; 4],
            children: Vec::new(),
        });
        match parent {
            Some(p) => self.tree.fragments[p.index()].children.push(id),
            None => self.tree.root = Some(id),
        }
        id
    }

    fn block(
        &mut self,
        parent: Option<FragmentId>,
        style: ComputedStyle,
        rect: Rect,
    ) -> FragmentId {
        self.add(parent, style, rect, FragmentKind::Box)
    }

    fn text(
        &mut self,
        parent: FragmentId,
        style: ComputedStyle,
        x: f32,
        baseline: f32,
    ) -> FragmentId {
        let metrics = FontMetrics {
            ascent: 8.0,
            descent: 2.0,
            line_gap: 0.0,
            x_height: 5.0,
            cap_height: 7.0,
            underline_offset: 1.0,
            underline_thickness: 1.0,
        };
        let text = TextFragment {
            font_size: 10.0,
            metrics,
            baseline,
            glyphs: vec![PositionedGlyph {
                font: FontKey(0),
                glyph_id: 'a' as u16,
                cluster: 0,
                x,
                y: baseline,
            }],
            text_range: 0..1,
            bidi_level: 0,
            turn: 0,
            sub: 0,
        };
        self.add(
            Some(parent),
            style,
            Rect::new(x, baseline - 8.0, 5.0, 10.0),
            FragmentKind::Text(text),
        )
    }

    fn build(&self) -> DisplayList {
        Painter::new().build(&self.tree)
    }
}

fn bg(color: Color) -> ComputedStyle {
    ComputedStyle {
        display: Display::Block,
        background_color: color,
        ..ComputedStyle::default()
    }
}

fn r(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::new(x, y, w, h)
}

/// A root (`html`) with a white background, which moves to the canvas so the
/// root itself emits nothing.
fn root(tb: &mut TreeBuilder) -> FragmentId {
    tb.block(None, bg(Color::WHITE), r(0.0, 0.0, 800.0, 600.0))
}

/// Compact description of the paint-relevant items.
#[derive(Debug, PartialEq)]
enum Op {
    Fill(Color),
    Border,
    Text(Color),
    Image,
    /// Background image tile.
    Tiled(Rect),
    /// Mask with its tile rect.
    Mask(Rect),
    Push(Rect),
    Pop,
    Icon(lumen_common::display::Icon),
    /// Viewport-fixed brackets (`PushFixed`/`PopFixed`), indistinct here.
    Fixed,
    /// One box-shadow layer (`inset` flag included).
    Shadow(bool),
    /// Background gradient tile.
    Gradient(Rect),
    /// Media element content rect.
    Video(Rect),
    /// Embedded frame content rect.
    Frame(Rect),
    /// `background-clip: text` mask with its glyph count.
    TextMask(usize),
    /// One `text-shadow` layer's color.
    TextShadow(Color),
    /// `-webkit-text-stroke`.
    TextStroke(Color, f32),
    /// `filter` layer with its bounds.
    Filter(Rect),
    /// `backdrop-filter` over this rect.
    Backdrop(Rect),
    /// `clip-path: polygon()` with its point count.
    Polygon(usize),
    /// `mask-image: linear-gradient()` with its tile.
    GradientMask(Rect),
    Decoration,
}

fn ops(list: &DisplayList) -> Vec<Op> {
    list.items
        .iter()
        .map(|item| match item {
            DisplayItem::Rect { color, .. } => Op::Fill(*color),
            DisplayItem::Border { .. } => Op::Border,
            DisplayItem::Glyphs { color, .. } => Op::Text(*color),
            DisplayItem::Image { .. } => Op::Image,
            DisplayItem::TiledImage { tiling, .. } => Op::Tiled(tiling.tile),
            DisplayItem::PushMask { tiling, .. } => Op::Mask(tiling.tile),
            DisplayItem::PushMaskLayers { layers } => Op::Mask(layers[0].tiling.tile),
            DisplayItem::PushClip { rect, .. } => Op::Push(*rect),
            DisplayItem::PopClip => Op::Pop,
            DisplayItem::Icon { icon, .. } => Op::Icon(*icon),
            DisplayItem::PushFixed | DisplayItem::PopFixed => Op::Fixed,
            DisplayItem::BoxShadow { inset, .. } => Op::Shadow(*inset),
            DisplayItem::Gradient { tiling, .. } => Op::Gradient(tiling.tile),
            DisplayItem::Video { rect, .. } => Op::Video(*rect),
            DisplayItem::Frame { rect, .. } => Op::Frame(*rect),
            DisplayItem::TextShadow { color, .. } => Op::TextShadow(*color),
            DisplayItem::TextStroke { color, width, .. } => Op::TextStroke(*color, *width),
            DisplayItem::PushTextMask { runs } => {
                Op::TextMask(runs.iter().map(|r| r.glyphs.len()).sum())
            }
            DisplayItem::PushFilter { bounds, .. } => Op::Filter(*bounds),
            DisplayItem::BackdropFilter { rect, .. } => Op::Backdrop(*rect),
            DisplayItem::PushClipPolygon { points } => Op::Polygon(points.len()),
            DisplayItem::PushGradientMask { tiling, .. } => Op::GradientMask(tiling.tile),
            DisplayItem::Decoration(_) => Op::Decoration,
        })
        .collect()
}

#[test]
fn empty_tree_has_white_canvas() {
    let list = Painter::new().build(&LayoutTree {
        document_size: Size::new(10.0, 20.0),
        ..LayoutTree::default()
    });
    assert!(list.items.is_empty());
    assert_eq!(list.background, Color::WHITE);
    assert_eq!(list.size, Size::new(10.0, 20.0));
}

/// `rounded-full` (`border-radius: calc(infinity * 1px)`, f32::MAX) makes
/// a circle of a square box, not a square (the radius sum overflows f32).
#[test]
fn infinite_border_radius_rounds_fully() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let style = ComputedStyle {
        border_radius: [CornerRadius::px(f32::MAX); 4],
        ..bg(RED)
    };
    tb.block(Some(html), style, r(0.0, 0.0, 40.0, 40.0));
    let list = tb.build();
    match &list.items[0] {
        DisplayItem::Rect { radii, .. } => {
            assert_eq!(*radii, CornerRadii::circular([20.0; 4]));
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn background_before_border_before_text() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let style = ComputedStyle {
        display: Display::Block,
        background_color: RED,
        border_style: Edges::all(BorderStyle::Solid),
        border_width: Edges::all(2.0),
        border_color: Edges::all(BLUE),
        border_radius: [
            CornerRadius::px(3.0),
            CornerRadius::ZERO,
            CornerRadius::ZERO,
            CornerRadius::ZERO,
        ],
        color: GREEN,
        ..ComputedStyle::default()
    };
    let div = tb.block(Some(html), style.clone(), r(10.0, 10.0, 100.0, 50.0));
    tb.tree.fragments[div.index()].border = Edges::all(2.0);
    tb.text(div, style, 12.0, 30.0);
    let list = tb.build();
    assert_eq!(ops(&list), [Op::Fill(RED), Op::Border, Op::Text(GREEN)]);
    match &list.items[0] {
        DisplayItem::Rect { rect, radii, .. } => {
            assert_eq!(
                *rect,
                r(10.0, 10.0, 100.0, 50.0),
                "background covers the border box"
            );
            assert_eq!(*radii, CornerRadii::circular([3.0, 0.0, 0.0, 0.0]));
        }
        other => panic!("unexpected {other:?}"),
    }
    match &list.items[1] {
        DisplayItem::Border {
            widths,
            colors,
            styles,
            ..
        } => {
            assert_eq!(*widths, Edges::all(2.0));
            assert_eq!(*colors, Edges::all(BLUE));
            assert_eq!(*styles, Edges::all(BorderStyle::Solid));
        }
        other => panic!("unexpected {other:?}"),
    }
    match &list.items[2] {
        DisplayItem::Glyphs {
            font_size, glyphs, ..
        } => {
            assert_eq!(*font_size, 10.0);
            assert_eq!(glyphs.len(), 1);
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn canvas_background_propagates_from_root_or_body() {
    let mut tb = TreeBuilder::new();
    let html = tb.block(None, bg(Color::TRANSPARENT), r(0.0, 0.0, 800.0, 600.0));
    let body = tb.block(Some(html), bg(BLUE), r(8.0, 8.0, 784.0, 100.0));
    tb.block(Some(body), bg(RED), r(8.0, 8.0, 10.0, 10.0));
    let list = tb.build();
    assert_eq!(list.background, BLUE);
    assert_eq!(
        ops(&list),
        [Op::Fill(RED)],
        "body background is not painted twice"
    );

    tb.tree.fragments[html.index()].style = Arc::new(bg(GREEN));
    let list = tb.build();
    assert_eq!(list.background, GREEN);
    assert_eq!(
        ops(&list),
        [Op::Fill(BLUE), Op::Fill(RED)],
        "root wins; body paints normally"
    );
}

/// An `<iframe>` document without a root or body background lets the
/// embedder show through (consent dialogs in full-page frames); one with
/// a background keeps it.
#[test]
fn frame_canvas_is_transparent_without_backgrounds() {
    let mut tb = TreeBuilder::new();
    let html = tb.block(None, bg(Color::TRANSPARENT), r(0.0, 0.0, 800.0, 600.0));
    let body = tb.block(
        Some(html),
        bg(Color::TRANSPARENT),
        r(8.0, 8.0, 784.0, 100.0),
    );
    tb.tree.transparent_canvas = true;
    assert_eq!(tb.build().background, Color::TRANSPARENT);
    tb.tree.fragments[body.index()].style = Arc::new(bg(BLUE));
    assert_eq!(tb.build().background, BLUE);
}

#[test]
fn painting_order_follows_stacking_rules() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let positioned = |color: Color, z: Option<i32>| ComputedStyle {
        position: Position::Relative,
        z_index: z,
        ..bg(color)
    };
    tb.block(
        Some(html),
        positioned(RED, Some(2)),
        r(0.0, 0.0, 10.0, 10.0),
    );
    tb.block(
        Some(html),
        positioned(MAGENTA, Some(1)),
        r(0.0, 0.0, 10.0, 10.0),
    );
    tb.block(
        Some(html),
        positioned(GREEN, Some(-1)),
        r(0.0, 0.0, 10.0, 10.0),
    );
    tb.block(
        Some(html),
        positioned(YELLOW, None),
        r(0.0, 0.0, 10.0, 10.0),
    );
    tb.block(
        Some(html),
        ComputedStyle {
            float: Float::Left,
            ..bg(CYAN)
        },
        r(0.0, 0.0, 10.0, 10.0),
    );
    let text_style = ComputedStyle {
        color: Color::rgb(1, 1, 1),
        ..ComputedStyle::default()
    };
    let para = tb.block(Some(html), bg(BLUE), r(0.0, 20.0, 100.0, 10.0));
    tb.text(para, text_style, 0.0, 28.0);
    let list = tb.build();
    assert_eq!(
        ops(&list),
        [
            Op::Fill(GREEN),               // negative z-index
            Op::Fill(BLUE),                // in-flow block background
            Op::Fill(CYAN),                // float
            Op::Text(Color::rgb(1, 1, 1)), // inline content
            Op::Fill(YELLOW),              // positioned, z-index auto
            Op::Fill(MAGENTA),             // z-index 1
            Op::Fill(RED),                 // z-index 2
        ]
    );
}

#[test]
fn z_auto_positioned_descendants_join_the_parent_context() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let rel = ComputedStyle {
        position: Position::Relative,
        ..bg(YELLOW)
    };
    let outer = tb.block(Some(html), rel, r(0.0, 0.0, 50.0, 50.0));
    // A z-index:1 grandchild escapes `outer` and paints after its later sibling.
    let inner_ctx = ComputedStyle {
        position: Position::Absolute,
        z_index: Some(1),
        ..bg(RED)
    };
    tb.block(Some(outer), inner_ctx, r(0.0, 0.0, 5.0, 5.0));
    tb.block(Some(outer), bg(GREEN), r(0.0, 10.0, 5.0, 5.0));
    let later = ComputedStyle {
        position: Position::Relative,
        ..bg(BLUE)
    };
    tb.block(Some(html), later, r(0.0, 0.0, 50.0, 50.0));
    let list = tb.build();
    assert_eq!(
        ops(&list),
        [
            Op::Fill(YELLOW),
            Op::Fill(GREEN),
            Op::Fill(BLUE),
            Op::Fill(RED)
        ]
    );
}

#[test]
fn stacking_context_contents_stay_together() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let ctx = ComputedStyle {
        position: Position::Relative,
        z_index: Some(1),
        ..bg(YELLOW)
    };
    let a = tb.block(Some(html), ctx, r(0.0, 0.0, 50.0, 50.0));
    // Very high z-index inside a z-index:1 context still paints below a z:2 sibling.
    let high = ComputedStyle {
        position: Position::Absolute,
        z_index: Some(100),
        ..bg(RED)
    };
    tb.block(Some(a), high, r(0.0, 0.0, 5.0, 5.0));
    let neg = ComputedStyle {
        position: Position::Absolute,
        z_index: Some(-5),
        ..bg(GREEN)
    };
    tb.block(Some(a), neg, r(0.0, 0.0, 5.0, 5.0));
    let b = ComputedStyle {
        position: Position::Relative,
        z_index: Some(2),
        ..bg(BLUE)
    };
    tb.block(Some(html), b, r(0.0, 0.0, 50.0, 50.0));
    let list = tb.build();
    assert_eq!(
        ops(&list),
        [
            Op::Fill(YELLOW),
            Op::Fill(GREEN),
            Op::Fill(RED),
            Op::Fill(BLUE)
        ]
    );
}

#[test]
fn inline_block_is_painted_atomically_after_blocks() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let line = tb.block(Some(html), bg(Color::TRANSPARENT), r(0.0, 0.0, 100.0, 20.0));
    let ib = tb.block(
        Some(line),
        ComputedStyle {
            display: Display::InlineBlock,
            ..bg(RED)
        },
        r(0.0, 0.0, 20.0, 20.0),
    );
    tb.block(Some(ib), bg(GREEN), r(0.0, 0.0, 10.0, 10.0));
    let span = tb.block(
        Some(line),
        ComputedStyle {
            display: Display::Inline,
            ..bg(YELLOW)
        },
        r(20.0, 0.0, 20.0, 20.0),
    );
    tb.text(span, ComputedStyle::default(), 20.0, 15.0);
    tb.block(Some(html), bg(BLUE), r(0.0, 20.0, 100.0, 20.0));
    let list = tb.build();
    assert_eq!(
        ops(&list),
        [
            Op::Fill(BLUE),
            Op::Fill(RED),
            Op::Fill(GREEN),
            Op::Fill(YELLOW),
            Op::Text(Color::BLACK)
        ]
    );
}

#[test]
fn overflow_clip_push_pop_balanced() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let clipper = ComputedStyle {
        overflow_x: Overflow::Hidden,
        overflow_y: Overflow::Hidden,
        ..bg(YELLOW)
    };
    let outer = tb.block(Some(html), clipper.clone(), r(10.0, 10.0, 100.0, 100.0));
    tb.tree.fragments[outer.index()].border = Edges::all(5.0);
    let inner = tb.block(
        Some(outer),
        ComputedStyle {
            overflow_y: Overflow::Auto,
            ..bg(RED)
        },
        r(15.0, 15.0, 50.0, 50.0),
    );
    tb.block(Some(inner), bg(GREEN), r(15.0, 15.0, 500.0, 10.0));
    // Absolutely positioned, containing block = initial one: not clipped.
    tb.block(
        Some(outer),
        ComputedStyle {
            position: Position::Absolute,
            ..bg(BLUE)
        },
        r(0.0, 0.0, 5.0, 5.0),
    );
    tb.block(Some(html), bg(CYAN), r(0.0, 200.0, 5.0, 5.0));
    let list = tb.build();
    assert_eq!(
        ops(&list),
        [
            Op::Fill(YELLOW),
            Op::Push(r(15.0, 15.0, 90.0, 90.0)),
            Op::Fill(RED),
            Op::Push(r(15.0, 15.0, 50.0, 50.0)),
            Op::Fill(GREEN),
            Op::Pop,
            Op::Pop,
            Op::Fill(CYAN),
            Op::Fill(BLUE),
        ]
    );
}

#[test]
fn absolute_inside_positioned_clipper_is_clipped() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let clipper = ComputedStyle {
        position: Position::Relative,
        overflow_x: Overflow::Clip,
        overflow_y: Overflow::Clip,
        ..bg(YELLOW)
    };
    let outer = tb.block(Some(html), clipper, r(0.0, 0.0, 50.0, 50.0));
    tb.block(
        Some(outer),
        ComputedStyle {
            position: Position::Absolute,
            ..bg(BLUE)
        },
        r(40.0, 40.0, 50.0, 50.0),
    );
    tb.block(
        Some(outer),
        ComputedStyle {
            position: Position::Fixed,
            ..bg(RED)
        },
        r(40.0, 40.0, 50.0, 50.0),
    );
    let list = tb.build();
    assert_eq!(
        ops(&list),
        [
            Op::Fill(YELLOW),
            Op::Push(r(0.0, 0.0, 50.0, 50.0)),
            Op::Fill(BLUE),
            Op::Pop,
            Op::Fixed,
            Op::Fill(RED),
            Op::Fixed
        ]
    );
}

#[test]
fn hidden_fragments_are_skipped_but_visible_children_paint() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let hidden = ComputedStyle {
        visibility: Visibility::Hidden,
        ..bg(RED)
    };
    let div = tb.block(Some(html), hidden.clone(), r(0.0, 0.0, 50.0, 50.0));
    tb.text(div, hidden.clone(), 0.0, 10.0);
    tb.block(
        Some(div),
        ComputedStyle {
            visibility: Visibility::Visible,
            ..bg(GREEN)
        },
        r(0.0, 0.0, 5.0, 5.0),
    );
    tb.block(
        Some(div),
        ComputedStyle {
            visibility: Visibility::Collapse,
            ..bg(BLUE)
        },
        r(0.0, 0.0, 5.0, 5.0),
    );
    let list = tb.build();
    assert_eq!(ops(&list), [Op::Fill(GREEN)]);
}

/// The frame of a native button is grey, though its border computes to
/// `ButtonBorder`, which is black, or white in dark.
#[test]
fn native_button_frames_are_grey() {
    for (border, frame) in [
        (Color::BLACK, Color::rgb(0x76, 0x76, 0x76)),
        (Color::WHITE, Color::rgb(0x6B, 0x6B, 0x6B)),
        (RED, RED),
    ] {
        let mut tb = TreeBuilder::new();
        let html = root(&mut tb);
        let style = ComputedStyle {
            native_frame: true,
            border_color: Edges::all(border),
            ..ComputedStyle::default()
        };
        let button = tb.block(Some(html), style, r(5.0, 5.0, 60.0, 21.0));
        tb.tree.fragments[button.index()].border = Edges::all(2.0);
        let list = tb.build();
        let colors = list.items.iter().find_map(|item| match item {
            DisplayItem::Border { colors, .. } => Some(colors.top),
            _ => None,
        });
        assert_eq!(colors, Some(frame));
    }
}

/// A dot drawn as the spread shadow of a box without a size.
#[test]
fn boxes_without_a_size_have_shadows() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let dot = ComputedStyle {
        box_shadow: Arc::from([BoxShadow {
            offset_x: 0.0,
            offset_y: 0.0,
            blur: 0.0,
            spread: 5.0,
            color: RED,
            inset: false,
        }]),
        ..bg(GREEN)
    };
    tb.block(Some(html), dot, r(20.0, 20.0, 0.0, 0.0));
    assert_eq!(ops(&tb.build()), [Op::Shadow(false)]);
}

/// Parts of a translucent element that lie over each other do not show
/// through (a disabled button's label on its background): the element is a
/// layer. Apart from each other they take the opacity into their colors.
#[test]
fn translucent_groups_are_layers_only_where_they_overlap() {
    let half = |s: ComputedStyle| ComputedStyle { opacity: 0.5, ..s };
    let label = |background: ComputedStyle, text_y: f32| {
        let mut tb = TreeBuilder::new();
        let html = root(&mut tb);
        let outer = tb.block(
            Some(html),
            half(ComputedStyle::default()),
            r(0.0, 0.0, 50.0, 90.0),
        );
        tb.block(Some(outer), background, r(0.0, 0.0, 50.0, 40.0));
        tb.text(outer, ComputedStyle::default(), 0.0, text_y);
        tb.build()
    };
    let layer = |list: &DisplayList| {
        list.items.iter().find_map(|i| match i {
            DisplayItem::PushFilter { ops, .. } => Some(ops.to_vec()),
            _ => None,
        })
    };
    let over = label(bg(RED), 10.0);
    assert_eq!(layer(&over), Some(vec![FilterOp::Opacity(0.5)]));
    let whole = r(0.0, 0.0, 50.0, 90.0);
    assert_eq!(
        ops(&over),
        [
            Op::Filter(whole),
            Op::Fill(RED),
            Op::Text(Color::BLACK),
            Op::Pop
        ]
    );
    let below = label(bg(RED), 60.0);
    assert_eq!(layer(&below), None);
    let faded = [
        Op::Fill(RED.with_opacity(0.5)),
        Op::Text(Color::BLACK.with_opacity(0.5)),
    ];
    assert_eq!(ops(&below), faded);
    // A group in a group: both apply, once each.
    let nested = label(half(bg(BLUE)), 60.0);
    assert_eq!(layer(&nested), None);
    assert!(ops(&nested).contains(&Op::Fill(BLUE.with_opacity(0.25))));
}

/// Every decorating box's lines paint in order: under and over the text
/// before it, through it after; transparent ones not at all.
#[test]
fn text_decorations_surround_the_text() {
    let lines = |underline, overline, line_through| TextDecorationLine {
        underline,
        overline,
        line_through,
    };
    let deco = |line, color| AppliedDecoration {
        line,
        style: TextDecorationStyle::Solid,
        color,
        thickness: DecorationThickness::Auto,
        underline_offset: None,
        underline_position: UnderlinePosition::Auto,
        skip_ink: true,
        font_size: 10.0,
    };
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let p = tb.block(Some(html), bg(Color::TRANSPARENT), r(0.0, 0.0, 100.0, 20.0));
    let style = ComputedStyle {
        decorations: Some(Arc::new([
            deco(lines(true, true, true), RED),
            deco(lines(true, false, false), GREEN),
            deco(lines(false, true, false), Color::TRANSPARENT),
        ])),
        color: BLUE,
        ..ComputedStyle::default()
    };
    tb.text(p, style, 4.0, 10.0);
    let list = tb.build();
    assert_eq!(
        ops(&list),
        [
            Op::Decoration,
            Op::Decoration,
            Op::Decoration,
            Op::Text(BLUE),
            Op::Decoration
        ]
    );
    let runs: Vec<_> = list
        .items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Decoration(d) => Some((d.line, d.color, d.skip.is_some())),
            _ => None,
        })
        .collect();
    assert_eq!(
        runs,
        [
            (DecorationLine::Underline, RED, true),
            (DecorationLine::Overline, RED, true),
            (DecorationLine::Underline, GREEN, true),
            (DecorationLine::LineThrough, RED, false),
        ]
    );
}

#[test]
fn images_fill_the_content_box() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let image = Arc::new(DecodedImage::raster(1, 1, vec![0, 0, 0, 255]));
    let style = ComputedStyle {
        display: Display::Inline,
        background_color: RED,
        border_style: Edges::all(BorderStyle::Solid),
        ..ComputedStyle::default()
    };
    let img = tb.add(
        Some(html),
        style,
        r(0.0, 0.0, 40.0, 30.0),
        FragmentKind::Image(image.clone()),
    );
    tb.tree.fragments[img.index()].border = Edges::all(2.0);
    tb.tree.fragments[img.index()].padding = Edges::all(3.0);
    let list = tb.build();
    assert_eq!(ops(&list), [Op::Fill(RED), Op::Border, Op::Image]);
    assert_eq!(
        list.items[2],
        DisplayItem::Image {
            rect: r(5.0, 5.0, 30.0, 20.0),
            image,
            fit: ObjectFit::Fill,
            position: (
                LengthPercentage::Percent(0.5),
                LengthPercentage::Percent(0.5)
            ),
            opacity: 1.0,
        }
    );
}

#[test]
fn image_opacity_accumulates_from_ancestors() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let image = Arc::new(DecodedImage::raster(1, 1, vec![0, 0, 0, 255]));
    let div = tb.block(
        Some(html),
        ComputedStyle {
            opacity: 0.5,
            ..bg(Color::TRANSPARENT)
        },
        r(0.0, 0.0, 50.0, 50.0),
    );
    let img_style = ComputedStyle {
        display: Display::Inline,
        opacity: 0.5,
        ..ComputedStyle::default()
    };
    tb.add(
        Some(div),
        img_style.clone(),
        r(0.0, 0.0, 10.0, 10.0),
        FragmentKind::Image(image.clone()),
    );
    tb.add(
        Some(div),
        ComputedStyle {
            opacity: 0.0,
            ..img_style
        },
        r(10.0, 0.0, 10.0, 10.0),
        FragmentKind::Image(image.clone()),
    );
    let list = tb.build();
    assert_eq!(
        list.items,
        [DisplayItem::Image {
            rect: r(0.0, 0.0, 10.0, 10.0),
            image,
            fit: ObjectFit::Fill,
            position: (
                LengthPercentage::Percent(0.5),
                LengthPercentage::Percent(0.5)
            ),
            opacity: 0.25,
        }],
        "0.5 × 0.5; fully transparent images are dropped"
    );
}

#[test]
fn borders_without_visible_sides_are_dropped() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let style = ComputedStyle {
        display: Display::Block,
        border_style: Edges::all(BorderStyle::None),
        border_color: Edges::all(Color::BLACK),
        ..ComputedStyle::default()
    };
    let div = tb.block(Some(html), style, r(0.0, 0.0, 10.0, 10.0));
    tb.tree.fragments[div.index()].border = Edges::all(1.0);
    let transparent = ComputedStyle {
        display: Display::Block,
        border_style: Edges::all(BorderStyle::Solid),
        border_color: Edges::all(Color::TRANSPARENT),
        ..ComputedStyle::default()
    };
    let div2 = tb.block(Some(html), transparent, r(0.0, 0.0, 10.0, 10.0));
    tb.tree.fragments[div2.index()].border = Edges::all(1.0);
    assert!(tb.build().items.is_empty());
}

fn radius(x: LengthPercentage, y: LengthPercentage) -> [CornerRadius; 4] {
    [CornerRadius { x, y }; 4]
}

fn first_rect_radii(list: &DisplayList) -> CornerRadii {
    list.items
        .iter()
        .find_map(|item| match item {
            DisplayItem::Rect { radii, .. } => Some(*radii),
            _ => None,
        })
        .expect("a rect item")
}

#[test]
fn elliptical_and_percentage_radii_resolve_against_the_border_box() {
    let cases = [
        // `20px / 10px`
        (
            radius(LengthPercentage::Px(20.0), LengthPercentage::Px(10.0)),
            Size::new(20.0, 10.0),
        ),
        // `50%` on 100×50 → 50 × 25.
        (
            radius(
                LengthPercentage::Percent(0.5),
                LengthPercentage::Percent(0.5),
            ),
            Size::new(50.0, 25.0),
        ),
        // `100%` overlaps: every radius scaled by 1/2.
        (
            radius(
                LengthPercentage::Percent(1.0),
                LengthPercentage::Percent(1.0),
            ),
            Size::new(50.0, 25.0),
        ),
        // `60px / 10px`: 120 > 100 horizontally → factor 100/120 on both axes.
        (
            radius(LengthPercentage::Px(60.0), LengthPercentage::Px(10.0)),
            Size::new(50.0, 10.0 * 100.0 / 120.0),
        ),
    ];
    for (border_radius, expected) in cases {
        let mut tb = TreeBuilder::new();
        let html = root(&mut tb);
        tb.block(
            Some(html),
            ComputedStyle {
                border_radius,
                ..bg(RED)
            },
            r(10.0, 10.0, 100.0, 50.0),
        );
        assert_eq!(first_rect_radii(&tb.build()), CornerRadii([expected; 4]));
    }
    // A zero radius on one axis makes that corner square.
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let mut border_radius = radius(LengthPercentage::Px(8.0), LengthPercentage::Px(8.0));
    border_radius[1].y = LengthPercentage::ZERO;
    tb.block(
        Some(html),
        ComputedStyle {
            border_radius,
            ..bg(RED)
        },
        r(0.0, 0.0, 100.0, 50.0),
    );
    let radii = first_rect_radii(&tb.build());
    assert_eq!(radii.0[0], Size::new(8.0, 8.0));
    assert_eq!(radii.0[1], Size::ZERO);
}

/// `overflow` does nothing to an inline box, which is no taller than its text
/// (the pictures in Bing's news cards).
#[test]
fn inline_boxes_do_not_clip() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let inline = ComputedStyle {
        display: Display::Inline,
        overflow_x: Overflow::Hidden,
        overflow_y: Overflow::Hidden,
        ..Default::default()
    };
    let outer = tb.block(Some(html), inline, r(0.0, 60.0, 50.0, 20.0));
    tb.block(Some(outer), bg(BLUE), r(0.0, 0.0, 50.0, 80.0));
    assert_eq!(ops(&tb.build()), [Op::Fill(BLUE)]);
}

/// `overflow-x: clip` beside `overflow-y: visible` cuts nothing above and
/// below, and not along round corners (Canva's header is on the picture of
/// the section under it).
#[test]
fn overflow_clip_of_one_axis_leaves_the_other_open() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let clipper = ComputedStyle {
        overflow_x: Overflow::Clip,
        border_radius: radius(LengthPercentage::Px(9.0), LengthPercentage::Px(9.0)),
        ..bg(YELLOW)
    };
    let outer = tb.block(Some(html), clipper, r(10.0, 80.0, 50.0, 50.0));
    tb.block(Some(outer), bg(BLUE), r(0.0, 0.0, 90.0, 130.0));
    let list = tb.build();
    let clip = list.items.iter().find_map(|i| match i {
        DisplayItem::PushClip { rect, radii } => Some((*rect, *radii)),
        _ => None,
    });
    let (clip, radii) = clip.expect("a clip");
    assert_eq!(
        (clip.x, clip.max_x(), radii),
        (10.0, 60.0, CornerRadii::default())
    );
    assert!(clip.y <= 0.0 && clip.max_y() >= 1e6, "{clip:?}");
}

/// Cells with collapsed borders have half of each, made whole pixels by the
/// layout: what is drawn is as wide as the border and lies on the edge (lines
/// of 1 px were 2 px wide in every table).
#[test]
fn collapsed_borders_are_as_wide_as_stated() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let cell = ComputedStyle {
        display: Display::TableCell,
        border_collapse: lumen_common::style::BorderCollapse::Collapse,
        border_width: Edges::all(0.5),
        border_style: Edges::all(BorderStyle::Solid),
        ..ComputedStyle::default()
    };
    // (From 20.5 to 40.5 px.)
    let cell = tb.block(Some(html), cell, r(21.0, 21.0, 20.0, 20.0));
    tb.tree.fragments[cell.index()].border = Edges::all(1.0);
    tb.tree.fragments[cell.index()].sub = [-32; 4];
    let list = tb.build();
    let border = list.items.iter().find_map(|i| match i {
        DisplayItem::Border { rect, widths, .. } => Some((*rect, *widths)),
        _ => None,
    });
    assert_eq!(border, Some((r(20.0, 20.0, 21.0, 21.0), Edges::all(1.0))));
}

#[test]
fn overflow_with_radius_emits_a_rounded_padding_box_clip() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let clipper = ComputedStyle {
        overflow_x: Overflow::Hidden,
        overflow_y: Overflow::Hidden,
        border_radius: radius(LengthPercentage::Px(20.0), LengthPercentage::Px(10.0)),
        ..bg(YELLOW)
    };
    let outer = tb.block(Some(html), clipper, r(0.0, 0.0, 100.0, 60.0));
    tb.tree.fragments[outer.index()].border = Edges::new(5.0, 5.0, 5.0, 12.0);
    tb.block(Some(outer), bg(GREEN), r(0.0, 0.0, 200.0, 200.0));
    let list = tb.build();
    assert_eq!(
        ops(&list),
        [
            Op::Fill(YELLOW),
            Op::Push(r(12.0, 5.0, 83.0, 50.0)),
            Op::Fill(GREEN),
            Op::Pop,
        ]
    );
    let DisplayItem::PushClip { radii, .. } = &list.items[1] else {
        panic!("expected a clip");
    };
    // Padding-edge curve: outer radii minus the adjacent border widths.
    assert_eq!(
        *radii,
        CornerRadii([
            Size::new(8.0, 5.0),
            Size::new(15.0, 5.0),
            Size::new(15.0, 5.0),
            Size::new(8.0, 5.0),
        ])
    );
}

#[test]
fn rounded_image_is_clipped_to_its_content_curve() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let image = Arc::new(DecodedImage::raster(1, 1, vec![0, 0, 0, 255]));
    let style = ComputedStyle {
        display: Display::Inline,
        border_radius: radius(LengthPercentage::Px(10.0), LengthPercentage::Px(10.0)),
        ..ComputedStyle::default()
    };
    let img = tb.add(
        Some(html),
        style.clone(),
        r(0.0, 0.0, 40.0, 30.0),
        FragmentKind::Image(image.clone()),
    );
    tb.tree.fragments[img.index()].border = Edges::all(2.0);
    tb.tree.fragments[img.index()].padding = Edges::all(3.0);
    // A square image next to it gets no clip.
    tb.add(
        Some(html),
        ComputedStyle {
            display: Display::Inline,
            ..ComputedStyle::default()
        },
        r(50.0, 0.0, 10.0, 10.0),
        FragmentKind::Image(image),
    );
    let list = tb.build();
    assert_eq!(
        ops(&list),
        [
            Op::Push(r(5.0, 5.0, 30.0, 20.0)),
            Op::Image,
            Op::Pop,
            Op::Image
        ]
    );
    assert_eq!(
        list.items[0],
        DisplayItem::PushClip {
            rect: r(5.0, 5.0, 30.0, 20.0),
            radii: CornerRadii::uniform(5.0),
        }
    );
}

#[test]
fn dark_color_scheme_darkens_the_default_canvas() {
    let dark = |background| ComputedStyle {
        color_scheme: ColorScheme::Dark,
        ..bg(background)
    };
    let mut tb = TreeBuilder::new();
    let html = tb.block(None, dark(Color::TRANSPARENT), r(0.0, 0.0, 800.0, 600.0));
    tb.block(
        Some(html),
        dark(Color::TRANSPARENT),
        r(8.0, 8.0, 784.0, 100.0),
    );
    let list = tb.build();
    assert_eq!(list.background, lumen_paint::DARK_CANVAS);
    assert_eq!(list.background, Color::rgb(0x12, 0x12, 0x12));
    // An author background still wins.
    let mut tb = TreeBuilder::new();
    let html = tb.block(None, dark(Color::TRANSPARENT), r(0.0, 0.0, 800.0, 600.0));
    tb.block(Some(html), dark(BLUE), r(8.0, 8.0, 784.0, 100.0));
    assert_eq!(tb.build().background, BLUE);
    // Light scheme keeps white.
    let mut tb = TreeBuilder::new();
    tb.block(None, bg(Color::TRANSPARENT), r(0.0, 0.0, 800.0, 600.0));
    assert_eq!(tb.build().background, Color::WHITE);
}

fn mask_icon() -> Arc<DecodedImage> {
    Arc::new(DecodedImage::raster(4, 4, vec![255; 64]))
}

fn url(s: &str) -> Url {
    Url::parse(s).unwrap()
}

/// Register decoded CSS images on the tree, as the page engine does.
fn css_images(tb: &mut TreeBuilder, images: &[(&str, Arc<DecodedImage>)]) {
    tb.tree.css_images = Arc::new(
        images
            .iter()
            .map(|(u, img)| (url(u), img.clone()))
            .collect(),
    );
}

/// Vector 2022 `.vector-icon`: 20×20, `background-color`, `mask-size:
/// 16px`, `mask-position: center`, `mask-repeat: no-repeat`.
fn masked(color: Color, mask: MaskImage) -> ComputedStyle {
    ComputedStyle {
        mask_image: mask,
        mask_geometry: Some(Arc::new(LayerGeometry {
            size: LayerSize::Explicit(LengthPercentageAuto::Px(16.0), LengthPercentageAuto::Auto),
            position_x: LengthPercentage::Percent(0.5),
            position_y: LengthPercentage::Percent(0.5),
            repeat_x: false,
            repeat_y: false,
            density: 1.0,
        })),
        ..bg(color)
    }
}

const ICON: &str = "https://example.com/icon.svg";

#[test]
fn mask_wraps_element_and_descendants() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let icon = tb.block(
        Some(html),
        masked(GREEN, MaskImage::Url(Arc::new(url(ICON)))),
        r(10.0, 10.0, 20.0, 20.0),
    );
    tb.text(icon, ComputedStyle::default(), 12.0, 20.0);
    let abs = ComputedStyle {
        position: Position::Absolute,
        ..bg(RED)
    };
    tb.block(Some(icon), abs, r(0.0, 0.0, 5.0, 5.0));
    css_images(&mut tb, &[(ICON, mask_icon())]);
    let list = tb.build();
    assert_eq!(
        ops(&list),
        vec![
            Op::Mask(r(12.0, 12.0, 16.0, 16.0)),
            Op::Fill(GREEN),
            Op::Text(Color::BLACK),
            Op::Fill(RED),
            Op::Pop
        ],
        "own background, text and the absolutely positioned child are all masked"
    );
    let DisplayItem::PushMask { tiling, .. } = &list.items[0] else {
        unreachable!()
    };
    assert_eq!(tiling.area, r(10.0, 10.0, 20.0, 20.0));
}

#[test]
fn missing_mask_hides_and_unsupported_mask_drops_the_box() {
    // Not (yet) decoded: painted like a transparent mask, i.e. not at all.
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let icon = tb.block(
        Some(html),
        masked(GREEN, MaskImage::Url(Arc::new(url(ICON)))),
        r(10.0, 10.0, 20.0, 20.0),
    );
    tb.text(icon, ComputedStyle::default(), 12.0, 20.0);
    tb.block(Some(html), bg(BLUE), r(0.0, 40.0, 10.0, 10.0));
    assert_eq!(ops(&tb.build()), vec![Op::Fill(BLUE)]);

    // Unsupported (e.g. a gradient): never an unmasked block, content kept.
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let fade = ComputedStyle {
        border_width: Edges::all(2.0),
        border_style: Edges::all(BorderStyle::Solid),
        ..masked(GREEN, MaskImage::Unsupported)
    };
    let el = tb.block(Some(html), fade, r(10.0, 10.0, 20.0, 20.0));
    tb.text(el, ComputedStyle::default(), 12.0, 20.0);
    assert_eq!(ops(&tb.build()), vec![Op::Text(Color::BLACK)]);
}

/// A gradient mask wraps the element and its content like an image mask,
/// its tile the border box (stripe.com's ticker hides the incoming digits
/// below its box this way).
#[test]
fn gradient_mask_wraps_the_element() {
    let gradient = Gradient {
        kind: GradientKind::Linear(LinearDirection::Angle(180.0)),
        stops: vec![
            ColorStop {
                color: Color::BLACK,
                position: None,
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
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let style = ComputedStyle {
        mask_image: MaskImage::Gradient(Arc::new(gradient)),
        ..bg(GREEN)
    };
    let el = tb.block(Some(html), style, r(10.0, 10.0, 20.0, 30.0));
    tb.text(el, ComputedStyle::default(), 12.0, 20.0);
    assert_eq!(
        ops(&tb.build()),
        vec![
            Op::GradientMask(r(10.0, 10.0, 20.0, 30.0)),
            Op::Fill(GREEN),
            Op::Text(Color::BLACK),
            Op::Pop
        ]
    );
}

/// A mask that is opaque everywhere (`radial-gradient(#fff, #000)`, which
/// apple.com puts over its films) only clips: a layer for it would keep the
/// film from being drawn by itself.
#[test]
fn an_opaque_gradient_mask_is_a_clip() {
    let stop = |color| ColorStop {
        color,
        position: None,
    };
    let gradient = Gradient {
        kind: GradientKind::Linear(LinearDirection::Angle(180.0)),
        stops: vec![stop(Color::WHITE), stop(Color::BLACK)],
        repeating: false,
        hints: Vec::new(),
        interpolation: None,
    };
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let style = ComputedStyle {
        mask_image: MaskImage::Gradient(Arc::new(gradient)),
        ..bg(GREEN)
    };
    let area = r(10.0, 10.0, 20.0, 30.0);
    tb.block(Some(html), style, area);
    let painted = ops(&tb.build());
    assert_eq!(painted, vec![Op::Push(area), Op::Fill(GREEN), Op::Pop]);
}

/// Further `url()` layers paint under the first, the last listed lowest.
#[test]
fn extra_background_layers_paint_below_the_first() {
    const TOP: &str = "https://example.com/top.png";
    const MID: &str = "https://example.com/mid.png";
    const LOW: &str = "https://example.com/low.png";
    let image = || Arc::new(DecodedImage::raster(10, 10, vec![255; 400]));
    let at = |x: f32| LayerGeometry {
        position_x: LengthPercentage::Px(x),
        repeat_x: false,
        repeat_y: false,
        ..LayerGeometry::INITIAL
    };
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    tb.block(
        Some(html),
        ComputedStyle {
            background_image: Some(url(TOP)),
            background_geometry: Some(Arc::new(at(0.0))),
            background_layers: vec![
                lumen_common::style::ImageLayer {
                    url: url(MID),
                    geometry: at(20.0),
                },
                lumen_common::style::ImageLayer {
                    url: url(LOW),
                    geometry: at(40.0),
                },
            ]
            .into(),
            ..ComputedStyle::default()
        },
        r(0.0, 0.0, 100.0, 50.0),
    );
    css_images(&mut tb, &[(TOP, image()), (MID, image()), (LOW, image())]);
    assert_eq!(
        ops(&tb.build()),
        vec![
            Op::Tiled(r(40.0, 0.0, 10.0, 10.0)),
            Op::Tiled(r(20.0, 0.0, 10.0, 10.0)),
            Op::Tiled(r(0.0, 0.0, 10.0, 10.0)),
        ]
    );
}

#[test]
fn background_image_follows_size_position_and_repeat() {
    const BG: &str = "https://example.com/bg.png";
    let image = Arc::new(DecodedImage::raster(10, 10, vec![255; 400]));
    let style = |geometry: LayerGeometry| ComputedStyle {
        background_image: Some(url(BG)),
        background_geometry: Some(Arc::new(geometry)),
        ..bg(BLUE)
    };
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    // `no-repeat right center`.
    tb.block(
        Some(html),
        style(LayerGeometry {
            position_x: LengthPercentage::Percent(1.0),
            position_y: LengthPercentage::Percent(0.5),
            repeat_x: false,
            repeat_y: false,
            ..LayerGeometry::INITIAL
        }),
        r(0.0, 0.0, 100.0, 50.0),
    );
    // `contain` in a 40×20 box: 20×20, at the left.
    tb.block(
        Some(html),
        style(LayerGeometry {
            size: LayerSize::Contain,
            ..LayerGeometry::INITIAL
        }),
        r(0.0, 60.0, 40.0, 20.0),
    );
    // Not decoded yet: only the color.
    tb.block(
        Some(html),
        ComputedStyle {
            background_image: Some(url("https://example.com/other.png")),
            ..bg(BLUE)
        },
        r(0.0, 90.0, 10.0, 10.0),
    );
    // An SVG with just a `viewBox` has no size of its own: it fits.
    const LOGO: &str = "https://example.com/logo.svg";
    tb.block(
        Some(html),
        ComputedStyle {
            background_image: Some(url(LOGO)),
            ..bg(BLUE)
        },
        r(0.0, 110.0, 50.0, 20.0),
    );
    let logo = Arc::new(DecodedImage {
        natural_size: false,
        ..DecodedImage::raster(100, 20, vec![255; 8000])
    });
    css_images(&mut tb, &[(BG, image), (LOGO, logo)]);
    let list = tb.build();
    assert_eq!(
        ops(&list),
        vec![
            Op::Fill(BLUE),
            Op::Tiled(r(90.0, 20.0, 10.0, 10.0)),
            Op::Fill(BLUE),
            Op::Tiled(r(0.0, 60.0, 20.0, 20.0)),
            Op::Fill(BLUE),
            Op::Fill(BLUE),
            Op::Tiled(r(0.0, 110.0, 50.0, 10.0)),
        ]
    );
    let DisplayItem::TiledImage { tiling, .. } = &list.items[1] else {
        unreachable!()
    };
    assert!(!tiling.repeat_x && !tiling.repeat_y);
    assert_eq!(tiling.area, r(0.0, 0.0, 100.0, 50.0));
}

/// The whole Wikipedia icon path: an SVG decoded by `ImageCodec`, used as
/// the mask of a 20×20 `#202122` box, built and rasterized. Only the
/// icon's shape is painted (before the fix this was a solid dark square).
#[test]
fn wikipedia_icon_end_to_end() {
    use lumen_common::display::{FrameBufferMut, RasterParams, Rasterizer};
    use lumen_common::fakes::FixedWidthText;
    use lumen_common::geom::Point;
    use lumen_common::image::ImageDecoder;

    // Left half of the 20×20 viewBox filled.
    let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20" viewBox="0 0 20 20" fill="#000"><path d="M0 0h10v20H0z"/></svg>"##;
    let icon = Arc::new(
        lumen_paint::ImageCodec::new()
            .decode(svg, Some("image/svg+xml"))
            .unwrap(),
    );
    let dark = Color::rgb(0x20, 0x21, 0x22);
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let style = ComputedStyle {
        mask_geometry: Some(Arc::new(LayerGeometry {
            size: LayerSize::Explicit(LengthPercentageAuto::Px(20.0), LengthPercentageAuto::Auto),
            position_x: LengthPercentage::Percent(0.5),
            position_y: LengthPercentage::Percent(0.5),
            repeat_x: false,
            repeat_y: false,
            density: 1.0,
        })),
        ..masked(dark, MaskImage::Url(Arc::new(url(ICON))))
    };
    tb.block(Some(html), style, r(10.0, 10.0, 20.0, 20.0));
    css_images(&mut tb, &[(ICON, icon)]);
    let list = tb.build();

    let (w, h) = (40u32, 40u32);
    let mut pixels = vec![0u32; (w * h) as usize];
    let mut fb = FrameBufferMut {
        width: w,
        height: h,
        pixels: &mut pixels,
    };
    let params = RasterParams {
        dest: r(0.0, 0.0, w as f32, h as f32),
        scroll: Point::ZERO,
        scale: 1.0,
        fixed_offset: lumen_common::geom::Point::ZERO,
    };
    Painter::new().rasterize(&list, &FixedWidthText, &mut fb, &params);
    let at = |x: u32, y: u32| pixels[(y * w + x) as usize];
    assert_eq!(at(14, 20), 0x20_21_22, "inside the icon shape");
    assert_eq!(at(10, 10), 0x20_21_22, "icon corner");
    assert_eq!(at(25, 20), 0xFF_FF_FF, "transparent part of the icon");
    assert_eq!(at(5, 5), 0xFF_FF_FF, "outside the box");
}

// --- form controls (phase 3) ---------------------------------------------------

use lumen_common::display::Icon;
use lumen_common::dom::ElementState;
use lumen_common::layout::Widget;
use lumen_paint::{ACCENT_DARK, ACCENT_LIGHT};

const FIELD: Color = Color::WHITE;
const FRAME: Color = Color::rgb(0x76, 0x76, 0x76);

/// An inline-block control style with a field background and, if `border`,
/// a 1 px gray border.
fn control_style(border: bool) -> ComputedStyle {
    ComputedStyle {
        display: Display::InlineBlock,
        background_color: FIELD,
        border_style: Edges::all(if border {
            BorderStyle::Solid
        } else {
            BorderStyle::None
        }),
        border_width: Edges::all(if border { 1.0 } else { 0.0 }),
        border_color: Edges::all(FRAME),
        ..ComputedStyle::default()
    }
}

fn control(
    tb: &mut TreeBuilder,
    parent: FragmentId,
    style: ComputedStyle,
    rect: Rect,
    widget: Widget,
) -> FragmentId {
    control_in(tb, parent, style, rect, widget, ElementState::NONE)
}

/// A control whose element is in `state`.
fn control_in(
    tb: &mut TreeBuilder,
    parent: FragmentId,
    style: ComputedStyle,
    rect: Rect,
    widget: Widget,
    state: ElementState,
) -> FragmentId {
    let border = if style.border_style.top == BorderStyle::None {
        0.0
    } else {
        style.border_width.top
    };
    let id = tb.add(
        Some(parent),
        style,
        rect,
        FragmentKind::Control(widget, state),
    );
    tb.tree.fragments[id.index()].border = Edges::all(border);
    id
}

fn checkbox(style: ComputedStyle, checked: bool, indeterminate: bool) -> DisplayList {
    checkbox_in(style, checked, indeterminate, ElementState::NONE)
}

fn checkbox_in(
    style: ComputedStyle,
    checked: bool,
    indeterminate: bool,
    state: ElementState,
) -> DisplayList {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    control_in(
        &mut tb,
        html,
        style,
        r(10.0, 10.0, 13.0, 13.0),
        Widget::Checkbox {
            checked,
            indeterminate,
        },
        state,
    );
    tb.build()
}

fn icon_of(list: &DisplayList) -> Option<(Rect, Icon, Color)> {
    list.items.iter().find_map(|item| match item {
        DisplayItem::Icon { rect, icon, color } => Some((*rect, *icon, *color)),
        _ => None,
    })
}

#[test]
fn checked_checkbox_emits_box_fill_and_check() {
    let list = checkbox(control_style(true), true, false);
    assert_eq!(
        ops(&list),
        [
            Op::Fill(FIELD),
            Op::Border,
            Op::Fill(ACCENT_LIGHT),
            Op::Icon(Icon::Check)
        ]
    );
    let (rect, _, color) = icon_of(&list).unwrap();
    assert_eq!(rect, r(10.0, 10.0, 13.0, 13.0));
    assert_eq!(color, Color::WHITE, "white mark on the light accent");
    // The accent fill covers the border box with the default 2 px radius.
    match &list.items[2] {
        DisplayItem::Rect { rect, radii, .. } => {
            assert_eq!(*rect, r(10.0, 10.0, 13.0, 13.0));
            assert_eq!(*radii, CornerRadii::uniform(2.0));
        }
        other => panic!("expected the accent fill, got {other:?}"),
    }
}

#[test]
fn unchecked_checkbox_emits_no_icon() {
    let list = checkbox(control_style(true), false, false);
    assert_eq!(ops(&list), [Op::Fill(FIELD), Op::Border]);
    // Without a CSS border paint draws the native frame instead.
    let list = checkbox(control_style(false), false, false);
    assert_eq!(ops(&list), [Op::Fill(FIELD), Op::Fill(FIELD), Op::Border]);
    assert!(icon_of(&list).is_none());
}

#[test]
fn indeterminate_checkbox_emits_dash() {
    for checked in [false, true] {
        let list = checkbox(control_style(true), checked, true);
        assert_eq!(
            ops(&list),
            [
                Op::Fill(FIELD),
                Op::Border,
                Op::Fill(ACCENT_LIGHT),
                Op::Icon(Icon::Dash)
            ]
        );
    }
}

#[test]
fn accent_color_scheme_and_disabled() {
    let accent = checkbox(
        ComputedStyle {
            accent_color: Some(Color::rgb(0xFF, 0xEE, 0x00)),
            ..bare_control()
        },
        true,
        false,
    );
    assert_eq!(
        ops(&accent),
        [
            Op::Fill(Color::rgb(0xFF, 0xEE, 0x00)),
            Op::Icon(Icon::Check)
        ]
    );
    assert_eq!(
        icon_of(&accent).unwrap().2,
        Color::BLACK,
        "dark mark on yellow"
    );

    let dark = checkbox(
        ComputedStyle {
            color_scheme: ColorScheme::Dark,
            ..bare_control()
        },
        true,
        false,
    );
    assert_eq!(ops(&dark), [Op::Fill(ACCENT_DARK), Op::Icon(Icon::Check)]);
    assert_eq!(icon_of(&dark).unwrap().2, Color::BLACK);

    // Disabledness comes from the element state, not from the style: a
    // gray-text control is not disabled, and a disabled one is gray (as
    // Chromium's) whatever its colors.
    let gray = Color::rgb(0x6D, 0x6D, 0x6D);
    let gray_text = checkbox(
        ComputedStyle {
            color: gray,
            ..bare_control()
        },
        true,
        false,
    );
    assert_eq!(
        ops(&gray_text),
        [Op::Fill(ACCENT_LIGHT), Op::Icon(Icon::Check)]
    );
    let author_colored = ComputedStyle {
        color: GREEN,
        accent_color: Some(RED),
        ..bare_control()
    };
    let disabled = checkbox_in(author_colored.clone(), true, false, ElementState::DISABLED);
    let light = Color::rgb(0xD1, 0xD1, 0xD1);
    assert_eq!(ops(&disabled), [Op::Fill(light), Op::Icon(Icon::Check)]);
    let dark_disabled = checkbox_in(
        ComputedStyle {
            color_scheme: ColorScheme::Dark,
            ..author_colored.clone()
        },
        true,
        false,
        ElementState::DISABLED,
    );
    assert_eq!(
        ops(&dark_disabled),
        [
            Op::Fill(Color::rgb(0x75, 0x75, 0x75)),
            Op::Icon(Icon::Check)
        ]
    );
    // Unchecked and disabled: the native frame fades.
    let frame = checkbox_in(author_colored, false, false, ElementState::DISABLED);
    match frame.items.last() {
        Some(DisplayItem::Border { colors, .. }) => {
            assert_eq!(colors.top, light);
        }
        other => panic!("expected the native frame, got {other:?}"),
    }
}

/// The focus ring: the last item, a 2 px accent ring 1 px outside `inner`.
fn assert_focus_ring(list: &DisplayList, inner: Rect, inner_radius: f32) {
    match list.items.last() {
        Some(DisplayItem::Border {
            rect,
            widths,
            colors,
            styles,
            radii,
        }) => {
            let outer = r(
                inner.x - 3.0,
                inner.y - 3.0,
                inner.width + 6.0,
                inner.height + 6.0,
            );
            assert_eq!(*rect, outer);
            assert_eq!(*widths, Edges::all(2.0));
            assert_eq!(*colors, Edges::all(ACCENT_LIGHT));
            assert_eq!(*styles, Edges::all(BorderStyle::Solid));
            assert_eq!(*radii, CornerRadii::uniform(inner_radius + 3.0));
        }
        other => panic!("expected the focus ring, got {other:?}"),
    }
}

#[test]
fn focus_visible_checkbox_radio_and_range_get_a_ring() {
    let focus = ElementState::FOCUS_VISIBLE;
    let boxed = r(10.0, 10.0, 13.0, 13.0);
    for checked in [false, true] {
        let list = checkbox_in(bare_control(), checked, false, focus);
        assert_focus_ring(&list, boxed, 2.0);
        // Without the flag there is no ring.
        let plain = checkbox(bare_control(), checked, false);
        assert_eq!(list.items.len(), plain.items.len() + 1);
        assert!(!plain.items.iter().any(|item| matches!(
            item,
            DisplayItem::Border { widths, .. } if widths.top == 2.0
        )));
    }

    let widget_list = |widget: Widget, rect: Rect, state: ElementState| {
        let mut tb = TreeBuilder::new();
        let html = root(&mut tb);
        control_in(&mut tb, html, bare_control(), rect, widget, state);
        tb.build()
    };
    // Radio: around the circle (centred square of the border box).
    let radio = widget_list(
        Widget::Radio { checked: true },
        r(0.0, 0.0, 20.0, 16.0),
        focus,
    );
    assert_focus_ring(&radio, r(2.0, 0.0, 16.0, 16.0), 8.0);
    // Range: around the border box.
    let range = widget_list(
        Widget::Range { fraction: 0.5 },
        r(5.0, 5.0, 100.0, 16.0),
        focus,
    );
    assert_focus_ring(&range, r(5.0, 5.0, 100.0, 16.0), 2.0);
    // Drop-downs and text fields show focus with their CSS border instead.
    let dropdown = widget_list(Widget::Dropdown, r(0.0, 0.0, 100.0, 20.0), focus);
    assert!(matches!(
        dropdown.items.last(),
        Some(DisplayItem::Icon { .. })
    ));
    let field = widget_list(Widget::Plain, r(0.0, 0.0, 100.0, 20.0), focus);
    assert!(field.items.is_empty());
}

/// A control style without background and border.
fn bare_control() -> ComputedStyle {
    ComputedStyle {
        background_color: Color::TRANSPARENT,
        ..control_style(false)
    }
}

#[test]
fn control_children_are_clipped_to_the_padding_box() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let style = ComputedStyle {
        border_style: Edges::all(BorderStyle::Solid),
        border_width: Edges::all(2.0),
        border_radius: [CornerRadius::px(4.0); 4],
        ..control_style(true)
    };
    let input = control(
        &mut tb,
        html,
        style,
        r(10.0, 10.0, 100.0, 20.0),
        Widget::Plain,
    );
    tb.tree.fragments[input.index()].border = Edges::all(2.0);
    tb.tree.fragments[input.index()].padding = Edges::all(1.0);
    // Selection highlight box, then the (overflowing, scrolled) inner text.
    let highlight = ComputedStyle {
        display: Display::Block,
        background_color: BLUE,
        ..ComputedStyle::default()
    };
    tb.block(Some(input), highlight, r(13.0, 13.0, 30.0, 14.0));
    tb.text(
        input,
        ComputedStyle {
            color: GREEN,
            ..ComputedStyle::default()
        },
        -5.0,
        25.0,
    );
    let after = ComputedStyle {
        display: Display::InlineBlock,
        ..bg(RED)
    };
    tb.block(Some(html), after, r(10.0, 40.0, 10.0, 10.0));
    let list = tb.build();
    let padding_box = r(12.0, 12.0, 96.0, 16.0);
    assert_eq!(
        ops(&list),
        [
            Op::Fill(FIELD),
            Op::Border,
            Op::Push(padding_box),
            Op::Fill(BLUE),
            Op::Text(GREEN),
            Op::Pop,
            Op::Fill(RED),
        ]
    );
    match &list.items[2] {
        DisplayItem::PushClip { radii, .. } => assert_eq!(*radii, CornerRadii::uniform(2.0)),
        other => panic!("expected the padding clip, got {other:?}"),
    }
}

#[test]
fn block_level_control_paints_widget_and_clipped_text() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let style = ComputedStyle {
        display: Display::Block,
        color: GREEN,
        ..control_style(true)
    };
    let select = control(
        &mut tb,
        html,
        style.clone(),
        r(0.0, 0.0, 100.0, 20.0),
        Widget::Dropdown,
    );
    tb.tree.fragments[select.index()].padding = Edges::new(1.0, 20.0, 1.0, 2.0);
    tb.text(select, style, 3.0, 15.0);
    let list = tb.build();
    assert_eq!(
        ops(&list),
        [
            Op::Fill(FIELD),
            Op::Border,
            Op::Icon(Icon::ChevronDown),
            Op::Push(r(1.0, 1.0, 98.0, 18.0)),
            Op::Text(GREEN),
            Op::Pop,
        ]
    );
    // Chevron: in the arrow area (17 px) at the
    // inline end of the content box (3..79 × 2..18), text color.
    let (rect, _, color) = icon_of(&list).unwrap();
    assert_eq!(rect, r(62.0, 1.5, 17.0, 17.0));
    assert_eq!(color, GREEN);
}

#[test]
fn rtl_dropdown_chevron_at_the_left() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let style = ComputedStyle {
        direction: lumen_common::style::Direction::Rtl,
        ..control_style(false)
    };
    let select = control(
        &mut tb,
        html,
        style,
        r(0.0, 0.0, 100.0, 20.0),
        Widget::Dropdown,
    );
    tb.tree.fragments[select.index()].padding = Edges::new(2.0, 2.0, 2.0, 20.0);
    let (rect, icon, _) = icon_of(&tb.build()).unwrap();
    assert_eq!((rect, icon), (r(20.0, 1.5, 17.0, 17.0), Icon::ChevronDown));
}

/// A drop-down as `lumen-layout` emits it: 17 px reserved for the arrow at the
/// inline end of the content box, whatever the font; the arrow does not shrink
/// with the box (as Chromium's).
#[test]
fn dropdown_chevron_fits_layouts_arrow_area() {
    use lumen_common::style::Direction;
    for (direction, area_x) in [(Direction::Ltr, 101.0), (Direction::Rtl, 2.0)] {
        for content_h in [15.0f32, 17.0, 22.0] {
            let mut tb = TreeBuilder::new();
            let html = root(&mut tb);
            let style = ComputedStyle {
                direction,
                ..control_style(true)
            };
            let rect = r(0.0, 0.0, 120.0, content_h + 4.0);
            let select = control(&mut tb, html, style, rect, Widget::Dropdown);
            tb.tree.fragments[select.index()].padding = Edges::all(1.0);
            let (icon, _, _) = icon_of(&tb.build()).unwrap();
            // Content box: x 2..118; arrow area: 17 px at its inline end.
            assert_eq!((icon.width, icon.height), (17.0, 17.0));
            assert!(
                icon.x >= area_x && icon.max_x() <= area_x + 17.0,
                "{icon:?}"
            );
            assert_eq!(icon.x - area_x, area_x + 17.0 - icon.max_x(), "centred");
            assert_eq!(icon.y - 2.0, 2.0 + content_h - icon.max_y(), "centred");
        }
    }
}

#[test]
fn radio_ring_and_dot() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    control(
        &mut tb,
        html,
        control_style(false),
        r(0.0, 0.0, 20.0, 20.0),
        Widget::Radio { checked: true },
    );
    control(
        &mut tb,
        html,
        control_style(false),
        r(30.0, 0.0, 20.0, 20.0),
        Widget::Radio { checked: false },
    );
    let list = tb.build();
    assert_eq!(
        ops(&list),
        [
            // Checked: CSS background, accent disc, field gap, accent dot.
            Op::Fill(FIELD),
            Op::Fill(ACCENT_LIGHT),
            Op::Fill(FIELD),
            Op::Fill(ACCENT_LIGHT),
            // Unchecked: CSS background, native frame.
            Op::Fill(FIELD),
            Op::Fill(FIELD),
            Op::Border,
        ]
    );
    let rects: Vec<(Rect, CornerRadii)> = list.items[1..4]
        .iter()
        .map(|item| match item {
            DisplayItem::Rect { rect, radii, .. } => (*rect, *radii),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        rects[0],
        (r(0.0, 0.0, 20.0, 20.0), CornerRadii::uniform(10.0))
    );
    assert_eq!(rects[1].0, r(2.0, 2.0, 16.0, 16.0));
    assert_eq!(rects[2].0, r(5.0, 5.0, 10.0, 10.0));
}

fn range_items(fraction: f32, direction: lumen_common::style::Direction) -> Vec<DisplayItem> {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let style = ComputedStyle {
        background_color: Color::TRANSPARENT,
        direction,
        ..control_style(false)
    };
    let range = control(
        &mut tb,
        html,
        style,
        r(10.0, 10.0, 104.0, 20.0),
        Widget::Range { fraction },
    );
    tb.tree.fragments[range.index()].padding = Edges::new(2.0, 2.0, 2.0, 2.0);
    tb.build().items
}

fn rect_center(item: &DisplayItem) -> (f32, f32) {
    match item {
        DisplayItem::Rect { rect, .. } => (rect.x + rect.width / 2.0, rect.y + rect.height / 2.0),
        other => panic!("{other:?}"),
    }
}

#[test]
fn range_track_progress_and_centred_thumb() {
    use lumen_common::style::Direction;
    let items = range_items(0.5, Direction::Ltr);
    // Track, track ring, progress, thumb.
    assert_eq!(items.len(), 4);
    assert!(matches!(items[1], DisplayItem::Border { .. }));
    // Content box: (12, 12) 100 × 16 → centre (62, 20).
    assert_eq!(rect_center(&items[3]), (62.0, 20.0));
    match &items[3] {
        DisplayItem::Rect { rect, color, radii } => {
            assert_eq!(*rect, r(54.0, 12.0, 16.0, 16.0));
            assert_eq!(*color, ACCENT_LIGHT);
            assert_eq!(*radii, CornerRadii::uniform(8.0));
        }
        other => panic!("{other:?}"),
    }
    match &items[2] {
        DisplayItem::Rect { rect, color, .. } => {
            assert_eq!(*color, ACCENT_LIGHT);
            assert_eq!(*rect, r(12.0, 16.0, 50.0, 8.0));
        }
        other => panic!("{other:?}"),
    }
    match &items[0] {
        DisplayItem::Rect { rect, .. } => assert_eq!(*rect, r(12.0, 16.0, 100.0, 8.0)),
        other => panic!("{other:?}"),
    }
    // Ends: the thumb stays inside the content box.
    assert_eq!(rect_center(&range_items(0.0, Direction::Ltr)[3]).0, 20.0);
    assert_eq!(rect_center(&range_items(1.0, Direction::Ltr)[3]).0, 104.0);
    assert_eq!(
        rect_center(&range_items(f32::NAN, Direction::Ltr)[3]).0,
        20.0
    );
    // RTL: minimum at the right.
    assert_eq!(rect_center(&range_items(0.25, Direction::Rtl)[3]).0, 83.0);
}

#[test]
fn hidden_control_paints_no_widget() {
    let list = checkbox(
        ComputedStyle {
            visibility: Visibility::Hidden,
            ..control_style(true)
        },
        true,
        false,
    );
    assert!(list.items.is_empty());
}

#[test]
fn translucent_control_widget_takes_opacity() {
    let list = checkbox(
        ComputedStyle {
            opacity: 0.5,
            ..bare_control()
        },
        true,
        false,
    );
    assert_eq!(
        ops(&list),
        [
            Op::Filter(r(10.0, 10.0, 13.0, 13.0)),
            Op::Fill(ACCENT_LIGHT),
            Op::Icon(Icon::Check),
            Op::Pop
        ]
    );
}

#[test]
fn checkbox_and_radio_pixels() {
    use lumen_common::display::{FrameBufferMut, RasterParams, Rasterizer};
    use lumen_common::fakes::FixedWidthText;
    use lumen_common::geom::Point;
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let checked = Widget::Checkbox {
        checked: true,
        indeterminate: false,
    };
    control(
        &mut tb,
        html,
        bare_control(),
        r(0.0, 0.0, 13.0, 13.0),
        checked,
    );
    let radio = Widget::Radio { checked: false };
    control(
        &mut tb,
        html,
        bare_control(),
        r(20.0, 0.0, 13.0, 13.0),
        radio,
    );
    let list = tb.build();

    let (w, h) = (80u32, 30u32);
    let mut pixels = vec![0u32; (w * h) as usize];
    let mut fb = FrameBufferMut {
        width: w,
        height: h,
        pixels: &mut pixels,
    };
    let params = RasterParams {
        dest: r(0.0, 0.0, w as f32, h as f32),
        scroll: Point::ZERO,
        scale: 2.0,
        fixed_offset: lumen_common::geom::Point::ZERO,
    };
    Painter::new().rasterize(&list, &FixedWidthText, &mut fb, &params);
    let at = |x: u32, y: u32| pixels[(y * w + x) as usize];
    // Checkbox: accent fill in the top-left area, white mark on the
    // diagonal, square-ish (2 px radius) corners.
    assert_eq!(at(4, 4), 0x00_75_FF);
    assert_eq!(at(14, 12), 0xFF_FF_FF, "check mark");
    assert_eq!(at(0, 0), 0xFF_FF_FF, "rounded corner");
    // Unchecked radio: gray ring, white inside, white outside the circle.
    assert_eq!(at(53, 13), 0xFF_FF_FF, "inside");
    assert_ne!(at(40, 13), 0xFF_FF_FF, "ring at the left edge");
    assert_eq!(at(41, 1), 0xFF_FF_FF, "outside the circle");
}

// --- transforms ------------------------------------------------------------

/// A block with `transform` `t` (and `origin`), registered with its
/// resolved transform the way layout does.
fn transformed(
    tb: &mut TreeBuilder,
    parent: FragmentId,
    mut style: ComputedStyle,
    rect: Rect,
    t: lumen_common::style::Transform,
    origin: lumen_common::style::TransformOrigin,
) -> FragmentId {
    style.transform = Some(t);
    style.transform_origin = origin;
    let id = tb.block(Some(parent), style, rect);
    tb.tree.transforms.push((id, t.resolve(origin, &rect)));
    id
}

/// Rasterize `list` into a 100×100 buffer; returns a pixel reader.
fn raster_100(list: &DisplayList) -> impl Fn(u32, u32) -> u32 + use<> {
    use lumen_common::display::{FrameBufferMut, RasterParams, Rasterizer};
    use lumen_common::fakes::FixedWidthText;
    let (w, h) = (100u32, 100u32);
    let mut pixels = vec![0u32; (w * h) as usize];
    let mut fb = FrameBufferMut {
        width: w,
        height: h,
        pixels: &mut pixels,
    };
    let params = RasterParams {
        dest: r(0.0, 0.0, w as f32, h as f32),
        scroll: lumen_common::geom::Point::ZERO,
        scale: 1.0,
        fixed_offset: lumen_common::geom::Point::ZERO,
    };
    Painter::new().rasterize(list, &FixedWidthText, &mut fb, &params);
    move |x, y| pixels[(y * w + x) as usize]
}

fn translate_px(x: f32, y: f32) -> lumen_common::style::Transform {
    lumen_common::style::Transform {
        scale_x: 1.0,
        scale_y: 1.0,
        translate_x: LengthPercentage::Px(x),
        translate_y: LengthPercentage::Px(y),
    }
}

fn scale(s: f32) -> lumen_common::style::Transform {
    lumen_common::style::Transform {
        scale_x: s,
        scale_y: s,
        translate_x: LengthPercentage::ZERO,
        translate_y: LengthPercentage::ZERO,
    }
}

#[test]
fn translate_moves_the_subtree_and_its_clips() {
    use lumen_common::style::TransformOrigin;
    let mut tb = TreeBuilder::new();
    let root = root(&mut tb);
    let clipper = ComputedStyle {
        overflow_x: Overflow::Hidden,
        overflow_y: Overflow::Hidden,
        ..bg(RED)
    };
    let parent = transformed(
        &mut tb,
        root,
        clipper,
        r(10.0, 10.0, 20.0, 20.0),
        translate_px(30.0, 5.0),
        TransformOrigin::CENTER,
    );
    tb.block(Some(parent), bg(BLUE), r(10.0, 10.0, 40.0, 40.0));
    tb.text(parent, bg(Color::TRANSPARENT), 12.0, 20.0);
    let list = tb.build();
    // Glyphs move with the box.
    let glyph = list
        .items
        .iter()
        .find_map(|i| match i {
            DisplayItem::Glyphs {
                glyphs, font_size, ..
            } => Some((glyphs[0].x, glyphs[0].y, *font_size)),
            _ => None,
        })
        .unwrap();
    assert_eq!(glyph, (42.0, 25.0, 10.0));
    let at = raster_100(&list);
    // Painted at (40, 15)–(60, 35); the child is clipped to that box.
    assert_eq!(at(55, 30), 0x00_00_FF);
    assert_eq!(at(59, 34), 0x00_00_FF);
    assert_eq!(at(65, 20), 0xFF_FF_FF, "clip moved with the box");
    assert_eq!(at(15, 15), 0xFF_FF_FF, "nothing left at the layout box");
    assert_eq!(at(45, 12), 0xFF_FF_FF);
}

#[test]
fn scale_around_the_transform_origin() {
    use lumen_common::style::TransformOrigin;
    let mut tb = TreeBuilder::new();
    let root = root(&mut tb);
    let top_left = TransformOrigin {
        x: LengthPercentage::ZERO,
        y: LengthPercentage::ZERO,
        z: 0.0,
    };
    // Scaled ×2 from its top-left corner: (20, 20)–(60, 60).
    let red = transformed(
        &mut tb,
        root,
        bg(RED),
        r(20.0, 20.0, 20.0, 20.0),
        scale(2.0),
        top_left,
    );
    // A child scales with its parent: (30, 30)–(40, 40) is painted at
    // (40, 40)–(60, 60).
    tb.block(Some(red), bg(GREEN), r(30.0, 30.0, 10.0, 10.0));
    // Scaled ×0.5 around its center (70, 70): (65, 65)–(75, 75).
    transformed(
        &mut tb,
        root,
        bg(BLUE),
        r(60.0, 60.0, 20.0, 20.0),
        scale(0.5),
        TransformOrigin::CENTER,
    );
    let at = raster_100(&tb.build());
    assert_eq!(at(21, 21), 0xFF_00_00);
    assert_eq!(at(38, 55), 0xFF_00_00);
    assert_eq!(at(45, 45), 0x00_FF_00);
    assert_eq!(at(59, 59), 0x00_FF_00);
    assert_eq!(at(61, 30), 0xFF_FF_FF);
    assert_eq!(at(19, 30), 0xFF_FF_FF);
    assert_eq!(at(66, 66), 0x00_00_FF);
    assert_eq!(at(74, 74), 0x00_00_FF);
    assert_eq!(at(63, 63), 0xFF_FF_FF);
    assert_eq!(at(77, 77), 0xFF_FF_FF);
}

#[test]
fn transformed_boxes_are_stacking_contexts() {
    let mut tb = TreeBuilder::new();
    let root = root(&mut tb);
    // As a stacking context (z-index 0) the transformed block paints after
    // the later in-flow block, not in tree order.
    transformed(
        &mut tb,
        root,
        bg(RED),
        r(0.0, 0.0, 50.0, 50.0),
        translate_px(0.0, 0.0),
        lumen_common::style::TransformOrigin::CENTER,
    );
    tb.block(Some(root), bg(GREEN), r(0.0, 0.0, 50.0, 50.0));
    assert_eq!(ops(&tb.build()), vec![Op::Fill(GREEN), Op::Fill(RED)]);
}

#[test]
fn viewport_fixed_content_is_bracketed() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let mut style = bg(RED);
    style.position = Position::Fixed;
    tb.block(Some(html), style, r(10.0, 20.0, 100.0, 50.0));
    let list = tb.build();
    assert_eq!(
        ops(&list),
        [Op::Fixed, Op::Fill(RED), Op::Fixed],
        "the fixed subtree is painted between PushFixed and PopFixed"
    );
}

#[test]
fn box_shadows_paint_below_and_above_the_background() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let mut style = bg(RED);
    style.box_shadow = Arc::from([
        BoxShadow {
            offset_x: 0.0,
            offset_y: 2.0,
            blur: 4.0,
            spread: 0.0,
            color: Color::BLACK,
            inset: false,
        },
        BoxShadow {
            offset_x: 0.0,
            offset_y: 0.0,
            blur: 0.0,
            spread: 2.0,
            color: Color::BLACK,
            inset: true,
        },
    ]);
    tb.block(Some(html), style, r(10.0, 10.0, 50.0, 50.0));
    assert_eq!(
        ops(&tb.build()),
        [Op::Shadow(false), Op::Fill(RED), Op::Shadow(true)],
        "outer shadows paint below the background, inset ones above it"
    );
}

#[test]
fn top_layer_paints_after_the_document() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    // The top-layer box comes first in document order but paints last.
    let top = tb.block(Some(html), bg(RED), r(0.0, 0.0, 100.0, 100.0));
    tb.block(Some(html), bg(BLUE), r(0.0, 0.0, 100.0, 100.0));
    tb.tree.top_layer = vec![top];
    assert_eq!(ops(&tb.build()), [Op::Fill(BLUE), Op::Fill(RED)]);
}

/// `border-image` replaces the border: a gradient source sized to the
/// border box, sliced 128 px from the right and stretched into a 320 px
/// right border (learn.microsoft.com's hero fade painted a white block).
/// Without a source the border paints as usual.
#[test]
fn border_image_gradient_replaces_the_border() {
    use lumen_common::style::{BorderImage, BorderImageLength, BorderImageSource};
    let gradient = Gradient {
        kind: GradientKind::Linear(LinearDirection::Angle(90.0)),
        stops: vec![
            ColorStop {
                color: RED,
                position: None,
            },
            ColorStop {
                color: BLUE,
                position: None,
            },
        ],
        repeating: false,
        hints: Vec::new(),
        interpolation: None,
    };
    let build = |source: Option<BorderImageSource>| {
        let mut tb = TreeBuilder::new();
        let html = root(&mut tb);
        let mut style = ComputedStyle::default();
        style.border_style.right = BorderStyle::Solid;
        style.border_color.right = Color::WHITE;
        style.border_image = Some(Arc::new(BorderImage {
            source,
            slice: [
                BorderImageLength::Number(0.0),
                BorderImageLength::Number(128.0),
                BorderImageLength::Number(0.0),
                BorderImageLength::Number(0.0),
            ],
            ..BorderImage::INITIAL
        }));
        let div = tb.block(Some(html), style, r(0.0, 0.0, 500.0, 100.0));
        tb.tree.fragments[div.index()].border = Edges::new(0.0, 320.0, 0.0, 0.0);
        ops(&tb.build())
    };
    assert_eq!(
        build(Some(BorderImageSource::Gradient(gradient))),
        [Op::Gradient(r(180.0 - 372.0 * 2.5, 0.0, 1250.0, 100.0))]
    );
    assert_eq!(build(None), [Op::Border]);
}

#[test]
fn background_gradient_paints_with_its_layer_stack() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let mut style = bg(RED);
    style.background_gradients = Arc::from([Arc::new(GradientLayer {
        gradient: Gradient {
            kind: GradientKind::Linear(LinearDirection::Angle(90.0)),
            stops: vec![
                ColorStop {
                    color: RED,
                    position: None,
                },
                ColorStop {
                    color: BLUE,
                    position: None,
                },
            ],
            repeating: false,
            hints: Vec::new(),
            interpolation: None,
        },
        geometry: LayerGeometry::INITIAL,
        urls_above: 0,
    })]);
    tb.block(Some(html), style, r(10.0, 10.0, 50.0, 50.0));
    assert_eq!(
        ops(&tb.build()),
        [Op::Fill(RED), Op::Gradient(r(10.0, 10.0, 50.0, 50.0))]
    );
}

#[test]
fn video_fragment_emits_a_video_item() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let style = ComputedStyle {
        display: Display::Block,
        padding: lumen_common::geom::Edges::new(
            LengthPercentage::Px(2.0),
            LengthPercentage::Px(3.0),
            LengthPercentage::Px(4.0),
            LengthPercentage::Px(5.0),
        ),
        border_radius: [CornerRadius::px(8.0); 4],
        object_fit: ObjectFit::Contain,
        object_position: (
            LengthPercentage::Percent(1.0),
            LengthPercentage::Percent(0.0),
        ),
        ..ComputedStyle::default()
    };
    let surface: VideoSurfaceRef =
        lumen_common::fakes::StillSurface::new(None, Some((640, 360))).shared();
    let poster = Arc::new(DecodedImage::raster(4, 2, vec![255; 32]));
    tb.add(
        Some(html),
        style,
        r(10.0, 20.0, 120.0, 80.0),
        FragmentKind::Video(VideoFragment {
            surface: surface.clone(),
            poster: Some(poster.clone()),
            controls: lumen_common::media::ControlsBar::VIDEO,
            cues: None,
        }),
    );
    let list = tb.build();
    let item = list
        .items
        .iter()
        .find_map(|item| match item {
            DisplayItem::Video {
                rect,
                surface: s,
                poster: p,
                fit,
                position,
                opacity,
                controls,
            } => Some((*rect, s, p, *fit, *position, *opacity, *controls)),
            _ => None,
        })
        .expect("one video item");
    // Content box: the border box minus (zero) border and the padding.
    assert_eq!(item.0, r(10.0, 20.0, 120.0, 80.0));
    assert_eq!(item.1, &surface);
    assert_eq!(item.2.as_ref(), Some(&poster));
    assert_eq!(item.3, ObjectFit::Contain);
    assert_eq!(
        item.4,
        (
            LengthPercentage::Percent(1.0),
            LengthPercentage::Percent(0.0)
        )
    );
    assert_eq!(item.5, 1.0);
    assert_eq!(item.6, lumen_common::media::ControlsBar::VIDEO);
    // The `overflow: hidden` + inner border radii path runs before it.
    assert!(matches!(list.items[0], DisplayItem::PushClip { .. }));
}

/// `background-clip: text` paints the background through the subtree's
/// glyphs; `-webkit-text-fill-color: transparent` hides the glyphs
/// themselves. `padding-box` clips to the padding box.
#[test]
fn background_clip_text_and_padding_box() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let clipped = ComputedStyle {
        background_clip: BackgroundClip::Text,
        text_fill_color: Some(Color::TRANSPARENT),
        ..bg(RED)
    };
    let div = tb.block(Some(html), clipped.clone(), r(10.0, 10.0, 100.0, 50.0));
    tb.text(div, clipped, 12.0, 30.0);
    let list = tb.build();
    assert_eq!(ops(&list), [Op::TextMask(1), Op::Fill(RED), Op::Pop]);

    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let padded = ComputedStyle {
        background_clip: BackgroundClip::PaddingBox,
        ..bg(BLUE)
    };
    let div = tb.block(Some(html), padded, r(10.0, 10.0, 100.0, 50.0));
    tb.tree.fragments[div.index()].border = Edges::all(5.0);
    let list = tb.build();
    assert_eq!(
        ops(&list),
        [Op::Push(r(15.0, 15.0, 90.0, 40.0)), Op::Fill(BLUE), Op::Pop]
    );
}

/// `filter` wraps the element's painting and its descendants' in one
/// layer whose bounds cover the content plus the blur's reach.
#[test]
fn filter_wraps_the_subtree_in_a_layer() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let filtered = ComputedStyle {
        filter: vec![lumen_common::style::FilterOp::Blur(2.0)].into(),
        ..bg(RED)
    };
    let div = tb.block(Some(html), filtered, r(10.0, 10.0, 100.0, 50.0));
    tb.block(Some(div), bg(BLUE), r(10.0, 50.0, 20.0, 30.0));
    let list = tb.build();
    assert_eq!(
        ops(&list),
        [
            Op::Filter(r(4.0, 4.0, 112.0, 82.0)),
            Op::Fill(RED),
            Op::Fill(BLUE),
            Op::Pop
        ]
    );
}

/// A blending element gets a blend layer, and its stacking context an
/// isolated group, so it mixes only with that context's painting.
#[test]
fn mix_blend_mode_isolates_its_stacking_context() {
    use lumen_common::style::{BlendMode, Position};
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let context = ComputedStyle {
        position: Position::Relative,
        z_index: Some(0),
        ..bg(RED)
    };
    let group = tb.block(Some(html), context, r(0.0, 0.0, 100.0, 50.0));
    let plain = tb.block(
        Some(group),
        ComputedStyle::default(),
        r(0.0, 0.0, 100.0, 50.0),
    );
    let blending = ComputedStyle {
        mix_blend_mode: BlendMode::Multiply,
        ..bg(BLUE)
    };
    tb.block(Some(plain), blending, r(10.0, 10.0, 20.0, 20.0));
    assert_eq!(
        ops(&tb.build()),
        [
            Op::Filter(r(0.0, 0.0, 100.0, 50.0)),
            Op::Fill(RED),
            Op::Filter(r(10.0, 10.0, 20.0, 20.0)),
            Op::Fill(BLUE),
            Op::Pop,
            Op::Pop
        ]
    );
}

/// A layer reaches as far as what it contains is painted: descendants moved
/// by a transform (Leaflet's map tiles blend and are placed that way) and
/// their shadows were cut off at their untransformed place.
#[test]
fn layers_cover_transformed_descendants() {
    use lumen_common::geom::AxisTransform;
    use lumen_common::style::{BlendMode, Position, TransformOp, TransformOrigin};
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let context = ComputedStyle {
        position: Position::Relative,
        z_index: Some(0),
        ..ComputedStyle::default()
    };
    let group = tb.block(Some(html), context, r(0.0, 0.0, 0.0, 0.0));
    let tile = ComputedStyle {
        mix_blend_mode: BlendMode::PlusLighter,
        ..bg(BLUE)
    };
    let moved = tb.block(Some(group), tile, r(0.0, 0.0, 20.0, 20.0));
    // A quarter turn about its top left corner, below the moved tile.
    let turned = ComputedStyle {
        transform_matrix: Some([TransformOp::Linear([0.0, 1.0, -1.0, 0.0])].into()),
        transform_origin: TransformOrigin {
            x: LengthPercentage::ZERO,
            y: LengthPercentage::ZERO,
            z: 0.0,
        },
        ..bg(RED)
    };
    tb.block(Some(moved), turned, r(0.0, 20.0, 50.0, 10.0));
    tb.tree.transforms.push((
        moved,
        AxisTransform {
            offset_x: 100.0,
            offset_y: 5.0,
            ..AxisTransform::IDENTITY
        },
    ));
    let list = tb.build();
    // The group: the tile at (100, 5), the turned box left of and below it.
    let layers: Vec<_> = ops(&list)
        .into_iter()
        .filter(|op| matches!(op, Op::Filter(_)))
        .collect();
    assert_eq!(layers[0], Op::Filter(r(0.0, 0.0, 120.0, 75.0)));
    assert_eq!(layers[1], Op::Filter(r(90.0, 5.0, 30.0, 70.0)));
}

/// A style with `transform: rotateY(<deg>)`, `preserve-3d` when `space`.
fn turned(deg: f32, space: bool, style: ComputedStyle) -> ComputedStyle {
    use lumen_common::style::{Space, Transform, TransformOp};
    let half = LengthPercentage::Percent(0.5);
    ComputedStyle {
        transform: Some(Transform {
            scale_x: 1.0,
            scale_y: 1.0,
            translate_x: LengthPercentage::ZERO,
            translate_y: LengthPercentage::ZERO,
        }),
        transform_matrix: Some([TransformOp::RotateAxis([0.0, 1.0, 0.0], deg)].into()),
        space: space.then(|| {
            Arc::new(Space {
                perspective: None,
                origin_x: half,
                origin_y: half,
                preserve: true,
            })
        }),
        ..style
    }
}

/// A card flip: the face turned away with `backface-visibility: hidden`
/// paints nothing, its subtree included; the flipped parent turns the back
/// face toward the viewer.
#[test]
fn back_facing_hidden_faces_are_not_painted() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let flipper = turned(180.0, true, bg(Color::TRANSPARENT));
    let card = tb.block(Some(html), flipper, r(0.0, 0.0, 100.0, 50.0));
    let face = |c| ComputedStyle {
        backface_hidden: true,
        ..bg(c)
    };
    let front = tb.block(Some(card), face(RED), r(0.0, 0.0, 100.0, 50.0));
    tb.block(Some(front), bg(GREEN), r(0.0, 0.0, 10.0, 10.0));
    let back = turned(180.0, false, face(BLUE));
    tb.block(Some(card), back, r(0.0, 0.0, 100.0, 50.0));
    tb.tree.resolve_transforms();
    let list = tb.build();
    let fills: Vec<Op> = ops(&list)
        .into_iter()
        .filter(|op| matches!(op, Op::Fill(_)))
        .collect();
    assert_eq!(fills, [Op::Fill(BLUE)]);
}

/// The boxes of a 3D scene paint from the back to the front whatever their
/// order in the document, also through a nested `preserve-3d` box; outside
/// a scene depth does not count.
#[test]
fn scenes_paint_by_depth() {
    use lumen_common::style::TransformOp;
    let build = |preserve: bool| {
        let mut tb = TreeBuilder::new();
        let html = root(&mut tb);
        let scene = tb.block(
            Some(html),
            turned(10.0, preserve, bg(Color::TRANSPARENT)),
            r(0.0, 0.0, 100.0, 100.0),
        );
        let at = |z: f32, inner: bool, c| ComputedStyle {
            transform_matrix: Some([TransformOp::TranslateZ(z)].into()),
            ..turned(0.0, inner, bg(c))
        };
        let near = tb.block(
            Some(scene),
            at(40.0, preserve, RED),
            r(0.0, 0.0, 100.0, 100.0),
        );
        // 40 - 90 = -50: the farthest.
        tb.block(
            Some(near),
            at(-90.0, false, GREEN),
            r(0.0, 0.0, 100.0, 100.0),
        );
        tb.block(
            Some(scene),
            at(-20.0, false, BLUE),
            r(0.0, 0.0, 100.0, 100.0),
        );
        tb.tree.resolve_transforms();
        let list = tb.build();
        ops(&list)
            .into_iter()
            .filter_map(|op| match op {
                Op::Fill(c) => Some(c),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(build(true), [GREEN, BLUE, RED]);
    assert_eq!(build(false), [RED, GREEN, BLUE]);
}

/// `isolation: isolate` keeps a negative z-index child above the box's
/// background (its own stacking context).
#[test]
fn isolate_contains_negative_z_children() {
    use lumen_common::style::Position;
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let isolated = ComputedStyle {
        isolate: true,
        ..bg(RED)
    };
    let parent = tb.block(Some(html), isolated, r(0.0, 0.0, 100.0, 50.0));
    let below = ComputedStyle {
        position: Position::Relative,
        z_index: Some(-1),
        ..bg(BLUE)
    };
    tb.block(Some(parent), below, r(0.0, 0.0, 50.0, 50.0));
    assert_eq!(ops(&tb.build()), [Op::Fill(RED), Op::Fill(BLUE)]);
}

/// `backdrop-filter` runs before the box's own background.
#[test]
fn backdrop_filter_precedes_the_background() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let glass = ComputedStyle {
        backdrop_filter: vec![lumen_common::style::FilterOp::Blur(8.0)].into(),
        ..bg(Color::rgba(255, 255, 255, 128))
    };
    tb.block(Some(html), glass, r(0.0, 0.0, 100.0, 40.0));
    assert_eq!(
        ops(&tb.build()),
        [
            Op::Backdrop(r(0.0, 0.0, 100.0, 40.0)),
            Op::Fill(Color::rgba(255, 255, 255, 128))
        ]
    );
}

/// `clip-path` clips the element and its descendants: a circle is a
/// rounded clip rect, a polygon its own clip item.
#[test]
fn clip_path_shapes_clip_the_subtree() {
    use lumen_common::style::{ClipPath, ShapeRadius};
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let circle = ComputedStyle {
        clip_path: Some(Arc::new(ClipPath::Circle {
            r: ShapeRadius::ClosestSide,
            x: LengthPercentage::Percent(0.5),
            y: LengthPercentage::Percent(0.5),
        })),
        ..bg(RED)
    };
    let div = tb.block(Some(html), circle, r(0.0, 0.0, 100.0, 40.0));
    tb.block(Some(div), bg(BLUE), r(0.0, 0.0, 10.0, 10.0));
    let list = tb.build();
    assert_eq!(
        ops(&list),
        [
            Op::Push(r(30.0, 0.0, 40.0, 40.0)),
            Op::Fill(RED),
            Op::Fill(BLUE),
            Op::Pop
        ]
    );
    let DisplayItem::PushClip { radii, .. } = &list.items[0] else {
        unreachable!()
    };
    assert_eq!(*radii, CornerRadii::uniform(20.0));

    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let tri = ComputedStyle {
        clip_path: Some(Arc::new(ClipPath::Polygon(
            vec![
                (LengthPercentage::Percent(0.5), LengthPercentage::ZERO),
                (
                    LengthPercentage::Percent(1.0),
                    LengthPercentage::Percent(1.0),
                ),
                (LengthPercentage::ZERO, LengthPercentage::Percent(1.0)),
            ]
            .into(),
        ))),
        ..bg(RED)
    };
    tb.block(Some(html), tri, r(0.0, 0.0, 100.0, 40.0));
    assert_eq!(ops(&tb.build()), [Op::Polygon(3), Op::Fill(RED), Op::Pop]);
}

/// `clip: rect()` clips an absolutely positioned box and its subtree to
/// edges measured from its border box (`auto` = that edge); a static box
/// ignores it. The skip-links pattern `clip: rect(1px, 1px, 1px, 1px)`
/// hides everything (aljazeera.com's "Skip to …" links).
#[test]
fn clip_rect_clips_absolutely_positioned_boxes() {
    use lumen_common::style::Position;
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let abs = ComputedStyle {
        position: Position::Absolute,
        clip: Some([Some(5.0), None, Some(30.0), Some(10.0)]),
        ..bg(RED)
    };
    let div = tb.block(Some(html), abs, r(20.0, 10.0, 100.0, 40.0));
    tb.block(Some(div), bg(BLUE), r(20.0, 10.0, 10.0, 10.0));
    assert_eq!(
        ops(&tb.build()),
        [
            Op::Push(r(30.0, 15.0, 90.0, 25.0)),
            Op::Fill(RED),
            Op::Fill(BLUE),
            Op::Pop
        ]
    );

    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let hidden = ComputedStyle {
        position: Position::Absolute,
        clip: Some([Some(1.0); 4]),
        ..bg(RED)
    };
    tb.block(Some(html), hidden, r(0.0, 0.0, 100.0, 40.0));
    assert_eq!(
        ops(&tb.build()),
        [Op::Push(r(1.0, 1.0, 0.0, 0.0)), Op::Fill(RED), Op::Pop]
    );

    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let stat = ComputedStyle {
        clip: Some([Some(1.0); 4]),
        ..bg(RED)
    };
    tb.block(Some(html), stat, r(0.0, 0.0, 100.0, 40.0));
    assert_eq!(ops(&tb.build()), [Op::Fill(RED)]);
}

/// An outline paints outside the border box (grown by `outline-offset`),
/// with corners following the border radii.
#[test]
fn outline_paints_outside_the_border_box() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let style = ComputedStyle {
        outline_width: 2.0,
        outline_style: lumen_common::style::BorderStyle::Dashed,
        outline_color: RED,
        outline_offset: 3.0,
        ..ComputedStyle::default()
    };
    tb.block(Some(html), style, r(10.0, 10.0, 100.0, 50.0));
    let list = tb.build();
    let outline = list
        .items
        .iter()
        .find_map(|i| match i {
            DisplayItem::Border {
                rect,
                widths,
                colors,
                styles,
                ..
            } => Some((*rect, widths.top, colors.left, styles.right)),
            _ => None,
        })
        .expect("an outline item");
    assert_eq!(
        outline,
        (
            r(5.0, 5.0, 110.0, 60.0),
            2.0,
            RED,
            lumen_common::style::BorderStyle::Dashed
        )
    );
}

/// Text without a fill still has its `-webkit-text-stroke` (videojs.org).
#[test]
fn transparent_text_shows_its_stroke() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let mut style = ComputedStyle {
        display: Display::Block,
        color: RED,
        text_fill_color: Some(Color::TRANSPARENT),
        ..ComputedStyle::default()
    };
    style.set_property_text("-webkit-text-stroke-width", true, Some("1.5px".into()));
    let div = tb.block(Some(html), style.clone(), r(0.0, 0.0, 100.0, 20.0));
    tb.text(div, style.clone(), 12.0, 30.0);
    style.set_property_text(
        "-webkit-text-stroke-color",
        true,
        Some("rgba(0, 0, 255, 1)".into()),
    );
    tb.text(div, style, 12.0, 30.0);
    assert_eq!(
        ops(&tb.build()),
        [Op::TextStroke(RED, 1.5), Op::TextStroke(BLUE, 1.5)]
    );
}

/// `text-shadow` layers paint under the glyphs, the first listed on top.
#[test]
fn text_shadows_paint_under_the_text_in_reverse_order() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let shadow = |color| BoxShadow {
        offset_x: 2.0,
        offset_y: 2.0,
        blur: 0.0,
        spread: 0.0,
        color,
        inset: false,
    };
    let style = ComputedStyle {
        display: Display::Block,
        color: GREEN,
        text_shadow: Arc::from([shadow(RED), shadow(BLUE)]),
        ..ComputedStyle::default()
    };
    let div = tb.block(Some(html), style.clone(), r(0.0, 0.0, 100.0, 20.0));
    tb.text(div, style, 12.0, 30.0);
    assert_eq!(
        ops(&tb.build()),
        [Op::TextShadow(BLUE), Op::TextShadow(RED), Op::Text(GREEN)]
    );
}

/// Offset scroll-container content: the box's own painting (background and
/// the padding-box clip) stays put, its descendants move by `-offset`.
#[test]
fn scroll_offset_translates_content_but_not_the_clip() {
    let mut tb = TreeBuilder::new();
    let root = tb.block(None, bg(Color::WHITE), r(0.0, 0.0, 800.0, 600.0));
    let scroller_style = ComputedStyle {
        display: Display::Block,
        overflow_x: Overflow::Hidden,
        overflow_y: Overflow::Auto,
        background_color: GREEN,
        ..ComputedStyle::default()
    };
    let scroller = tb.block(Some(root), scroller_style, r(10.0, 10.0, 200.0, 100.0));
    let child = tb.block(Some(scroller), bg(BLUE), r(15.0, 15.0, 180.0, 400.0));
    let node = tb.tree.fragments[scroller.index()].node.unwrap();
    let mut offsets = HashMap::new();
    offsets.insert(node, Point::new(0.0, 50.0));
    tb.tree.scroll = Arc::new(ScrollState {
        offsets,
        ..ScrollState::default()
    });
    let list = tb.build();

    let rects = |color: Color| -> Vec<Rect> {
        list.items
            .iter()
            .filter_map(|i| match i {
                DisplayItem::Rect { rect, color: c, .. } if *c == color => Some(*rect),
                _ => None,
            })
            .collect()
    };
    assert_eq!(rects(GREEN), [r(10.0, 10.0, 200.0, 100.0)], "own box stays");
    assert_eq!(
        rects(BLUE),
        [r(15.0, -35.0, 180.0, 400.0)],
        "content moves up by the scroll offset"
    );
    let pushes: Vec<Rect> = list
        .items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::PushClip { rect, .. } => Some(*rect),
            _ => None,
        })
        .collect();
    assert!(
        pushes.contains(&r(10.0, 10.0, 200.0, 100.0)),
        "clip is the unscrolled padding box: {pushes:?}"
    );
    let _ = child;
}

/// `overflow: scroll` draws classic 15 px gutters inside the padding box; the
/// thumb size follows the scrollable overflow.
#[test]
fn overflow_scroll_paints_classic_scrollbars() {
    let mut tb = TreeBuilder::new();
    let root = tb.block(None, bg(Color::WHITE), r(0.0, 0.0, 800.0, 600.0));
    let scroller_style = ComputedStyle {
        display: Display::Block,
        overflow_x: Overflow::Scroll,
        overflow_y: Overflow::Scroll,
        ..ComputedStyle::default()
    };
    let scroller = tb.block(Some(root), scroller_style, r(10.0, 10.0, 200.0, 100.0));
    let node = tb.tree.fragments[scroller.index()].node.unwrap();
    tb.tree
        .scroll_overflow
        .insert(node, r(10.0, 10.0, 800.0, 400.0));
    let list = tb.build();
    let all: Vec<Rect> = list
        .items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Rect { rect, .. } => Some(*rect),
            _ => None,
        })
        .collect();
    // Vertical track in the right gutter (above the horizontal one).
    assert!(
        all.iter().any(|q| *q == r(195.0, 10.0, 15.0, 85.0)),
        "vertical gutter: {all:?}"
    );
    // Horizontal track under the content.
    assert!(
        all.iter().any(|q| *q == r(10.0, 95.0, 185.0, 15.0)),
        "horizontal gutter: {all:?}"
    );
    // Thumbs are inside those tracks.
    assert!(
        all.iter()
            .any(|q| q.x >= 195.0 && q.width == 15.0 && q.height < 85.0),
        "vertical thumb: {all:?}"
    );
    assert!(
        all.iter()
            .any(|q| q.y >= 95.0 && q.height == 15.0 && q.width < 185.0),
        "horizontal thumb: {all:?}"
    );
}

/// In the dark color scheme the thumb is lighter than the track, in the
/// light one darker.
#[test]
fn scrollbars_follow_the_color_scheme() {
    let bars = |color_scheme| {
        let mut tb = TreeBuilder::new();
        let root = tb.block(None, bg(Color::WHITE), r(0.0, 0.0, 800.0, 600.0));
        let style = ComputedStyle {
            display: Display::Block,
            overflow_x: Overflow::Hidden,
            overflow_y: Overflow::Scroll,
            color_scheme,
            ..ComputedStyle::default()
        };
        let scroller = tb.block(Some(root), style, r(10.0, 10.0, 200.0, 100.0));
        let node = tb.tree.fragments[scroller.index()].node.unwrap();
        tb.tree
            .scroll_overflow
            .insert(node, r(10.0, 10.0, 200.0, 400.0));
        let list = tb.build();
        let bar: Vec<u8> = list
            .items
            .iter()
            .filter_map(|i| match i {
                DisplayItem::Rect { rect, color, .. } if rect.width == 15.0 => Some(color.r),
                _ => None,
            })
            .collect();
        <[u8; 2]>::try_from(bar).expect("a track and a thumb")
    };
    let [track, thumb] = bars(ColorScheme::Light);
    assert!(track > thumb);
    let [track, thumb] = bars(ColorScheme::Dark);
    assert!(track < thumb);
}

/// A scroller whose track is shorter than the 20 px minimum thumb gets a
/// thumb no longer than the track (SoundCloud's 15 px tall scrollers
/// panicked painting it).
#[test]
fn tiny_scroller_thumb_fits_its_track() {
    let mut tb = TreeBuilder::new();
    let root = tb.block(None, bg(Color::WHITE), r(0.0, 0.0, 800.0, 600.0));
    let scroller_style = ComputedStyle {
        display: Display::Block,
        overflow_x: Overflow::Auto,
        overflow_y: Overflow::Auto,
        ..ComputedStyle::default()
    };
    let scroller = tb.block(Some(root), scroller_style, r(10.0, 10.0, 12.0, 15.0));
    let node = tb.tree.fragments[scroller.index()].node.unwrap();
    tb.tree
        .scroll_overflow
        .insert(node, r(10.0, 10.0, 400.0, 300.0));
    let list = tb.build();
    for item in &list.items {
        if let DisplayItem::Rect { rect, .. } = item
            && rect.x >= 10.0
            && rect.y >= 10.0
        {
            assert!(
                rect.max_x() <= 22.0 + 0.01 && rect.max_y() <= 25.0 + 0.01,
                "{rect:?}"
            );
        }
    }
}

/// A `visibility: hidden` scroller (a closed flyout menu) paints no
/// scrollbar thumb.
#[test]
fn hidden_scroller_paints_no_scrollbar() {
    let mut tb = TreeBuilder::new();
    let root = tb.block(None, bg(Color::WHITE), r(0.0, 0.0, 800.0, 600.0));
    let scroller_style = ComputedStyle {
        display: Display::Block,
        overflow_x: Overflow::Auto,
        overflow_y: Overflow::Auto,
        visibility: Visibility::Hidden,
        ..ComputedStyle::default()
    };
    let scroller = tb.block(Some(root), scroller_style, r(100.0, 10.0, 200.0, 100.0));
    let node = tb.tree.fragments[scroller.index()].node.unwrap();
    tb.tree
        .scroll_overflow
        .insert(node, r(100.0, 10.0, 200.0, 400.0));
    let list = tb.build();
    let inside = list.items.iter().any(|i| {
        matches!(i, DisplayItem::Rect { rect, .. } if rect.x >= 100.0 && rect.max_x() <= 300.0 && rect.width < 20.0)
    });
    assert!(!inside, "{:?}", list.items);
}

/// `scrollbar-width: none` hides classic (`overflow: scroll`) and overlay
/// scrollbars alike; `auto` keeps the classic track (aljazeera.com's
/// trending bar had a grey track under it).
#[test]
fn scrollbar_width_none_paints_no_scrollbar() {
    use lumen_common::style::ScrollbarWidth;
    let bars = |width: ScrollbarWidth| {
        let mut tb = TreeBuilder::new();
        let root = tb.block(None, bg(Color::WHITE), r(0.0, 0.0, 800.0, 600.0));
        let style = ComputedStyle {
            display: Display::Block,
            overflow_x: Overflow::Scroll,
            overflow_y: Overflow::Hidden,
            scrollbar_width: width,
            ..ComputedStyle::default()
        };
        let scroller = tb.block(Some(root), style, r(100.0, 10.0, 200.0, 100.0));
        let node = tb.tree.fragments[scroller.index()].node.unwrap();
        tb.tree
            .scroll_overflow
            .insert(node, r(100.0, 10.0, 900.0, 100.0));
        tb.build()
            .items
            .iter()
            .filter(|i| {
                matches!(i, DisplayItem::Rect { rect, .. }
                    if rect.x >= 100.0 && rect.max_x() <= 300.0 && rect.height <= 15.0)
            })
            .count()
    };
    assert!(bars(ScrollbarWidth::Auto) > 0);
    assert_eq!(bars(ScrollbarWidth::None), 0);
}

/// `position: sticky` boxes paint shifted by their displacement (layout
/// keeps them in flow; paint pins them to the scrollport).
#[test]
fn sticky_box_paints_at_its_pinned_position() {
    let mut tb = TreeBuilder::new();
    let root = tb.block(None, bg(Color::WHITE), r(0.0, 0.0, 800.0, 600.0));
    let panel = tb.block(Some(root), bg(GREEN), r(0.0, 0.0, 800.0, 600.0));
    let mut sticky_style = bg(BLUE);
    sticky_style.position = Position::Sticky;
    sticky_style.inset.top = LengthPercentageAuto::Px(10.0);
    tb.block(Some(panel), sticky_style, r(0.0, 100.0, 200.0, 20.0));
    tb.tree.scroll = Arc::new(ScrollState {
        document: Point::new(0.0, 200.0),
        viewport: Size::new(800.0, 600.0),
        ..ScrollState::default()
    });
    let list = tb.build();
    let fills: Vec<Rect> = list
        .items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Rect { rect, color, .. } if *color == BLUE => Some(*rect),
            _ => None,
        })
        .collect();
    assert_eq!(fills, [r(0.0, 210.0, 200.0, 20.0)]);
}

/// Printing without background graphics (Chrome's print economy): the
/// canvas and every background turn white, light text is darkened, and an
/// element with `print-color-adjust: exact` keeps its colors.
#[test]
fn printing_paints_backgrounds_white_and_darkens_light_text() {
    let mut tb = TreeBuilder::new();
    tb.tree.printing = true;
    let html = tb.block(None, bg(Color::rgb(0, 0, 0x33)), r(0.0, 0.0, 800.0, 600.0));
    let light = ComputedStyle {
        color: Color::rgb(0xff, 0xff, 0xdd),
        ..bg(BLUE)
    };
    let economy = tb.block(Some(html), light.clone(), r(0.0, 0.0, 100.0, 20.0));
    tb.text(economy, light.clone(), 2.0, 12.0);
    let exact_style = ComputedStyle {
        print_color_adjust_exact: true,
        ..light
    };
    let exact = tb.block(Some(html), exact_style.clone(), r(0.0, 20.0, 100.0, 20.0));
    tb.text(exact, exact_style, 2.0, 32.0);
    let list = tb.build();
    assert_eq!(list.background, Color::WHITE);
    let fills: Vec<Color> = list
        .items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Rect { color, .. } => Some(*color),
            _ => None,
        })
        .collect();
    assert_eq!(fills, [Color::WHITE, BLUE]);
    let texts: Vec<Color> = list
        .items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Glyphs { color, .. } => Some(*color),
            _ => None,
        })
        .collect();
    // Blink's `Color::Dark()`: each channel × (v − 0.33) / v, v = max / 256.
    assert_eq!(
        texts,
        [Color::rgb(0xaa, 0xaa, 0x93), Color::rgb(0xff, 0xff, 0xdd)]
    );
    // On screen nothing changes.
    tb.tree.printing = false;
    let screen = tb.build();
    assert_eq!(screen.background, Color::rgb(0, 0, 0x33));
}
