//! Layout tests against `fakes::FixedWidthText` (16px font: 8px advance,
//! ascent 12.8, descent 3.2). Most tests use `line-height: 20px`, so a line
//! box is 20px tall with its baseline 14.8px below the line top.

use std::sync::Arc;

use lumen_common::dom::{Document, ElementData, NodeId};
use lumen_common::fakes::{DocBuilder, FixedWidthText, simple_styles};
use lumen_common::geom::{Point, Size};
use lumen_common::image::DecodedImage;
use lumen_common::layout::{
    Fragment, FragmentKind, ImageMap, LayoutEngine, LayoutInput, LayoutTree,
};
use lumen_common::style::{
    BoxSizing, ComputedStyle, Display, FlexDirection, Float, LengthPercentage,
    LengthPercentageAuto, LineHeight, ListStylePosition, Position, StyleMap, TextAlign,
    VerticalAlign, WhiteSpace,
};
use lumen_layout::TaffyLayout;

const VIEWPORT: Size = Size::new(800.0, 600.0);

fn px(v: f32) -> LengthPercentageAuto {
    LengthPercentageAuto::Px(v)
}

fn assert_near(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 0.01,
        "expected {expected}, got {actual}"
    );
}

fn doc_of(build: impl FnOnce(DocBuilder) -> DocBuilder) -> Document {
    let b = DocBuilder::new("https://example.com/")
        .open("html", &[])
        .open("body", &[]);
    build(b).close().close().finish()
}

/// Styles with `line-height: 20px` plus per-`id` tweaks.
fn styles(
    doc: &Document,
    mut tweak: impl FnMut(&str, &ElementData, &mut ComputedStyle),
) -> StyleMap {
    simple_styles(doc, |_, el, s| {
        if el.name == "html" {
            s.line_height = LineHeight::Px(20.0);
        }
        tweak(el.id().unwrap_or(""), el, s);
    })
}

fn run(doc: &Document, styles: &StyleMap, images: &ImageMap) -> LayoutTree {
    TaffyLayout::new().layout(&LayoutInput {
        document: doc,
        styles,
        viewport: VIEWPORT,
        text: &FixedWidthText,
        images,
    })
}

fn layout(doc: &Document, styles: &StyleMap) -> LayoutTree {
    run(doc, styles, &ImageMap::new())
}

fn el(doc: &Document, id: &str) -> NodeId {
    doc.descendants(doc.root())
        .find(|&n| doc.element(n).and_then(ElementData::id) == Some(id))
        .unwrap_or_else(|| panic!("no #{id}"))
}

fn frag<'t>(tree: &'t LayoutTree, doc: &Document, id: &str) -> &'t Fragment {
    tree.first_fragment_for(el(doc, id))
        .unwrap_or_else(|| panic!("no fragment for #{id}"))
}

/// Text fragments in document order as `(text, fragment)`.
fn texts<'t>(tree: &'t LayoutTree, doc: &Document) -> Vec<(String, &'t Fragment)> {
    tree.fragments
        .iter()
        .filter_map(|f| match &f.kind {
            FragmentKind::Text(t) => {
                let s = f
                    .node
                    .and_then(|n| doc.text(n))
                    .map(|s| s[t.text_range.clone()].to_owned())
                    .unwrap_or_default();
                Some((s, f))
            }
            _ => None,
        })
        .collect()
}

fn text_of(f: &Fragment) -> &lumen_common::layout::TextFragment {
    match &f.kind {
        FragmentKind::Text(t) => t,
        _ => panic!("not a text fragment"),
    }
}

#[test]
fn empty_document_has_no_root() {
    let doc = DocBuilder::new("https://example.com/").finish();
    let tree = layout(&doc, &StyleMap::new(doc.len()));
    assert!(tree.root.is_none());
    assert_eq!(tree.document_size, VIEWPORT);
}

#[test]
fn block_stacking_and_margin_collapsing() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "a")])
            .close()
            .open("div", &[("id", "b")])
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "a" => {
            s.height = px(50.0);
            s.margin = lumen_common::geom::Edges::all(px(10.0));
        }
        "b" => {
            s.height = px(30.0);
            s.margin.top = px(20.0);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    let root = tree.get(tree.root.unwrap());
    assert_eq!(root.node, doc.document_element());
    let a = frag(&tree, &doc, "a");
    let b = frag(&tree, &doc, "b");
    assert_near(a.rect.x, 10.0);
    assert_near(a.rect.y, 10.0);
    assert_near(a.rect.width, 780.0);
    assert_near(a.rect.height, 50.0);
    // Sibling margins 10 and 20 collapse to 20.
    assert_near(b.rect.y, 80.0);
    assert_near(b.rect.width, 800.0);
    assert_eq!(tree.document_size, VIEWPORT);
}

#[test]
fn padding_border_and_box_sizing() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "c")])
            .close()
            .open("div", &[("id", "bb")])
            .close()
    });
    let st = styles(&doc, |id, _, s| {
        if id == "c" || id == "bb" {
            s.width = px(200.0);
            s.padding = lumen_common::geom::Edges::all(LengthPercentage::Px(10.0));
            s.border_width = lumen_common::geom::Edges::all(5.0);
            if id == "bb" {
                s.box_sizing = BoxSizing::BorderBox;
            }
        }
    });
    let tree = layout(&doc, &st);
    let c = frag(&tree, &doc, "c");
    assert_near(c.rect.width, 230.0);
    assert_near(c.rect.height, 30.0);
    assert_near(c.content_box().x, 15.0);
    assert_near(c.content_box().width, 200.0);
    assert_eq!(c.border.left, 5.0);
    assert_eq!(c.padding.top, 10.0);
    let bb = frag(&tree, &doc, "bb");
    assert_near(bb.rect.y, 30.0);
    assert_near(bb.rect.width, 200.0);
    assert_near(bb.content_box().width, 170.0);
}

#[test]
fn percentage_widths_and_auto_margin_centering() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "half")])
            .open("div", &[("id", "quarter")])
            .close()
            .close()
            .open("div", &[("id", "center")])
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "half" => s.width = LengthPercentageAuto::Percent(0.5),
        "quarter" => {
            s.width = LengthPercentageAuto::Percent(0.25);
            s.height = px(10.0);
        }
        "center" => {
            s.width = px(200.0);
            s.height = px(10.0);
            s.margin.left = LengthPercentageAuto::Auto;
            s.margin.right = LengthPercentageAuto::Auto;
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    assert_near(frag(&tree, &doc, "half").rect.width, 400.0);
    assert_near(frag(&tree, &doc, "quarter").rect.width, 100.0);
    let c = frag(&tree, &doc, "center");
    assert_near(c.rect.x, 300.0);
    assert_near(c.rect.y, 10.0);
}

#[test]
fn long_sentence_wraps_at_width() {
    let doc = doc_of(|b| {
        b.open("p", &[("id", "p")])
            .text("aaaa bbbb cccc dddd eeeeeeeeeeeeeeee ff")
            .close()
    });
    let st = styles(&doc, |id, _, s| {
        if id == "p" {
            s.width = px(100.0);
        }
    });
    let tree = layout(&doc, &st);
    let t = texts(&tree, &doc);
    let lines: Vec<&str> = t.iter().map(|(s, _)| s.as_str()).collect();
    // 100px = 12.5 characters; the 16-char word overflows on its own line.
    assert_eq!(lines, ["aaaa bbbb", "cccc dddd", "eeeeeeeeeeeeeeee", "ff"]);
    for (i, (_, f)) in t.iter().enumerate() {
        assert_near(f.rect.x, 0.0);
        assert_near(f.rect.y, 20.0 * i as f32);
        assert_near(f.rect.height, 20.0);
        assert_near(text_of(f).baseline, 20.0 * i as f32 + 14.8);
    }
    // Hanging trailing space is excluded.
    assert_near(t[0].1.rect.width, 72.0);
    let g = &text_of(t[1].1).glyphs;
    assert_eq!(g.len(), 9);
    assert_near(g[5].x, 40.0);
    assert_eq!(g[5].glyph_id, u16::from(b'd'));
    assert_near(frag(&tree, &doc, "p").rect.height, 80.0);
}

#[test]
fn text_align_center_and_right() {
    let doc = doc_of(|b| {
        b.open("p", &[("id", "c")])
            .text("abcd")
            .close()
            .open("p", &[("id", "r")])
            .text("  abcd  ")
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "c" => {
            s.width = px(200.0);
            s.text_align = TextAlign::Center;
        }
        "r" => {
            s.width = px(200.0);
            s.text_align = TextAlign::Right;
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    let t = texts(&tree, &doc);
    assert_eq!(t[0].0, "abcd");
    assert_near(t[0].1.rect.x, 84.0);
    assert_near(t[0].1.rect.width, 32.0);
    // Leading collapsible space removed, trailing space hangs.
    assert_eq!(t[1].0, "abcd");
    assert_near(t[1].1.rect.x, 168.0);
}

#[test]
fn justify_distributes_space() {
    let doc = doc_of(|b| b.open("p", &[("id", "p")]).text("aa bb cc dd ee").close());
    let st = styles(&doc, |id, _, s| {
        if id == "p" {
            s.width = px(100.0);
            s.text_align = TextAlign::Justify;
        }
    });
    let tree = layout(&doc, &st);
    let t = texts(&tree, &doc);
    // First line "aa bb cc dd" = 88px, 3 spaces share 12px; last line is not justified.
    assert_eq!(t[0].0, "aa bb cc dd");
    let g = &text_of(t[0].1).glyphs;
    assert_near(g[9].x, 9.0 * 8.0 + 12.0);
    assert_near(t[0].1.rect.width, 100.0);
    assert_near(text_of(t[1].1).glyphs[0].x, 0.0);
}

#[test]
fn nested_inline_styles_share_baseline() {
    let doc = doc_of(|b| {
        b.open("p", &[("id", "p")])
            .text("ab ")
            .open("b", &[("id", "b")])
            .text("cd")
            .close()
            .text(" ")
            .open("span", &[("id", "big")])
            .text("ef")
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| {
        if id == "big" {
            s.font_size = 32.0;
        }
    });
    let tree = layout(&doc, &st);
    let t = texts(&tree, &doc);
    let words: Vec<&str> = t.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(words, ["ab ", "cd", " ", "ef"]);
    let xs: Vec<f32> = t.iter().map(|(_, f)| f.rect.x).collect();
    assert_eq!(xs, [0.0, 24.0, 40.0, 48.0]);
    assert_near(t[3].1.rect.width, 32.0);
    // 32px text with line-height 20px: half-leading -6 → 19.6 above the baseline.
    for (_, f) in &t {
        assert_near(text_of(f).baseline, 19.6);
        assert_near(f.rect.y, 0.0);
    }
    assert_near(frag(&tree, &doc, "p").rect.height, 24.8);
    // Inline boxes produce Box fragments that parent their text.
    let b = frag(&tree, &doc, "b");
    assert!(matches!(b.kind, FragmentKind::Box));
    assert_near(b.rect.x, 24.0);
    assert_near(b.rect.width, 16.0);
    assert_near(b.rect.y, 19.6 - 12.8);
    assert_near(b.rect.height, 16.0);
    assert_eq!(b.children.len(), 1);
}

#[test]
fn vertical_align_super_and_sub() {
    let doc = doc_of(|b| {
        b.open("p", &[])
            .text("x")
            .open("sup", &[("id", "sup")])
            .text("2")
            .close()
            .open("sub", &[("id", "sub")])
            .text("3")
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "sup" => s.vertical_align = VerticalAlign::Super,
        "sub" => s.vertical_align = VerticalAlign::Sub,
        _ => {}
    });
    let tree = layout(&doc, &st);
    let t = texts(&tree, &doc);
    let base = text_of(t[0].1).baseline;
    assert_near(text_of(t[1].1).baseline, base - 16.0 / 3.0);
    assert_near(text_of(t[2].1).baseline, base + 16.0 / 5.0);
}

#[test]
fn white_space_pre_keeps_newlines_and_spaces() {
    let doc = doc_of(|b| {
        b.open("pre", &[("id", "pre")])
            .text("a  b\nline2\n\n\tx")
            .close()
    });
    let st = styles(&doc, |id, _, s| {
        if id == "pre" {
            s.white_space = WhiteSpace::Pre;
        }
    });
    let tree = layout(&doc, &st);
    let t = texts(&tree, &doc);
    let lines: Vec<&str> = t.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(lines, ["a  b", "line2", "\tx"]);
    let ys: Vec<f32> = t.iter().map(|(_, f)| f.rect.y).collect();
    assert_eq!(ys, [0.0, 20.0, 60.0]);
    // Tab expands to 8 columns.
    assert_near(text_of(t[2].1).glyphs[8].x, 64.0);
    assert_near(frag(&tree, &doc, "pre").rect.height, 80.0);
}

#[test]
fn white_space_normal_collapses_across_elements() {
    let doc = doc_of(|b| {
        b.open("p", &[])
            .text("  a \n\t b ")
            .open("i", &[])
            .text("  c")
            .close()
            .text(" ")
            .close()
    });
    let tree = layout(&doc, &styles(&doc, |_, _, _| {}));
    let t = texts(&tree, &doc);
    let words: Vec<&str> = t.iter().map(|(s, _)| s.as_str()).collect();
    assert_eq!(words, ["a \n\t b ", "c"]);
    assert_eq!(text_of(t[0].1).glyphs.len(), 4);
    assert_near(t[1].1.rect.x, 32.0);
}

#[test]
fn br_forces_line_break() {
    let doc = doc_of(|b| {
        b.open("p", &[("id", "p")])
            .text("one")
            .open("br", &[])
            .close()
            .text(" two")
            .close()
    });
    let tree = layout(&doc, &styles(&doc, |_, _, _| {}));
    let t = texts(&tree, &doc);
    assert_eq!(t.len(), 2);
    assert_eq!(t[1].0, "two");
    assert_near(t[1].1.rect.x, 0.0);
    assert_near(t[1].1.rect.y, 20.0);
    assert_near(frag(&tree, &doc, "p").rect.height, 40.0);
}

fn image(w: u32, h: u32) -> Arc<DecodedImage> {
    Arc::new(DecodedImage {
        width: w,
        height: h,
        pixels: vec![0; (w * h * 4) as usize],
    })
}

#[test]
fn img_sizing_from_image_map_and_attributes() {
    let doc = doc_of(|b| {
        b.open("div", &[])
            .open("img", &[("id", "natural")])
            .close()
            .open("img", &[("id", "attr-w"), ("width", "200")])
            .close()
            .open("img", &[("id", "attrs"), ("width", "30"), ("height", "40")])
            .close()
            .open("img", &[("id", "css")])
            .close()
            .open("img", &[("id", "missing")])
            .close()
            .close()
    });
    let mut images = ImageMap::new();
    for id in ["natural", "attr-w", "css"] {
        images.insert(el(&doc, id), image(100, 50));
    }
    let st = styles(&doc, |id, _, s| {
        if id == "css" {
            s.width = px(50.0);
        }
    });
    let tree = run(&doc, &st, &images);
    let n = frag(&tree, &doc, "natural");
    assert!(matches!(n.kind, FragmentKind::Image(_)));
    assert_eq!((n.rect.width, n.rect.height), (100.0, 50.0));
    let w = frag(&tree, &doc, "attr-w");
    assert_eq!((w.rect.width, w.rect.height), (200.0, 100.0));
    let a = frag(&tree, &doc, "attrs");
    assert!(matches!(a.kind, FragmentKind::Box));
    assert_eq!((a.rect.width, a.rect.height), (30.0, 40.0));
    let c = frag(&tree, &doc, "css");
    assert_eq!((c.rect.width, c.rect.height), (50.0, 25.0));
    let m = frag(&tree, &doc, "missing");
    assert_eq!((m.rect.width, m.rect.height), (0.0, 0.0));
    // All on one line (100+200+30+50 = 380 < 800), bottoms on the baseline.
    assert_near(n.rect.x, 0.0);
    assert_near(w.rect.x, 100.0);
    assert_near(a.rect.x, 300.0);
    assert_near(c.rect.x, 330.0);
    assert_near(w.rect.y, 0.0);
    assert_near(n.rect.max_y(), 100.0);
    assert_near(a.rect.max_y(), 100.0);
}

#[test]
fn inline_image_sits_on_text_baseline() {
    let doc = doc_of(|b| {
        b.open("p", &[("id", "p")])
            .text("ab")
            .open("img", &[("id", "img")])
            .close()
            .text("cd")
            .close()
    });
    let mut images = ImageMap::new();
    images.insert(el(&doc, "img"), image(40, 50));
    let tree = run(&doc, &styles(&doc, |_, _, _| {}), &images);
    let img = frag(&tree, &doc, "img");
    let t = texts(&tree, &doc);
    assert_near(img.rect.x, 16.0);
    assert_near(img.rect.y, 0.0);
    assert_near(text_of(t[0].1).baseline, 50.0);
    assert_near(t[1].1.rect.x, 56.0);
    assert_near(frag(&tree, &doc, "p").rect.height, 55.2);
}

#[test]
fn inline_block_is_atomic() {
    let doc = doc_of(|b| {
        b.open("p", &[])
            .text("a ")
            .open("span", &[("id", "ib")])
            .text("xy")
            .close()
            .text(" b")
            .close()
    });
    let st = styles(&doc, |id, _, s| {
        if id == "ib" {
            s.display = Display::InlineBlock;
            s.padding = lumen_common::geom::Edges::all(LengthPercentage::Px(4.0));
        }
    });
    let tree = layout(&doc, &st);
    let ib = frag(&tree, &doc, "ib");
    // Shrink-to-fit: 2 chars + padding.
    assert_near(ib.rect.width, 24.0);
    assert_near(ib.rect.x, 16.0);
    let t = texts(&tree, &doc);
    // Baseline of the inline-block's text aligns with the line's baseline.
    let base = text_of(t[0].1).baseline;
    assert_near(text_of(t[1].1).baseline, base);
    assert_near(ib.rect.y, base - 14.8 - 4.0);
    assert_near(t[2].1.rect.x, 40.0);
}

#[test]
fn flex_row_and_column_with_grow() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "row")])
            .open("div", &[("id", "r1")])
            .close()
            .open("div", &[("id", "r2")])
            .close()
            .open("div", &[("id", "r3")])
            .close()
            .close()
            .open("div", &[("id", "col")])
            .open("div", &[("id", "c1")])
            .close()
            .open("div", &[("id", "c2")])
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "row" => {
            s.display = Display::Flex;
            s.width = px(400.0);
            s.height = px(50.0);
        }
        "r1" => s.width = px(100.0),
        "r2" => s.flex_grow = 1.0,
        "r3" => s.flex_grow = 2.0,
        "col" => {
            s.display = Display::Flex;
            s.flex_direction = FlexDirection::Column;
            s.height = px(300.0);
        }
        "c1" => s.height = px(100.0),
        "c2" => s.flex_grow = 1.0,
        _ => {}
    });
    let tree = layout(&doc, &st);
    let (r1, r2, r3) = (
        frag(&tree, &doc, "r1"),
        frag(&tree, &doc, "r2"),
        frag(&tree, &doc, "r3"),
    );
    assert_near(r1.rect.width, 100.0);
    assert_near(r2.rect.x, 100.0);
    assert_near(r2.rect.width, 100.0);
    assert_near(r3.rect.x, 200.0);
    assert_near(r3.rect.width, 200.0);
    assert_near(r3.rect.height, 50.0);
    let (c1, c2) = (frag(&tree, &doc, "c1"), frag(&tree, &doc, "c2"));
    assert_near(c1.rect.y, 50.0);
    assert_near(c2.rect.y, 150.0);
    assert_near(c2.rect.height, 200.0);
    assert_near(c2.rect.width, 800.0);
}

#[test]
fn flex_item_text_is_measured() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "f")])
            .open("span", &[("id", "s")])
            .text("hello")
            .close()
            .text("world")
            .close()
    });
    let st = styles(&doc, |id, _, s| {
        if id == "f" {
            s.display = Display::Flex;
        }
    });
    let tree = layout(&doc, &st);
    let s = frag(&tree, &doc, "s");
    assert_near(s.rect.width, 40.0);
    let t = texts(&tree, &doc);
    assert_eq!(t[1].0, "world");
    assert_near(t[1].1.rect.x, 40.0);
}

#[test]
fn absolute_and_fixed_positioning() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "rel")])
            .open("div", &[("id", "abs")])
            .close()
            .close()
            .open("div", &[("id", "fixed")])
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "rel" => {
            s.position = Position::Relative;
            s.margin.top = px(30.0);
            s.margin.left = px(40.0);
            s.height = px(100.0);
        }
        "abs" => {
            s.position = Position::Absolute;
            s.inset.top = px(10.0);
            s.inset.left = px(20.0);
            s.width = px(50.0);
            s.height = px(60.0);
        }
        "fixed" => {
            s.position = Position::Fixed;
            s.inset.right = px(0.0);
            s.inset.bottom = px(0.0);
            s.width = px(10.0);
            s.height = px(10.0);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    let rel = frag(&tree, &doc, "rel");
    assert_eq!((rel.rect.x, rel.rect.y), (40.0, 30.0));
    let abs = frag(&tree, &doc, "abs");
    assert_eq!(
        (abs.rect.x, abs.rect.y, abs.rect.width, abs.rect.height),
        (60.0, 40.0, 50.0, 60.0)
    );
    let fixed = frag(&tree, &doc, "fixed");
    assert_eq!((fixed.rect.x, fixed.rect.y), (790.0, 590.0));
}

#[test]
fn absolute_inside_inline_content_uses_static_position() {
    let doc = doc_of(|b| {
        b.open("p", &[("id", "p")])
            .text("abcd")
            .open("span", &[("id", "abs")])
            .text("x")
            .close()
            .text("ef")
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "p" => {
            s.position = Position::Relative;
            s.margin.top = px(5.0);
        }
        "abs" => s.position = Position::Absolute,
        _ => {}
    });
    let tree = layout(&doc, &st);
    let abs = frag(&tree, &doc, "abs");
    assert_near(abs.rect.x, 32.0);
    assert_near(abs.rect.y, 5.0);
    assert_near(abs.rect.width, 8.0);
    let t = texts(&tree, &doc);
    assert_eq!(
        t.iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>(),
        ["abcd", "x", "ef"]
    );
    assert_near(t[2].1.rect.x, 32.0);
}

#[test]
fn display_none_subtree_produces_no_fragments() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "gone")])
            .open("p", &[("id", "inner")])
            .text("hidden")
            .close()
            .close()
            .open("p", &[("id", "shown")])
            .text("visible")
            .close()
    });
    let st = styles(&doc, |id, _, s| {
        if id == "gone" {
            s.display = Display::None;
        }
    });
    let tree = layout(&doc, &st);
    let gone = el(&doc, "gone");
    let hidden: Vec<NodeId> = std::iter::once(gone).chain(doc.descendants(gone)).collect();
    assert!(
        tree.fragments
            .iter()
            .all(|f| f.node.is_none_or(|n| !hidden.contains(&n)))
    );
    assert_near(frag(&tree, &doc, "shown").rect.y, 0.0);
    // Pre-order invariant: children have larger indices than their parent.
    for (i, f) in tree.fragments.iter().enumerate() {
        assert!(f.children.iter().all(|c| c.index() > i));
    }
}

#[test]
fn hit_test_finds_text_node() {
    let doc = doc_of(|b| {
        b.open("p", &[])
            .text("hello ")
            .open("a", &[("id", "link")])
            .text("link")
            .close()
            .close()
    });
    let tree = layout(&doc, &styles(&doc, |_, _, _| {}));
    let link = el(&doc, "link");
    let link_text = doc.children(link).next().unwrap();
    assert_eq!(tree.hit_test(Point::new(60.0, 10.0)), Some(link_text));
    let hello = doc
        .children(doc.node(link).parent().unwrap())
        .next()
        .unwrap();
    assert_eq!(tree.hit_test(Point::new(4.0, 10.0)), Some(hello));
    // Right of the text on the same line: the paragraph's box.
    assert_eq!(
        tree.hit_test(Point::new(700.0, 10.0)),
        doc.node(link).parent()
    );
    // Below all content: nothing (boxes are only as tall as their content).
    assert_eq!(tree.hit_test(Point::new(4.0, 500.0)), None);
}

#[test]
fn text_flows_around_float() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "fl")])
            .close()
            .open("p", &[("id", "p")])
            .text("aaaa bbbb cccc dddd")
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "fl" => {
            s.float = Float::Left;
            s.width = px(100.0);
            s.height = px(30.0);
        }
        "p" => s.width = px(200.0),
        _ => {}
    });
    let tree = layout(&doc, &st);
    let t = texts(&tree, &doc);
    let lines: Vec<(&str, f32, f32)> = t
        .iter()
        .map(|(s, f)| (s.as_str(), f.rect.x, f.rect.y))
        .collect();
    // Beside the float only 100px are left (12 chars); below it the full 200px.
    assert_eq!(
        lines,
        [("aaaa bbbb", 100.0, 0.0), ("cccc dddd", 100.0, 20.0),]
    );
    let fl = frag(&tree, &doc, "fl");
    assert_eq!((fl.rect.x, fl.rect.y), (0.0, 0.0));
}

#[test]
fn float_inside_inline_content() {
    let doc = doc_of(|b| {
        b.open("p", &[("id", "p")])
            .text("ab ")
            .open("img", &[("id", "fl")])
            .close()
            .text("cd")
            .close()
    });
    let mut images = ImageMap::new();
    images.insert(el(&doc, "fl"), image(50, 50));
    let st = styles(&doc, |id, _, s| {
        if id == "fl" {
            s.float = Float::Right;
        }
    });
    let tree = run(&doc, &st, &images);
    let fl = frag(&tree, &doc, "fl");
    assert_eq!((fl.rect.x, fl.rect.y), (750.0, 0.0));
    let t = texts(&tree, &doc);
    assert_eq!(t.len(), 2);
    assert_near(t[1].1.rect.x, 24.0);
    assert_near(t[1].1.rect.y, 0.0);
}

#[test]
fn list_markers() {
    let doc = doc_of(|b| {
        b.open("ol", &[("start", "3")])
            .open("li", &[("id", "l1")])
            .text("one")
            .close()
            .open("li", &[("id", "l2")])
            .text("two")
            .close()
            .close()
            .open("ul", &[])
            .open("li", &[("id", "in")])
            .text("x")
            .close()
            .close()
    });
    let st = styles(&doc, |id, el, s| {
        if el.name == "ol" || el.name == "ul" {
            s.padding.left = LengthPercentage::Px(40.0);
        }
        if el.name == "ol" {
            s.list_style_type = lumen_common::style::ListStyleType::Decimal;
        }
        if id == "in" {
            s.list_style_position = ListStylePosition::Inside;
        }
    });
    let tree = layout(&doc, &st);
    let l2 = el(&doc, "l2");
    let markers: Vec<&Fragment> = tree
        .fragments
        .iter()
        .filter(|f| f.node == Some(l2) && matches!(f.kind, FragmentKind::Text(_)))
        .collect();
    assert_eq!(markers.len(), 1);
    let m = text_of(markers[0]);
    // "4. " is 24px wide, right-aligned against the content edge at x=40.
    assert_near(markers[0].rect.x, 16.0);
    assert_eq!(m.glyphs[0].glyph_id, u16::from(b'4'));
    let t = texts(&tree, &doc);
    let two = t.iter().find(|(s, _)| s == "two").unwrap().1;
    assert_near(m.baseline, text_of(two).baseline);
    assert_near(two.rect.x, 40.0);
    // Inside marker: generated text before the content on the same line.
    let x = t.iter().find(|(s, _)| s == "x").unwrap().1;
    assert_near(x.rect.x, 40.0 + 16.0);
}

#[test]
fn block_inside_inline_splits_the_inline() {
    let doc = doc_of(|b| {
        b.open("div", &[])
            .open("span", &[("id", "s")])
            .text("a")
            .open("div", &[("id", "inner")])
            .text("b")
            .close()
            .text("c")
            .close()
            .close()
    });
    let tree = layout(&doc, &styles(&doc, |_, _, _| {}));
    let t = texts(&tree, &doc);
    let ys: Vec<(&str, f32)> = t.iter().map(|(s, f)| (s.as_str(), f.rect.y)).collect();
    assert_eq!(ys, [("a", 0.0), ("b", 20.0), ("c", 40.0)]);
    let span = el(&doc, "s");
    assert_eq!(
        tree.fragments
            .iter()
            .filter(|f| f.node == Some(span))
            .count(),
        2
    );
    assert_near(frag(&tree, &doc, "inner").rect.y, 20.0);
}

#[test]
fn table_rows_become_flex_rows() {
    let doc = doc_of(|b| {
        b.open("table", &[("id", "t")])
            .open("tr", &[])
            .open("td", &[("id", "c1")])
            .text("aa")
            .close()
            .open("td", &[("id", "c2")])
            .text("bbbb")
            .close()
            .close()
            .close()
    });
    let st = styles(&doc, |id, el, s| {
        match el.name.as_str() {
            "table" => s.display = Display::Table,
            "tr" => s.display = Display::TableRow,
            "td" => s.display = Display::TableCell,
            _ => {}
        }
        if id == "t" {
            s.width = px(200.0);
        }
    });
    let tree = layout(&doc, &st);
    let (c1, c2) = (frag(&tree, &doc, "c1"), frag(&tree, &doc, "c2"));
    // Content widths 16 and 32, leftover 152 shared equally.
    assert_near(c1.rect.width, 92.0);
    assert_near(c2.rect.x, 92.0);
    assert_near(c2.rect.width, 108.0);
    assert_near(c1.rect.y, c2.rect.y);
}

#[test]
fn document_size_grows_with_content() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "tall")])
            .close()
            .open("div", &[("id", "wide")])
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "tall" => s.height = px(1500.0),
        "wide" => {
            s.width = px(1200.0);
            s.height = px(10.0);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    assert_eq!(tree.document_size, Size::new(1200.0, 1510.0));
}

#[test]
fn inline_box_edges_take_inline_space() {
    let doc = doc_of(|b| {
        b.open("p", &[("id", "p")])
            .open("span", &[("id", "s")])
            .text("ab")
            .close()
            .text("cd")
            .close()
    });
    let st = styles(&doc, |id, _, s| {
        if id == "s" {
            s.margin.left = px(3.0);
            s.border_width.left = 2.0;
            s.padding.left = LengthPercentage::Px(4.0);
            s.padding.right = LengthPercentage::Px(4.0);
            s.padding.top = LengthPercentage::Px(1.0);
        }
    });
    let tree = layout(&doc, &st);
    let span = frag(&tree, &doc, "s");
    assert_near(span.rect.x, 3.0);
    assert_near(span.rect.width, 2.0 + 4.0 + 16.0 + 4.0);
    assert_eq!(
        (
            span.border.left,
            span.padding.left,
            span.padding.right,
            span.padding.top
        ),
        (2.0, 4.0, 4.0, 1.0)
    );
    // Content area (ascent+descent = 16) plus vertical padding; does not affect the line height.
    assert_near(span.rect.y, 14.8 - 12.8 - 1.0);
    assert_near(span.rect.height, 17.0);
    let t = texts(&tree, &doc);
    assert_near(t[0].1.rect.x, 9.0);
    assert_near(t[1].1.rect.x, 29.0);
    assert_near(frag(&tree, &doc, "p").rect.height, 20.0);
}

#[test]
fn inline_box_split_across_lines_has_edges_only_at_ends() {
    let doc = doc_of(|b| {
        b.open("p", &[("id", "p")])
            .open("span", &[("id", "s")])
            .text("aaaa bbbb")
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "p" => s.width = px(50.0),
        "s" => s.padding = lumen_common::geom::Edges::all(LengthPercentage::Px(2.0)),
        _ => {}
    });
    let tree = layout(&doc, &st);
    let span = el(&doc, "s");
    let parts: Vec<&Fragment> = tree
        .fragments
        .iter()
        .filter(|f| f.node == Some(span))
        .collect();
    assert_eq!(parts.len(), 2);
    assert_eq!((parts[0].padding.left, parts[0].padding.right), (2.0, 0.0));
    assert_eq!((parts[1].padding.left, parts[1].padding.right), (0.0, 2.0));
    assert_near(parts[0].rect.x, 0.0);
    assert_near(parts[0].rect.width, 2.0 + 32.0);
    assert_near(parts[1].rect.x, 0.0);
    assert_near(parts[1].rect.width, 32.0 + 2.0);
    assert_near(parts[1].rect.y - parts[0].rect.y, 20.0);
}

#[test]
fn overflow_hidden_contains_floats() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "bfc")])
            .open("div", &[("id", "fl")])
            .close()
            .close()
            .open("div", &[("id", "plain")])
            .open("div", &[("id", "fl2")])
            .close()
            .close()
            .open("div", &[("id", "after")])
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "bfc" => s.overflow_x = lumen_common::style::Overflow::Hidden,
        "fl" | "fl2" => {
            s.float = Float::Left;
            s.width = px(30.0);
            s.height = px(50.0);
        }
        "after" => {
            s.clear = lumen_common::style::Clear::Both;
            s.height = px(5.0);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    assert_near(frag(&tree, &doc, "bfc").rect.height, 50.0);
    assert_near(frag(&tree, &doc, "plain").rect.height, 0.0);
    assert_near(frag(&tree, &doc, "fl2").rect.y, 50.0);
    // `clear: both` moves below the second float.
    assert_near(frag(&tree, &doc, "after").rect.y, 100.0);
}

#[test]
fn grid_columns() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "g")])
            .open("div", &[("id", "g1")])
            .close()
            .open("div", &[("id", "g2")])
            .close()
            .open("div", &[("id", "g3")])
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "g" => {
            s.display = Display::Grid;
            s.width = px(300.0);
            s.grid_template_columns = vec![
                lumen_common::style::TrackSize::Px(100.0),
                lumen_common::style::TrackSize::Fr(1.0),
            ];
            s.column_gap = LengthPercentage::Px(10.0);
        }
        "g1" | "g2" | "g3" => s.height = px(20.0),
        _ => {}
    });
    let tree = layout(&doc, &st);
    let (g1, g2, g3) = (
        frag(&tree, &doc, "g1"),
        frag(&tree, &doc, "g2"),
        frag(&tree, &doc, "g3"),
    );
    assert_eq!((g1.rect.x, g1.rect.width), (0.0, 100.0));
    assert_eq!((g2.rect.x, g2.rect.width), (110.0, 190.0));
    assert_eq!((g3.rect.x, g3.rect.y), (0.0, 20.0));
}

#[test]
fn display_contents_is_flattened() {
    let doc = doc_of(|b| {
        b.open("p", &[])
            .text("ab")
            .open("span", &[("id", "c")])
            .text("cd")
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| {
        if id == "c" {
            s.display = Display::Contents;
        }
    });
    let tree = layout(&doc, &st);
    assert!(tree.first_fragment_for(el(&doc, "c")).is_none());
    let t = texts(&tree, &doc);
    assert_eq!(t[1].0, "cd");
    assert_near(t[1].1.rect.x, 16.0);
}

#[test]
fn relative_inline_block_is_offset() {
    let doc = doc_of(|b| {
        b.open("p", &[])
            .text("a")
            .open("span", &[("id", "ib")])
            .text("b")
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| {
        if id == "ib" {
            s.display = Display::InlineBlock;
            s.position = Position::Relative;
            s.inset.left = px(5.0);
            s.inset.top = px(7.0);
        }
    });
    let tree = layout(&doc, &st);
    let ib = frag(&tree, &doc, "ib");
    assert_near(ib.rect.x, 8.0 + 5.0);
    assert_near(ib.rect.y, 7.0);
    let t = texts(&tree, &doc);
    assert_near(t[1].1.rect.x, 13.0);
}

#[test]
fn mixed_inline_and_block_children_get_anonymous_blocks() {
    let doc = doc_of(|b| {
        b.text("before")
            .open("div", &[("id", "d")])
            .text("inside")
            .close()
            .text("after")
    });
    let tree = layout(&doc, &styles(&doc, |_, _, _| {}));
    let t = texts(&tree, &doc);
    let ys: Vec<(&str, f32)> = t.iter().map(|(s, f)| (s.as_str(), f.rect.y)).collect();
    assert_eq!(ys, [("before", 0.0), ("inside", 20.0), ("after", 40.0)]);
    let anon: Vec<&Fragment> = tree.fragments.iter().filter(|f| f.node.is_none()).collect();
    assert_eq!(anon.len(), 2);
    assert_eq!(anon[0].style.display, Display::Block);
}

#[test]
fn text_transform_keeps_source_ranges() {
    let doc = doc_of(|b| b.open("p", &[("id", "p")]).text("  ab   straße").close());
    let st = styles(&doc, |id, _, s| {
        if id == "p" {
            s.text_transform = lumen_common::style::TextTransform::Uppercase;
        }
    });
    let tree = layout(&doc, &st);
    let t = texts(&tree, &doc);
    assert_eq!(t.len(), 1);
    assert_eq!(t[0].0, "ab   straße");
    let ids: String = text_of(t[0].1)
        .glyphs
        .iter()
        .map(|g| char::from_u32(u32::from(g.glyph_id)).unwrap())
        .collect();
    assert_eq!(ids, "AB STRASSE");
}

#[test]
#[ignore = "benchmark; run with --release -- --ignored"]
fn bench_5000_paragraphs() {
    let mut b = DocBuilder::new("https://example.com/")
        .open("html", &[])
        .open("body", &[]);
    for i in 0..5000 {
        b = b.open("p", &[]).text(&format!("Paragraph {i}: the quick brown fox jumps over the lazy dog, again and again and again.")).close();
    }
    let doc = b.close().close().finish();
    let st = styles(&doc, |_, _, _| {});
    let start = std::time::Instant::now();
    let tree = layout(&doc, &st);
    let elapsed = start.elapsed();
    assert!(tree.fragments.len() > 10_000);
    eprintln!("5000 paragraphs: {elapsed:?}");
    assert!(elapsed.as_millis() < 300, "layout took {elapsed:?}");
}
