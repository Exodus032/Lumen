//! Layout tests against `fakes::FixedWidthText` (16px font: 8px advance,
//! ascent 12.8, descent 3.2). Most tests use `line-height: 20px`, so a line
//! box is 20px tall with its baseline 14.8px below the line top.

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::dom::{Document, ElementData, ElementState, NodeId};
use lumen_common::fakes::{DocBuilder, FixedWidthText, simple_styles};
use lumen_common::geom::{Point, Size};
use lumen_common::image::DecodedImage;
use lumen_common::layout::{
    CssImageMap, Fragment, FragmentKind, ImageMap, LayoutEngine, LayoutInput, LayoutTree,
};
use lumen_common::style::{
    BoxSizing, ComputedStyle, Content, ContentItem, Display, FlexDirection, Float,
    LengthPercentage, LengthPercentageAuto, LineHeight, ListStylePosition, Overflow, PointerEvents,
    Position, PseudoElement, StyleMap, TextAlign, TextOverflow, VerticalAlign, WhiteSpace,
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
    run_with_videos(doc, styles, images, lumen_common::media::empty_video_map())
}

fn run_with_videos(
    doc: &Document,
    styles: &StyleMap,
    images: &ImageMap,
    videos: &lumen_common::media::VideoMap,
) -> LayoutTree {
    TaffyLayout::new().layout(&LayoutInput {
        document: doc,
        styles,
        viewport: VIEWPORT,
        text: &FixedWidthText,
        images,
        css_images: None,
        videos,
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
fn thin_borders_survive_snapping_at_fractional_positions() {
    // At 125 % zoom the style snaps `1px` borders to 0.8 CSS px (one device
    // px). Wherever the box lands, every side keeps a 1 px border (the
    // new-tab search field lost its right/top/bottom border edges).
    let offsets = [0.0, 0.2, 0.4, 0.5, 0.6, 0.8];
    let doc = doc_of(|mut b| {
        for i in 0..offsets.len() {
            b = b.open("div", &[("id", &format!("d{i}"))]).close();
        }
        b
    });
    let st = styles(&doc, |id, _, s| {
        if let Some(i) = id.strip_prefix('d').and_then(|i| i.parse::<usize>().ok()) {
            let f = offsets[i];
            s.margin.left = px(10.0 + f);
            s.margin.top = px(f);
            s.width = px(100.0 + f);
            s.height = px(20.4 + f);
            s.padding = lumen_common::geom::Edges::all(LengthPercentage::Px(0.0));
            s.border_width = lumen_common::geom::Edges::all(0.8);
        }
    });
    let tree = layout(&doc, &st);
    for i in 0..offsets.len() {
        let f = frag(&tree, &doc, &format!("d{i}"));
        let b = f.border;
        assert_eq!(
            (b.left, b.top, b.right, b.bottom),
            (1.0, 1.0, 1.0, 1.0),
            "d{i}: {f:?}"
        );
        let p = f.padding;
        assert_eq!(
            (p.left, p.top, p.right, p.bottom),
            (0.0, 0.0, 0.0, 0.0),
            "d{i}"
        );
        assert_eq!(f.rect.x, f.rect.x.round(), "d{i}: whole-px edges");
    }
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
        // Baselines snap to whole px (14.8 → 15).
        assert_near(text_of(f).baseline, 20.0 * i as f32 + 15.0);
    }
    // Hanging trailing space is excluded.
    assert_near(t[0].1.rect.width, 72.0);
    let g = &text_of(t[1].1).glyphs;
    assert_eq!(g.len(), 9);
    assert_near(g[5].x, 40.0);
    assert_eq!(g[5].glyph_id, u16::from(b'd'));
    assert_near(frag(&tree, &doc, "p").rect.height, 80.0);
}

/// `text-wrap: balance` keeps the line count but evens the lines out
/// (notion.com's two-line hero heading).
#[test]
fn balanced_text_evens_out_its_lines() {
    let doc = doc_of(|b| {
        b.open("p", &[("id", "p")])
            .text("aaaa bbbb cccc dd")
            .close()
            .open("p", &[("id", "q")])
            .text("aaaa bbbb cccc dd")
            .close()
    });
    let st = styles(&doc, |id, _, s| {
        if id == "p" || id == "q" {
            // 15 characters.
            s.width = px(120.0);
        }
        if id == "q" {
            s.text_wrap_style = lumen_common::style::TextWrapStyle::Balance;
        }
    });
    let tree = layout(&doc, &st);
    let lines: Vec<String> = texts(&tree, &doc).into_iter().map(|(s, _)| s).collect();
    assert_eq!(lines, ["aaaa bbbb cccc", "dd", "aaaa bbbb", "cccc dd"]);
}

#[test]
fn overflow_wrap_breaks_only_words_that_overflow() {
    let doc = doc_of(|b| {
        b.open("p", &[("id", "p")])
            .text("aaaa bbbb cccc dddd eeeeeeeeeeeeeeee ff")
            .close()
            .open("p", &[("id", "q")])
            .text("aaaa bbbb cccc")
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "p" => {
            s.width = px(100.0);
            s.overflow_wrap = lumen_common::style::OverflowWrap::BreakWord;
        }
        "q" => {
            s.width = px(100.0);
            s.word_break = lumen_common::style::WordBreak::BreakAll;
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    let t = texts(&tree, &doc);
    let lines: Vec<&str> = t.iter().map(|(s, _)| s.as_str()).collect();
    // The long word moves to its own line first, then breaks where the line
    // is full; `break-all` fills every line.
    assert_eq!(
        lines,
        [
            "aaaa bbbb",
            "cccc dddd",
            "eeeeeeeeeeee",
            "eeee ff",
            "aaaa bbbb cc",
            "cc"
        ]
    );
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
    // 32px text with line-height 20px: half-leading -6 → 19.6 above the
    // baseline, snapped to 20.
    for (_, f) in &t {
        assert_near(text_of(f).baseline, 20.0);
        assert_near(f.rect.y, 0.0);
    }
    assert_near(frag(&tree, &doc, "p").rect.height, 25.0);
    // Inline boxes produce Box fragments that parent their text.
    let b = frag(&tree, &doc, "b");
    assert!(matches!(b.kind, FragmentKind::Box));
    assert_near(b.rect.x, 24.0);
    assert_near(b.rect.width, 16.0);
    assert_near(b.rect.y, (19.6f32 - 12.8).round());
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
    // The superscript raises the line by 16/3 + 1: root baseline 21.13,
    // snapped 21; sup 14.8 → 15; sub 16/5 + 1 lower, 25.33 → 25.
    assert_near(base, 21.0);
    assert_near(text_of(t[1].1).baseline, 15.0);
    assert_near(text_of(t[2].1).baseline, 25.0);
}

/// `middle`, `text-top` and `text-bottom` place an inline box by its line
/// height, not by its glyphs.
#[test]
fn vertical_align_places_the_box_with_its_leading() {
    let doc = doc_of(|b| {
        b.open("p", &[])
            .text("x")
            .open("span", &[("id", "s")])
            .text("y")
            .close()
            .close()
    });
    let raised = |align: VerticalAlign| {
        let st = styles(&doc, |id, _, s| {
            if id == "s" {
                s.vertical_align = align;
                s.line_height = LineHeight::Px(0.0);
            }
        });
        let tree = layout(&doc, &st);
        let t = texts(&tree, &doc);
        text_of(t[0].1).baseline - text_of(t[1].1).baseline
    };
    // Without line height the box is 4.8 above to 4.8 below the baseline:
    // a line at that height, which goes to the parent's text edges.
    assert_near(raised(VerticalAlign::TextTop), 8.0);
    assert_near(raised(VerticalAlign::TextBottom), -8.0);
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
    // The tab is one character, 8 columns wide.
    assert_near(text_of(t[2].1).glyphs[1].x, 64.0);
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
    Arc::new(DecodedImage::raster(w, h, vec![0; (w * h * 4) as usize]))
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
    // `width`/`height` attributes reach layout as the cascade's
    // presentational hints.
    let st = styles(&doc, |id, _, s| match id {
        "css" => s.width = px(50.0),
        "attr-w" => s.width = px(200.0),
        "attrs" => {
            s.width = px(30.0);
            s.height = px(40.0);
        }
        _ => {}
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

/// Quirks mode: a line with an image but no text has no strut, so a spacer
/// GIF row is exactly as tall as the image; standards mode keeps the strut.
#[test]
fn quirks_mode_image_only_lines_have_no_strut() {
    for quirks in [true, false] {
        let mut doc = doc_of(|b| {
            b.open("div", &[("id", "d")])
                .open("img", &[("id", "spacer")])
                .close()
                .close()
                .open("div", &[("id", "t")])
                .open("span", &[("id", "small")])
                .text("x")
                .close()
                .close()
        });
        if quirks {
            doc.quirks_mode = lumen_common::dom::QuirksMode::Quirks;
        }
        let mut images = ImageMap::new();
        images.insert(el(&doc, "spacer"), image(1, 5));
        let st = styles(&doc, |id, _, s| {
            if id == "small" {
                s.font_size = 8.0;
                s.line_height = LineHeight::Px(8.0);
            }
        });
        let tree = run(&doc, &st, &images);
        let h = frag(&tree, &doc, "d").rect.height;
        // Text only inside a smaller span: the root's 16px strut is skipped.
        let t = frag(&tree, &doc, "t").rect.height;
        let span = frag(&tree, &doc, "small").rect.height;
        if quirks {
            assert_near(h, 5.0);
            assert_near(t, span);
        } else {
            assert!(h > 10.0, "standards mode keeps the strut: {h}");
            assert!(
                t > span + 4.0,
                "standards mode keeps the strut: {t} vs {span}"
            );
        }
    }
}

/// A `<button>` taller than its content centers the content vertically;
/// a `<div>` keeps it at the top.
#[test]
fn button_content_is_centered_vertically() {
    for tag in ["button", "div"] {
        let doc = doc_of(|b| b.open(tag, &[("id", "b")]).text("Menu").close());
        let st = styles(&doc, |id, _, s| {
            if id == "b" {
                s.height = px(60.0);
                s.display = lumen_common::style::Display::Block;
            }
        });
        let tree = layout(&doc, &st);
        let (_, text) = &texts(&tree, &doc)[0];
        let top = frag(&tree, &doc, "b").rect.y;
        // 20px lines: 20px free above in a 60px button.
        let expected = if tag == "button" { 20.0 } else { 0.0 };
        assert_near(text.rect.y - top, expected);
    }
}

/// A fit-content flex-wrap row whose items wrap onto several lines, with a
/// border-box `max-width` and padding (npmjs.com's package page): it fills
/// the space up to its max-width, not that minus its padding.
#[test]
fn wrapping_flex_row_fills_up_to_its_max_width() {
    let words = "lorem ipsum dolor sit amet ".repeat(12);
    let doc = doc_of(|b| {
        b.open("div", &[("id", "main")])
            .open("div", &[("id", "w")])
            .open("div", &[("id", "a")])
            .text(&words)
            .close()
            .open("div", &[("id", "b")])
            .text(&words)
            .close()
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "main" => {
            s.display = Display::Flex;
            s.flex_direction = FlexDirection::Column;
        }
        "w" => {
            s.display = Display::Flex;
            s.flex_wrap = lumen_common::style::FlexWrap::Wrap;
            s.box_sizing = BoxSizing::BorderBox;
            s.max_width = px(600.0);
            s.margin.left = LengthPercentageAuto::Auto;
            s.margin.right = LengthPercentageAuto::Auto;
            s.padding.left = LengthPercentage::Px(16.0);
            s.padding.right = LengthPercentage::Px(16.0);
        }
        // Wider together than the max-width: two lines.
        "a" => s.width = px(400.0),
        "b" => s.width = px(300.0),
        _ => {}
    });
    let tree = layout(&doc, &st);
    let w = frag(&tree, &doc, "w").rect;
    assert_near(w.width, 600.0);
    assert_near(w.x, 100.0);
    // Percentage items (2/3 + 1/3) share a line once the container's
    // fit-content width is known, also when the column parent measures its
    // height: no taller than its content.
    let st = styles(&doc, |id, _, s| match id {
        "main" => {
            s.display = Display::Flex;
            s.flex_direction = FlexDirection::Column;
        }
        "w" => {
            s.display = Display::Flex;
            s.flex_wrap = lumen_common::style::FlexWrap::Wrap;
            s.max_width = px(600.0);
            s.margin.left = LengthPercentageAuto::Auto;
            s.margin.right = LengthPercentageAuto::Auto;
        }
        "a" => s.width = LengthPercentageAuto::Percent(2.0 / 3.0),
        "b" => s.width = LengthPercentageAuto::Percent(1.0 / 3.0),
        _ => {}
    });
    let tree = layout(&doc, &st);
    let (a, b, w) = (
        frag(&tree, &doc, "a").rect,
        frag(&tree, &doc, "b").rect,
        frag(&tree, &doc, "w").rect,
    );
    assert_near(a.y, b.y);
    assert_near(w.height, a.height.max(b.height));
    // The same inside a column flex item that is itself measured by a
    // column flex container (npmjs.com: `div.flex-column > main.flex-column`).
    let nested = doc_of(|b| {
        b.open("div", &[("id", "outer")])
            .open("div", &[("id", "main")])
            .open("div", &[("id", "w")])
            .open("div", &[("id", "a")])
            .text(&words)
            .close()
            .open("div", &[("id", "b")])
            .text(&words)
            .close()
            .close()
            .close()
            .close()
    });
    let st = styles(&nested, |id, _, s| match id {
        "outer" => {
            s.display = Display::Flex;
            s.flex_direction = FlexDirection::Column;
            s.height = px(100.0);
        }
        "main" => {
            s.display = Display::Flex;
            s.flex_direction = FlexDirection::Column;
            s.flex_grow = 1.0;
            s.flex_shrink = 0.0;
        }
        "w" => {
            s.display = Display::Flex;
            s.flex_wrap = lumen_common::style::FlexWrap::Wrap;
            s.max_width = px(600.0);
            s.margin.left = LengthPercentageAuto::Auto;
            s.margin.right = LengthPercentageAuto::Auto;
        }
        "a" => s.width = LengthPercentageAuto::Percent(2.0 / 3.0),
        "b" => s.width = LengthPercentageAuto::Percent(1.0 / 3.0),
        _ => {}
    });
    let tree = layout(&nested, &st);
    let (main, w) = (
        frag(&tree, &nested, "main").rect,
        frag(&tree, &nested, "w").rect,
    );
    assert_near(main.height, w.height);
    assert_near(
        w.height,
        frag(&tree, &nested, "a")
            .rect
            .height
            .max(frag(&tree, &nested, "b").rect.height),
    );
}

/// A query container (`container-type: inline-size`) contributes no
/// content width when shrink-wrapped (inline-size containment): a float
/// around a 500 px child stays as wide as its padding; without containment
/// it is 500 px wide.
/// The root box is block-level whatever its display: a flex or grid
/// `<html>` fills the viewport width, and its stretched `<body>` too, even
/// with a wider unbreakable child (learn.microsoft.com's column flex root).
#[test]
fn flex_and_grid_roots_fill_the_viewport_width() {
    for (display, column) in [
        (Display::Flex, true),
        (Display::Flex, false),
        (Display::Grid, false),
    ] {
        let mut doc = DocBuilder::new("https://example.com/")
            .open("html", &[("id", "root")])
            .open("body", &[("id", "body")])
            .open("div", &[("id", "wide")])
            .close()
            .close()
            .close()
            .finish();
        doc.url = lumen_common::Url::parse("https://example.com/").unwrap();
        let st = styles(&doc, |id, _, s| match id {
            "root" => {
                s.display = display;
                if column {
                    s.flex_direction = lumen_common::style::FlexDirection::Column;
                }
            }
            "body" if !column && display == Display::Flex => {
                s.flex_grow = 1.0;
                s.min_width = px(0.0);
            }
            "wide" => {
                s.width = px(1500.0);
                s.height = px(10.0);
            }
            _ => {}
        });
        let tree = layout(&doc, &st);
        assert_near(frag(&tree, &doc, "root").rect.width, VIEWPORT.width);
        // An implicit `auto` grid column grows to its item's min-content.
        if display == Display::Flex {
            assert_near(frag(&tree, &doc, "body").rect.width, VIEWPORT.width);
        }
    }
}

#[test]
fn inline_size_container_has_no_intrinsic_width() {
    for contain in [false, true] {
        let doc = doc_of(|b| {
            b.open("div", &[("id", "f")])
                .open("div", &[("id", "wide")])
                .close()
                .close()
        });
        let st = styles(&doc, |id, _, s| match id {
            "f" => {
                s.float = Float::Left;
                s.padding.left = LengthPercentage::Px(5.0);
                if contain {
                    s.container_type = lumen_common::style::ContainerType::InlineSize;
                    s.containment.inline_size = true;
                }
            }
            "wide" => {
                s.width = px(500.0);
                s.height = px(10.0);
            }
            _ => {}
        });
        let tree = layout(&doc, &st);
        let w = frag(&tree, &doc, "f").rect.width;
        assert_near(w, if contain { 5.0 } else { 505.0 });
    }
    // In flow, a query container still fills its containing block, in a
    // block, a flex column and a grid.
    for display in [Display::Block, Display::Flex, Display::Grid] {
        let doc = doc_of(|b| {
            b.open("div", &[("id", "p")])
                .open("div", &[("id", "c")])
                .open("div", &[("id", "wide")])
                .close()
                .close()
                .close()
        });
        let st = styles(&doc, |id, _, s| match id {
            "p" => {
                s.display = display;
                s.flex_direction = lumen_common::style::FlexDirection::Column;
            }
            "c" => s.container_type = lumen_common::style::ContainerType::InlineSize,
            "wide" => {
                s.width = px(100.0);
                s.height = px(10.0);
            }
            _ => {}
        });
        let tree = layout(&doc, &st);
        assert_near(frag(&tree, &doc, "c").rect.width, VIEWPORT.width);
    }
}

/// A block-level `<button>` with `width: auto` shrink-wraps its label and
/// `margin: auto` centres it (Photopea's pills); a `<div>` fills the line.
#[test]
fn block_buttons_shrink_wrap() {
    for tag in ["button", "div"] {
        let doc = doc_of(|b| b.open(tag, &[("id", "b")]).text("Start").close());
        let st = styles(&doc, |id, _, s| {
            if id == "b" {
                s.display = lumen_common::style::Display::Block;
                s.margin.left = LengthPercentageAuto::Auto;
                s.margin.right = LengthPercentageAuto::Auto;
            }
        });
        let tree = layout(&doc, &st);
        let r = frag(&tree, &doc, "b").rect;
        if tag == "button" {
            assert!(r.width > 10.0 && r.width < 200.0, "{}", r.width);
            assert_near(r.x + r.width / 2.0, VIEWPORT.width / 2.0);
        } else {
            assert_near(r.width, VIEWPORT.width);
        }
    }
}

/// An `<img>` showing an SVG with only a viewBox fills the available width
/// at the SVG's ratio (archive.org's icon row).
#[test]
fn ratio_only_svg_images_fill_the_available_width() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "cell")])
            .open("img", &[("id", "icon")])
            .close()
            .close()
    });
    let mut images = ImageMap::new();
    images.insert(
        el(&doc, "icon"),
        Arc::new(DecodedImage {
            natural_size: false,
            inner: None,
            ..DecodedImage::raster(300, 150, vec![0; 300 * 150 * 4])
        }),
    );
    let st = styles(&doc, |id, _, s| {
        if id == "cell" {
            s.width = px(41.0);
        }
    });
    let tree = run(&doc, &st, &images);
    let r = frag(&tree, &doc, "icon").rect;
    assert_near(r.width, 41.0);
    // 20.5 px, snapped to whole pixels.
    assert!((r.height - 20.5).abs() <= 0.5, "{}", r.height);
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
    assert_near(frag(&tree, &doc, "p").rect.height, 55.0);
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
    // Unsnapped: baseline 18.8 = 4 + 14.8 below the line top; edges snap independently.
    assert_near(ib.rect.y, 0.0);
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

/// An out-of-flow box that was block-level (not blockified from inline)
/// starts a block of its own inside inline content: the container's start
/// edge, below the line its preceding content is on (Chrome).
#[test]
fn block_level_absolute_inside_inline_content_starts_a_new_line() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "box")])
            .text("abcd")
            .open("div", &[("id", "abs")])
            .close()
            .text("ef")
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "box" => s.position = Position::Relative,
        "abs" => {
            s.position = Position::Absolute;
            s.display = Display::Block;
            s.block_origin = true;
            s.width = px(10.0);
            s.height = px(10.0);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    let abs = frag(&tree, &doc, "abs");
    let line = texts(&tree, &doc)[0].1.rect;
    assert_near(abs.rect.x, 0.0);
    assert_near(abs.rect.y, line.y + line.height);
}

/// `text-box-trim` removes the space above the first line's over edge and
/// below the last line's under edge from the content box; the lines move
/// up into the trimmed space.
#[test]
fn text_box_trim_cuts_to_the_cap_and_alphabetic_edges() {
    use lumen_common::style::{TextBoxTrim, TextEdgeOver, TextEdgeUnder};
    let doc = doc_of(|b| b.open("div", &[("id", "d")]).text("Hi").close());
    let plain = layout(&doc, &styles(&doc, |_, _, _| {}));
    let st = styles(&doc, |id, _, s| {
        if id == "d" {
            s.text_box_trim = TextBoxTrim::TrimBoth;
            s.text_box_edge = Some((TextEdgeOver::Cap, TextEdgeUnder::Alphabetic));
        }
    });
    let trimmed = layout(&doc, &st);
    let (before, after) = (frag(&plain, &doc, "d").rect, frag(&trimmed, &doc, "d").rect);
    // FixedWidthText 16px: one line trimmed from cap height (11.2) down
    // to the baseline is the content height (fragments snap to whole px).
    assert!((after.height - 11.2).abs() <= 0.5, "{after:?}");
    assert!(after.height < before.height);
    let (line, moved) = (
        texts(&plain, &doc)[0].1.rect,
        texts(&trimmed, &doc)[0].1.rect,
    );
    assert!(moved.y < line.y, "{moved:?} vs {line:?}");
}

/// Half of the leading, rounded down to whole pixels, goes above the text
/// (also when it is negative), the rest below; lines keep their height.
#[test]
fn odd_leading_goes_below_the_text() {
    let doc = doc_of(|b| b.open("div", &[("id", "d")]).text("Hi").close());
    // FixedWidthText 16px: 12.8 above and 3.2 below the baseline.
    for (line_height, above) in [(20.0, 2.0), (21.0, 2.0), (22.5, 3.0), (15.0, -1.0)] {
        let st = styles(&doc, |id, _, s| {
            if id == "d" {
                s.line_height = LineHeight::Px(line_height);
            }
        });
        let tree = layout(&doc, &st);
        let t = texts(&tree, &doc)[0].1;
        assert_near(text_of(t).baseline, (12.8f32 + above).round());
        let height = frag(&tree, &doc, "d").rect.height;
        assert!((height - line_height).abs() <= 0.5, "{height}");
    }
}

/// `text-box-trim` reaches the first and last formatted line through nested
/// blocks; padding, borders and flex containers on the way stop it.
#[test]
fn text_box_trim_reaches_lines_in_nested_blocks() {
    use lumen_common::style::{TextBoxTrim, TextEdgeOver, TextEdgeUnder};
    let doc = doc_of(|b| {
        b.open("div", &[("id", "d")])
            .open("section", &[("id", "s")])
            .open("p", &[("id", "a")])
            .text("One")
            .close()
            .close()
            .open("p", &[("id", "m")])
            .text("Mid")
            .close()
            .open("p", &[("id", "z")])
            .text("Two")
            .close()
            .close()
    });
    let heights = |trim: TextBoxTrim, tweak: &dyn Fn(&str, &mut ComputedStyle)| {
        let st = styles(&doc, |id, _, s| {
            if id == "d" {
                s.text_box_trim = trim;
            }
            s.text_box_edge = Some((TextEdgeOver::Cap, TextEdgeUnder::Alphabetic));
            s.margin = lumen_common::geom::Edges::all(px(0.0));
            tweak(id, s);
        });
        let tree = layout(&doc, &st);
        ["a", "m", "z"].map(|id| frag(&tree, &doc, id).rect.height)
    };
    let near = |got: [f32; 3], want: [f32; 3]| {
        assert!(
            got.iter().zip(want).all(|(g, w)| (g - w).abs() <= 0.5),
            "{got:?}, expected {want:?}"
        );
    };
    // The 20px line has its baseline 14.8 below its top, caps 11.2 tall.
    let (over, under) = (20.0 - 3.6, 14.8);
    let none = |_: &str, _: &mut ComputedStyle| {};
    near(heights(TextBoxTrim::None, &none), [20.0; 3]);
    near(heights(TextBoxTrim::TrimBoth, &none), [over, 20.0, under]);
    near(heights(TextBoxTrim::TrimStart, &none), [over, 20.0, 20.0]);
    near(heights(TextBoxTrim::TrimEnd, &none), [20.0, 20.0, under]);
    near(
        heights(TextBoxTrim::TrimBoth, &|id, s| match id {
            "s" => s.padding.top = LengthPercentage::Px(5.0),
            "z" => s.border_width.bottom = 1.0,
            _ => {}
        }),
        [20.0, 20.0, 21.0],
    );
    near(
        heights(TextBoxTrim::TrimBoth, &|id, s| {
            if id == "s" {
                s.display = Display::Flex;
            }
        }),
        [20.0, 20.0, under],
    );
}

/// `display: inline list-item`: the marker flows in front of the text.
#[test]
fn inline_list_item_has_an_inside_marker() {
    let doc = doc_of(|b| {
        b.text("x")
            .open("span", &[("id", "i")])
            .text("y")
            .close()
            .text("z")
    });
    let start_of_z = |list_item: bool| {
        let st = styles(&doc, |id, _, s| {
            if id == "i" {
                s.display = Display::Inline;
                s.inline_list_item = list_item;
                s.list_style_type = lumen_common::style::ListStyleType::Decimal;
            }
        });
        let tree = layout(&doc, &st);
        let t = texts(&tree, &doc);
        let z = t.iter().find(|(s, _)| s == "z").expect("the text after").1;
        assert_near(z.rect.y, t[0].1.rect.y);
        z.rect.x
    };
    // "1. " is three 8px glyphs.
    assert_near(start_of_z(true) - start_of_z(false), 24.0);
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
    // Below all content: the root element, which covers the viewport.
    assert_eq!(
        tree.hit_test(Point::new(4.0, 500.0)),
        doc.document_element()
    );
}

/// An overlay with `pointer-events: none` (Google's search-box decoration)
/// lets clicks reach what is painted below it; a descendant that sets
/// `auto` again is still hit.
#[test]
fn hit_test_skips_pointer_events_none() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "under")])
            .text("under")
            .close()
            .open("div", &[("id", "over")])
            .open("div", &[("id", "again")])
            .close()
            .close()
    });
    for none in [false, true] {
        let st = styles(&doc, |id, _, s| match id {
            "over" => {
                s.position = Position::Absolute;
                s.inset.top = px(0.0);
                s.inset.left = px(0.0);
                s.width = px(400.0);
                s.height = px(40.0);
                if none {
                    s.pointer_events = PointerEvents::None;
                }
            }
            "again" => {
                s.margin.left = px(200.0);
                s.width = px(50.0);
                s.height = px(40.0);
                s.pointer_events = PointerEvents::Auto;
            }
            _ => {}
        });
        let tree = layout(&doc, &st);
        let under = el(&doc, "under");
        let hit = tree.hit_test(Point::new(4.0, 10.0));
        if none {
            assert!(
                hit == Some(under) || hit == doc.children(under).next(),
                "{hit:?}"
            );
        } else {
            assert_eq!(hit, Some(el(&doc, "over")));
        }
        assert_eq!(
            tree.hit_test(Point::new(210.0, 10.0)),
            Some(el(&doc, "again"))
        );
    }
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
fn table_auto_layout_distributes_by_max_content() {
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
    // Max-content widths 16 and 32; the 152px left over grow them
    // proportionally: 66.67 and 133.33 (snapped to 67 / 133).
    assert_near(c1.rect.width, 67.0);
    assert_near(c2.rect.x, 67.0);
    assert_near(c2.rect.width, 133.0);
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

/// A flex item with `min-width: fit-content` does not shrink below its
/// max-content width (Microsoft's cookie banner kept its buttons in a row).
#[test]
fn min_width_fit_content_flex_item_keeps_its_content_width() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "row")])
            .open("div", &[("id", "txt")])
            .text("aaaa bbbb cccc dddd eeee ffff gggg hhhh iiii jjjj kkkk llll")
            .close()
            .open("div", &[("id", "btns")])
            .open("span", &[("id", "b1")])
            .close()
            .open("span", &[("id", "b2")])
            .close()
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "row" => {
            s.display = Display::Flex;
            s.width = px(300.0);
        }
        "btns" => s.min_width = lumen_common::style::LengthPercentageAuto::FitContent,
        "b1" | "b2" => {
            s.display = Display::InlineBlock;
            s.width = px(80.0);
            s.height = px(10.0);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    assert_near(frag(&tree, &doc, "btns").rect.width, 160.0);
    assert_near(
        frag(&tree, &doc, "b2").rect.y,
        frag(&tree, &doc, "b1").rect.y,
    );
}

/// Two consecutive `clear: both` blocks: the second starts below the first
/// (python.org's navigation and the slideshow after it).
#[test]
fn consecutive_cleared_blocks_stack() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "box")])
            .open("div", &[("id", "fl")])
            .close()
            .open("div", &[("id", "fr")])
            .close()
            .open("div", &[("id", "a")])
            .open("span", &[("id", "item")])
            .close()
            .close()
            .open("div", &[("id", "b")])
            .open("div", &[("id", "inner")])
            .close()
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "box" => s.width = px(600.0),
        "inner" => {
            s.float = Float::Left;
            s.width = px(50.0);
            s.height = px(30.0);
        }
        "fl" | "fr" => {
            s.float = if id == "fl" {
                Float::Left
            } else {
                Float::Right
            };
            s.width = px(100.0);
            s.height = px(if id == "fl" { 90.0 } else { 100.0 });
        }
        "a" => {
            s.clear = lumen_common::style::Clear::Both;
            s.margin.bottom = lumen_common::style::LengthPercentageAuto::Px(1.0);
        }
        "item" => {
            s.display = Display::InlineBlock;
            s.width = px(90.0);
            s.height = px(55.0);
        }
        "b" => {
            s.clear = lumen_common::style::Clear::Both;
            s.position = lumen_common::style::Position::Relative;
            s.height = px(20.0);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    let a = frag(&tree, &doc, "a").rect;
    assert_near(a.y, 100.0);
    assert_near(frag(&tree, &doc, "b").rect.y, a.y + a.height + 1.0);
}

/// A tall inline-block's line avoids every float beside its whole height,
/// not only those at the line top (OneTrust banners: a floated title, then
/// a wider floated text with `clear`, then an inline-block column).
#[test]
fn tall_line_avoids_floats_below_its_top() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "box")])
            .open("div", &[("id", "title")])
            .close()
            .open("div", &[("id", "text")])
            .close()
            .open("div", &[("id", "col")])
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "box" => s.width = px(600.0),
        "title" => {
            s.float = Float::Left;
            s.width = px(100.0);
            s.height = px(20.0);
        }
        "text" => {
            s.float = Float::Left;
            s.clear = lumen_common::style::Clear::Both;
            s.width = px(150.0);
            s.height = px(100.0);
        }
        "col" => {
            s.display = Display::InlineBlock;
            s.width = px(200.0);
            s.height = px(80.0);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    let col = frag(&tree, &doc, "col").rect;
    assert_near(col.y, 0.0);
    assert_near(col.x, 150.0);
}

/// An inline-block too wide for the space beside a float moves below it
/// (Netflix's OneTrust banner buttons).
#[test]
fn wide_atomic_inline_moves_below_a_float() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "box")])
            .open("div", &[("id", "f")])
            .close()
            .open("span", &[("id", "pad")])
            .open("span", &[("id", "ib")])
            .close()
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "box" => s.width = px(400.0),
        "f" => {
            s.float = Float::Left;
            s.width = px(300.0);
            s.height = px(50.0);
        }
        "pad" => s.padding.left = LengthPercentage::Px(20.0),
        "ib" => {
            s.display = Display::InlineBlock;
            s.width = px(300.0);
            s.height = px(40.0);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    let ib = frag(&tree, &doc, "ib").rect;
    assert_near(ib.y, 50.0);
    // The span's padding moves down with the inline-block it opens.
    assert_near(ib.x, 20.0);
}

/// The space after an atomic inline wider than its line hangs on that line
/// instead of making an empty line before the next atomic (Steam's stacked
/// cookie buttons).
#[test]
fn space_after_an_overflowing_atomic_inline_hangs() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "box")])
            .open("span", &[("id", "a")])
            .close()
            .text(" ")
            .open("span", &[("id", "b")])
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "box" => s.width = px(100.0),
        "a" | "b" => {
            s.display = Display::InlineBlock;
            s.width = px(120.0);
            s.height = px(40.0);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    let (a, b) = (frag(&tree, &doc, "a").rect, frag(&tree, &doc, "b").rect);
    assert_near(b.y - a.y, frag(&tree, &doc, "box").rect.height / 2.0);
    assert!(b.y - a.y < 50.0, "{} → {}", a.y, b.y);
}

/// An atomic inline's percentage height resolves against the nearest
/// non-anonymous block, also when an out-of-flow sibling made its line an
/// anonymous box (w3schools' consent iframe).
#[test]
fn atomic_percentage_height_skips_the_anonymous_line_box() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "box")])
            .open("div", &[("id", "abs")])
            .close()
            .open("span", &[("id", "ib")])
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "box" => {
            s.width = px(400.0);
            s.height = px(200.0);
        }
        "abs" => s.position = Position::Absolute,
        "ib" => {
            s.display = Display::InlineBlock;
            s.width = px(10.0);
            s.height = LengthPercentageAuto::Percent(0.5);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    assert_near(frag(&tree, &doc, "ib").rect.height, 100.0);
}

/// A scroll container sized by its content counts a line pushed below a
/// float (Netflix's fixed OneTrust banner, `overflow-y: auto`).
#[test]
fn scroll_container_height_includes_a_line_below_a_float() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "box")])
            .open("div", &[("id", "f")])
            .close()
            .open("span", &[("id", "ib")])
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "box" => {
            s.width = px(400.0);
            s.position = Position::Fixed;
            s.max_height = LengthPercentageAuto::Percent(0.9);
        }
        "f" => {
            s.float = Float::Left;
            s.width = px(300.0);
            s.height = px(50.0);
        }
        "ib" => {
            s.display = Display::InlineBlock;
            s.width = px(300.0);
            s.height = px(40.0);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    let b = frag(&tree, &doc, "box").rect;
    assert_near(frag(&tree, &doc, "ib").rect.y, 50.0);
    assert!(b.height >= 90.0, "box height {}", b.height);
}

/// `display: flow-root` contains floats and stops a child's margin from
/// collapsing through it.
#[test]
fn flow_root_is_a_block_formatting_context() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "root")])
            .open("div", &[("id", "fl")])
            .close()
            .close()
            .open("div", &[("id", "outer")])
            .open("div", &[("id", "kid")])
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "root" | "outer" => s.flow_root = true,
        "fl" => {
            s.float = Float::Left;
            s.width = px(30.0);
            s.height = px(50.0);
        }
        "kid" => {
            s.margin.top = lumen_common::style::LengthPercentageAuto::Px(20.0);
            s.height = px(10.0);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    assert_near(frag(&tree, &doc, "root").rect.height, 50.0);
    let outer = frag(&tree, &doc, "outer").rect;
    assert_near(outer.y, 50.0);
    assert_near(outer.height, 30.0);
    assert_near(frag(&tree, &doc, "kid").rect.y, 70.0);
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
fn grid_auto_flow_column_fills_implicit_columns() {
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
            s.grid_auto_flow = lumen_common::style::GridAutoFlow::Column;
            s.grid_auto_columns = vec![lumen_common::style::TrackSize::Px(50.0)];
        }
        "g1" | "g2" | "g3" => s.height = px(20.0),
        _ => {}
    });
    let tree = layout(&doc, &st);
    for (id, x) in [("g1", 0.0), ("g2", 50.0), ("g3", 100.0)] {
        let f = frag(&tree, &doc, id);
        assert_eq!((f.rect.x, f.rect.y, f.rect.width), (x, 0.0, 50.0), "{id}");
    }
}

/// A `container-type: size` grid item still stretches to its row; in a
/// block parent its auto height stays 0.
#[test]
fn size_containers_stretch_in_grid_areas() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "g")])
            .open("div", &[("id", "side")])
            .close()
            .open("div", &[("id", "main")])
            .close()
            .close()
            .open("div", &[("id", "flow")])
            .open("div", &[("id", "kid")])
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "g" => {
            s.display = Display::Grid;
            s.height = px(300.0);
            s.grid_template_columns = vec![
                lumen_common::style::TrackSize::Px(100.0),
                lumen_common::style::TrackSize::Fr(1.0),
            ];
        }
        "side" => s.height = px(300.0),
        "main" | "flow" => {
            s.container_type = lumen_common::style::ContainerType::Size;
            s.containment.size = true;
        }
        "kid" => s.height = px(40.0),
        _ => {}
    });
    let tree = layout(&doc, &st);
    assert_eq!(frag(&tree, &doc, "main").rect.height, 300.0);
    assert_eq!(frag(&tree, &doc, "flow").rect.height, 0.0);
}

#[test]
fn justify_items_aligns_grid_items_but_not_block_children() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "g")])
            .open("div", &[("id", "gi")])
            .close()
            .close()
            .open("div", &[("id", "b")])
            .open("div", &[("id", "bi")])
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "g" => {
            s.display = Display::Grid;
            s.width = px(200.0);
            s.justify_items = lumen_common::style::ItemAlignment::Center;
        }
        "b" => {
            s.width = px(200.0);
            s.justify_items = lumen_common::style::ItemAlignment::Center;
        }
        "gi" => s.width = px(50.0),
        "bi" => {
            s.width = px(50.0);
            s.justify_self = Some(lumen_common::style::ItemAlignment::End);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    assert_eq!(frag(&tree, &doc, "gi").rect.x, 75.0);
    assert_eq!(frag(&tree, &doc, "bi").rect.x, 0.0);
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

/// The returned tree holds no growth slack: the fragment arena and every
/// text fragment's glyphs are allocated at their exact size (text pieces
/// of one run on one line are merged into one fragment).
#[test]
fn fragments_and_glyphs_are_exactly_sized() {
    let mut b = DocBuilder::new("https://example.com/")
        .open("html", &[])
        .open("body", &[]);
    for i in 0..300 {
        b = b
            .open("p", &[])
            .text(&format!("Paragraph {i}: some words that wrap "))
            .open("a", &[])
            .text("a link")
            .close()
            .text(" and more words after the link to fill a few lines of text.")
            .close();
    }
    let doc = b.close().close().finish();
    let st = styles(&doc, |_, _, _| {});
    let tree = layout(&doc, &st);
    assert!(tree.fragments.len() > 1000);
    assert_eq!(tree.fragments.capacity(), tree.fragments.len());
    let mut texts = 0;
    for f in &tree.fragments {
        if let FragmentKind::Text(t) = &f.kind {
            texts += 1;
            assert_eq!(t.glyphs.capacity(), t.glyphs.len());
        }
    }
    assert!(texts > 600);
}

#[test]
fn viewport_fixed_content_is_hit_where_it_is_painted() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "tall")])
            .close()
            .open("div", &[("id", "fix")])
            .text("Fixed")
            .close()
    });
    let styles = styles(&doc, |id, _, s| match id {
        "fix" => {
            s.position = Position::Fixed;
            s.inset.left = px(10.0);
            s.inset.top = px(10.0);
            s.width = px(100.0);
            s.height = px(50.0);
        }
        "tall" => {
            s.height = LengthPercentageAuto::Px(2000.0);
        }
        _ => {}
    });
    let tree = layout(&doc, &styles);
    let fixed = el(&doc, "fix");
    let flags = tree.viewport_fixed().expect("viewport-fixed content");
    let i = tree
        .fragments
        .iter()
        .position(|f| f.node == Some(fixed))
        .unwrap();
    assert!(flags[i], "the fixed element is flagged");
    // Pointer input is in document coordinates: at scroll 300 the fixed box
    // is still at the viewport's top-left.
    // Hit testing returns the deepest node (the text run); check it is
    // inside the fixed element.
    let inside = |node: NodeId, ancestor: NodeId| {
        node == ancestor || doc.ancestors(node).any(|n| n == ancestor)
    };
    let hit = tree
        .hit_test_at(Point::new(20.0, 310.0), Point::new(0.0, 300.0))
        .expect("hit at the viewport");
    assert!(inside(hit, fixed), "{hit:?} not in #fix");
    // Scrolling content is hit where it scrolled to.
    let tall = el(&doc, "tall");
    let hit = tree
        .hit_test_at(Point::new(700.0, 310.0), Point::new(0.0, 300.0))
        .expect("hit in the tall box");
    assert!(inside(hit, tall), "{hit:?} not in #tall");
    let hit = tree
        .hit_test(Point::new(20.0, 20.0))
        .expect("hit at scroll 0");
    assert!(inside(hit, fixed), "{hit:?} not in #fix");
}

#[test]
fn text_overflow_ellipsis_truncates_a_nowrap_line() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "box")])
            .text("abcdefghijklmnop")
            .close()
    });
    let styles = styles(&doc, |id, _, s| {
        if id == "box" {
            s.display = Display::Block;
            s.width = px(48.0);
            s.white_space = WhiteSpace::Nowrap;
            s.overflow_x = Overflow::Hidden;
            s.text_overflow = TextOverflow::Ellipsis;
        }
    });
    let tree = layout(&doc, &styles);
    let boxf = frag(&tree, &doc, "box");
    let mut stack: Vec<_> = boxf.children.clone();
    let mut glyphs: Vec<(f32, u16)> = Vec::new();
    while let Some(id) = stack.pop() {
        let f = tree.get(id);
        stack.extend(f.children.iter().copied());
        if let FragmentKind::Text(t) = &f.kind {
            glyphs.extend(t.glyphs.iter().map(|g| (g.x, g.glyph_id)));
        }
    }
    assert!(
        glyphs
            .iter()
            .any(|&(_, id)| id == ('…' as u32 & 0xffff) as u16),
        "the line ends with an ellipsis glyph: {glyphs:?}"
    );
    assert!(
        glyphs.iter().all(|&(x, _)| x < boxf.rect.max_x()),
        "every glyph stays inside the clipping edge: {glyphs:?}"
    );
    assert!(
        glyphs.len() < 16,
        "the text was truncated, not painted in full: {glyphs:?}"
    );
}

/// `(x, glyph id)` of every glyph under `#id`'s fragment.
fn glyphs_under(tree: &LayoutTree, doc: &Document, id: &str) -> Vec<(f32, u16)> {
    let mut stack: Vec<_> = frag(tree, doc, id).children.clone();
    let mut glyphs = Vec::new();
    while let Some(id) = stack.pop() {
        let f = tree.get(id);
        stack.extend(f.children.iter().copied());
        if let FragmentKind::Text(t) = &f.kind {
            glyphs.extend(t.glyphs.iter().map(|g| (g.x, g.glyph_id)));
        }
    }
    glyphs
}

const ELLIPSIS_GLYPH: u16 = ('…' as u32 & 0xffff) as u16;

#[test]
fn text_overflow_ellipsis_only_when_the_line_overflows() {
    // The box sits right of x=0: fitting text gets no ellipsis.
    let doc = doc_of(|b| b.open("div", &[("id", "box")]).text("abc").close());
    let st = styles(&doc, |id, _, s| {
        if id == "box" {
            s.margin.left = LengthPercentageAuto::Px(200.0);
            s.width = px(48.0);
            s.white_space = WhiteSpace::Nowrap;
            s.overflow_x = Overflow::Hidden;
            s.text_overflow = TextOverflow::Ellipsis;
        }
    });
    let tree = layout(&doc, &st);
    let glyphs = glyphs_under(&tree, &doc, "box");
    assert_eq!(glyphs.len(), 3, "{glyphs:?}");
    assert!(glyphs.iter().all(|&(_, g)| g != ELLIPSIS_GLYPH));

    // A trailing space hangs: text that fits exactly is not cut (Reddit's
    // " Join " button in a shrink-to-fit box).
    let doc = doc_of(|b| b.open("div", &[("id", "box")]).text(" abc ").close());
    let st = styles(&doc, |id, _, s| {
        if id == "box" {
            s.width = px(24.0);
            s.white_space = WhiteSpace::Nowrap;
            s.overflow_x = Overflow::Hidden;
            s.text_overflow = TextOverflow::Ellipsis;
        }
    });
    let tree = layout(&doc, &st);
    let glyphs = glyphs_under(&tree, &doc, "box");
    assert!(
        glyphs.iter().all(|&(_, g)| g != ELLIPSIS_GLYPH),
        "{glyphs:?}"
    );
}

#[test]
fn webkit_line_clamp_cuts_lines_and_ends_in_an_ellipsis() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "c")])
            .text("aaaa bbbb cccc dddd eeee")
            .close()
            .open("div", &[("id", "short")])
            .text("aaaa")
            .close()
    });
    let styles = styles(&doc, |id, _, s| {
        if id == "c" || id == "short" {
            // What the cascade makes of `display: -webkit-box;
            // -webkit-box-orient: vertical`.
            s.display = Display::Block;
            s.flow_root = true;
            s.box_orient_vertical = true;
            s.line_clamp = 2;
            s.width = px(48.0);
            s.overflow_y = Overflow::Hidden;
        }
    });
    let tree = layout(&doc, &styles);
    // Two 20px lines, not five.
    assert_near(frag(&tree, &doc, "c").rect.height, 40.0);
    let glyphs = glyphs_under(&tree, &doc, "c");
    assert!(
        glyphs.iter().any(|&(_, g)| g == ELLIPSIS_GLYPH),
        "{glyphs:?}"
    );
    assert!(
        glyphs.iter().all(|&(_, g)| g != u16::from(b'c')),
        "{glyphs:?}"
    );
    // Content within the clamp: no ellipsis.
    let short = glyphs_under(&tree, &doc, "short");
    assert!(short.iter().all(|&(_, g)| g != ELLIPSIS_GLYPH), "{short:?}");
}

#[test]
fn slotted_boxes_nest_through_reprojected_slots() {
    use lumen_common::dom::{
        Attribute, ElementState, Namespace, NodeData, ShadowRootData, ShadowRootMode,
    };
    fn el(doc: &mut Document, name: &str, attrs: &[(&str, &str)]) -> NodeId {
        doc.create_node(NodeData::Element(ElementData {
            name: name.to_owned(),
            namespace: Namespace::Html,
            attrs: attrs.iter().map(|&(n, v)| Attribute::new(n, v)).collect(),
            state: ElementState::NONE,
        }))
    }
    let mut doc = Document::new(lumen_common::Url::parse("https://example.com/").unwrap());
    let html = el(&mut doc, "html", &[]);
    doc.append_child(NodeId::ROOT, html);
    let body = el(&mut doc, "body", &[]);
    doc.append_child(html, body);
    let outer = el(&mut doc, "div", &[("id", "outer")]);
    doc.append_child(body, outer);
    let mid = el(&mut doc, "div", &[("id", "mid"), ("slot", "a")]);
    doc.append_child(outer, mid);
    let leaf = el(&mut doc, "span", &[("id", "leaf"), ("slot", "b")]);
    doc.append_child(mid, leaf);
    let leaf_text = doc.create_text("leaf");
    doc.append_child(leaf, leaf_text);
    let root1 = doc
        .attach_shadow(
            outer,
            ShadowRootData {
                mode: ShadowRootMode::Open,
                delegates_focus: false,
                ..ShadowRootData::default()
            },
        )
        .unwrap();
    let wrap = el(&mut doc, "div", &[]);
    doc.append_child(root1, wrap);
    let slot1 = el(&mut doc, "slot", &[("name", "a")]);
    doc.append_child(wrap, slot1);
    let root2 = doc
        .attach_shadow(
            mid,
            ShadowRootData {
                mode: ShadowRootMode::Open,
                delegates_focus: false,
                ..ShadowRootData::default()
            },
        )
        .unwrap();
    let box2 = el(&mut doc, "div", &[]);
    doc.append_child(root2, box2);
    let slot2 = el(&mut doc, "slot", &[("name", "b")]);
    doc.append_child(box2, slot2);

    let mut st = styles(&doc, |_, _, s| s.display = Display::Block);
    for n in [wrap, box2] {
        let s = st
            .get(n)
            .cloned()
            .unwrap_or_else(|| Arc::new(ComputedStyle::default()));
        st.set(
            n,
            Arc::new(ComputedStyle {
                display: Display::Block,
                padding: lumen_common::geom::Edges::all(LengthPercentage::Px(12.0)),
                line_height: LineHeight::Px(20.0),
                ..(*s).clone()
            }),
        );
    }
    for n in [slot1, slot2] {
        let s = st
            .get(n)
            .cloned()
            .unwrap_or_else(|| Arc::new(ComputedStyle::default()));
        st.set(
            n,
            Arc::new(ComputedStyle {
                display: Display::Contents,
                ..(*s).clone()
            }),
        );
    }
    let tree = layout(&doc, &st);
    let mid_frag = tree.first_fragment_for(mid).expect("mid box");
    let text_frag = tree
        .fragments
        .iter()
        .find(|f| f.node == Some(leaf_text))
        .expect("leaf text");
    assert!(
        text_frag.rect.x >= mid_frag.rect.x + 10.0,
        "the twice-slotted leaf is placed inside its host's shadow box: {:?} vs {:?}",
        text_frag.rect,
        mid_frag.rect
    );
}

#[test]
fn container_sizes_are_measured() {
    let doc = doc_of(|b| b.open("div", &[("id", "c")]).text("hello").close());
    let styles = styles(&doc, |id, _, s| {
        if id == "c" {
            s.display = Display::Block;
            s.width = px(300.0);
            s.container_type = lumen_common::style::ContainerType::InlineSize;
        }
    });
    let tree = layout(&doc, &styles);
    let size = tree
        .container_sizes
        .get(&el(&doc, "c"))
        .copied()
        .expect("container size");
    assert!((size.width - 300.0).abs() < 0.5, "{size:?}");
}

#[test]
fn posterless_video_paints_nothing() {
    let doc = doc_of(|b| {
        b.open("video", &[("id", "v"), ("width", "320"), ("height", "180")])
            .close()
    });
    let styles = styles(&doc, |_, _, _| {});
    let tree = layout(&doc, &styles);
    let f = frag(&tree, &doc, "v");
    assert!(
        matches!(f.kind, FragmentKind::Box),
        "a video with no poster and no decoded frame is a plain box, not an image"
    );
    assert!(
        f.style.background_color.is_transparent(),
        "the box is transparent, so it paints nothing (Chrome before the first frame)"
    );
    assert!(
        !tree
            .fragments
            .iter()
            .any(|f| matches!(f.kind, FragmentKind::Image(_))),
        "no image fragment is produced without a poster"
    );
}

// --- media (video/audio) sizing -------------------------------------------

#[test]
fn video_with_surface_uses_its_video_size() {
    let doc = doc_of(|b| b.open("video", &[("id", "v")]).close());
    let styles = styles(&doc, |_, _, _| {});
    let mut videos = lumen_common::media::VideoMap::new();
    let surface = lumen_common::fakes::StillSurface::new(None, Some((640, 360))).shared();
    videos.insert(el(&doc, "v"), surface.clone());
    let tree = run_with_videos(&doc, &styles, &ImageMap::new(), &videos);
    let f = frag(&tree, &doc, "v");
    let FragmentKind::Video(v) = &f.kind else {
        panic!("expected a video fragment, got {:?}", f.kind);
    };
    assert_eq!(f.rect.size(), Size::new(640.0, 360.0));
    assert_eq!(v.surface, surface);
    assert!(v.poster.is_none());
    assert_eq!(v.controls, lumen_common::media::ControlsBar::None);
}

#[test]
fn video_width_attribute_keeps_the_aspect_ratio() {
    let doc = doc_of(|b| b.open("video", &[("id", "v"), ("width", "320")]).close());
    // The attribute's presentational hint.
    let styles = styles(&doc, |id, _, s| {
        if id == "v" {
            s.width = px(320.0);
        }
    });
    let mut videos = lumen_common::media::VideoMap::new();
    videos.insert(
        el(&doc, "v"),
        lumen_common::fakes::StillSurface::new(None, Some((640, 360))).shared(),
    );
    let tree = run_with_videos(&doc, &styles, &ImageMap::new(), &videos);
    let f = frag(&tree, &doc, "v");
    assert!(matches!(f.kind, FragmentKind::Video(_)));
    assert_eq!(f.rect.size(), Size::new(320.0, 180.0));
}

#[test]
fn video_surface_without_size_uses_the_poster() {
    let doc = doc_of(|b| b.open("video", &[("id", "v"), ("poster", "p.png")]).close());
    let styles = styles(&doc, |_, _, _| {});
    let mut images = ImageMap::new();
    let poster = Arc::new(DecodedImage::raster(200, 100, vec![255; 200 * 100 * 4]));
    images.insert(el(&doc, "v"), poster.clone());
    let mut videos = lumen_common::media::VideoMap::new();
    videos.insert(
        el(&doc, "v"),
        lumen_common::fakes::StillSurface::new(None, None).shared(),
    );
    let tree = run_with_videos(&doc, &styles, &images, &videos);
    let f = frag(&tree, &doc, "v");
    let FragmentKind::Video(v) = &f.kind else {
        panic!("expected a video fragment, got {:?}", f.kind);
    };
    assert_eq!(f.rect.size(), Size::new(200.0, 100.0));
    assert!(v.poster.is_some());
}

#[test]
fn video_without_surface_or_poster_is_300x150() {
    let doc = doc_of(|b| b.open("video", &[("id", "v")]).close());
    let styles = styles(&doc, |_, _, _| {});
    let tree = layout(&doc, &styles);
    let f = frag(&tree, &doc, "v");
    assert!(matches!(f.kind, FragmentKind::Box));
    assert_eq!(f.rect.size(), Size::new(300.0, 150.0));
}

/// loom.com: round films whose sources come later.
#[test]
fn a_video_without_a_picture_has_the_ratio_of_its_attributes() {
    let doc = doc_of(|b| {
        b.open("video", &[("id", "v"), ("width", "648"), ("height", "324")])
            .close()
    });
    let styles = styles(&doc, |id, _, s| {
        if id == "v" {
            s.width = px(80.0);
        }
    });
    let tree = layout(&doc, &styles);
    assert_eq!(frag(&tree, &doc, "v").rect.size(), Size::new(80.0, 40.0));
}

#[test]
fn audio_with_controls_is_300x54_and_without_is_hidden() {
    let doc = doc_of(|b| {
        b.open("audio", &[("id", "a"), ("controls", "")])
            .close()
            .open("audio", &[("id", "b")])
            .close()
            .open("audio", &[("id", "c"), ("controls", "")])
            .close()
    });
    // The UA stylesheet hides `audio:not([controls])`.
    let styles = styles(&doc, |_, el, s| {
        if el.name == "audio" && el.attr("controls").is_none() {
            s.display = Display::None;
        }
    });
    let mut videos = lumen_common::media::VideoMap::new();
    videos.insert(
        el(&doc, "a"),
        lumen_common::fakes::StillSurface::new(None, None).shared(),
    );
    videos.insert(
        el(&doc, "b"),
        lumen_common::fakes::StillSurface::new(None, None).shared(),
    );
    let tree = run_with_videos(&doc, &styles, &ImageMap::new(), &videos);
    let f = frag(&tree, &doc, "a");
    let FragmentKind::Video(v) = &f.kind else {
        panic!("expected a video fragment, got {:?}", f.kind);
    };
    assert_eq!(f.rect.size(), Size::new(300.0, 54.0));
    assert_eq!(v.controls, lumen_common::media::ControlsBar::AUDIO);
    // One without a source has its bar, too.
    let FragmentKind::Video(v) = &frag(&tree, &doc, "c").kind else {
        panic!("no bar without a source");
    };
    assert!(v.surface.controls().idle);
    assert!(tree.first_fragment_for(el(&doc, "b")).is_none());
}

#[test]
fn content_url_makes_element_and_pseudo_replaced_boxes() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "box")])
            .text("dropped")
            .close()
            .open("p", &[("id", "p")])
            .text("x")
            .close()
    });
    let url = Url::parse("https://example.com/i.png").unwrap();
    let item = ContentItem::Image(Arc::new(url.clone()));
    let st = styles(&doc, |id, _, s| {
        if id == "box" {
            s.content = Content::Items(Arc::from([item.clone()]));
        }
    });
    // `::before { content: url(i.png) }` on the paragraph.
    let p = el(&doc, "p");
    let mut before = st.get(p).unwrap().as_ref().clone();
    before.content = Content::Items(Arc::from([item]));
    before.display = Display::Inline;
    let mut st = st;
    st.set_pseudo(p, PseudoElement::Before, Arc::new(before));
    let mut css = CssImageMap::new();
    css.insert(
        url,
        Arc::new(DecodedImage::raster(13, 10, vec![0; 13 * 10 * 4])),
    );
    let tree = TaffyLayout::new().layout(&LayoutInput {
        document: &doc,
        styles: &st,
        viewport: VIEWPORT,
        text: &FixedWidthText,
        images: &ImageMap::new(),
        css_images: Some(&css),
        videos: lumen_common::media::empty_video_map(),
    });
    // The element is a 13×10 replaced box; its text child generates nothing.
    let r = frag(&tree, &doc, "box").rect;
    assert_near(r.width, 13.0);
    assert_near(r.height, 10.0);
    assert!(texts(&tree, &doc).iter().all(|(t, _)| t != "dropped"));
    // The inline `::before` is a replaced inline box of the same size.
    let before = tree
        .fragments
        .iter()
        .find(|f| matches!(f.kind, FragmentKind::Image(_)) && f.node == Some(p))
        .expect("generated replaced box");
    assert_near(before.rect.width, 13.0);
    assert_near(before.rect.height, 10.0);
}

/// `hit_test_at` returns the element painted last, not the last in pre-order:
/// a higher z-index wins even when it comes earlier in the DOM.
#[test]
fn hit_test_follows_z_index() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "hi")])
            .close()
            .open("div", &[("id", "lo")])
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "hi" => {
            s.position = Position::Absolute;
            s.inset.top = px(0.0);
            s.inset.left = px(0.0);
            s.width = px(200.0);
            s.height = px(100.0);
            s.z_index = Some(2);
        }
        "lo" => {
            s.position = Position::Absolute;
            s.inset.top = px(0.0);
            s.inset.left = px(0.0);
            s.width = px(200.0);
            s.height = px(100.0);
            s.z_index = Some(1);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    assert_eq!(tree.hit_test(Point::new(50.0, 50.0)), Some(el(&doc, "hi")));
}

/// Negative z-index stacking contexts paint under in-flow content even when
/// they come later in tree order.
#[test]
fn hit_test_negative_z_index_is_below_in_flow_content() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "flow")])
            .close()
            .open("div", &[("id", "neg")])
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "flow" => {
            s.width = px(200.0);
            s.height = px(100.0);
        }
        "neg" => {
            s.position = Position::Absolute;
            s.inset.top = px(0.0);
            s.inset.left = px(0.0);
            s.width = px(200.0);
            s.height = px(100.0);
            s.z_index = Some(-1);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    let flow = el(&doc, "flow");
    let hit = tree.hit_test(Point::new(50.0, 50.0));
    assert!(
        hit == Some(flow) || hit.is_some_and(|n| doc.ancestors(n).any(|a| a == flow)),
        "{hit:?} is not #flow"
    );
}

/// A z-index 9999 child inside a z-index 1 context cannot paint over a
/// sibling context with z-index 2: stacking contexts are atomic.
#[test]
fn hit_test_nested_stacking_contexts_stay_ordered() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "a")])
            .open("div", &[("id", "deep")])
            .close()
            .close()
            .open("div", &[("id", "b")])
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "a" => {
            s.position = Position::Absolute;
            s.inset.top = px(0.0);
            s.inset.left = px(0.0);
            s.width = px(200.0);
            s.height = px(200.0);
            s.z_index = Some(1);
        }
        "deep" => {
            s.position = Position::Absolute;
            s.inset.top = px(0.0);
            s.inset.left = px(0.0);
            s.width = px(200.0);
            s.height = px(200.0);
            s.z_index = Some(9999);
        }
        "b" => {
            s.position = Position::Absolute;
            s.inset.top = px(0.0);
            s.inset.left = px(0.0);
            s.width = px(200.0);
            s.height = px(200.0);
            s.z_index = Some(2);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    assert_eq!(tree.hit_test(Point::new(50.0, 50.0)), Some(el(&doc, "b")));
}

/// `overflow: hidden` clips hit testing to the ancestor's padding box: a
/// descendant sticking out of it does not catch clicks there.
#[test]
fn hit_test_respects_overflow_clipping() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "under")])
            .close()
            .open("div", &[("id", "clip")])
            .open("div", &[("id", "spill")])
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "under" => {
            s.width = px(300.0);
            s.height = px(100.0);
        }
        "clip" => {
            s.position = Position::Absolute;
            s.inset.top = px(0.0);
            s.inset.left = px(0.0);
            s.width = px(100.0);
            s.height = px(100.0);
            s.overflow_x = Overflow::Hidden;
            s.overflow_y = Overflow::Hidden;
        }
        "spill" => {
            s.width = px(200.0);
            s.height = px(200.0);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    // Inside the clipping box the descendant is hit.
    assert_eq!(
        tree.hit_test(Point::new(50.0, 50.0)),
        Some(el(&doc, "spill"))
    );
    // Outside the clipping box it is clipped away; the content below shows.
    let under = el(&doc, "under");
    let hit = tree.hit_test(Point::new(150.0, 50.0)).expect("hit under");
    assert!(
        hit == under || doc.ancestors(hit).any(|a| a == under),
        "{hit:?} is not #under"
    );
}

/// A `position: fixed` descendant is not clipped by a non-transformed
/// `overflow: hidden` ancestor: its containing block is the viewport.
#[test]
fn hit_test_fixed_escapes_overflow_clip() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "clip")])
            .open("div", &[("id", "fix")])
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "clip" => {
            s.width = px(100.0);
            s.height = px(100.0);
            s.overflow_x = Overflow::Hidden;
            s.overflow_y = Overflow::Hidden;
        }
        "fix" => {
            s.position = Position::Fixed;
            s.inset.left = px(300.0);
            s.inset.top = px(0.0);
            s.width = px(100.0);
            s.height = px(50.0);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    assert_eq!(
        tree.hit_test(Point::new(350.0, 20.0)),
        Some(el(&doc, "fix"))
    );
}

/// Transformed boxes are hit where they are painted (the axis-aligned map
/// layout records in `LayoutTree::transforms`).
#[test]
fn hit_test_uses_transformed_geometry() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "under")])
            .close()
            .open("div", &[("id", "scaled")])
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "under" => {
            s.position = Position::Absolute;
            s.inset.top = px(500.0);
            s.inset.left = px(0.0);
            s.width = px(400.0);
            s.height = px(200.0);
        }
        "scaled" => {
            s.position = Position::Absolute;
            s.inset.top = px(500.0);
            s.inset.left = px(0.0);
            s.width = px(100.0);
            s.height = px(100.0);
            s.transform = Some(lumen_common::style::Transform {
                scale_x: 2.0,
                scale_y: 2.0,
                translate_x: LengthPercentage::Px(0.0),
                translate_y: LengthPercentage::Px(0.0),
            });
            s.transform_origin = lumen_common::style::TransformOrigin {
                x: LengthPercentage::Percent(0.0),
                y: LengthPercentage::Percent(0.0),
                z: 0.0,
            };
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    assert!(!tree.transforms.is_empty(), "transform resolved");
    assert_eq!(
        tree.hit_test(Point::new(150.0, 550.0)),
        Some(el(&doc, "scaled"))
    );
    let under = el(&doc, "under");
    let hit = tree.hit_test(Point::new(250.0, 550.0));
    assert!(
        hit == Some(under) || hit.is_some_and(|n| doc.ancestors(n).any(|a| a == under)),
        "{hit:?} is not #under"
    );
}

/// Inner scroll offsets move the content for hit testing exactly like paint:
/// the scrolled-away sibling no longer catches the click.
#[test]
fn hit_test_follows_inner_scroll_offsets() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "s")])
            .open("div", &[("id", "a")])
            .close()
            .open("div", &[("id", "b")])
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "s" => {
            s.position = Position::Absolute;
            s.inset.top = px(0.0);
            s.inset.left = px(0.0);
            s.width = px(200.0);
            s.height = px(100.0);
            s.overflow_x = Overflow::Hidden;
            s.overflow_y = Overflow::Hidden;
        }
        "a" => {
            s.width = px(200.0);
            s.height = px(100.0);
        }
        "b" => {
            s.width = px(200.0);
            s.height = px(100.0);
        }
        _ => {}
    });
    let mut tree = layout(&doc, &st);
    // Unscrolled, the first row is under the point.
    assert_eq!(tree.hit_test(Point::new(50.0, 50.0)), Some(el(&doc, "a")));
    // Scrolled by one row, the point maps to the second row's content.
    let s = el(&doc, "s");
    tree.scroll = std::sync::Arc::new(lumen_common::layout::ScrollState {
        offsets: [(s, Point::new(0.0, 100.0))].into_iter().collect(),
        ..Default::default()
    });
    assert_eq!(tree.hit_test(Point::new(50.0, 50.0)), Some(el(&doc, "b")));
}

/// Inner scroll offsets move content inside a `position: fixed` subtree
/// (dialogs, popup menus): `getBoundingClientRect` and hit testing follow.
#[test]
fn inner_scroll_offsets_apply_inside_fixed_dialogs() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "dlg")])
            .open("div", &[("id", "sc")])
            .open("div", &[("id", "row")])
            .close()
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "dlg" => {
            s.position = Position::Fixed;
            s.inset.top = px(0.0);
            s.inset.left = px(0.0);
            s.width = px(300.0);
            s.height = px(200.0);
        }
        "sc" => {
            s.height = px(100.0);
            s.overflow_x = Overflow::Hidden;
            s.overflow_y = Overflow::Auto;
        }
        "row" => s.height = px(350.0),
        _ => {}
    });
    let mut tree = layout(&doc, &st);
    let row = el(&doc, "row");
    let before = tree.visual_rect(row).expect("rect").y;
    let sc = el(&doc, "sc");
    tree.scroll = std::sync::Arc::new(lumen_common::layout::ScrollState {
        offsets: [(sc, Point::new(0.0, 40.0))].into_iter().collect(),
        ..Default::default()
    });
    let after = tree.visual_rect(row).expect("rect").y;
    assert_near(before - after, 40.0);
}

#[test]
fn scroll_container_overflow_includes_margins_and_excludes_fixed() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "sc")])
            .open("p", &[("id", "inner")])
            .text("body")
            .close()
            .open("div", &[("id", "fixed")])
            .text("fixed")
            .close()
            .close()
    });
    let styles2 = styles(&doc, |id, _, s| match id {
        "sc" => {
            s.height = px(100.0);
            s.overflow_x = Overflow::Hidden;
            s.overflow_y = Overflow::Auto;
        }
        "inner" => {
            s.height = px(400.0);
            s.margin.bottom = px(20.0);
            s.margin.top = px(0.0);
        }
        "fixed" => {
            s.position = Position::Fixed;
            s.height = px(5000.0);
        }
        _ => {}
    });
    let tree = layout(&doc, &styles2);
    let sc = el(&doc, "sc");
    let overflow = *tree
        .scroll_overflow
        .get(&sc)
        .expect("overflow-hidden/auto box is a scroll container");
    // Own 100 px box, child 400 px + 20 px margin; the fixed child (5000 px
    // at the viewport) is not part of the scrollable area.
    assert_near(overflow.width, 800.0);
    assert_near(overflow.max_y(), 420.0);
    let (scroll, client) = tree.scroll_extent(sc).expect("extent");
    assert_near(client.height, 100.0);
    assert_near(scroll.height, 420.0);
    let range = tree.scroll_range(sc).expect("range");
    assert_near(range.x, 0.0);
    assert_near(range.y, 320.0);
    assert!(!tree.scroll_overflow.contains_key(&el(&doc, "inner")));
}

/// An absolutely positioned box whose containing block is outside a scroll
/// container (it is static) is not part of that container's scrollable
/// overflow; it is part of its containing block's.
#[test]
fn absolute_box_overflows_its_containing_block_not_a_static_scroller() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "menu")])
            .open("div", &[("id", "sc")])
            .open("div", &[("id", "item")])
            .close()
            .open("div", &[("id", "footer")])
            .close()
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "menu" => {
            s.position = Position::Relative;
            s.height = px(140.0);
            s.overflow_y = Overflow::Auto;
        }
        "sc" => {
            s.height = px(100.0);
            s.overflow_y = Overflow::Auto;
        }
        "item" => s.height = px(100.0),
        "footer" => {
            s.position = Position::Absolute;
            s.inset.top = px(100.0);
            s.width = px(20.0);
            s.height = px(60.0);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    let (scroll, client) = tree.scroll_extent(el(&doc, "sc")).expect("extent");
    assert_near(scroll.height, client.height);
    let menu = tree.scroll_overflow[&el(&doc, "menu")];
    assert_near(menu.max_y(), 160.0);
}

/// The body's `overflow` propagates to the viewport when the root's is
/// `visible` (CSS Overflow 3 §3.3): the body box is then no scroll container
/// (YouTube's `body { overflow-y: scroll }` with a zero-height body must not
/// clip intersection observers or swallow wheel scrolling); with a
/// non-visible root the body keeps its own overflow.
#[test]
fn body_overflow_propagates_to_the_viewport() {
    let doc = doc_of(|b| b.open("div", &[("id", "content")]).text("x").close());
    let body = doc
        .descendants(doc.root())
        .find(|&n| doc.element(n).is_some_and(|e| e.name == "body"))
        .expect("body");
    let propagated = styles(&doc, |_, el, s| {
        if el.name == "body" {
            s.overflow_y = Overflow::Scroll;
        }
    });
    assert!(
        !layout(&doc, &propagated)
            .scroll_overflow
            .contains_key(&body)
    );
    let own = styles(&doc, |_, el, s| match el.name.as_str() {
        "html" => s.overflow_y = Overflow::Hidden,
        "body" => s.overflow_y = Overflow::Scroll,
        _ => {}
    });
    assert!(layout(&doc, &own).scroll_overflow.contains_key(&body));
}

/// Min/max sizes transfer through `aspect-ratio` only into an axis whose
/// preferred size is auto (Chrome): `width: 300px; min-height: 500px` stays
/// 300 px wide and a `width: 100%` box keeps its width under `max-height`
/// (netlify.com's hero), while an auto width still follows the transfer.
#[test]
fn aspect_ratio_limits_do_not_override_a_definite_size() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "fixed")])
            .close()
            .open("div", &[("id", "full")])
            .close()
            .open("div", &[("id", "auto")])
            .close()
    });
    let st = styles(&doc, |id, _, s| {
        if !id.is_empty() {
            s.aspect_ratio = Some(16.0 / 9.0);
        }
        match id {
            "fixed" => {
                s.width = px(300.0);
                s.min_height = px(500.0);
            }
            "full" => {
                s.width = LengthPercentageAuto::Percent(1.0);
                s.max_height = px(100.0);
            }
            "auto" => s.max_height = px(100.0),
            _ => {}
        }
    });
    let tree = layout(&doc, &st);
    let size = |id| {
        let r = frag(&tree, &doc, id).rect;
        (r.width.round(), r.height.round())
    };
    assert_eq!(size("fixed"), (300.0, 500.0));
    assert_eq!(size("full"), (VIEWPORT.width, 100.0));
    assert_eq!(size("auto"), (178.0, 100.0));
}

/// The root's overflow is the viewport's (overlay scrollbars): `scroll`
/// reserves no gutter, so the body and a fixed 100%-wide box keep the
/// viewport width (Sky's consent overlay), and the root box is no scroll
/// container that would clip a `height: 100%` root's overflowing content.
#[test]
fn root_overflow_applies_to_the_viewport_not_the_root_box() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "fixed")])
            .close()
            .open("div", &[("id", "flow")])
            .close()
    });
    let st = styles(&doc, |id, el, s| {
        if el.name == "html" {
            s.overflow_y = Overflow::Scroll;
            s.height = px(100.0);
        }
        if id == "flow" {
            s.height = px(500.0);
        }
        if id == "fixed" {
            s.position = Position::Fixed;
            s.width = LengthPercentageAuto::Percent(1.0);
        }
    });
    let tree = layout(&doc, &st);
    assert_near(frag(&tree, &doc, "fixed").rect.width, VIEWPORT.width);
    assert_near(frag(&tree, &doc, "flow").rect.width, VIEWPORT.width);
    let html = doc.document_element().expect("html");
    assert!(!tree.scroll_overflow.contains_key(&html));
}

/// A scroll container that is itself `position: fixed` (dialogs, popup menus)
/// sees its descendants' overflow; only the fixed subtree's contribution to
/// non-fixed ancestors is dropped.
#[test]
fn fixed_scroll_container_sees_its_descendants_overflow() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "sc")])
            .open("p", &[("id", "inner")])
            .text("deep")
            .close()
            .close()
    });
    let styles2 = styles(&doc, |id, _, s| match id {
        "sc" => {
            s.position = Position::Fixed;
            s.height = px(100.0);
            s.overflow_x = Overflow::Hidden;
            s.overflow_y = Overflow::Auto;
        }
        "inner" => {
            s.height = px(400.0);
            s.margin.bottom = px(20.0);
            s.margin.top = px(0.0);
        }
        _ => {}
    });
    let tree = layout(&doc, &styles2);
    let sc = el(&doc, "sc");
    let (scroll, client) = tree.scroll_extent(sc).expect("fixed container extent");
    assert_near(client.height, 100.0);
    assert_near(scroll.height, 420.0);
}

/// A scroll container's extent covers boxes below static wrappers, not just
/// its direct children (YouTube's consent dialog: `#content` > `.body` >
/// `.eom-buttons`; the rows must enlarge `scrollHeight`). Only the margins of
/// its own children add to it, as in Chromium.
#[test]
fn scroll_container_overflow_reaches_through_static_wrappers() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "sc")])
            .open("div", &[("id", "wrap")])
            .open("p", &[("id", "inner")])
            .text("deep")
            .close()
            .close()
            .close()
    });
    let styles2 = styles(&doc, |id, _, s| match id {
        "sc" => {
            s.height = px(100.0);
            s.overflow_x = Overflow::Hidden;
            s.overflow_y = Overflow::Auto;
        }
        "wrap" => s.height = px(0.0),
        "inner" => {
            s.height = px(400.0);
            s.margin.bottom = px(20.0);
            s.margin.top = px(0.0);
        }
        _ => {}
    });
    let tree = layout(&doc, &styles2);
    let sc = el(&doc, "sc");
    let (scroll, client) = tree.scroll_extent(sc).expect("extent");
    assert_near(client.height, 100.0);
    assert_near(scroll.height, 400.0);
    let range = tree.scroll_range(sc).expect("range");
    assert_near(range.y, 300.0);
}

#[test]
fn overflow_scroll_reserves_a_classic_gutter() {
    let doc = doc_of(|b| b.open("div", &[("id", "sc")]).text("x").close());
    let styles = styles(&doc, |id, _, s| {
        if id == "sc" {
            s.width = px(200.0);
            s.height = px(100.0);
            s.overflow_x = Overflow::Scroll;
            s.overflow_y = Overflow::Scroll;
        }
    });
    let tree = layout(&doc, &styles);
    let sc = el(&doc, "sc");
    let f = frag(&tree, &doc, "sc");
    assert_near(f.rect.width, 200.0);
    // `scroll` reserves gutters on both axes (Chrome on Windows).
    let (scroll, client) = tree.scroll_extent(sc).expect("extent");
    assert_near(client.width, 200.0 - 15.0);
    assert_near(client.height, 100.0 - 15.0);
    // Nothing lies under them: there is nothing to scroll to.
    assert_near(scroll.width, client.width);
    assert_near(scroll.height, client.height);
    // `scrollbar-width: none` reserves nothing.
    let hidden = self::styles(&doc, |id, _, s| {
        if id == "sc" {
            s.width = px(200.0);
            s.height = px(100.0);
            s.overflow_x = Overflow::Scroll;
            s.overflow_y = Overflow::Scroll;
            s.scrollbar_width = lumen_common::style::ScrollbarWidth::None;
        }
    });
    let tree = layout(&doc, &hidden);
    let (_, client) = tree.scroll_extent(el(&doc, "sc")).expect("extent");
    assert_near(client.width, 200.0);
    assert_near(client.height, 100.0);
}

/// `position: sticky` pins a box to its scrollport (document viewport or the
/// nearest scroll container), bounded by its containing block, and the
/// resulting geometry shows up in `scroll_shifts`/`visual_rect`.
#[test]
fn sticky_boxes_follow_the_scrollport_within_their_containing_block() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "panel")])
            .open("div", &[("id", "stick")])
            .text("pinned")
            .close()
            .close()
    });
    let styles1 = styles(&doc, |id, _, s| match id {
        "panel" => {
            s.height = px(600.0);
            s.margin.top = px(100.0);
        }
        "stick" => {
            s.position = Position::Sticky;
            s.height = px(20.0);
            s.inset.top = px(10.0);
        }
        _ => {}
    });
    let mut tree = layout(&doc, &styles1);
    let panel = frag(&tree, &doc, "panel").rect;
    let sticky_rect = frag(&tree, &doc, "stick").rect;
    // Laid out at its static position: `top` is no relative offset
    // (unsplash.com's category bar sat 52 px too low).
    assert_near(sticky_rect.y, panel.y);
    let scroll = std::sync::Arc::make_mut(&mut tree.scroll);
    scroll.document = Point::new(0.0, 200.0);
    scroll.viewport = Size::new(800.0, 600.0);

    let shifts = tree.scroll_shifts().expect("sticky shifts");
    let index = tree
        .fragments
        .iter()
        .position(|f| f.node == Some(el(&doc, "stick")))
        .unwrap();
    // `top: 10` in a viewport scrolled down 200: the box stays 10 px below
    // the viewport top (painted y 210).
    let painted = tree.visual_rect(el(&doc, "stick")).unwrap();
    assert_near(painted.y, 210.0);
    assert_near(shifts[index].y, 210.0 - sticky_rect.y);

    // Beyond its containing block's bottom it stops (600 - 20 tall box).
    std::sync::Arc::make_mut(&mut tree.scroll).document = Point::new(0.0, 2000.0);
    let shifts = tree.scroll_shifts().expect("sticky shifts");
    let limit = (panel.max_y() - sticky_rect.max_y()).max(0.0);
    assert_near(shifts[index].y, limit);
    // What it holds moves with it.
    let inside = tree.fragments[index].children[0].index();
    let known = lumen_common::layout::GeometryTables::default();
    assert_near(tree.sticky_offset(index, &known).y, limit);
    assert_near(tree.sticky_offset(inside, &known).y, limit);
    assert_near(tree.sticky_offset(0, &known).y, 0.0);

    // Inside a scroll container the offset and the sticky displacement
    // cancel while the box stays pinned to the container's top.
    let doc = doc_of(|b| {
        b.open("div", &[("id", "sc")])
            .open("div", &[("id", "stick")])
            .text("pinned")
            .close()
            .close()
    });
    let styles2 = styles(&doc, |id, _, s| match id {
        "sc" => {
            s.height = px(100.0);
            s.overflow_y = Overflow::Auto;
            s.overflow_x = Overflow::Hidden;
        }
        "stick" => {
            s.position = Position::Sticky;
            s.height = px(20.0);
            s.inset.top = px(0.0);
        }
        _ => {}
    });

    let mut tree = layout(&doc, &styles2);
    let sc = el(&doc, "sc");
    std::sync::Arc::make_mut(&mut tree.scroll)
        .offsets
        .insert(sc, Point::new(0.0, 30.0));
    let shifts = tree.scroll_shifts().expect("sticky shifts");
    let index = tree
        .fragments
        .iter()
        .position(|f| f.node == Some(el(&doc, "stick")))
        .unwrap();
    assert_near(shifts[index].y, 0.0);
}

/// A scroll container inside a viewport-fixed subtree still measures its own
/// overflowing content (a fixed dialog with a scrolling body).
#[test]
fn fixed_dialog_scroller_measures_its_content() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "dlg")])
            .open("div", &[("id", "content")])
            .open("div", &[("id", "body")])
            .text("tall")
            .close()
            .close()
            .close()
    });
    let styles = styles(&doc, |id, _, s| match id {
        "dlg" => {
            s.position = Position::Fixed;
            s.height = px(300.0);
            s.width = px(400.0);
        }
        "content" => {
            s.overflow_y = Overflow::Auto;
            s.height = px(300.0);
        }
        "body" => {
            s.height = px(500.0);
        }
        _ => {}
    });
    let tree = layout(&doc, &styles);
    let content = el(&doc, "content");
    let (scroll, client) = tree.scroll_extent(content).expect("fixed dialog scroller");
    assert_near(client.height, 300.0);
    assert!(scroll.height > client.height, "content overflows");
    assert_near(scroll.height, 500.0);
}

/// A modal dialog's `::backdrop` is a viewport-sized top-layer box right
/// below the dialog: the dialog's own content stays hit-testable, points
/// outside it hit the dialog (the rest of the document is inert), and the
/// dialog's client rect is its own box, not the backdrop's.
#[test]
fn modal_dialog_backdrop_blocks_the_document() {
    let mut doc = doc_of(|b| {
        b.open("button", &[("id", "under")])
            .text("under")
            .close()
            .open("dialog", &[("id", "dlg"), ("open", "")])
            .open("button", &[("id", "inner")])
            .text("inner")
            .close()
            .close()
    });
    let dlg = el(&doc, "dlg");
    doc.set_top_layer(dlg, ElementState::MODAL, true, None);
    let mut st = styles(&doc, |id, _, s| {
        if id == "dlg" {
            s.position = Position::Fixed;
            s.inset.top = px(200.0);
            s.inset.left = px(200.0);
            s.width = px(200.0);
            s.height = px(100.0);
        }
    });
    let backdrop = ComputedStyle {
        position: Position::Fixed,
        ..ComputedStyle::default()
    };
    st.set_pseudo(dlg, PseudoElement::Backdrop, std::sync::Arc::new(backdrop));
    let tree = layout(&doc, &st);
    assert_eq!(tree.backdrops.len(), 1, "{:?}", tree.top_layer);
    let inner = el(&doc, "inner");
    let hit = |x, y| tree.hit_test_at(Point::new(x, y), Point::ZERO);
    let inner_hit = hit(205.0, 205.0).map(|n| {
        doc.flat_parent(n)
            .filter(|_| doc.element(n).is_none())
            .unwrap_or(n)
    });
    assert_eq!(inner_hit, Some(inner));
    assert_eq!(
        hit(10.0, 10.0),
        Some(dlg),
        "outside the dialog: the backdrop"
    );
    let rect = tree.visual_rects(dlg)[0];
    assert_near(rect.x, 200.0);
    assert_near(rect.width, 200.0);
}

/// Script geometry of viewport-fixed boxes: their document rect is the
/// viewport position plus the document scroll, so the client rect
/// (`rect - scroll`) stays put while the page scrolls (dropdown libraries
/// position popups from it); in-flow boxes are unaffected.
#[test]
fn document_rects_of_fixed_boxes_follow_the_scroll() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "fixed")])
            .text("menu")
            .close()
            .open("div", &[("id", "flow")])
            .text("text")
            .close()
    });
    let st = styles(&doc, |id, _, s| {
        if id == "fixed" {
            s.position = Position::Fixed;
            s.inset.top = px(50.0);
            s.inset.left = px(10.0);
            s.width = px(100.0);
            s.height = px(40.0);
        }
    });
    let tree = layout(&doc, &st);
    let scroll = Point::new(0.0, 300.0);
    let fixed = tree.document_rects(el(&doc, "fixed"), scroll)[0];
    assert_near(fixed.y - scroll.y, 50.0);
    let flow = el(&doc, "flow");
    assert_eq!(tree.document_rects(flow, scroll), tree.visual_rects(flow));
}
