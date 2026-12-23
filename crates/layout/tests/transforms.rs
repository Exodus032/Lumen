//! CSS transforms end to end: real HTML parsing and cascade, then layout's
//! resolved transforms as used by hit testing and element rects.

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::dom::{Document, HtmlParser, NodeId};
use lumen_common::fakes::FixedWidthText;
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::layout::{ImageMap, LayoutEngine, LayoutInput, LayoutTree};
use lumen_common::style::{
    ColorScheme, MediaContext, PseudoElement, StyleEngine, StyleInput, StyleMap, Stylesheet,
};
use lumen_css::CssEngine;
use lumen_html::Html5everParser;
use lumen_layout::TaffyLayout;

const VIEWPORT: Size = Size::new(1280.0, 800.0);

struct Page {
    doc: Document,
    styles: StyleMap,
    tree: LayoutTree,
}

impl Page {
    fn el(&self, sel: &str) -> NodeId {
        let doc = &self.doc;
        doc.descendants(doc.root())
            .find(|&n| {
                doc.element(n).is_some_and(|e| match sel.strip_prefix('#') {
                    Some(id) => e.id() == Some(id),
                    None => e.classes().any(|c| c == &sel[1..]),
                })
            })
            .unwrap_or_else(|| panic!("no {sel}"))
    }

    fn rect(&self, sel: &str) -> Rect {
        self.tree.visual_rects(self.el(sel))[0]
    }

    fn hit(&self, x: f32, y: f32) -> Option<NodeId> {
        self.tree.hit_test(Point::new(x, y))
    }
}

fn load(html: &str) -> Page {
    let url = Url::parse("https://example.com/").unwrap();
    let doc = Html5everParser::new().parse(html.as_bytes(), None, &url, false);
    let engine = CssEngine::new();
    let sheets: Vec<Arc<dyn Stylesheet>> = doc
        .descendants(doc.root())
        .filter(|&n| doc.element(n).is_some_and(|e| e.is("style")))
        .map(|n| engine.parse_stylesheet(&doc.text_content(n), &url, &[]))
        .collect();
    let media = MediaContext {
        viewport: VIEWPORT,
        device_pixel_ratio: 1.0,
        color_scheme: ColorScheme::Light,
        scripting: false,
        print: false,
    };
    let styles = engine.compute_styles(&StyleInput {
        document: &doc,
        author_sheets: &sheets,
        scoped_sheets: &[],
        media: &media,
        container_sizes: &std::collections::HashMap::new(),
        text: &FixedWidthText,
    });
    let tree = TaffyLayout::new().layout(&LayoutInput {
        document: &doc,
        styles: &styles,
        viewport: VIEWPORT,
        text: &FixedWidthText,
        images: &ImageMap::new(),
        css_images: None,
        videos: lumen_common::media::empty_video_map(),
    });
    Page {
        doc,
        styles,
        tree,
    }
}

/// The acceptance case: a hidden sticky header moved up by its own height
/// must neither cover nor intercept the search field below it.
#[test]
fn translated_fixed_header_does_not_cover_the_field() {
    let page = load(
        r#"<!doctype html>
<style>
  body { margin: 0 }
  .sticky { position: fixed; top: 0; left: 0; right: 0; height: 50px; z-index: 3;
            display: flex; opacity: 0; transform: translateY(-100%); background: #fff }
  .start { flex: 1 }
  #q { display: block; margin: 17px 0 0 266px; width: 400px; height: 32px }
</style>
<div class="sticky"><div class="start"></div></div>
<input id="q">"#,
    );
    assert_eq!(page.hit(450.0, 33.0), Some(page.el("#q")));
    let sticky = page.rect(".sticky");
    assert_eq!(sticky.y, -50.0);
    assert_eq!(sticky.height, 50.0);
    assert_eq!(sticky.width, VIEWPORT.width);
    // Descendants move with it.
    assert_eq!(page.rect(".start").y, -50.0);
    // Its layout box is untouched.
    let f = page.tree.first_fragment_for(page.el(".sticky")).unwrap();
    assert_eq!(f.rect.y, 0.0);
}

#[test]
fn scale_maps_hit_testing_and_rects() {
    let page = load(
        r#"<!doctype html>
<style>
  body { margin: 0 }
  #a { margin: 100px 0 0 100px; width: 50px; height: 20px;
       transform: scale(2); transform-origin: 0 0 }
  #b { width: 10px; height: 10px; margin-left: 20px }
  #c { margin: 0 0 0 300px; width: 40px; height: 40px;
       transform: translate(10px, 50%) scale(0.5) }
</style>
<div id="a"><div id="b"></div></div>
<div id="c"></div>"#,
    );
    let a = page.el("#a");
    assert_eq!(page.rect("#a"), Rect::new(100.0, 100.0, 100.0, 40.0));
    // Outside the layout box, inside the scaled one.
    assert_eq!(page.hit(190.0, 135.0), Some(a));
    // The child scales around its parent's origin.
    assert_eq!(page.rect("#b"), Rect::new(140.0, 100.0, 20.0, 20.0));
    assert_eq!(page.hit(155.0, 115.0), Some(page.el("#b")));
    // Below the scaled box: the body.
    assert_ne!(page.hit(190.0, 145.0), Some(a));
    // Default origin (center), translation in its own percentages:
    // layout box (300, 120, 40, 40), center (320, 140).
    assert_eq!(page.rect("#c"), Rect::new(320.0, 150.0, 20.0, 20.0));
    assert_eq!(page.hit(305.0, 125.0), Some(page.doc.body().unwrap()));
}

#[test]
fn transformed_box_contains_fixed_and_absolute_descendants() {
    let page = load(
        r#"<!doctype html>
<style>
  body { margin: 0 }
  #t { margin: 200px 0 0 50px; width: 300px; height: 100px; transform: translateX(0) }
  #f { position: fixed; top: 10px; left: 20px; width: 5px; height: 5px }
  #s { margin: 400px 0 0 0; height: 10px }
  #abs { position: absolute; top: 30px; left: 40px; width: 5px; height: 5px }
  #plain { position: fixed; top: 10px; left: 20px; width: 5px; height: 5px }
</style>
<div id="t"><div id="f"></div><div id="abs"></div></div>
<div id="s"><div id="plain"></div></div>"#,
    );
    // Against the transformed box, not the viewport / initial block.
    assert_eq!(page.rect("#f"), Rect::new(70.0, 210.0, 5.0, 5.0));
    assert_eq!(page.rect("#abs"), Rect::new(90.0, 230.0, 5.0, 5.0));
    // Without a transformed ancestor: the viewport.
    assert_eq!(page.rect("#plain"), Rect::new(20.0, 10.0, 5.0, 5.0));
}

/// Client rects are the bounds of what is painted, and points map back
/// through the whole transform: rotations, perspective from the parent and
/// `preserve-3d`.
#[test]
fn rotated_and_projected_boxes_have_bounds_and_hits() {
    let page = load(
        r#"<!doctype html>
<style>
  body { margin: 0 }
  #r { width: 10px; height: 10px; transform: translateX(5px) rotate(45deg) }
  #p { position: absolute; left: 100px; top: 100px; width: 100px; height: 100px; perspective: 100px }
  #q { width: 100px; height: 100px; transform: translateZ(50px) }
  #s { position: absolute; left: 300px; top: 100px; width: 100px; height: 100px;
       transform-style: preserve-3d; transform: rotateY(180deg) }
  #s div { position: absolute; width: 100px; height: 50px; backface-visibility: hidden }
  #back { transform: rotateY(180deg) }
</style>
<div id="r"></div><div id="p"><div id="q"></div></div>
<div id="s"><div id="front"></div><div id="back"></div></div>"#,
    );
    let close = |a: Rect, b: Rect| {
        let near = |x: f32, y: f32| (x - y).abs() < 0.01;
        assert!(
            near(a.x, b.x) && near(a.y, b.y) && near(a.width, b.width) && near(a.height, b.height),
            "{a:?} is not {b:?}"
        );
    };
    let half = 5.0 * std::f32::consts::SQRT_2;
    close(page.rect("#r"), Rect::new(10.0 - half, 5.0 - half, 2.0 * half, 2.0 * half));
    let hit = |x: f32, y: f32| page.tree.hit_test(Point::new(x, y));
    // The corner of the bounds is outside the diamond.
    assert_ne!(hit(4.0, 1.0), Some(page.el("#r")));
    assert_eq!(hit(10.0, 11.0), Some(page.el("#r")));
    // Half way to the viewer: twice as large about the parent's center.
    close(page.rect("#q"), Rect::new(50.0, 50.0, 200.0, 200.0));
    assert_eq!(hit(60.0, 240.0), Some(page.el("#q")));
    // The flipped card shows its back; the front is not there.
    assert_eq!(hit(350.0, 120.0), Some(page.el("#back")));
    close(page.rect("#front"), Rect::new(300.0, 100.0, 100.0, 50.0));
}

/// Client rects are the element's own boxes: a tall absolutely positioned
/// `::after` (dropdown shadows, overlays) does not grow
/// `getBoundingClientRect`.
#[test]
fn pseudo_element_boxes_are_not_client_rects() {
    let page = load(
        "<style>body{margin:0} .w{position:relative;height:48px}
         .w::after{content:'';position:absolute;top:0;left:0;width:10px;height:400px}
         .w::before{content:'x';display:block;height:5px}</style><div class=w></div>",
    );
    let rects = page.tree.visual_rects(page.el(".w"));
    assert_eq!(rects.len(), 1);
    assert_eq!(rects[0].height, 48.0);
    // The pseudo boxes are there under their own styles (getComputedStyle
    // reports those sizes, not the element's).
    let w = page.el(".w");
    for (which, height) in [(PseudoElement::After, 400.0), (PseudoElement::Before, 5.0)] {
        let style = page.styles.pseudo(w, which).expect("pseudo style").clone();
        let rect = page
            .tree
            .visual_rect_of_style(w, &style)
            .unwrap_or_else(|| panic!("no {which:?} box"));
        assert_eq!(rect.height, height, "{which:?}");
    }
}

/// A percentage-width image is compressible: its huge natural width does
/// not stretch a shrinking flex item (ESPN's 6154 px wide logo SVG).
#[test]
fn percentage_width_image_does_not_force_min_content() {
    let page = load(
        "<style>body{margin:0} header{display:flex;width:200px} svg{width:50%}</style>
         <header><h2 id=h><svg width=6000 height=1200></svg></h2></header>",
    );
    assert!(page.rect("#h").width <= 200.0, "{:?}", page.rect("#h"));
}

/// An explicit `height: auto` beats the `height` attribute (a hint): the
/// image keeps its ratio at the styled width (Photopea's 512×512 logo at
/// `width: 36px`).
#[test]
fn css_auto_height_overrides_the_height_attribute() {
    let page = load(
        "<style>body{margin:0}</style><img id=i width=512 height=512 style='width:36px;height:auto'>",
    );
    assert_eq!(page.rect("#i").height, 36.0);
}

/// An `<svg>`'s `width`/`height` attributes are presentation hints: author
/// `width: auto` beats them and the viewBox ratio sizes it (Booking.com's
/// 50px-attributed icons in 20px-high wrappers); alone they size it.
#[test]
fn svg_size_attributes_are_hints() {
    let page = load(
        "<style>body{margin:0} span{display:inline-block;height:20px} span svg{height:100%;width:auto}</style>
         <span><svg id=a viewBox='0 0 24 24' width=50px></svg></span><svg id=b viewBox='0 0 24 24' width=50></svg>",
    );
    assert_eq!(page.rect("#a").width, 20.0);
    assert_eq!(
        (page.rect("#b").width, page.rect("#b").height),
        (50.0, 50.0)
    );
}
