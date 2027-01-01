//! Phase 3 form-control layout tests against `fakes::FixedWidthText`
//! (16px font: 8px advance, ascent 12.8, descent 3.2) with
//! `line-height: 20px`.

use std::sync::Arc;

use lumen_common::dom::{Document, ElementData, ElementState, NodeId};
use lumen_common::fakes::{DocBuilder, FixedWidthText, simple_styles};
use lumen_common::forms::TextSelection;
use lumen_common::geom::{Edges, Point, Size};
use lumen_common::layout::{
    Fragment, FragmentKind, ImageMap, LayoutEngine, LayoutInput, LayoutTree, Widget,
};
use lumen_common::style::{
    Appearance, Color, ComputedStyle, Display, LengthPercentage, LengthPercentageAuto, LineHeight,
    PseudoElement, StyleMap,
};
use lumen_layout::TaffyLayout;

const VIEWPORT: Size = Size::new(800.0, 600.0);
const ADV: f32 = 8.0;

fn doc_of(build: impl FnOnce(DocBuilder) -> DocBuilder) -> Document {
    let b = DocBuilder::new("https://example.com/")
        .open("html", &[])
        .open("body", &[]);
    build(b).close().close().finish()
}

/// `line-height: 20px`, controls `appearance: auto` with a 2px border and
/// `1px 2px` padding (like the UA sheet), plus per-`id` tweaks.
fn styles(doc: &Document, mut tweak: impl FnMut(&str, &mut ComputedStyle)) -> StyleMap {
    simple_styles(doc, |_, el: &ElementData, s| {
        if el.name == "html" {
            s.line_height = LineHeight::Px(20.0);
        }
        if matches!(el.name.as_str(), "input" | "textarea" | "select") {
            s.display = Display::InlineBlock;
            s.appearance = Appearance::Auto;
            s.border_width = Edges::all(2.0);
            s.padding = Edges::new(
                LengthPercentage::Px(1.0),
                LengthPercentage::Px(2.0),
                LengthPercentage::Px(1.0),
                LengthPercentage::Px(2.0),
            );
        }
        tweak(el.id().unwrap_or(""), s);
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

fn glyphs(f: &Fragment) -> String {
    match &f.kind {
        FragmentKind::Text(t) => t
            .glyphs
            .iter()
            .map(|g| char::from_u32(u32::from(g.glyph_id)).unwrap())
            .collect(),
        _ => panic!("not a text fragment"),
    }
}

/// Text fragments inside fragment `f` (direct children).
fn inner_texts<'t>(tree: &'t LayoutTree, f: &Fragment) -> Vec<&'t Fragment> {
    f.children
        .iter()
        .map(|&c| tree.get(c))
        .filter(|c| matches!(c.kind, FragmentKind::Text(_)))
        .collect()
}

fn range(f: &Fragment) -> std::ops::Range<usize> {
    match &f.kind {
        FragmentKind::Text(t) => t.text_range.clone(),
        _ => panic!("not a text fragment"),
    }
}

fn widget(f: &Fragment) -> Widget {
    match f.kind {
        FragmentKind::Control(w, _) => w,
        ref k => panic!("not a control: {k:?}"),
    }
}

fn input_doc(attrs: &[(&str, &str)]) -> Document {
    doc_of(|b| b.open("input", attrs).close())
}

#[test]
fn input_size_sets_width() {
    let doc = input_doc(&[("id", "i"), ("size", "20")]);
    let tree = layout(&doc, &styles(&doc, |_, _| {}));
    let f = frag(&tree, &doc, "i");
    assert!(matches!(f.kind, FragmentKind::Control(Widget::Plain, _)));
    assert_eq!(f.rect.width, 20.0 * ADV + 2.0 * 2.0 + 2.0 * 2.0);
    // Height: line height + padding + border.
    assert_eq!(f.rect.height, 20.0 + 2.0 + 4.0);
    // Default size is 20, `size=5` shrinks it.
    let doc = input_doc(&[("id", "i"), ("size", "5")]);
    let tree = layout(&doc, &styles(&doc, |_, _| {}));
    assert_eq!(frag(&tree, &doc, "i").rect.width, 5.0 * ADV + 8.0);
}

#[test]
fn css_width_wins_over_size() {
    let doc = input_doc(&[("id", "i"), ("size", "20")]);
    let st = styles(&doc, |id, s| {
        if id == "i" {
            s.width = LengthPercentageAuto::Px(300.0);
            s.height = LengthPercentageAuto::Px(40.0);
        }
    });
    let tree = layout(&doc, &st);
    let f = frag(&tree, &doc, "i");
    assert_eq!(f.rect.width, 308.0);
    assert_eq!(f.rect.height, 46.0);
    // No aspect ratio from the natural size: width alone keeps the height.
    let st = styles(&doc, |id, s| {
        if id == "i" {
            s.width = LengthPercentageAuto::Px(300.0);
        }
    });
    let tree = layout(&doc, &st);
    assert_eq!(frag(&tree, &doc, "i").rect.height, 26.0);
}

#[test]
fn value_is_one_inner_text_fragment() {
    let doc = input_doc(&[("id", "i"), ("value", "abc")]);
    let tree = layout(&doc, &styles(&doc, |_, _| {}));
    let f = frag(&tree, &doc, "i");
    let texts = inner_texts(&tree, f);
    assert_eq!(texts.len(), 1);
    let t = texts[0];
    assert_eq!(t.node, Some(el(&doc, "i")));
    assert_eq!(range(t), 0..3);
    assert_eq!(glyphs(t), "abc");
    // Content box starts at border + padding; text is vertically centered.
    assert_eq!(t.rect.x, f.rect.x + 4.0);
    assert_eq!(t.rect.y, f.rect.y + 3.0);
}

#[test]
fn control_state_value_overrides_attribute() {
    let mut doc = input_doc(&[("id", "i"), ("value", "abc")]);
    let id = el(&doc, "i");
    doc.control_mut(id).value = Some("hello  world".into());
    let tree = layout(&doc, &styles(&doc, |_, _| {}));
    let t = inner_texts(&tree, frag(&tree, &doc, "i"))[0];
    // `white-space: pre`: spaces are kept.
    assert_eq!(glyphs(t), "hello  world");
    assert_eq!(range(t), 0..12);
}

#[test]
fn placeholder_uses_pseudo_style() {
    let doc = input_doc(&[("id", "i"), ("placeholder", "Search")]);
    let mut st = styles(&doc, |_, _| {});
    let id = el(&doc, "i");
    let mut ps = ComputedStyle::inherit_from(st.get(id).unwrap());
    ps.color = Color::rgb(200, 0, 0);
    st.set_pseudo(id, PseudoElement::Placeholder, Arc::new(ps));
    let tree = layout(&doc, &st);
    let texts = inner_texts(&tree, frag(&tree, &doc, "i"));
    assert_eq!(texts.len(), 1);
    assert_eq!(glyphs(texts[0]), "Search");
    assert_eq!(texts[0].style.color, Color::rgb(200, 0, 0));
    assert_eq!(range(texts[0]), 0..0);
    // A non-empty value hides the placeholder.
    let doc = input_doc(&[("id", "i"), ("placeholder", "Search"), ("value", "x")]);
    let tree = layout(&doc, &styles(&doc, |_, _| {}));
    assert_eq!(glyphs(inner_texts(&tree, frag(&tree, &doc, "i"))[0]), "x");
}

#[test]
fn placeholder_pseudo_opacity_is_applied() {
    // `::placeholder { opacity: 0 }` (GitHub): nothing is painted.
    let doc = input_doc(&[("id", "i"), ("placeholder", "Search")]);
    let mut st = styles(&doc, |_, _| {});
    let id = el(&doc, "i");
    let mut ps = ComputedStyle::inherit_from(st.get(id).unwrap());
    ps.opacity = 0.0;
    st.set_pseudo(id, PseudoElement::Placeholder, Arc::new(ps));
    let tree = layout(&doc, &st);
    assert!(inner_texts(&tree, frag(&tree, &doc, "i")).is_empty());

    // A translucent placeholder folds the pseudo opacity into its color (a
    // glyph run inside the control has no painted box of its own).
    let doc = input_doc(&[("id", "i"), ("placeholder", "Search")]);
    let mut st = styles(&doc, |_, _| {});
    let id = el(&doc, "i");
    let mut ps = ComputedStyle::inherit_from(st.get(id).unwrap());
    ps.opacity = 0.5;
    ps.color = Color::rgb(0, 0, 255);
    st.set_pseudo(id, PseudoElement::Placeholder, Arc::new(ps));
    let tree = layout(&doc, &st);
    let t = inner_texts(&tree, frag(&tree, &doc, "i"))[0];
    assert_eq!(glyphs(t), "Search");
    assert_eq!(t.style.color.a, 128);
}

#[test]
fn password_is_masked_with_value_ranges() {
    let doc = input_doc(&[("id", "i"), ("type", "password"), ("value", "pa\u{e9}s")]);
    let tree = layout(&doc, &styles(&doc, |_, _| {}));
    let texts = inner_texts(&tree, frag(&tree, &doc, "i"));
    assert_eq!(texts.len(), 1);
    assert_eq!(glyphs(texts[0]), "\u{2022}".repeat(4));
    assert_eq!(range(texts[0]), 0..5);
}

#[test]
fn password_caret_stops_map_to_graphemes() {
    let mut doc = input_doc(&[("id", "i"), ("type", "password")]);
    let id = el(&doc, "i");
    // "e" + combining acute = one grapheme.
    doc.control_mut(id).value = Some("ae\u{301}b".into());
    doc.control_mut(id).selection = TextSelection::caret(0);
    doc.set_focus(Some(id));
    let tree = layout(&doc, &styles(&doc, |_, _| {}));
    assert_eq!(
        glyphs(inner_texts(&tree, frag(&tree, &doc, "i"))[0]),
        "\u{2022}".repeat(3)
    );
    let g = tree.text_control.as_ref().expect("geometry");
    let offsets: Vec<u32> = g.lines[0].stops.iter().map(|s| s.0).collect();
    assert_eq!(offsets, vec![0, 1, 4, 5]);
}

#[test]
fn textarea_wraps_and_has_caret_lines() {
    let doc = doc_of(|b| {
        b.open("textarea", &[("id", "t"), ("cols", "10"), ("rows", "3")])
            .text("aaaa bbbb cccc")
            .close()
    });
    let mut doc = doc;
    let id = el(&doc, "t");
    doc.set_focus(Some(id));
    doc.control_mut(id).selection = TextSelection::caret(0);
    let tree = layout(&doc, &styles(&doc, |_, _| {}));
    let f = frag(&tree, &doc, "t");
    // Chrome: `cols` × the average width plus a reserved scrollbar.
    assert_eq!(f.rect.width, 10.0 * ADV + 15.0 + 8.0);
    assert_eq!(f.rect.height, 3.0 * 20.0 + 6.0);
    let texts = inner_texts(&tree, f);
    // 10 columns: "aaaa bbbb " fits (trailing space hangs), "cccc" wraps.
    assert_eq!(texts.len(), 2);
    assert_eq!(glyphs(texts[0]), "aaaa bbbb");
    assert_eq!(glyphs(texts[1]), "cccc");
    assert_eq!(range(texts[1]), 10..14);
    let g = tree.text_control.as_ref().expect("geometry");
    assert_eq!(g.element, id);
    assert_eq!(g.lines.len(), 2);
    for line in &g.lines {
        assert!(
            line.stops
                .windows(2)
                .all(|w| w[0].0 < w[1].0 && w[0].1 < w[1].1)
        );
    }
    assert_eq!(g.lines[0].stops.first().unwrap().0, 0);
    // A soft-wrapped line's end equals the next line's start.
    assert_eq!(g.lines[0].stops.last().unwrap().0, 10);
    assert_eq!(g.lines[1].stops.first().unwrap().0, 10);
    assert_eq!(g.lines[1].stops.last().unwrap().0, 14);
    assert_eq!(g.lines[1].top, g.lines[0].top + 20.0);
    let cx = f.rect.x + 4.0;
    assert_eq!(g.lines[1].stops[0].1, cx);
    assert_eq!(g.lines[0].stops[2], (2, cx + 2.0 * ADV));
    assert_eq!(g.clip.x, f.rect.x + 2.0);
    assert_eq!(g.clip.width, f.rect.width - 4.0);
}

#[test]
fn textarea_hard_breaks_and_empty_lines() {
    let mut doc = doc_of(|b| b.open("textarea", &[("id", "t")]).close());
    let id = el(&doc, "t");
    doc.control_mut(id).value = Some("ab\n\ncd\n".into());
    doc.control_mut(id).selection = TextSelection::caret(7);
    doc.set_focus(Some(id));
    let tree = layout(&doc, &styles(&doc, |_, _| {}));
    let g = tree.text_control.as_ref().expect("geometry");
    let lines: Vec<Vec<u32>> = g
        .lines
        .iter()
        .map(|l| l.stops.iter().map(|s| s.0).collect())
        .collect();
    assert_eq!(lines, vec![vec![0, 1, 2], vec![3], vec![4, 5, 6], vec![7]]);
    for w in g.lines.windows(2) {
        assert_eq!(w[1].top, w[0].top + 20.0);
    }
    // Rows=2: the caret on the 4th line scrolls the textarea down.
    assert_eq!(g.scroll.y, 40.0);
    let f = frag(&tree, &doc, "t");
    let last = g.lines.last().unwrap();
    assert!(last.top + last.height <= g.clip.max_y() + 0.01);
    assert!(last.top >= f.rect.y);
    let texts = inner_texts(&tree, f);
    assert_eq!(range(texts[1]), 4..6);
}

#[test]
fn long_value_scrolls_caret_into_view() {
    let mut doc = input_doc(&[("id", "i"), ("size", "10")]);
    let id = el(&doc, "i");
    let value = "x".repeat(30);
    doc.control_mut(id).value = Some(value.clone());
    doc.control_mut(id).selection = TextSelection::caret(30);
    doc.set_focus(Some(id));
    let tree = layout(&doc, &styles(&doc, |_, _| {}));
    let g = tree.text_control.as_ref().expect("geometry");
    assert_eq!(g.lines.len(), 1);
    assert!(g.scroll.x > 0.0, "scroll {:?}", g.scroll);
    // 240px of text in an 80px content box: scrolled by 240 + 1 - 80.
    assert_eq!(g.scroll.x, 161.0);
    let caret = *g.lines[0].stops.last().unwrap();
    assert_eq!(caret.0, 30);
    assert!(
        caret.1 >= g.clip.x && caret.1 <= g.clip.max_x(),
        "{caret:?} {:?}",
        g.clip
    );
    // The inner text is offset by the scroll.
    let f = frag(&tree, &doc, "i");
    let t = inner_texts(&tree, f)[0];
    assert_eq!(t.rect.x, f.rect.x + 4.0 - 161.0);
    // Caret back at the start: the stored scroll is clamped back.
    doc.control_mut(id).selection = TextSelection::caret(0);
    doc.control_mut(id).scroll = Point::new(161.0, 0.0);
    let tree = layout(&doc, &styles(&doc, |_, _| {}));
    assert_eq!(tree.text_control.as_ref().unwrap().scroll.x, 0.0);
}

#[test]
fn unfocused_control_applies_stored_scroll() {
    let mut doc = input_doc(&[("id", "i"), ("size", "10")]);
    let id = el(&doc, "i");
    doc.control_mut(id).value = Some("x".repeat(30));
    doc.control_mut(id).scroll = Point::new(500.0, 0.0);
    let tree = layout(&doc, &styles(&doc, |_, _| {}));
    assert!(tree.text_control.is_none());
    let f = frag(&tree, &doc, "i");
    let t = inner_texts(&tree, f)[0];
    assert_eq!(t.rect.x, f.rect.x + 4.0 - 161.0);
}

#[test]
fn selection_gets_one_highlight_box_and_selected_color() {
    let mut doc = input_doc(&[("id", "i"), ("value", "abcdef")]);
    let id = el(&doc, "i");
    doc.control_mut(id).selection = TextSelection {
        start: 1,
        end: 3,
        backward: false,
    };
    doc.set_focus(Some(id));
    let tree = layout(&doc, &styles(&doc, |_, _| {}));
    let f = frag(&tree, &doc, "i");
    let g = tree.text_control.as_ref().expect("geometry");
    let boxes: Vec<&Fragment> = f
        .children
        .iter()
        .map(|&c| tree.get(c))
        .filter(|c| matches!(c.kind, FragmentKind::Box))
        .collect();
    assert_eq!(boxes.len(), 1);
    let hb = boxes[0];
    assert_eq!(hb.node, None);
    assert_eq!(hb.style.background_color, Color::rgb(0x00, 0x78, 0xD7));
    let stop = |o: u32| g.lines[0].stops.iter().find(|s| s.0 == o).unwrap().1;
    assert_eq!(hb.rect.x, stop(1));
    assert_eq!(hb.rect.max_x(), stop(3));
    assert_eq!(hb.rect.y, g.lines[0].top);
    assert_eq!(hb.rect.height, g.lines[0].height);
    // Highlight before the text; the selected run uses the highlight text color.
    assert!(f.children.iter().position(|&c| tree.get(c).node.is_none()) == Some(0));
    let texts = inner_texts(&tree, f);
    let ranges: Vec<_> = texts.iter().map(|t| range(t)).collect();
    assert_eq!(ranges, vec![0..1, 1..3, 3..6]);
    assert_eq!(texts[1].style.color, Color::WHITE);
    assert_eq!(texts[0].style.color, Color::BLACK);
}

#[test]
fn selection_pseudo_style_colors() {
    let mut doc = input_doc(&[("id", "i"), ("value", "abcdef")]);
    let id = el(&doc, "i");
    doc.control_mut(id).selection = TextSelection {
        start: 0,
        end: 2,
        backward: true,
    };
    doc.set_focus(Some(id));
    let mut st = styles(&doc, |_, _| {});
    let mut ps = ComputedStyle::inherit_from(st.get(id).unwrap());
    ps.color = Color::rgb(1, 2, 3);
    ps.background_color = Color::rgb(9, 9, 9);
    st.set_pseudo(id, PseudoElement::Selection, Arc::new(ps));
    let tree = layout(&doc, &st);
    let f = frag(&tree, &doc, "i");
    let hb = tree.get(f.children[0]);
    assert_eq!(hb.style.background_color, Color::rgb(9, 9, 9));
    assert_eq!(inner_texts(&tree, f)[0].style.color, Color::rgb(1, 2, 3));
}

#[test]
fn checkbox_and_radio_widgets() {
    let mut doc = doc_of(|b| {
        b.open("input", &[("id", "c"), ("type", "checkbox")])
            .close()
            .open("input", &[("id", "d"), ("type", "checkbox")])
            .close()
            .open("input", &[("id", "r"), ("type", "radio")])
            .close()
            .open("input", &[("id", "n"), ("type", "checkbox")])
            .close()
    });
    let c = el(&doc, "c");
    let d = el(&doc, "d");
    let r = el(&doc, "r");
    let n = el(&doc, "n");
    doc.set_element_state(c, ElementState::CHECKED, true);
    doc.set_element_state(
        d,
        ElementState::INDETERMINATE | ElementState::DISABLED,
        true,
    );
    doc.set_element_state(r, ElementState::CHECKED, true);
    doc.set_element_state(n, ElementState::CHECKED, true);
    let st = styles(&doc, |id, s| {
        s.border_width = Edges::all(0.0);
        s.padding = Edges::all(LengthPercentage::Px(0.0));
        if id == "n" {
            s.appearance = Appearance::None;
        }
    });
    let tree = layout(&doc, &st);
    let fc = frag(&tree, &doc, "c");
    assert_eq!(
        widget(fc),
        Widget::Checkbox {
            checked: true,
            indeterminate: false
        }
    );
    assert_eq!((fc.rect.width, fc.rect.height), (13.0, 13.0));
    assert_eq!(
        widget(frag(&tree, &doc, "d")),
        Widget::Checkbox {
            checked: false,
            indeterminate: true
        }
    );
    match frag(&tree, &doc, "d").kind {
        FragmentKind::Control(_, s) => assert!(s.contains(ElementState::DISABLED)),
        _ => unreachable!(),
    }
    assert_eq!(
        widget(frag(&tree, &doc, "r")),
        Widget::Radio { checked: true }
    );
    assert_eq!(widget(frag(&tree, &doc, "n")), Widget::Plain);
}

#[test]
fn range_fraction() {
    let doc = doc_of(|b| {
        b.open(
            "input",
            &[
                ("id", "a"),
                ("type", "range"),
                ("min", "0"),
                ("max", "10"),
                ("value", "7.5"),
            ],
        )
        .close()
        .open("input", &[("id", "b"), ("type", "range")])
        .close()
    });
    let st = styles(&doc, |_, s| {
        s.border_width = Edges::all(0.0);
        s.padding = Edges::all(LengthPercentage::Px(0.0));
    });
    let tree = layout(&doc, &st);
    let a = frag(&tree, &doc, "a");
    assert_eq!(widget(a), Widget::Range { fraction: 0.75 });
    assert_eq!((a.rect.width, a.rect.height), (129.0, 16.0));
    assert_eq!(
        widget(frag(&tree, &doc, "b")),
        Widget::Range { fraction: 0.5 }
    );
}

#[test]
fn appearance_none_is_plain() {
    let doc = doc_of(|b| {
        b.open("select", &[("id", "s")])
            .open("option", &[])
            .text("One")
            .close()
            .close()
    });
    let st = styles(&doc, |_, s| s.appearance = Appearance::None);
    let tree = layout(&doc, &st);
    let f = frag(&tree, &doc, "s");
    assert_eq!(widget(f), Widget::Plain);
    // No arrow area without the native drop-down.
    assert_eq!(f.rect.width, 3.0 * ADV + 8.0);
}

#[test]
fn select_shows_checked_option_label() {
    let mut doc = doc_of(|b| {
        b.open("select", &[("id", "s")])
            .open("option", &[])
            .text("Apple")
            .close()
            .open("option", &[("id", "b")])
            .text("  Banana \n split ")
            .close()
            .open("option", &[("label", "Cherry!")])
            .text("c")
            .close()
            .close()
    });
    let b = el(&doc, "b");
    doc.set_element_state(b, ElementState::CHECKED, true);
    let tree = layout(&doc, &styles(&doc, |_, _| {}));
    let f = frag(&tree, &doc, "s");
    assert_eq!(widget(f), Widget::Dropdown);
    let texts = inner_texts(&tree, f);
    assert_eq!(texts.len(), 1);
    assert_eq!(glyphs(texts[0]), "Banana split");
    assert_eq!(texts[0].node, Some(el(&doc, "s")));
    // Widest label ("Banana split", 12 chars) plus Chrome's 4 px start
    // padding and the arrow area.
    let arrow = 17.0;
    assert_eq!(f.rect.width, 12.0 * ADV + 4.0 + arrow + 8.0);
    // Without a checked option the first one is shown.
    let doc2 = doc_of(|b| {
        b.open("select", &[("id", "s")])
            .open("option", &[])
            .text("Apple")
            .close()
            .close()
    });
    let tree = layout(&doc2, &styles(&doc2, |_, _| {}));
    assert_eq!(
        glyphs(inner_texts(&tree, frag(&tree, &doc2, "s"))[0]),
        "Apple"
    );
}

#[test]
fn list_box_rows_highlight_checked_options() {
    let mut doc = doc_of(|b| {
        let mut b = b.open("select", &[("id", "s"), ("multiple", "")]);
        for i in 0..6 {
            b = b
                .open("option", &[("id", &format!("o{i}"))])
                .text(&format!("Opt{i}"))
                .close();
        }
        b.close()
    });
    let o1 = el(&doc, "o1");
    doc.set_element_state(o1, ElementState::CHECKED, true);
    let s = el(&doc, "s");
    // (A row has a pixel of padding below its line, which is that of the
    // font whatever the `line-height`.)
    let row = 20.0 * 1.2 + 1.0;
    doc.control_mut(s).scroll = Point::new(0.0, row);
    doc.set_focus(Some(s));
    let tree = layout(&doc, &styles(&doc, |_, s| s.font_size = 20.0));
    let f = frag(&tree, &doc, "s");
    assert_eq!(widget(f), Widget::Plain);
    // 4 rows by default for `multiple`.
    assert_eq!(f.rect.height, 4.0 * row + 6.0);
    let rows: Vec<&Fragment> = f.children.iter().map(|&c| tree.get(c)).collect();
    // Scrolled by one row: options 1..=4 are visible.
    let ids: Vec<NodeId> = rows.iter().filter_map(|r| r.node).collect();
    assert_eq!(
        ids,
        (1..5)
            .map(|i| el(&doc, &format!("o{i}")))
            .collect::<Vec<_>>()
    );
    assert_eq!(rows[0].rect.y, f.rect.y + 3.0);
    assert_eq!(rows[0].style.background_color, Color::rgb(0x00, 0x78, 0xD7));
    assert!(rows[1].style.background_color.is_transparent());
    let label = tree.get(rows[0].children[0]);
    assert_eq!(glyphs(label), "Opt1");
    assert_eq!(label.node, Some(o1));
}

#[test]
fn buttons_and_file_inputs() {
    let mut doc = doc_of(|b| {
        b.open("input", &[("id", "s"), ("type", "submit")])
            .close()
            .open("input", &[("id", "v"), ("type", "button"), ("value", "Go")])
            .close()
            .open("input", &[("id", "f"), ("type", "file")])
            .close()
            .open("input", &[("id", "one"), ("type", "file")])
            .close()
            .open(
                "input",
                &[("id", "many"), ("type", "file"), ("multiple", "")],
            )
            .close()
            .open("button", &[("id", "b")])
            .text("Press")
            .close()
    });
    let file = |name: &str| lumen_common::forms::SelectedFile {
        name: name.to_owned(),
        ..Default::default()
    };
    let long = format!("{}.txt", "x".repeat(80));
    let one = doc.element_by_id("one").unwrap();
    doc.control_mut(one).files = vec![file(&long)];
    let many = doc.element_by_id("many").unwrap();
    doc.control_mut(many).files = vec![file("a.txt"), file("b.txt")];
    let tree = layout(&doc, &styles(&doc, |_, _| {}));
    let s = frag(&tree, &doc, "s");
    assert_eq!(glyphs(inner_texts(&tree, s)[0]), "Submit");
    assert_eq!(s.rect.width, 6.0 * ADV + 8.0);
    let v = frag(&tree, &doc, "v");
    assert_eq!(glyphs(inner_texts(&tree, v)[0]), "Go");
    let f = frag(&tree, &doc, "f");
    let kids: Vec<&Fragment> = f.children.iter().map(|&c| tree.get(c)).collect();
    // The "Choose File" button box and the status text; Chrome's width
    // (34 "0" advances, or button + label when wider).
    assert!(matches!(kids[0].kind, FragmentKind::Box));
    assert_eq!(glyphs(tree.get(kids[0].children[0])), "Choose File");
    assert_eq!(glyphs(kids[1]), "No file chosen");
    let width = f.rect.width;
    // A long file name is shortened in the middle to keep that width.
    let one = frag(&tree, &doc, "one");
    assert_eq!(one.rect.width, width);
    let label = glyphs(tree.get(one.children[1]));
    assert!(
        label.starts_with('x') && label.contains('…') && label.ends_with("x.txt"),
        "{label}"
    );
    let many = frag(&tree, &doc, "many");
    let kids: Vec<&Fragment> = many.children.iter().map(|&c| tree.get(c)).collect();
    assert_eq!(glyphs(tree.get(kids[0].children[0])), "Choose Files");
    assert_eq!(glyphs(kids[1]), "2 files");
    // `<button>` is an ordinary box with DOM content.
    assert!(matches!(frag(&tree, &doc, "b").kind, FragmentKind::Box));
}

#[test]
fn hidden_input_generates_no_control() {
    let doc = input_doc(&[("id", "h"), ("type", "hidden")]);
    let tree = layout(&doc, &styles(&doc, |_, _| {}));
    assert!(
        tree.fragments
            .iter()
            .all(|f| !matches!(f.kind, FragmentKind::Control(..)))
    );
}

#[test]
fn no_text_control_without_focus() {
    let doc = input_doc(&[("id", "i"), ("value", "abc")]);
    let tree = layout(&doc, &styles(&doc, |_, _| {}));
    assert!(tree.text_control.is_none());
    // Focus on a non-text control: none either.
    let mut doc = input_doc(&[("id", "c"), ("type", "checkbox")]);
    let c = el(&doc, "c");
    doc.set_focus(Some(c));
    let tree = layout(&doc, &styles(&doc, |_, _| {}));
    assert!(tree.text_control.is_none());
}

#[test]
fn empty_focused_input_has_one_line() {
    let mut doc = input_doc(&[("id", "i"), ("placeholder", "Type")]);
    let id = el(&doc, "i");
    doc.set_focus(Some(id));
    let tree = layout(&doc, &styles(&doc, |_, _| {}));
    let f = frag(&tree, &doc, "i");
    let g = tree.text_control.as_ref().expect("geometry");
    assert_eq!(g.lines.len(), 1);
    assert_eq!(g.lines[0].stops, vec![(0, f.rect.x + 4.0)]);
    assert_eq!(g.lines[0].top, f.rect.y + 3.0);
    assert_eq!(g.lines[0].height, 20.0);
    assert_eq!(g.scroll, Point::ZERO);
}

#[test]
fn input_baseline_aligns_with_text() {
    let doc = doc_of(|b| {
        b.open("p", &[])
            .text("ab ")
            .open("input", &[("id", "i"), ("value", "x")])
            .close()
            .close()
    });
    let tree = layout(&doc, &styles(&doc, |_, _| {}));
    let f = frag(&tree, &doc, "i");
    let inner = inner_texts(&tree, f)[0];
    let outer = tree
        .fragments
        .iter()
        .find(|t| matches!(t.kind, FragmentKind::Text(_)) && t.node != Some(el(&doc, "i")))
        .unwrap();
    let base = |t: &Fragment| match &t.kind {
        FragmentKind::Text(t) => t.baseline,
        _ => unreachable!(),
    };
    assert_eq!(base(inner), base(outer));
}

#[test]
#[ignore = "benchmark; run with --release -- --ignored"]
fn bench_5000_paragraphs_1000_inputs() {
    let mut b = DocBuilder::new("https://example.com/")
        .open("html", &[])
        .open("body", &[]);
    for i in 0..5000 {
        b = b.open("p", &[]).text(&format!(
            "Paragraph {i}: the quick brown fox jumps over the lazy dog, again and again."
        ));
        if i % 5 == 0 {
            b = b
                .open("input", &[("value", "some value"), ("placeholder", "x")])
                .close();
        }
        b = b.close();
    }
    let doc = b.close().close().finish();
    let st = styles(&doc, |_, _| {});
    let start = std::time::Instant::now();
    let tree = layout(&doc, &st);
    let elapsed = start.elapsed();
    let controls = tree
        .fragments
        .iter()
        .filter(|f| matches!(f.kind, FragmentKind::Control(..)))
        .count();
    assert_eq!(controls, 1000);
    eprintln!("5000 paragraphs + 1000 inputs: {elapsed:?}");
    assert!(elapsed.as_millis() < 350, "layout took {elapsed:?}");
}

/// Date/time inputs size like Chrome's editor: each field at its widest
/// text (placeholder, range maximum: six-digit years) plus 1 px padding
/// per side, literals, then the picker indicator (1em + 2 px padding; a
/// time's clock 1.05em + 3 px after 8 px); the height fits the padded
/// fields or the indicator. Color inputs are 44×23 swatch buttons.
#[test]
fn date_time_and_color_intrinsic_sizes() {
    use lumen_common::datetime::{self, DateLocale};
    datetime::set_locale(DateLocale::en_gb());
    let doc = doc_of(|b| {
        b.open(
            "input",
            &[("id", "d"), ("type", "date"), ("value", "2026-12-20")],
        )
        .close()
        .open(
            "input",
            &[
                ("id", "y"),
                ("type", "date"),
                ("min", "2026-01-01"),
                ("max", "2026-12-31"),
            ],
        )
        .close()
        .open("input", &[("id", "t"), ("type", "time")])
        .close()
        .open("input", &[("id", "c"), ("type", "color")])
        .close()
    });
    let tree = layout(&doc, &styles(&doc, |_, _| {}));
    let edges = 2.0 * 2.0 + 2.0 * 2.0;
    // dd(2) / mm(2) / yyyy(6: "275760"): 18 + 8 + 18 + 8 + 50, then 16 + 4.
    let d = frag(&tree, &doc, "d");
    assert_eq!(d.rect.width, 102.0 + 20.0 + edges);
    assert_eq!(d.rect.height, 22.0 + 2.0 + 4.0);
    assert!(matches!(
        widget(d),
        Widget::Indicator { size, end: 2.0, opacity: 1.0, .. } if size == Size::new(16.0, 16.0)
    ));
    // `min`/`max` in one year: the year field needs four digits only.
    assert_eq!(frag(&tree, &doc, "y").rect.width, 86.0 + 20.0 + edges);
    // HH(2) : mm(2), then 8 + 16.8 + 6 (fragments snap to whole px).
    let t = frag(&tree, &doc, "t");
    assert!((t.rect.width - (44.0 + 30.8 + edges)).abs() < 1.0);
    assert!((t.rect.height - (22.8 + 2.0 + 4.0)).abs() < 1.0);
    let c = frag(&tree, &doc, "c");
    assert_eq!(c.rect.width, 44.0 + edges);
    assert!(matches!(widget(c), Widget::Swatch { border: 1.0, .. }));
}

/// `::-webkit-calendar-picker-indicator`: `display: none` removes the
/// indicator and its space; `opacity` fades it; replacing its background
/// (sites hide Chrome's icon that way) hides it but keeps the space.
#[test]
fn picker_indicator_pseudo_element() {
    let doc = input_doc(&[("id", "d"), ("type", "date")]);
    let base = frag(&layout(&doc, &styles(&doc, |_, _| {})), &doc, "d")
        .rect
        .width;
    let id = el(&doc, "d");
    let with = |f: &dyn Fn(&mut ComputedStyle)| {
        let mut st = styles(&doc, |_, _| {});
        let mut ps = ComputedStyle::inherit_from(st.get(id).unwrap());
        ps.background_image =
            Some(lumen_common::Url::parse("about:lumen-picker-indicator").unwrap());
        f(&mut ps);
        st.set_pseudo(id, PseudoElement::CalendarPickerIndicator, Arc::new(ps));
        let tree = layout(&doc, &st);
        let f = frag(&tree, &doc, "d");
        (f.rect.width, widget(f))
    };
    let (w, wd) = with(&|s| s.display = Display::None);
    assert_eq!((w, wd), (base - 20.0, Widget::Plain));
    let (w, wd) = with(&|s| s.opacity = 0.5);
    assert_eq!(w, base);
    assert!(matches!(wd, Widget::Indicator { opacity: 0.5, .. }));
    let (w, wd) = with(&|s| s.background_image = None);
    assert_eq!(w, base);
    assert!(matches!(wd, Widget::Indicator { opacity: 0.0, .. }));
}
