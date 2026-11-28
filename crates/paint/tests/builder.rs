//! Display-list builder tests on hand-built layout trees.

use std::sync::Arc;

use lumen_common::display::{CornerRadii, DisplayItem, DisplayList, DisplayListBuilder};
use lumen_common::dom::NodeId;
use lumen_common::geom::{EdgeSizes, Edges, Rect, Size};
use lumen_common::image::DecodedImage;
use lumen_common::layout::{
    Fragment, FragmentId, FragmentKind, LayoutTree, PositionedGlyph, TextFragment,
};
use lumen_common::style::{
    BorderStyle, Color, ComputedStyle, CornerRadius, Display, Float, Overflow, Position,
    TextDecorationLine, Visibility,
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
                x,
                y: baseline,
            }],
            text_range: 0..1,
            bidi_level: 0,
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
    Push(Rect),
    Pop,
}

fn ops(list: &DisplayList) -> Vec<Op> {
    list.items
        .iter()
        .map(|item| match item {
            DisplayItem::Rect { color, .. } => Op::Fill(*color),
            DisplayItem::Border { .. } => Op::Border,
            DisplayItem::Glyphs { color, .. } => Op::Text(*color),
            DisplayItem::Image { .. } => Op::Image,
            DisplayItem::PushClip { rect, .. } => Op::Push(*rect),
            DisplayItem::PopClip => Op::Pop,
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
            Op::Fill(RED)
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

#[test]
fn opacity_multiplies_into_colors() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let half = ComputedStyle {
        opacity: 0.5,
        color: Color::rgba(0, 0, 0, 200),
        ..bg(RED)
    };
    let div = tb.block(Some(html), half, r(0.0, 0.0, 50.0, 50.0));
    tb.text(
        div,
        ComputedStyle {
            opacity: 0.5,
            color: Color::rgba(0, 0, 0, 200),
            ..ComputedStyle::default()
        },
        0.0,
        10.0,
    );
    tb.block(
        Some(div),
        ComputedStyle {
            opacity: 0.5,
            ..bg(BLUE)
        },
        r(0.0, 0.0, 5.0, 5.0),
    );
    tb.block(
        Some(div),
        ComputedStyle {
            opacity: 0.0,
            ..bg(GREEN)
        },
        r(0.0, 0.0, 5.0, 5.0),
    );
    let list = tb.build();
    assert_eq!(
        ops(&list),
        [
            Op::Fill(Color::rgba(255, 0, 0, 128)),
            Op::Text(Color::rgba(0, 0, 0, 100)), // text uses its element's (already counted) opacity
            Op::Fill(Color::rgba(0, 0, 255, 64)), // 0.5 × 0.5
        ]
    );
}

#[test]
fn text_decorations_become_rects() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let p = tb.block(Some(html), bg(Color::TRANSPARENT), r(0.0, 0.0, 100.0, 20.0));
    let style = ComputedStyle {
        text_decoration_line: TextDecorationLine {
            underline: true,
            overline: true,
            line_through: true,
        },
        text_decoration_color: RED,
        color: BLUE,
        ..ComputedStyle::default()
    };
    tb.text(p, style, 4.0, 10.0);
    let list = tb.build();
    assert_eq!(
        ops(&list),
        [Op::Fill(RED), Op::Fill(RED), Op::Text(BLUE), Op::Fill(RED)]
    );
    let rects: Vec<Rect> = list
        .items
        .iter()
        .filter_map(|i| match i {
            DisplayItem::Rect { rect, .. } => Some(*rect),
            _ => None,
        })
        .collect();
    // Baseline 10, ascent 8, x-height 5, underline offset 1, thickness 1.
    assert_eq!(
        rects,
        [
            r(4.0, 11.0, 5.0, 1.0),
            r(4.0, 2.0, 5.0, 1.0),
            r(4.0, 7.0, 5.0, 1.0)
        ]
    );
}

#[test]
fn images_fill_the_content_box() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let image = Arc::new(DecodedImage {
        width: 1,
        height: 1,
        pixels: vec![0, 0, 0, 255],
    });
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
            opacity: 1.0,
        }
    );
}

#[test]
fn image_opacity_accumulates_from_ancestors() {
    let mut tb = TreeBuilder::new();
    let html = root(&mut tb);
    let image = Arc::new(DecodedImage {
        width: 1,
        height: 1,
        pixels: vec![0, 0, 0, 255],
    });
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
