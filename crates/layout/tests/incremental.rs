//! `LayoutEngine::relayout_controls`: patching the previous tree after
//! edits confined to text controls must give exactly the tree a full layout
//! gives, and must refuse (tree untouched) when it cannot.

use std::sync::{Arc, Mutex};

use lumen_common::dom::{Document, ElementData, ElementState, NodeId};
use lumen_common::fakes::{DocBuilder, FixedWidthText, simple_styles};
use lumen_common::forms::TextSelection;
use lumen_common::geom::{Edges, Point, Size};
use lumen_common::layout::{ImageMap, LayoutEngine, LayoutInput, LayoutTree};
use lumen_common::style::{
    Appearance, ComputedStyle, Direction, Display, LengthPercentage, LineHeight, StyleMap,
};
use lumen_common::text::{
    FontDescriptor, FontMetrics, GlyphImage, GlyphKey, ShapedText, TextSystem,
};
use lumen_layout::TaffyLayout;

const VIEWPORT: Size = Size::new(800.0, 600.0);

/// Text before, between and after the controls; a wrapper with fractional
/// padding so the controls sit at fractional positions before snapping.
fn form_doc() -> Document {
    DocBuilder::new("https://example.com/")
        .open("html", &[])
        .open("body", &[])
        .open("p", &[])
        .text("Some text before the form controls.")
        .close()
        .open("div", &[("id", "w")])
        .text("Search: ")
        .open(
            "input",
            &[
                ("id", "i"),
                ("placeholder", "Search Wikipedia"),
                ("size", "12"),
            ],
        )
        .close()
        .text(" and ")
        .open("textarea", &[("id", "t"), ("cols", "10"), ("rows", "2")])
        .close()
        .open("input", &[("id", "b"), ("type", "button"), ("value", "Go")])
        .close()
        .open("input", &[("id", "h"), ("type", "hidden")])
        .close()
        .open("input", &[("id", "n")])
        .close()
        .close()
        .open("p", &[])
        .text("A paragraph after the controls with more words.")
        .close()
        .close()
        .close()
        .finish()
}

fn styles(doc: &Document) -> StyleMap {
    simple_styles(doc, |_, el: &ElementData, s: &mut ComputedStyle| {
        if el.name == "html" {
            s.line_height = LineHeight::Px(20.0);
        }
        if el.id() == Some("w") {
            s.padding.left = LengthPercentage::Px(3.3);
            s.padding.top = LengthPercentage::Px(0.6);
        }
        if el.id() == Some("n") {
            s.display = Display::None;
        }
        if matches!(el.name.as_str(), "input" | "textarea") && el.id() != Some("n") {
            s.display = Display::InlineBlock;
            s.appearance = Appearance::Auto;
            s.border_width = Edges::all(1.5);
            s.padding = Edges::new(
                LengthPercentage::Px(1.0),
                LengthPercentage::Px(2.25),
                LengthPercentage::Px(1.0),
                LengthPercentage::Px(2.25),
            );
        }
    })
}

fn input<'a>(doc: &'a Document, styles: &'a StyleMap, images: &'a ImageMap) -> LayoutInput<'a> {
    LayoutInput {
        document: doc,
        styles,
        viewport: VIEWPORT,
        text: &FixedWidthText,
        images,
        css_images: None,
        videos: lumen_common::media::empty_video_map(),
    }
}

fn el(doc: &Document, id: &str) -> NodeId {
    doc.descendants(doc.root())
        .find(|&n| doc.element(n).and_then(ElementData::id) == Some(id))
        .unwrap_or_else(|| panic!("no #{id}"))
}

/// Patches `tree` for `controls`, asserts it equals a fresh full layout,
/// then stores the used scroll back like the page does.
fn patch_matches(doc: &mut Document, st: &StyleMap, tree: &mut LayoutTree, controls: &[NodeId]) {
    let images = ImageMap::new();
    let engine = TaffyLayout::new();
    assert!(engine.relayout_controls(&input(doc, st, &images), tree, controls));
    let full = engine.layout(&input(doc, st, &images));
    assert_eq!(*tree, full);
    if let Some(g) = &tree.text_control {
        doc.control_mut(g.element).scroll = g.scroll;
    }
}

fn full(doc: &Document, st: &StyleMap) -> LayoutTree {
    TaffyLayout::new().layout(&input(doc, st, &ImageMap::new()))
}

/// Type `text` at the caret (as the page does: value, caret, flags).
fn type_into(doc: &mut Document, id: NodeId, text: &str) {
    let c = doc.control_mut(id);
    let mut value = c.value.take().unwrap_or_default();
    let at = c.selection.start as usize;
    value.insert_str(at, text);
    let caret = (at + text.len()) as u32;
    let empty = value.is_empty();
    c.value = Some(value);
    c.dirty_value = true;
    c.selection = TextSelection::caret(caret);
    doc.set_element_state(id, ElementState::PLACEHOLDER_SHOWN, empty);
}

fn focus(doc: &mut Document, id: Option<NodeId>) {
    if let Some(old) = doc.focused() {
        doc.set_element_state(old, ElementState::FOCUS, false);
    }
    doc.set_focus(id);
    if let Some(id) = id {
        doc.set_element_state(id, ElementState::FOCUS, true);
    }
}

#[test]
fn typing_deleting_and_selecting_match_full_layout() {
    let mut doc = form_doc();
    let st = styles(&doc);
    let i = el(&doc, "i");
    doc.set_element_state(i, ElementState::PLACEHOLDER_SHOWN, true);
    let mut tree = full(&doc, &st);
    // Focus: caret geometry appears.
    focus(&mut doc, Some(i));
    doc.control_mut(i).selection = TextSelection::caret(0);
    patch_matches(&mut doc, &st, &mut tree, &[i]);
    assert!(tree.text_control.is_some());
    // Insert, character by character (placeholder → value; the value grows
    // past the field so it scrolls).
    for ch in "rust programming language".chars() {
        type_into(&mut doc, i, &ch.to_string());
        patch_matches(&mut doc, &st, &mut tree, &[i]);
    }
    assert!(tree.text_control.as_ref().unwrap().scroll.x > 0.0);
    // Delete backwards.
    for _ in 0..6 {
        let c = doc.control_mut(i);
        let mut v = c.value.take().unwrap();
        v.pop();
        c.selection = TextSelection::caret(v.len() as u32);
        c.value = Some(v);
        patch_matches(&mut doc, &st, &mut tree, &[i]);
    }
    // Selection changes: highlight box appears, moves, disappears.
    for (start, end, backward) in [(0, 4, false), (2, 9, true), (5, 5, false), (0, 0, false)] {
        doc.control_mut(i).selection = TextSelection {
            start,
            end,
            backward,
        };
        patch_matches(&mut doc, &st, &mut tree, &[i]);
    }
    // Scroll offsets (e.g. a drag selection scrolling the field).
    for x in [40.0, 1000.0, 0.0] {
        doc.control_mut(i).scroll = Point::new(x, 0.0);
        patch_matches(&mut doc, &st, &mut tree, &[i]);
    }
    // Delete everything: the placeholder comes back.
    let c = doc.control_mut(i);
    c.value = Some(String::new());
    c.selection = TextSelection::caret(0);
    doc.set_element_state(i, ElementState::PLACEHOLDER_SHOWN, true);
    patch_matches(&mut doc, &st, &mut tree, &[i]);
}

#[test]
fn focus_moves_and_textarea_lines_match_full_layout() {
    let mut doc = form_doc();
    let st = styles(&doc);
    let (i, t) = (el(&doc, "i"), el(&doc, "t"));
    focus(&mut doc, Some(i));
    type_into(&mut doc, i, "abc");
    let mut tree = full(&doc, &st);
    // Focus moves from the input to the textarea: both relaid out.
    focus(&mut doc, Some(t));
    doc.control_mut(t).selection = TextSelection::caret(0);
    patch_matches(&mut doc, &st, &mut tree, &[i, t]);
    assert_eq!(tree.text_control.as_ref().unwrap().element, t);
    // Typing wraps and adds lines beyond the textarea's rows (it scrolls;
    // its box keeps its size).
    for chunk in [
        "hello ",
        "world ",
        "\n",
        "x",
        "\n\n",
        "a long line that wraps around",
    ] {
        type_into(&mut doc, t, chunk);
        patch_matches(&mut doc, &st, &mut tree, &[t]);
    }
    assert!(tree.text_control.as_ref().unwrap().lines.len() > 2);
    // Blur: geometry and highlight go away.
    doc.control_mut(t).selection = TextSelection {
        start: 0,
        end: 5,
        backward: false,
    };
    patch_matches(&mut doc, &st, &mut tree, &[t]);
    focus(&mut doc, None);
    patch_matches(&mut doc, &st, &mut tree, &[t]);
    assert!(tree.text_control.is_none());
}

#[test]
fn refuses_controls_it_cannot_patch() {
    let mut doc = form_doc();
    let st = styles(&doc);
    let tree = full(&doc, &st);
    let images = ImageMap::new();
    let engine = TaffyLayout::new();
    let (b, h, n, i) = (el(&doc, "b"), el(&doc, "h"), el(&doc, "n"), el(&doc, "i"));
    // A button label sizes its box: a longer value would move everything
    // after it, so only a full layout is correct.
    doc.control_mut(b).value = Some("A much longer label".into());
    for controls in [&[b][..], &[h], &[n], &[i, b]] {
        let mut patched = tree.clone();
        assert!(!engine.relayout_controls(&input(&doc, &st, &images), &mut patched, controls));
        assert_eq!(patched, tree, "untouched after refusing {controls:?}");
    }
    let wider = full(&doc, &st);
    assert_ne!(
        wider.first_fragment_for(b).unwrap().rect.width,
        tree.first_fragment_for(b).unwrap().rect.width
    );
}

#[test]
fn clipped_control_text_does_not_grow_the_document() {
    let mut doc = form_doc();
    let st = styles(&doc);
    let i = el(&doc, "i");
    doc.control_mut(i).value = Some("x".repeat(500));
    let tree = full(&doc, &st);
    assert_eq!(tree.document_size, VIEWPORT);
}

/// `FixedWidthText` recording which texts went through `shape_uncached`.
#[derive(Default)]
struct Recording {
    uncached: Mutex<Vec<String>>,
    cached: Mutex<Vec<String>>,
}

impl TextSystem for Recording {
    fn font_metrics(&self, font: &FontDescriptor) -> FontMetrics {
        FixedWidthText.font_metrics(font)
    }

    fn shape_with_direction(
        &self,
        text: &str,
        font: &FontDescriptor,
        direction: Direction,
    ) -> ShapedText {
        self.cached.lock().unwrap().push(text.to_owned());
        FixedWidthText.shape_with_direction(text, font, direction)
    }

    fn shape_uncached(
        &self,
        text: &str,
        font: &FontDescriptor,
        direction: Direction,
    ) -> ShapedText {
        self.uncached.lock().unwrap().push(text.to_owned());
        FixedWidthText.shape_with_direction(text, font, direction)
    }

    fn rasterize_glyph(&self, key: &GlyphKey) -> Option<Arc<GlyphImage>> {
        FixedWidthText.rasterize_glyph(key)
    }
}

#[test]
fn only_the_edited_value_bypasses_the_shape_cache() {
    let mut doc = form_doc();
    let st = styles(&doc);
    let (i, t) = (el(&doc, "i"), el(&doc, "t"));
    doc.control_mut(t).value = Some("stable".into());
    focus(&mut doc, Some(i));
    type_into(&mut doc, i, "typed");
    let text = Recording::default();
    let images = ImageMap::new();
    let full = TaffyLayout::new().layout(&LayoutInput {
        text: &text,
        ..input(&doc, &st, &images)
    });
    assert_eq!(*text.uncached.lock().unwrap(), ["typed"]);
    let cached = text.cached.lock().unwrap().clone();
    assert!(cached.iter().any(|s| s == "stable"), "{cached:?}");
    assert!(!cached.iter().any(|s| s.contains("typed")), "{cached:?}");
    // The incremental path shapes it the same way.
    type_into(&mut doc, i, "!");
    let mut tree = full;
    assert!(TaffyLayout::new().relayout_controls(
        &LayoutInput {
            text: &text,
            ..input(&doc, &st, &images)
        },
        &mut tree,
        &[i]
    ));
    assert_eq!(text.uncached.lock().unwrap().last().unwrap(), "typed!");
}
