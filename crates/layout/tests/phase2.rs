//! Phase-2 layout features against `fakes::FixedWidthText` (16px font: 8px
//! advance, ascent 12.8, descent 3.2; `line-height: 20px` → baseline 14.8px
//! below the line top, snapped to 15).

use std::sync::Arc;

use lumen_common::dom::{Document, ElementData, NodeId};
use lumen_common::fakes::{DocBuilder, FixedWidthText, simple_styles};
use lumen_common::geom::{Edges, Size};
use lumen_common::image::DecodedImage;
use lumen_common::layout::{
    Fragment, FragmentKind, ImageMap, LayoutEngine, LayoutInput, LayoutTree, TextFragment,
};
use lumen_common::style::{
    BorderCollapse, BorderStyle, CalcLength, CaptionSide, Color, ComputedStyle, Content,
    ContentItem, CounterChange, Direction, Display, Float, LengthPercentage, LengthPercentageAuto,
    LineHeight, ListStyleType, Position, PseudoElement, StyleMap, TableLayout, TextAlign,
    VerticalAlign,
};
use lumen_layout::TaffyLayout;

const VIEWPORT: Size = Size::new(800.0, 600.0);

fn px(v: f32) -> LengthPercentageAuto {
    LengthPercentageAuto::Px(v)
}

fn doc_of(build: impl FnOnce(DocBuilder) -> DocBuilder) -> Document {
    let b = DocBuilder::new("https://example.com/")
        .open("html", &[])
        .open("body", &[]);
    build(b).close().close().finish()
}

/// Styles with `line-height: 20px`, table displays by tag, plus per-`id` tweaks.
fn styles(
    doc: &Document,
    mut tweak: impl FnMut(&str, &ElementData, &mut ComputedStyle),
) -> StyleMap {
    simple_styles(doc, |_, el, s| {
        match el.name.as_str() {
            "html" => s.line_height = LineHeight::Px(20.0),
            "table" => s.display = Display::Table,
            "tbody" | "thead" | "tfoot" => s.display = Display::TableRowGroup,
            "tr" => s.display = Display::TableRow,
            "td" | "th" => s.display = Display::TableCell,
            "caption" => s.display = Display::TableCaption,
            _ => {}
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
        css_images: None,
        videos: lumen_common::media::empty_video_map(),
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

fn text_of(f: &Fragment) -> &TextFragment {
    match &f.kind {
        FragmentKind::Text(t) => t,
        _ => panic!("not a text fragment"),
    }
}

/// The glyphs of a text fragment as characters (FixedWidthText glyph id = code point).
fn glyphs(f: &Fragment) -> String {
    text_of(f)
        .glyphs
        .iter()
        .map(|g| char::from_u32(u32::from(g.glyph_id)).unwrap())
        .collect()
}

/// Text fragments in document order.
fn text_frags(tree: &LayoutTree) -> Vec<&Fragment> {
    tree.fragments
        .iter()
        .filter(|f| matches!(f.kind, FragmentKind::Text(_)))
        .collect()
}

/// Add a pseudo-element style inheriting from `el`'s style.
fn set_pseudo(
    st: &mut StyleMap,
    el: NodeId,
    which: PseudoElement,
    f: impl FnOnce(&mut ComputedStyle),
) {
    let mut s = ComputedStyle::inherit_from(st.get(el).expect("styled"));
    f(&mut s);
    st.set_pseudo(el, which, Arc::new(s));
}

fn items(list: Vec<ContentItem>) -> Content {
    Content::Items(Arc::from(list))
}

fn text_item(s: &str) -> ContentItem {
    ContentItem::Text(Arc::from(s))
}

fn image(w: u32, h: u32) -> Arc<DecodedImage> {
    Arc::new(DecodedImage::raster(w, h, vec![0; (w * h * 4) as usize]))
}

// --- calc -------------------------------------------------------------------------

#[test]
fn calc_lengths_resolve_exactly() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "outer")])
            .open("div", &[("id", "c")])
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "outer" => s.width = px(300.0),
        "c" => {
            s.width = LengthPercentageAuto::Calc(CalcLength::linear(-20.0, 1.0));
            s.margin.left = LengthPercentageAuto::Calc(CalcLength::linear(5.0, 0.1));
            s.height = px(10.0);
            // min(100%, 600px) inside 300px → 300; as max-width it does nothing here.
            s.max_width = LengthPercentageAuto::Calc(CalcLength {
                px: 0.0,
                percent: 1.0,
                min_px: f32::NEG_INFINITY,
                max_px: 600.0,
            });
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    let c = frag(&tree, &doc, "c");
    assert_eq!(c.rect.width, 280.0);
    assert_eq!(c.rect.x, 35.0);
}

// --- generated content -----------------------------------------------------------

#[test]
fn before_and_after_generate_boxes() {
    let doc = doc_of(|b| b.open("p", &[("id", "p")]).text("world").close());
    let mut st = styles(&doc, |_, _, _| {});
    let p = el(&doc, "p");
    set_pseudo(&mut st, p, PseudoElement::Before, |s| {
        s.content = items(vec![text_item("hello ")]);
    });
    set_pseudo(&mut st, p, PseudoElement::After, |s| {
        s.content = items(vec![text_item("!")]);
        s.display = Display::Block;
    });
    let tree = layout(&doc, &st);
    let t = text_frags(&tree);
    assert_eq!(t.len(), 3);
    assert_eq!(t[0].node, Some(p));
    assert_eq!(text_of(t[0]).text_range, 0..0);
    assert_eq!(glyphs(t[0]), "hello ");
    assert_eq!(glyphs(t[1]), "world");
    assert_eq!(t[1].rect.x, 48.0);
    assert_eq!(t[1].node, doc.children(p).next());
    // `::after { display: block }` starts a new line, attributed to the element.
    assert_eq!(glyphs(t[2]), "!");
    assert_eq!(t[2].node, Some(p));
    assert_eq!((t[2].rect.x, t[2].rect.y), (0.0, 20.0));
}

#[test]
fn counters_number_siblings() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "list")])
            .open("p", &[("class", "i")])
            .text("a")
            .close()
            .open("p", &[("class", "i")])
            .text("b")
            .close()
            .open("p", &[("class", "i")])
            .text("c")
            .close()
            .close()
    });
    let name: Arc<str> = Arc::from("c");
    let mut st = styles(&doc, |id, el, s| {
        if id == "list" {
            s.counter_reset = Some(Arc::from([CounterChange {
                name: name.clone(),
                value: 0,
            }]));
        }
        if el.name == "p" {
            s.counter_increment = Some(Arc::from([CounterChange {
                name: name.clone(),
                value: 1,
            }]));
        }
    });
    let ps: Vec<NodeId> = doc.children(el(&doc, "list")).collect();
    for &p in &ps {
        set_pseudo(&mut st, p, PseudoElement::Before, |s| {
            s.content = items(vec![
                ContentItem::Counter {
                    name: name.clone(),
                    style: ListStyleType::Decimal,
                },
                text_item(". "),
            ]);
        });
    }
    let tree = layout(&doc, &st);
    let generated: Vec<String> = text_frags(&tree)
        .into_iter()
        .filter(|f| f.node.is_some_and(|n| ps.contains(&n)))
        .map(glyphs)
        .collect();
    assert_eq!(generated, ["1. ", "2. ", "3. "]);
}

#[test]
fn nested_counters_and_quotes() {
    let doc = doc_of(|b| {
        b.open("ol", &[])
            .open("li", &[("id", "outer")])
            .text("x")
            .open("ol", &[])
            .open("li", &[])
            .text("y")
            .close()
            .open("li", &[("id", "deep")])
            .open("q", &[("id", "q1")])
            .text("a")
            .open("q", &[("id", "q2")])
            .text("b")
            .close()
            .close()
            .close()
            .close()
            .close()
            .close()
    });
    let mut st = styles(&doc, |_, _, _| {});
    let deep = el(&doc, "deep");
    set_pseudo(&mut st, deep, PseudoElement::Marker, |s| {
        s.content = items(vec![
            ContentItem::Counters {
                name: Arc::from("list-item"),
                separator: Arc::from("."),
                style: ListStyleType::Decimal,
            },
            text_item(" "),
        ]);
    });
    for q in ["q1", "q2"] {
        let q = el(&doc, q);
        set_pseudo(&mut st, q, PseudoElement::Before, |s| {
            s.content = items(vec![ContentItem::OpenQuote]);
        });
        set_pseudo(&mut st, q, PseudoElement::After, |s| {
            s.content = items(vec![ContentItem::CloseQuote]);
        });
    }
    let tree = layout(&doc, &st);
    let marker = text_frags(&tree)
        .into_iter()
        .find(|f| f.node == Some(deep))
        .expect("marker");
    assert_eq!(glyphs(marker), "1.2 ");
    let line: String = text_frags(&tree)
        .into_iter()
        .filter(|f| f.node != Some(deep) && f.rect.y == marker.rect.y)
        .map(glyphs)
        .collect();
    assert_eq!(line, "\u{201C}a\u{2018}b\u{2019}\u{201D}");
}

#[test]
fn first_line_belongs_to_leading_inline_content_or_first_block() {
    let doc = doc_of(|b| {
        b.open("div", &[("id", "lead")])
            .text("ab")
            .open("p", &[])
            .text("cd")
            .close()
            .close()
            .open("div", &[("id", "nested")])
            .open("p", &[])
            .text("ef")
            .close()
            .text("gh")
            .close()
    });
    let mut st = styles(&doc, |_, _, _| {});
    for id in ["lead", "nested"] {
        set_pseudo(&mut st, el(&doc, id), PseudoElement::FirstLine, |s| {
            s.font_size = 32.0
        });
    }
    let tree = layout(&doc, &st);
    let sizes: Vec<(String, f32)> = text_frags(&tree)
        .into_iter()
        .map(|f| (glyphs(f), text_of(f).font_size))
        .collect();
    assert_eq!(
        sizes,
        [
            ("ab".to_owned(), 32.0),
            ("cd".to_owned(), 16.0),
            ("ef".to_owned(), 32.0),
            ("gh".to_owned(), 16.0),
        ]
    );
}

#[test]
fn marker_none_suppresses_default_marker() {
    let doc = doc_of(|b| {
        b.open("ul", &[])
            .open("li", &[("id", "li")])
            .text("x")
            .close()
            .close()
    });
    let mut st = styles(&doc, |_, _, _| {});
    let li = el(&doc, "li");
    set_pseudo(&mut st, li, PseudoElement::Marker, |s| {
        s.content = Content::None
    });
    let tree = layout(&doc, &st);
    assert!(text_frags(&tree).iter().all(|f| f.node != Some(li)));
}

#[test]
fn first_line_restyles_and_rebreaks_the_first_line() {
    let doc = doc_of(|b| {
        b.open("p", &[("id", "p")])
            .text("aaaa bbbb cccc dddd")
            .close()
    });
    let mut st = styles(&doc, |id, _, s| {
        if id == "p" {
            s.width = px(100.0);
        }
    });
    let p = el(&doc, "p");
    set_pseudo(&mut st, p, PseudoElement::FirstLine, |s| {
        s.font_size = 32.0;
        s.color = Color::rgb(255, 0, 0);
    });
    let tree = layout(&doc, &st);
    let t = text_frags(&tree);
    // 32px glyphs are 16px wide: only "aaaa" fits on the first line.
    assert_eq!(glyphs(t[0]), "aaaa");
    assert_eq!(text_of(t[0]).font_size, 32.0);
    assert_eq!(t[0].style.color, Color::rgb(255, 0, 0));
    assert_eq!(glyphs(t[1]), "bbbb cccc");
    assert_eq!(text_of(t[1]).font_size, 16.0);
    assert_eq!(t[1].style.color, Color::BLACK);
    assert_eq!(t[1].rect.y, 20.0);
}

#[test]
fn first_letter_inline_and_floated() {
    let doc = doc_of(|b| {
        b.open("p", &[("id", "p")])
            .text("  hello world")
            .close()
            .open("p", &[("id", "q")])
            .text("drop cap")
            .close()
    });
    let mut st = styles(&doc, |_, _, _| {});
    let p = el(&doc, "p");
    set_pseudo(&mut st, p, PseudoElement::FirstLetter, |s| {
        s.font_size = 32.0
    });
    let q = el(&doc, "q");
    set_pseudo(&mut st, q, PseudoElement::FirstLetter, |s| {
        s.font_size = 32.0;
        s.float = Float::Left;
        s.line_height = LineHeight::Px(40.0);
    });
    let tree = layout(&doc, &st);
    let t = text_frags(&tree);
    let src = doc.text(doc.children(p).next().unwrap()).unwrap();
    assert_eq!(glyphs(t[0]), "h");
    assert_eq!(&src[text_of(t[0]).text_range.clone()], "h");
    assert_eq!(text_of(t[0]).font_size, 32.0);
    assert_eq!(glyphs(t[1]), "ello world");
    assert_eq!(t[1].rect.x, 16.0);
    // The floated letter box: the rest of the paragraph flows beside it.
    let letter_box = tree
        .fragments
        .iter()
        .find(|f| f.node == Some(q) && f.style.float == Float::Left)
        .expect("floated first letter");
    assert_eq!(letter_box.rect.width, 16.0);
    assert_eq!(glyphs(t[2]), "d");
    assert_eq!(glyphs(t[3]), "rop cap");
    assert_eq!(t[3].rect.x, 16.0);
}

// --- tables -------------------------------------------------------------------------

#[test]
fn table_colspan_and_rowspan() {
    let doc = doc_of(|b| {
        b.open("table", &[("id", "t")])
            .open("tr", &[])
            .open("td", &[("id", "a"), ("colspan", "2")])
            .text("aaaaaa")
            .close()
            .open("td", &[("id", "b")])
            .text("b")
            .close()
            .close()
            .open("tr", &[])
            .open("td", &[("id", "c"), ("rowspan", "2")])
            .text("c")
            .close()
            .open("td", &[("id", "d")])
            .text("dd")
            .close()
            .open("td", &[("id", "e")])
            .text("e")
            .close()
            .close()
            .open("tr", &[])
            .open("td", &[("id", "f")])
            .text("ff")
            .close()
            .open("td", &[("id", "g")])
            .text("g")
            .close()
            .close()
            .close()
    });
    let tree = layout(&doc, &styles(&doc, |_, _, _| {}));
    let r = |id: &str| frag(&tree, &doc, id).rect;
    // Columns 8|16|8 grown by the spanning 48px cell in proportion: 16|32|8.
    assert_eq!((r("a").x, r("a").width), (0.0, 48.0));
    assert_eq!((r("b").x, r("b").width), (48.0, 8.0));
    assert_eq!((r("c").x, r("c").width), (0.0, 16.0));
    assert_eq!((r("d").x, r("d").width), (16.0, 32.0));
    assert_eq!((r("f").x, r("f").width), (16.0, 32.0));
    assert_eq!(r("e").x, 48.0);
    assert_eq!(r("g").x, 48.0);
    // The rowspan cell covers rows 2 and 3.
    assert_eq!((r("c").y, r("c").height), (20.0, 40.0));
    assert_eq!(r("f").y, 40.0);
    assert_eq!(r("t").width, 56.0);
    assert_eq!(r("t").height, 60.0);
}

#[test]
fn table_cell_vertical_align() {
    let doc = doc_of(|b| {
        b.open("table", &[])
            .open("tr", &[])
            .open("td", &[("id", "tall")])
            .text("t")
            .close()
            .open("td", &[("id", "mid")])
            .text("m")
            .close()
            .open("td", &[("id", "bot")])
            .text("b")
            .close()
            .open("td", &[("id", "top")])
            .text("x")
            .close()
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "tall" => s.height = px(60.0),
        "mid" => s.vertical_align = VerticalAlign::Middle,
        "bot" => s.vertical_align = VerticalAlign::Bottom,
        "top" => s.vertical_align = VerticalAlign::Top,
        _ => {}
    });
    let tree = layout(&doc, &st);
    let text_in = |id: &str| {
        let cell = el(&doc, id);
        let t = doc.children(cell).next().unwrap();
        tree.first_fragment_for(t).unwrap().rect
    };
    assert_eq!(frag(&tree, &doc, "mid").rect.height, 60.0);
    assert_eq!(text_in("mid").y, 20.0);
    assert_eq!(text_in("bot").y, 40.0);
    assert_eq!(text_in("top").y, 0.0);
}

#[test]
fn table_border_spacing_gaps() {
    let doc = doc_of(|b| {
        b.open("table", &[("id", "t")])
            .open("tr", &[])
            .open("td", &[("id", "a")])
            .text("a")
            .close()
            .open("td", &[("id", "b")])
            .text("b")
            .close()
            .close()
            .open("tr", &[])
            .open("td", &[("id", "c")])
            .text("c")
            .close()
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| {
        if id == "t" {
            s.border_spacing = Size::new(10.0, 5.0);
        }
    });
    let tree = layout(&doc, &st);
    let r = |id: &str| frag(&tree, &doc, id).rect;
    assert_eq!((r("a").x, r("a").y), (10.0, 5.0));
    assert_eq!(r("b").x, 28.0);
    assert_eq!((r("c").x, r("c").y), (10.0, 30.0));
    assert_eq!((r("t").width, r("t").height), (46.0, 55.0));
}

#[test]
fn table_fixed_layout_uses_first_row() {
    let doc = doc_of(|b| {
        b.open("table", &[("id", "t")])
            .open("tr", &[])
            .open("td", &[("id", "x")])
            .text("x")
            .close()
            .open("td", &[("id", "y")])
            .text("y")
            .close()
            .close()
            .open("tr", &[])
            .open("td", &[("id", "z")])
            .text("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz")
            .close()
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "t" => {
            s.width = px(300.0);
            s.table_layout = TableLayout::Fixed;
        }
        "x" => s.width = px(100.0),
        _ => {}
    });
    let tree = layout(&doc, &st);
    let r = |id: &str| frag(&tree, &doc, id).rect;
    assert_eq!(r("z").width, 100.0);
    assert_eq!((r("y").x, r("y").width), (100.0, 200.0));
    assert_eq!(r("t").width, 300.0);
}

#[test]
fn table_collapsed_borders_and_captions() {
    let doc = doc_of(|b| {
        b.open("table", &[("id", "t")])
            .open("caption", &[("id", "cap")])
            .text("cap")
            .close()
            .open("tr", &[])
            .open("td", &[("id", "a")])
            .text("a")
            .close()
            .open("td", &[("id", "b")])
            .text("b")
            .close()
            .close()
            .close()
    });
    let st = styles(&doc, |id, el, s| {
        if id == "t" {
            s.border_collapse = BorderCollapse::Collapse;
            s.border_width = Edges::all(2.0);
            s.border_style = Edges::all(BorderStyle::Solid);
            s.padding = Edges::all(LengthPercentage::Px(7.0));
        }
        if el.name == "td" {
            s.border_width = Edges::all(4.0);
            s.border_style = Edges::all(BorderStyle::Solid);
        }
        if id == "cap" {
            s.caption_side = CaptionSide::Bottom;
        }
    });
    let tree = layout(&doc, &st);
    let t = frag(&tree, &doc, "t");
    let (a, b) = (frag(&tree, &doc, "a"), frag(&tree, &doc, "b"));
    // Every resolved border is 4px: cells and table each get half; no table padding.
    assert_eq!((t.border.left, t.padding.left), (2.0, 0.0));
    assert_eq!((a.border.left, a.border.right), (2.0, 2.0));
    assert_eq!((a.rect.x, a.rect.width), (2.0, 12.0));
    assert_eq!(b.rect.x, 14.0);
    assert_eq!((t.rect.y, t.rect.height), (0.0, 28.0));
    // Bottom caption below the grid, as wide as the table.
    let cap = frag(&tree, &doc, "cap");
    assert_eq!((cap.rect.y, cap.rect.width), (28.0, 28.0));
}

#[test]
fn anonymous_table_around_cells() {
    let doc = doc_of(|b| {
        b.open("div", &[])
            .open("div", &[("id", "c1")])
            .text("one")
            .close()
            .open("div", &[("id", "c2")])
            .text("two")
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| {
        if id == "c1" || id == "c2" {
            s.display = Display::TableCell;
        }
    });
    let tree = layout(&doc, &st);
    let (c1, c2) = (frag(&tree, &doc, "c1").rect, frag(&tree, &doc, "c2").rect);
    assert_eq!((c1.x, c1.y, c1.width), (0.0, 0.0, 24.0));
    assert_eq!((c2.x, c2.y), (24.0, 0.0));
}

// --- bidi -----------------------------------------------------------------------------

#[test]
fn hebrew_in_ltr_paragraph_is_reversed() {
    let doc = doc_of(|b| {
        b.open("p", &[("id", "p")])
            .text("abc \u{05D0}\u{05D1}\u{05D2} def")
            .close()
    });
    let tree = layout(&doc, &styles(&doc, |_, _, _| {}));
    let t = text_frags(&tree);
    assert_eq!(t.len(), 3);
    assert_eq!(glyphs(t[0]), "abc ");
    assert_eq!(text_of(t[0]).bidi_level, 0);
    assert_eq!(glyphs(t[1]), "\u{05D2}\u{05D1}\u{05D0}");
    assert_eq!(text_of(t[1]).bidi_level, 1);
    assert_eq!(text_of(t[1]).text_range, 4..10);
    assert_eq!(t[1].rect.x, 32.0);
    assert_eq!(glyphs(t[2]), " def");
    assert_eq!(t[2].rect.x, 56.0);
}

#[test]
fn rtl_paragraph_is_right_aligned_and_reordered() {
    let doc = doc_of(|b| {
        b.open("p", &[("id", "he")])
            .text("\u{05D0}\u{05D1} abc \u{05D2}")
            .close()
            .open("p", &[("id", "end")])
            .text("xy")
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "he" => {
            s.direction = Direction::Rtl;
            s.width = px(200.0);
        }
        "end" => {
            s.width = px(200.0);
            s.text_align = TextAlign::End;
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    let t = text_frags(&tree);
    // Logical runs "אב " (level 1), "abc" (2), " ג" (1); visual order, left
    // to right: "ג ", "abc", " בא". The line is 8 chars (64px) wide and
    // right-aligned in 200px.
    assert_eq!(glyphs(t[0]), "\u{05D2} ");
    assert_eq!(text_of(t[0]).bidi_level, 1);
    assert_eq!(glyphs(t[1]), "abc");
    assert_eq!(text_of(t[1]).bidi_level, 2);
    assert_eq!(glyphs(t[2]), " \u{05D1}\u{05D0}");
    assert_eq!(text_of(t[2]).bidi_level, 1);
    assert_eq!(t[0].rect.x, 136.0);
    assert_eq!(t[1].rect.x, 152.0);
    assert_eq!(t[2].rect.x, 176.0);
    // `text-align: end` in LTR is right.
    assert_eq!(t[3].rect.x, 184.0);
}

// --- inline positioning ------------------------------------------------------------

#[test]
fn relative_inline_span_is_offset() {
    let doc = doc_of(|b| {
        b.open("p", &[])
            .text("ab")
            .open("span", &[("id", "s")])
            .text("cd")
            .close()
            .text("ef")
            .close()
    });
    let st = styles(&doc, |id, _, s| {
        if id == "s" {
            s.position = Position::Relative;
            s.inset.top = px(5.0);
            s.inset.left = px(3.0);
        }
    });
    let tree = layout(&doc, &st);
    let s = frag(&tree, &doc, "s");
    assert_eq!((s.rect.x, s.rect.y), (19.0, 7.0));
    let t = text_frags(&tree);
    assert_eq!((t[1].rect.x, t[1].rect.y), (19.0, 5.0));
    assert_eq!(text_of(t[1]).baseline, 20.0);
    // Following content is not moved.
    assert_eq!((t[2].rect.x, t[2].rect.y), (32.0, 0.0));
}

#[test]
fn abspos_inside_relative_inline_uses_it_as_containing_block() {
    let doc = doc_of(|b| {
        b.open("p", &[])
            .text("abcd")
            .open("span", &[("id", "s")])
            .text("ef")
            .open("span", &[("id", "a")])
            .close()
            .open("span", &[("id", "z")])
            .close()
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "s" => s.position = Position::Relative,
        "a" | "z" => {
            s.position = Position::Absolute;
            s.width = px(10.0);
            s.height = px(10.0);
            if id == "a" {
                s.inset.top = px(0.0);
                s.inset.left = px(0.0);
            } else {
                s.inset.right = px(0.0);
                s.inset.bottom = px(0.0);
            }
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    // The span's padding box: x 32..48, y 2..18.
    let a = frag(&tree, &doc, "a").rect;
    assert_eq!((a.x, a.y), (32.0, 2.0));
    let z = frag(&tree, &doc, "z").rect;
    assert_eq!((z.x, z.y), (38.0, 8.0));
}

#[test]
fn vertical_align_top_and_bottom_use_the_line_box() {
    let doc = doc_of(|b| {
        b.open("p", &[("id", "p")])
            .open("span", &[("id", "big")])
            .text("B")
            .close()
            .open("span", &[("id", "top")])
            .text("t")
            .close()
            .open("span", &[("id", "bot")])
            .text("b")
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "big" => {
            s.font_size = 32.0;
            s.line_height = LineHeight::Px(40.0);
        }
        "top" => s.vertical_align = VerticalAlign::Top,
        "bot" => s.vertical_align = VerticalAlign::Bottom,
        _ => {}
    });
    let tree = layout(&doc, &st);
    let t = text_frags(&tree);
    // Line box 40px tall (the big span); the top box's 20px line sits at the
    // top (baseline 14.8), the bottom one at the bottom (baseline 34.8).
    assert_eq!(frag(&tree, &doc, "p").rect.height, 40.0);
    assert_eq!(text_of(t[0]).baseline, 30.0);
    assert_eq!(text_of(t[1]).baseline, 15.0);
    assert_eq!(text_of(t[2]).baseline, 35.0);
}

#[test]
fn float_lands_on_the_line_where_it_occurs() {
    let doc = doc_of(|b| {
        b.open("p", &[("id", "p")])
            .text("aaaa bbbb cccc ")
            .open("img", &[("id", "fl")])
            .close()
            .text("dddd eeee")
            .close()
    });
    let mut images = ImageMap::new();
    images.insert(el(&doc, "fl"), image(20, 30));
    let st = styles(&doc, |id, _, s| match id {
        "p" => s.width = px(100.0),
        "fl" => s.float = Float::Left,
        _ => {}
    });
    let tree = run(&doc, &st, &images);
    let fl = frag(&tree, &doc, "fl").rect;
    assert_eq!((fl.x, fl.y), (0.0, 20.0));
    let lines: Vec<(String, f32, f32)> = text_frags(&tree)
        .into_iter()
        .map(|f| (glyphs(f), f.rect.x, f.rect.y))
        .collect();
    assert_eq!(
        lines,
        [
            ("aaaa bbbb".to_owned(), 0.0, 0.0),
            ("cccc ".to_owned(), 20.0, 20.0),
            ("dddd".to_owned(), 60.0, 20.0),
            ("eeee".to_owned(), 20.0, 40.0),
        ]
    );
}

#[test]
fn grid_auto_fill_tracks() {
    use lumen_common::style::TrackSize;
    let doc = doc_of(|b| {
        b.open("div", &[("id", "g")])
            .open("div", &[("id", "g1")])
            .close()
            .open("div", &[("id", "g2")])
            .close()
            .open("div", &[("id", "g3")])
            .close()
            .open("div", &[("id", "g4")])
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "g" => {
            s.display = Display::Grid;
            s.width = px(350.0);
            s.grid_template_columns = vec![TrackSize::AutoRepeat {
                fit: false,
                tracks: Arc::from([TrackSize::Px(100.0)]),
            }];
        }
        "g1" | "g2" | "g3" | "g4" => s.height = px(10.0),
        _ => {}
    });
    let tree = layout(&doc, &st);
    let r = |id: &str| frag(&tree, &doc, id).rect;
    // 350px fits three 100px columns; the fourth item wraps to row 2.
    assert_eq!((r("g3").x, r("g3").y), (200.0, 0.0));
    assert_eq!((r("g4").x, r("g4").y), (0.0, 10.0));
}

#[test]
fn grid_calc_track_resolves_exactly() {
    use lumen_common::style::TrackSize;
    let doc = doc_of(|b| {
        b.open("div", &[("id", "g")])
            .open("div", &[("id", "g1")])
            .close()
            .open("div", &[("id", "g2")])
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "g" => {
            s.display = Display::Grid;
            s.width = px(300.0);
            s.grid_template_columns = vec![
                TrackSize::Calc(CalcLength::linear(-20.0, 1.0)),
                TrackSize::Fr(1.0),
            ];
        }
        "g1" | "g2" => s.height = px(10.0),
        _ => {}
    });
    let tree = layout(&doc, &st);
    let r = |id: &str| frag(&tree, &doc, id).rect;
    assert_eq!(r("g1").width, 280.0);
    assert_eq!((r("g2").x, r("g2").width), (280.0, 20.0));
}

#[test]
fn grid_tracks_are_reported_and_place_out_of_flow_items() {
    use lumen_common::style::{GridLine, Position, TrackSize};
    let doc = doc_of(|b| {
        b.open("div", &[("id", "g")])
            .open("div", &[("id", "a")])
            .close()
            .open("div", &[("id", "abs")])
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "g" => {
            s.display = Display::Grid;
            s.position = Position::Relative;
            s.width = px(300.0);
            s.grid_template_columns = vec![TrackSize::Px(100.0), TrackSize::Fr(1.0)];
        }
        "a" => s.height = px(10.0),
        "abs" => {
            s.position = Position::Absolute;
            s.grid_column_start = GridLine::Line(2);
            s.inset.left = px(0.0);
            s.inset.right = px(0.0);
            s.inset.top = px(0.0);
            s.inset.bottom = px(0.0);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    let tracks = &tree.grid_tracks[&el(&doc, "g")];
    assert_eq!(
        (tracks.columns.as_str(), tracks.rows.as_str()),
        ("100px 200px", "10px")
    );
    // The out-of-flow item fills its grid area (column 2), not the padding box.
    let r = frag(&tree, &doc, "abs").rect;
    assert_eq!((r.x, r.width, r.height), (100.0, 200.0, 10.0));
}

// --- snapping / root ------------------------------------------------------------------

#[test]
fn fragments_are_snapped_to_whole_pixels() {
    let doc = doc_of(|b| {
        b.open("p", &[("id", "p")])
            .text("snap me ")
            .open("span", &[("id", "s")])
            .text("please")
            .close()
            .close()
            .open("div", &[("id", "d")])
            .close()
    });
    let st = styles(&doc, |id, _, s| match id {
        "p" => {
            s.font_size = 15.0;
            s.line_height = LineHeight::Number(1.3);
            s.padding.left = LengthPercentage::Px(0.3);
            s.margin.top = px(0.45);
        }
        "s" => s.padding = Edges::all(LengthPercentage::Px(1.5)),
        "d" => {
            s.width = LengthPercentageAuto::Percent(0.333);
            s.height = px(10.7);
        }
        _ => {}
    });
    let tree = layout(&doc, &st);
    for f in &tree.fragments {
        let r = f.rect;
        for v in [r.x, r.y, r.width, r.height] {
            assert_eq!(v, v.round(), "fragment {f:?}");
        }
        if let FragmentKind::Text(t) = &f.kind {
            assert_eq!(t.baseline, t.baseline.round());
        }
    }
}

#[test]
fn root_covers_the_viewport() {
    let doc = doc_of(|b| b.open("p", &[]).text("short").close());
    let tree = layout(&doc, &styles(&doc, |_, _, _| {}));
    let root = tree.get(tree.root.unwrap());
    assert_eq!(root.rect.height, VIEWPORT.height);
    assert_eq!(
        tree.hit_test(lumen_common::geom::Point::new(10.0, 590.0)),
        doc.document_element()
    );
}

// --- benchmarks ---------------------------------------------------------------------

#[test]
#[ignore = "benchmark; run with --release -- --ignored"]
fn bench_table_200x10() {
    let mut b = DocBuilder::new("https://example.com/")
        .open("html", &[])
        .open("body", &[])
        .open("table", &[]);
    for r in 0..200 {
        b = b.open("tr", &[]);
        for c in 0..10 {
            b = b
                .open("td", &[])
                .text(&format!("cell {r}:{c} text"))
                .close();
        }
        b = b.close();
    }
    let doc = b.close().close().close().finish();
    let st = styles(&doc, |_, _, _| {});
    let start = std::time::Instant::now();
    let tree = layout(&doc, &st);
    let elapsed = start.elapsed();
    assert!(tree.fragments.len() > 4_000);
    eprintln!("200x10 table: {elapsed:?}");
    assert!(elapsed.as_millis() < 50, "layout took {elapsed:?}");
}
