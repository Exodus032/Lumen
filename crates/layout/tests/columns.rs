//! CSS multi-column layout: column widths/count, balancing, column rules,
//! `column-span: all`, `column-fill: auto` and `break-inside: avoid`.
//!
//! `FixedWidthText` advances 8 px per character at 16 px, so a 100 px column
//! fits 12 characters (two 4-letter words plus the space between them).

use lumen_common::dom::{Document, ElementData, NodeId};
use lumen_common::fakes::{DocBuilder, FixedWidthText, simple_styles};
use lumen_common::geom::{Edges, Size};
use lumen_common::layout::{
    Fragment, FragmentKind, ImageMap, LayoutEngine, LayoutInput, LayoutTree,
};
use lumen_common::style::{
    BorderStyle, Color, ComputedStyle, LengthPercentage, LengthPercentageAuto, LineHeight, StyleMap,
};
use lumen_layout::TaffyLayout;

const VIEWPORT: Size = Size::new(800.0, 600.0);
const RED: Color = Color::rgb(255, 0, 0);

fn doc_of(build: impl FnOnce(DocBuilder) -> DocBuilder) -> Document {
    let b = DocBuilder::new("https://example.com/")
        .open("html", &[])
        .open("body", &[]);
    build(b).close().close().finish()
}

/// `line-height: 20px`, zero paragraph margins; `tweak` sets the columns.
fn styles(
    doc: &Document,
    mut tweak: impl FnMut(&str, &ElementData, &mut ComputedStyle),
) -> StyleMap {
    simple_styles(doc, |_, el, s| {
        if el.name == "html" {
            s.line_height = LineHeight::Px(20.0);
        }
        if matches!(el.name.as_str(), "p" | "h2" | "div" | "section") {
            s.margin = Edges::all(LengthPercentageAuto::Px(0.0));
        }
        tweak(el.id().unwrap_or(""), el, s);
    })
}

fn layout(doc: &Document, styles: &StyleMap) -> LayoutTree {
    TaffyLayout::new().layout(&LayoutInput {
        document: doc,
        styles,
        viewport: VIEWPORT,
        text: &FixedWidthText,
        images: &ImageMap::new(),
        css_images: None,
        videos: lumen_common::media::empty_video_map(),
    })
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

/// `(x, y, width, height)` of every fragment box for `id`.
fn rects(tree: &LayoutTree, doc: &Document, id: &str) -> Vec<(f32, f32, f32, f32)> {
    let node = el(doc, id);
    tree.fragments
        .iter()
        .filter(|f| f.node == Some(node) && matches!(f.kind, FragmentKind::Box))
        .map(|f| (f.rect.x, f.rect.y, f.rect.width, f.rect.height))
        .collect()
}

/// `(x, y, text)` of the text fragments of the element's subtree, in order
/// (a fragmented paragraph's lines in every column).
fn lines(tree: &LayoutTree, doc: &Document, id: &str) -> Vec<(f32, f32, String)> {
    let node = el(doc, id);
    let texts: Vec<NodeId> = doc
        .descendants(node)
        .filter(|&n| doc.text(n).is_some())
        .collect();
    tree.fragments
        .iter()
        .filter(|f| f.node.is_some_and(|n| texts.contains(&n)))
        .filter_map(|f| match &f.kind {
            FragmentKind::Text(t) => {
                let text = f
                    .node
                    .and_then(|n| doc.text(n))
                    .map(|s| s[t.text_range.clone()].to_owned())
                    .unwrap_or_default();
                Some((f.rect.x, f.rect.y, text))
            }
            _ => None,
        })
        .collect()
}

fn words(n: usize) -> String {
    (0..n)
        .map(|i| format!("w{:03}", i % 1000))
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn column_count_splits_lines_and_balances() {
    // 12 four-letter words in a 100 px column: two words per line, 6 lines.
    let text = words(12);
    let doc = doc_of(|b| {
        b.open("div", &[("id", "a")])
            .open("p", &[("id", "p")])
            .text(&text)
            .close()
            .close()
    });
    let styles = styles(&doc, |id, _, s| {
        if id == "a" {
            s.width = LengthPercentageAuto::Px(300.0);
            s.column_count = 3;
            s.column_gap = LengthPercentage::Px(0.0);
            s.column_gap_normal = false;
        }
    });
    let tree = layout(&doc, &styles);
    // Balanced: 120 px / 3 = 40 px (two lines per column).
    let a = frag(&tree, &doc, "a");
    assert_eq!((a.rect.width, a.rect.height), (300.0, 40.0));
    let got = lines(&tree, &doc, "p");
    assert_eq!(got.len(), 6, "one fragment per line");
    let xy: Vec<(f32, f32)> = got.iter().map(|(x, y, _)| (*x, *y)).collect();
    assert_eq!(
        xy,
        vec![
            (0.0, 0.0),
            (0.0, 20.0),
            (100.0, 0.0),
            (100.0, 20.0),
            (200.0, 0.0),
            (200.0, 20.0),
        ]
    );
    assert_eq!(got[0].2, "w000 w001");
}

#[test]
fn column_rule_paints_in_the_gap() {
    let text = words(12);
    let doc = doc_of(|b| {
        b.open("div", &[("id", "a")])
            .open("p", &[("id", "p")])
            .text(&text)
            .close()
            .close()
    });
    let st = styles(&doc, |id, _, s| {
        if id == "a" {
            s.width = LengthPercentageAuto::Px(300.0);
            s.column_count = 2;
            s.column_gap = LengthPercentage::Px(20.0);
            s.column_gap_normal = false;
            s.column_rule_width = 4.0;
            s.column_rule_style = BorderStyle::Dashed;
            s.column_rule_color = RED;
        }
    });
    let tree = layout(&doc, &st);
    let a = frag(&tree, &doc, "a");
    // (300 - 20) / 2 = 140 px columns.
    let rules: Vec<&Fragment> = tree
        .fragments
        .iter()
        .filter(|f| f.node.is_none() && f.style.border_color.left == RED)
        .collect();
    assert_eq!(rules.len(), 1, "one rule between two columns");
    let r = rules[0];
    // Centered in the 20 px gap after the first 140 px column.
    assert_eq!(r.rect.x, 148.0);
    assert_eq!(r.rect.width, 4.0);
    assert_eq!((r.rect.y, r.rect.height), (0.0, a.rect.height));
    // Painted as the box's left border, so the rule keeps its style.
    assert_eq!(r.border.left, 4.0);
    assert_eq!(r.style.border_style.left, BorderStyle::Dashed);

    // Short content uses a single column box: no rules are painted.
    let doc = doc_of(|b| b.open("div", &[("id", "a")]).text("aaaa").close());
    let st2 = styles(&doc, |id, _, s| {
        if id == "a" {
            s.width = LengthPercentageAuto::Px(300.0);
            s.column_count = 3;
            s.column_gap_normal = false;
            s.column_gap = LengthPercentage::Px(0.0);
            s.column_rule_width = 2.0;
            s.column_rule_style = BorderStyle::Solid;
            s.column_rule_color = RED;
        }
    });
    let tree = layout(&doc, &st2);
    assert!(
        !tree
            .fragments
            .iter()
            .any(|f| f.node.is_none() && f.style.border_color.left == RED),
        "one column has no rule"
    );
}

#[test]
fn column_span_all_spans_the_container() {
    let text = words(12);
    let doc = doc_of(|b| {
        b.open("div", &[("id", "a")])
            .open("h2", &[("id", "h")])
            .text("Heading")
            .close()
            .open("p", &[("id", "p")])
            .text(&text)
            .close()
            .close()
    });
    let styles = styles(&doc, |id, _, s| {
        if id == "a" {
            s.width = LengthPercentageAuto::Px(300.0);
            s.column_count = 3;
            s.column_gap = LengthPercentage::Px(0.0);
            s.column_gap_normal = false;
        }
        if id == "h" {
            s.column_span_all = true;
        }
    });
    let tree = layout(&doc, &styles);
    let h = frag(&tree, &doc, "h");
    assert_eq!((h.rect.x, h.rect.width, h.rect.height), (0.0, 300.0, 20.0));
    // The text after the spanner starts a new set of three columns below it.
    let got = lines(&tree, &doc, "p");
    let xy: Vec<(f32, f32)> = got.iter().map(|(x, y, _)| (*x, *y)).collect();
    assert_eq!(
        xy,
        vec![
            (0.0, 20.0),
            (0.0, 40.0),
            (100.0, 20.0),
            (100.0, 40.0),
            (200.0, 20.0),
            (200.0, 40.0),
        ]
    );
    let a = frag(&tree, &doc, "a");
    assert_eq!(a.rect.height, 60.0, "20 px spanner + 40 px column height");
}

#[test]
fn break_inside_avoid_keeps_a_block_whole() {
    // A 4-line block and a 2-line block; balanced height would cut the first.
    let a_text = words(8);
    let b_text = words(4);
    let make = |avoid: bool| {
        let doc = doc_of(|b| {
            b.open("div", &[("id", "a")])
                .open("section", &[("id", "s")])
                .open("p", &[("id", "p1")])
                .text(&a_text)
                .close()
                .close()
                .open("p", &[("id", "p2")])
                .text(&b_text)
                .close()
                .close()
        });
        let styles = styles(&doc, |id, _, s| {
            if id == "a" {
                s.width = LengthPercentageAuto::Px(200.0);
                s.column_count = 2;
                s.column_gap = LengthPercentage::Px(0.0);
                s.column_gap_normal = false;
            }
            if id == "s" {
                s.break_inside_avoid = avoid;
            }
        });
        let tree = layout(&doc, &styles);
        (doc, tree)
    };

    let (doc, tree) = make(true);
    let s = rects(&tree, &doc, "s");
    assert_eq!(s.len(), 1, "the avoided block is not fragmented");
    assert_eq!((s[0].1, s[0].3), (0.0, 80.0));
    let p1 = lines(&tree, &doc, "p1");
    assert!(p1.iter().all(|(x, y, _)| *x == 0.0 && *y < 80.0));
    let p2 = lines(&tree, &doc, "p2");
    assert_eq!(
        (p2[0].0, p2[0].1),
        (100.0, 0.0),
        "following block in column 2"
    );

    let (doc, tree) = make(false);
    let s = rects(&tree, &doc, "s");
    assert_eq!(s.len(), 2, "without avoid the block is split at a line");
    let p1 = lines(&tree, &doc, "p1");
    assert_eq!(p1.iter().filter(|(x, _, _)| *x == 100.0).count(), 1);
}

#[test]
fn column_fill_auto_uses_the_fixed_height() {
    let text = words(12);
    let doc = doc_of(|b| {
        b.open("div", &[("id", "a")])
            .open("p", &[("id", "p")])
            .text(&text)
            .close()
            .close()
    });
    let styles = styles(&doc, |id, _, s| {
        if id == "a" {
            s.width = LengthPercentageAuto::Px(200.0);
            s.height = LengthPercentageAuto::Px(40.0);
            s.column_count = 2;
            s.column_gap = LengthPercentage::Px(0.0);
            s.column_gap_normal = false;
            s.column_fill_auto = true;
            s.column_rule_width = 2.0;
            s.column_rule_style = BorderStyle::Solid;
            s.column_rule_color = RED;
        }
    });
    let tree = layout(&doc, &styles);
    let a = frag(&tree, &doc, "a");
    assert_eq!(a.rect.height, 40.0);
    let got = lines(&tree, &doc, "p");
    let xy: Vec<(f32, f32)> = got.iter().take(4).map(|(x, y, _)| (*x, *y)).collect();
    assert_eq!(
        xy,
        vec![(0.0, 0.0), (0.0, 20.0), (100.0, 0.0), (100.0, 20.0)],
        "two lines per 40 px column"
    );
    // Overflow columns beyond `column-count` get their rules too.
    let mut rules: Vec<f32> = tree
        .fragments
        .iter()
        .filter(|f| f.node.is_none() && f.style.border_color.left == RED)
        .map(|f| f.rect.x)
        .collect();
    rules.sort_by(f32::total_cmp);
    assert_eq!(rules, vec![99.0, 199.0]);
}

#[test]
fn rtl_columns_start_at_the_right_edge() {
    let text = words(12);
    let doc = doc_of(|b| {
        b.open("div", &[("id", "a")])
            .open("p", &[("id", "p")])
            .text(&text)
            .close()
            .close()
    });
    let styles = styles(&doc, |id, _, s| {
        if id == "a" {
            s.width = LengthPercentageAuto::Px(300.0);
            s.column_count = 3;
            s.column_gap = LengthPercentage::Px(0.0);
            s.column_gap_normal = false;
            s.direction = lumen_common::style::Direction::Rtl;
        }
    });
    let tree = layout(&doc, &styles);
    // First column at the right (200..300), then 100..200 and 0..100. The
    // 72 px line ("w000 w001") is start-aligned to the right edge of each.
    let got = lines(&tree, &doc, "p");
    let xs: Vec<f32> = got.iter().map(|(x, _, _)| *x).collect();
    assert_eq!(xs, vec![228.0, 228.0, 128.0, 128.0, 28.0, 28.0]);
    let a = frag(&tree, &doc, "a");
    assert_eq!((a.rect.x, a.rect.width), (0.0, 300.0));
}
