//! CSS Anchor Positioning end to end (real parsing and cascade): the
//! geometry of anchor-positioned boxes, with expected rects measured in
//! Chrome on the same pages (viewport 1365×768).

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::dom::{Document, HtmlParser, NodeId};
use lumen_common::fakes::FixedWidthText;
use lumen_common::geom::{Point, Rect, Size};
use lumen_common::layout::{ImageMap, LayoutEngine, LayoutInput, LayoutTree, ScrollState};
use lumen_common::style::{
    ColorScheme, MediaContext, StyleEngine, StyleInput, StyleMap, Stylesheet,
};
use lumen_css::CssEngine;
use lumen_html::Html5everParser;
use lumen_layout::TaffyLayout;

const VIEWPORT: Size = Size::new(1365.0, 768.0);

struct Page {
    doc: Document,
    #[allow(dead_code)]
    styles: StyleMap,
    tree: LayoutTree,
}

impl Page {
    fn el(&self, id: &str) -> NodeId {
        let doc = &self.doc;
        doc.descendants(doc.root())
            .find(|&n| doc.element(n).and_then(|e| e.id()) == Some(id))
            .unwrap_or_else(|| panic!("no #{id}"))
    }

    fn rect(&self, id: &str) -> Rect {
        self.tree.visual_rects(self.el(id))[0]
    }

    /// `#id` is at `(x, y)` with size `w × h` (Chrome's rect; Lumen snaps
    /// to whole px).
    fn at(&self, id: &str, x: f32, y: f32, w: f32, h: f32) {
        let r = self.rect(id);
        assert!(
            (r.x - x).abs() < 1.0
                && (r.y - y).abs() < 1.0
                && (r.width - w).abs() < 1.0
                && (r.height - h).abs() < 1.0,
            "#{id}: expected {x},{y} {w}×{h}, got {},{} {}×{}",
            r.x,
            r.y,
            r.width,
            r.height
        );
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
    Page { doc, styles, tree }
}

const ANCHOR: &str = r#"<!doctype html><style>body { margin: 0 } div { box-sizing: border-box }
  #a { anchor-name: --a; margin: 200px 0 0 300px; width: 120px; height: 40px }
  .p { position: absolute; position-anchor: --a }
  .c { width: 30px; height: 10px }</style>
<div id=a></div>"#;

#[test]
fn anchor_functions_place_boxes_against_the_anchor() {
    let page = load(&format!(
        r#"{ANCHOR}
<div id=above class=p style="bottom: anchor(top); left: anchor(left); width: 80px; height: 30px"></div>
<div id=below style="position: absolute; top: anchor(--a bottom); left: anchor(--a center); width: 50px; height: 20px"></div>
<div id=calc style="position: absolute; top: calc(anchor(--a top) + 10px); left: calc(anchor(--a right) + 5px); width: 10px; height: 10px"></div>
<div id=pct style="position: absolute; top: anchor(--a 25%); right: anchor(--a left); width: 10px; height: 10px"></div>
<div id=both class=p style="top: anchor(bottom); left: anchor(left); right: anchor(right); height: 10px"></div>
<div id=startend class=p style="top: anchor(end); left: anchor(start); width: 10px; height: 10px"></div>
<div id=inset class=p style="inset: anchor(top) anchor(right) anchor(bottom) anchor(left)"></div>"#
    ));
    page.at("a", 300.0, 200.0, 120.0, 40.0);
    page.at("above", 300.0, 170.0, 80.0, 30.0);
    page.at("below", 360.0, 240.0, 50.0, 20.0);
    page.at("calc", 425.0, 210.0, 10.0, 10.0);
    page.at("pct", 290.0, 210.0, 10.0, 10.0);
    page.at("both", 300.0, 240.0, 120.0, 10.0);
    page.at("startend", 300.0, 240.0, 10.0, 10.0);
    page.at("inset", 300.0, 200.0, 120.0, 40.0);
}

#[test]
fn position_area_selects_a_region_and_aligns_toward_the_anchor() {
    let page = load(&format!(
        r#"{ANCHOR}
<div id=a1 class=p style="position-area: bottom span-right; width: 60px; height: 20px"></div>
<div id=a2 class=p style="position-area: top"><div class=c></div></div>
<div id=a3 class=p style="position-area: right center"><div class=c></div></div>
<div id=a4 class=p style="position-area: span-all left"><div class=c></div></div>
<div id=a5 class=p style="position-area: block-start span-inline-end"><div class=c></div></div>
<div id=a6 class=p style="position-area: span-top span-left; margin: 5px"><div class=c></div></div>
<div id=a7 class=p style="position-area: bottom; width: 300px; height: 10px"></div>
<div id=a8 class=p style="position-area: center"><div class=c></div></div>
<div id=a9 class=p style="position-area: bottom; top: 5px; left: 7px"><div class=c></div></div>
<div id=p2 class=p style="position-area: bottom; left: 7px; right: 7px"><div class=c></div></div>
<div id=p3 class=p style="position-area: bottom center; left: 7px"><div class=c></div></div>
<div id=q1 class=p style="position-area: bottom center; left: 7px; justify-self: center"><div class=c></div></div>
<div id=q5 class=p style="position-area: bottom center; right: 7px"><div class=c></div></div>
<div id=p6 class=p style="position-area: bottom; justify-self: stretch"><div class=c></div></div>
<div id=p16 class=p style="position-area: center left"><div style="width: 30px; height: 100px"></div></div>
<div id=q14 class=p style="position-area: bottom span-all; top: 0"><div style="width: 2000px; height: 10px"></div></div>"#
    ));
    page.at("a1", 300.0, 240.0, 60.0, 20.0);
    page.at("a2", 345.0, 190.0, 30.0, 10.0);
    page.at("a3", 420.0, 215.0, 30.0, 10.0);
    page.at("a4", 270.0, 215.0, 30.0, 10.0);
    page.at("a5", 300.0, 190.0, 30.0, 10.0);
    page.at("a6", 385.0, 225.0, 30.0, 10.0);
    page.at("a7", 210.0, 240.0, 300.0, 10.0);
    page.at("a8", 345.0, 215.0, 30.0, 10.0);
    page.at("a9", 7.0, 245.0, 30.0, 10.0);
    page.at("p2", 345.0, 240.0, 30.0, 10.0);
    page.at("p3", 307.0, 240.0, 30.0, 10.0);
    page.at("q1", 348.5, 240.0, 30.0, 10.0);
    page.at("q5", 383.0, 240.0, 30.0, 10.0);
    page.at("p6", 0.0, 240.0, 1365.0, 10.0);
    page.at("p16", 270.0, 170.0, 30.0, 100.0);
    page.at("q14", 0.0, 240.0, 2000.0, 10.0);
}

#[test]
fn anchor_size_sizes_the_box() {
    let page = load(&format!(
        r#"{ANCHOR}
<div id=size class=p style="top: anchor(bottom); left: anchor(left); width: anchor-size(width); height: calc(anchor-size(height) / 2)"></div>
<div id=size2 class=p style="top: anchor(bottom); left: anchor(right); width: anchor-size(--a height); min-height: anchor-size(self-inline)"></div>
<div id=area class=p style="position-area: top left; width: anchor-size(width)"><div style="height: 10px"></div></div>"#
    ));
    page.at("size", 300.0, 240.0, 120.0, 20.0);
    page.at("size2", 420.0, 240.0, 40.0, 120.0);
    page.at("area", 180.0, 190.0, 120.0, 10.0);
}

#[test]
fn anchor_center_centers_on_the_anchor_inside_the_imcb() {
    let page = load(&format!(
        r#"{ANCHOR}
<div id=c1 class=p style="top: anchor(bottom); justify-self: anchor-center; width: 40px; height: 10px"></div>
<div id=c2 class=p style="top: anchor(bottom); left: anchor(left); justify-self: anchor-center; width: 40px; height: 10px"></div>
<div id=q7 class=p style="left: anchor(right); justify-self: anchor-center; width: 40px; height: 10px; top: 0"></div>
<div id=q8 class=p style="right: anchor(left); justify-self: anchor-center; width: 40px; height: 10px; top: 0"></div>
<div id=q11 class=p style="left: 10px; justify-self: anchor-center; width: 40px; height: 10px; top: 0"></div>
<div id=q13 class=p style="justify-self: anchor-center; align-self: anchor-center; width: 200px; height: 10px"></div>
<div id=q15 class=p style="justify-self: anchor-center; width: 900px; height: 10px; top: 0"></div>
<div id=q16 class=p style="justify-self: anchor-center; top: 0; margin-left: 10px"><div class=c></div></div>"#
    ));
    page.at("c1", 340.0, 240.0, 40.0, 10.0);
    page.at("c2", 340.0, 240.0, 40.0, 10.0);
    page.at("q7", 420.0, 0.0, 40.0, 10.0);
    page.at("q8", 260.0, 0.0, 40.0, 10.0);
    page.at("q11", 340.0, 0.0, 40.0, 10.0);
    page.at("q13", 260.0, 215.0, 200.0, 10.0);
    page.at("q15", 0.0, 0.0, 900.0, 10.0);
    page.at("q16", 350.0, 0.0, 30.0, 10.0);
}

#[test]
fn inline_elements_anchor_by_their_border_box() {
    let page = load(
        r#"<!doctype html><style>body { margin: 0 } p { margin: 50px 0 0 20px; line-height: 20px }
  #s { anchor-name: --s; padding: 0 5px; border: 2px solid }</style>
<p>text <span id=s>anchor</span> more</p>
<div id=tip style="position: absolute; top: anchor(--s bottom); left: anchor(--s left); width: 10px; height: 10px"></div>
<div id=area style="position: absolute; position-anchor: --s; position-area: top span-right; width: 10px; height: 10px"></div>"#,
    );
    let s = page.rect("s");
    page.at("tip", s.x, s.y + s.height, 10.0, 10.0);
    page.at("area", s.x, s.y - 10.0, 10.0, 10.0);
}

#[test]
fn unusable_anchors_fall_back_or_behave_as_auto() {
    let page = load(&format!(
        r#"{ANCHOR}
<div id=missing style="position: absolute; top: anchor(--nope bottom, 33px); left: anchor(--nope left); width: 10px; height: 10px"></div>
<div id=inner style="position: relative; margin: 20px 0 0 40px; width: 400px; height: 100px">
  <div id=ianc style="anchor-name: --in; width: 30px; height: 20px; margin-left: 100px"></div>
  <div id=itip style="position: absolute; top: anchor(--in bottom); left: anchor(--in right); width: 10px; height: 10px"></div>
  <div id=otip style="position: absolute; bottom: anchor(--a top); left: anchor(--a left); width: 10px; height: 10px"></div>
</div>
<div id=d1 style="anchor-name: --d; width: 20px; height: 20px; margin-left: 700px"></div>
<div id=d2 style="anchor-name: --d; width: 20px; height: 20px; margin-left: 750px"></div>
<div id=dtip style="position: absolute; top: anchor(--d top); left: anchor(--d right); width: 10px; height: 10px"></div>
<div id=self style="position: absolute; anchor-name: --self; top: anchor(--self bottom, 7px); width: 10px; height: 10px"></div>"#
    ));
    // Unknown anchor: the fallback, else `auto` (static position).
    page.at("missing", 0.0, 33.0, 10.0, 10.0);
    // Inside the containing block: used; outside it: not acceptable.
    page.at("ianc", 140.0, 260.0, 30.0, 20.0);
    page.at("itip", 170.0, 280.0, 10.0, 10.0);
    page.at("otip", 40.0, 280.0, 10.0, 10.0);
    // The last box in tree order with the name.
    page.at("dtip", 770.0, 380.0, 10.0, 10.0);
    // A box is never its own anchor.
    assert_eq!(page.rect("self").y, 7.0);
}

#[test]
fn fallbacks_flip_away_from_the_viewport_edges() {
    let page = load(
        r#"<!doctype html><style>body { margin: 0; height: 3000px } div { box-sizing: border-box }
  #a { position: absolute; anchor-name: --a; top: 700px; left: 300px; width: 120px; height: 40px }
  #b { position: absolute; anchor-name: --b; top: 100px; left: 1300px; width: 40px; height: 40px }
  .a { position-anchor: --a } .b { position-anchor: --b }</style>
<div id=a></div><div id=b></div>
<div id=f1 class=a style="position: absolute; top: anchor(bottom); left: anchor(left); width: 50px; height: 100px; position-try-fallbacks: flip-block"></div>
<div id=f2 class=a style="position: absolute; position-area: bottom; width: 50px; height: 100px; position-try-fallbacks: flip-block"></div>
<div id=f4 class=a style="position: fixed; top: anchor(bottom); left: anchor(left); width: 50px; height: 100px; position-try-fallbacks: flip-block; margin-top: 4px"></div>
<div id=f5 class=a style="position: fixed; top: anchor(bottom); left: anchor(left); width: 50px; height: 1000px; position-try-fallbacks: flip-block"></div>
<div id=fa class=a style="position: fixed; position-area: bottom; width: 50px; height: 100px; position-try-fallbacks: top"></div>
<div id=f6 class=b style="position: absolute; top: anchor(top); left: anchor(right); width: 100px; height: 20px; position-try-fallbacks: flip-inline"></div>
<div id=f7 class=b style="position: absolute; top: anchor(top); left: anchor(right); width: 100px; height: 20px; position-try-fallbacks: flip-block, flip-inline"></div>
<div id=f8 class=b style="position: absolute; top: anchor(bottom); left: anchor(right); width: 100px; height: 20px; position-try-fallbacks: flip-start"></div>
<div id=f9 class=b style="position: absolute; position-area: right span-bottom; width: 100px; height: 20px; position-try-fallbacks: flip-inline"></div>
<div id=f10 class=b style="position: absolute; position-area: right; width: 100px; height: 20px; position-try-fallbacks: left, bottom"></div>
<div id=f13 class=b style="position: absolute; top: anchor(top); left: calc(anchor(right) + 10px); width: 100px; height: 20px; position-try-fallbacks: flip-inline"></div>"#,
    );
    // An absolutely positioned box in the scrollable document fits below.
    page.at("f1", 300.0, 740.0, 50.0, 100.0);
    page.at("f2", 335.0, 740.0, 50.0, 100.0);
    // Fixed boxes overflow the viewport and flip (margins flip too).
    page.at("f4", 300.0, 596.0, 50.0, 100.0);
    page.at("fa", 335.0, 600.0, 50.0, 100.0);
    // No option fits: the own styles.
    page.at("f5", 300.0, 740.0, 50.0, 1000.0);
    page.at("f6", 1200.0, 100.0, 100.0, 20.0);
    page.at("f7", 1200.0, 100.0, 100.0, 20.0);
    page.at("f8", 1340.0, 140.0, 20.0, 100.0);
    page.at("f9", 1200.0, 100.0, 100.0, 20.0);
    page.at("f10", 1200.0, 110.0, 100.0, 20.0);
    page.at("f13", 1190.0, 100.0, 100.0, 20.0);
}

#[test]
fn overflowing_areas_stay_put_in_the_scrollable_directions() {
    // A short document: only absolutely positioned boxes may overflow the
    // initial containing block; fixed ones are shifted back inside the
    // viewport (the document does not scroll).
    let page = load(
        r#"<!doctype html><style>body { margin: 0; height: 300px } div { box-sizing: border-box }
  #a { position: absolute; anchor-name: --a; top: 700px; left: 300px; width: 120px; height: 40px }
  #b { position: absolute; anchor-name: --b; top: 100px; left: 1300px; width: 40px; height: 40px }</style>
<div id=a></div><div id=b></div>
<div id=g1 style="position: absolute; position-anchor: --a; position-area: bottom; width: 50px; height: 100px"></div>
<div id=g2 style="position: absolute; position-anchor: --b; position-area: right span-bottom; width: 100px; height: 20px"></div>
<div id=g3 style="position: fixed; position-anchor: --a; position-area: bottom; width: 50px; height: 100px"></div>
<div id=g4 style="position: fixed; position-anchor: --b; position-area: right span-bottom; width: 100px; height: 20px"></div>
<div id=f1 style="position: absolute; position-anchor: --a; top: anchor(bottom); left: anchor(left); width: 50px; height: 100px; position-try-fallbacks: flip-block"></div>
<div id=f15 style="position: absolute; position-anchor: --a; top: anchor(bottom); left: anchor(left); width: 50px; height: 100px; position-try: most-height flip-block"></div>"#,
    );
    page.at("g1", 335.0, 740.0, 50.0, 100.0);
    page.at("g2", 1340.0, 100.0, 100.0, 20.0);
    page.at("g3", 335.0, 668.0, 50.0, 100.0);
    page.at("g4", 1265.0, 100.0, 100.0, 20.0);
    // Nothing scrolls below the anchor: the flip is taken, first when
    // ordered by the most height.
    page.at("f1", 300.0, 600.0, 50.0, 100.0);
    page.at("f15", 300.0, 600.0, 50.0, 100.0);
}

#[test]
fn anchored_boxes_follow_their_anchor_when_it_scrolls() {
    let mut page = load(
        r#"<!doctype html><style>body { margin: 0; height: 3000px } div { box-sizing: border-box }</style>
<div id=sc style="overflow: auto; height: 200px; width: 300px; margin: 50px; border: 2px solid"><div style="height: 150px"></div><div id=anc style="anchor-name: --s; width: 50px; height: 20px; margin-left: 30px"></div><div style="height: 500px"></div></div>
<div id=tip style="position: absolute; position-anchor: --s; top: anchor(bottom); left: anchor(right); width: 40px; height: 10px"></div>
<div id=tip2 style="position: absolute; position-anchor: --s; position-area: top; width: 40px; height: 10px"></div>
<div id=fanc style="anchor-name: --f; margin: 600px 0 0 100px; width: 50px; height: 20px"></div>
<div id=ftip style="position: fixed; position-anchor: --f; top: anchor(bottom); left: anchor(left); width: 40px; height: 10px"></div>"#,
    );
    let mut scroll = ScrollState::default();
    scroll.offsets.insert(page.el("sc"), Point::new(0.0, 100.0));
    scroll.document = Point::new(0.0, 300.0);
    page.tree.scroll = Arc::new(scroll);
    // Document coordinates (Chrome's client rects plus the 300px document
    // scroll): the inner scroll moves the anchor and its boxes alike.
    page.at("anc", 82.0, 102.0, 50.0, 20.0);
    page.at("tip", 132.0, 122.0, 40.0, 10.0);
    page.at("tip2", 87.0, 92.0, 40.0, 10.0);
    // A fixed box follows its anchor through the document scroll (its
    // painted, viewport-relative position is the anchor's minus the scroll).
    let rects = page
        .tree
        .document_rects(page.el("ftip"), Point::new(0.0, 300.0));
    assert_eq!((rects[0].x, rects[0].y), (100.0, 870.0));
}

const TRY_PAGE: &str = r#"<!doctype html><style>
* { margin: 0 } body { height: 760px }
#a { position: absolute; left: 100px; top: 700px; width: 80px; height: 40px; anchor-name: --a }
.t { position: absolute; position-anchor: --a; position-area: bottom; width: 50px; height: 60px }
#t1 { position-try-fallbacks: --none, --side }
@position-try --side { position-area: right; width: 70px; margin-left: 10px; color: red }
#t2 { position-try-fallbacks: --above }
@position-try --above { position-area: none; top: auto; bottom: anchor(top); left: anchor(left); height: 30px }
#t3 { position-try-fallbacks: --beside flip-inline }
@position-try --beside { position-area: right; width: 60px; margin-left: 12px }
#no { position: absolute; position-anchor: --a; position-area: bottom; width: 30px; height: 300px;
      position-visibility: no-overflow }
</style><div id=a></div><div id=t1 class=t></div><div id=t2 class=t></div><div id=t3 class=t></div><div id=no></div>"#;

#[test]
fn position_try_rules_are_options() {
    let page = load(TRY_PAGE);
    page.at("t1", 190.0, 690.0, 70.0, 60.0);
    page.at("t2", 100.0, 670.0, 50.0, 30.0);
    page.at("t3", 28.0, 690.0, 60.0, 60.0);
}

/// Boxes that overflow every option, or whose anchor is scrolled or clipped
/// away, are laid out but neither shown nor hit.
#[test]
fn position_visibility_hides_boxes() {
    let page = load(TRY_PAGE);
    page.at("no", 125.0, 740.0, 30.0, 300.0);
    assert_ne!(
        page.tree.hit_test(Point::new(140.0, 750.0)),
        Some(page.el("no"))
    );

    let clipped = |top: u32, more: &str| {
        load(&format!(
            r#"<!doctype html><style>* {{ margin: 0 }}
#clip {{ position: absolute; left: 600px; top: 10px; width: 100px; height: 50px; overflow: hidden }}
#ca {{ position: absolute; top: {top}px; width: 20px; height: 20px; anchor-name: --c }}
#cb {{ position: absolute; position-anchor: --c; position-area: bottom right; width: 30px; height: 30px; {more} }}
</style><div id=clip><div id=ca></div></div><div id=cb></div>"#
        ))
    };
    let shown = |page: &Page| {
        let r = page.rect("cb");
        page.tree.hit_test(Point::new(r.x + 5.0, r.y + 5.0)) == Some(page.el("cb"))
    };
    let page = clipped(200, "");
    page.at("cb", 620.0, 230.0, 30.0, 30.0);
    assert!(!shown(&page));
    assert!(shown(&clipped(30, "")));
    assert!(shown(&clipped(200, "position-visibility: always")));
}

#[test]
fn anchor_scope_limits_names_to_a_subtree() {
    let page = load(
        r#"<!doctype html><style>* { margin: 0 }
.li { position: absolute; left: 400px; width: 60px; height: 20px; anchor-scope: --n }
.li i { position: absolute; left: 5px; top: 3px; width: 10px; height: 10px; anchor-name: --n }
.li b { position: absolute; position-anchor: --n; left: anchor(right); top: anchor(bottom); width: 20px; height: 5px }
</style><div class=li style="top: 10px"><i></i><b id=s1></b></div>
<div class=li style="top: 60px"><i></i><b id=s2></b></div>"#,
    );
    page.at("s1", 415.0, 23.0, 20.0, 5.0);
    page.at("s2", 415.0, 73.0, 20.0, 5.0);
}

/// `field-sizing: content`: controls are as large as what they show.
#[test]
fn field_sizing_fits_the_content() {
    let page = load(
        r#"<!doctype html><style>* { margin: 0 } body { font-size: 16px }
input, textarea, select { field-sizing: content; font: inherit; border: 0; padding: 0; display: block }
</style><input id=a value="Hello"><input id=b placeholder="Search here"><input id=c>
<input id=d value="Hello" style="min-width: 100px"><textarea id=e></textarea>
<textarea id=f>one
three</textarea><div style="width: 80px"><textarea id=g>one two three four</textarea></div>"#,
    );
    let size = |id: &str| (page.rect(id).width, page.rect(id).height);
    let (w, line) = (size("a").0 / 5.0, size("a").1);
    assert_eq!(size("b"), (11.0 * w, line));
    assert_eq!(size("c"), (1.0, line));
    assert_eq!(size("d"), (100.0, line));
    assert_eq!(size("e"), (1.0, line));
    let near = |a: f32, b: f32| (a - b).abs() < 0.1;
    assert!(size("f").0 == 5.0 * w && near(size("f").1, 2.0 * line));
    // Wrapped at the width it is given.
    assert_eq!(size("g").0, 80.0);
    assert!(near(size("g").1, 2.0 * line));
}

/// A textarea sits on the line with its bottom margin edge.
#[test]
fn textareas_align_by_their_bottom_edge() {
    let page = load(
        r#"<!doctype html><style>* { margin: 0 }</style>
<div id=line><textarea id=t style="height: 60px; border: 0; padding: 0">x</textarea></div>"#,
    );
    assert!(page.rect("line").height > page.rect("t").height);
}

/// Content wider than its line sticks out to the left of right-to-left
/// text, however it is aligned; a list item's box is its own, without the
/// marker.
#[test]
fn right_to_left_boxes() {
    let page = load(
        r#"<!doctype html><style>* { margin: 0 } body { font-size: 16px }
#o { width: 40px; margin-left: 200px; direction: rtl; white-space: nowrap } #c { text-align: center }
</style><div id=o><span id=a>0123456789</span><div id=c><span id=b>0123456789</span></div></div>
<ol dir=rtl style="width: 300px"><li id=li>one</li></ol>
<ol style="width: 300px"><li id=l2>one</li></ol>"#,
    );
    let x = |id: &str| {
        page.tree
            .visual_rects(page.el(id))
            .iter()
            .map(|r| r.x)
            .fold(f32::MAX, f32::min)
    };
    assert_eq!(x("a"), 160.0);
    assert_eq!(x("b"), 160.0);
    assert_eq!(
        page.tree.visual_rects(page.el("li")),
        [Rect::new(
            0.0,
            page.rect("li").y,
            300.0,
            page.rect("li").height
        )]
    );
    assert_eq!((x("l2"), page.rect("l2").width), (40.0, 300.0));
}

/// Vertical text: lines run down and stack to the left (`vertical-rl`) or
/// to the right (`vertical-lr`); sizes, margins and percentages keep their
/// physical meaning (rects as in Chrome with 8 px wide characters).
#[test]
fn vertical_writing_modes() {
    let page = load(
        r#"<!doctype html><style>* { margin: 0 } body { font: 16px/20px X }
.b { position: absolute; writing-mode: vertical-rl }
</style>
<div class=b id=a style="left: 10px; top: 10px">Label</div>
<div class=b id=b style="left: 60px; top: 10px; height: 80px; padding: 5px 10px; border-left: 3px solid red"
  >aaaa bbbb <b id=b1>cccc</b> dddd</div>
<div class=b id=c style="left: 180px; top: 10px; height: 80px; writing-mode: vertical-lr">aaaa bbbb <b id=c1>cccc</b></div>
<div class=b id=d style="left: 300px; top: 10px; height: 100px"><p id=d1 style="margin-block: 10px 5px">x</p
  ><div id=d2 style="writing-mode: horizontal-tb; width: 60px">flat</div></div>
<div class=b id=e style="left: 420px; top: 10px; writing-mode: sideways-lr"><b id=e1>ab</b>cd</div>
<div id=f style="position: absolute; left: 500px; top: 10px; width: 200px">
  <div id=f1 style="writing-mode: vertical-rl">block</div><div id=f2>next</div></div>"#,
    );
    page.at("a", 10.0, 10.0, 20.0, 40.0);
    // "aaaa bbbb" is 72 px long, 2 lines of 20 px.
    page.at("b", 60.0, 10.0, 63.0, 90.0);
    page.at("b1", 75.0, 15.0, 16.0, 32.0);
    page.at("c1", 202.0, 10.0, 16.0, 32.0);
    page.at("d", 300.0, 10.0, 95.0, 100.0);
    page.at("d1", 365.0, 10.0, 20.0, 100.0);
    page.at("d2", 300.0, 10.0, 60.0, 20.0);
    page.at("e", 420.0, 10.0, 20.0, 32.0);
    page.at("e1", 422.0, 26.0, 16.0, 16.0);
    page.at("f1", 500.0, 10.0, 20.0, 40.0);
    page.at("f2", 500.0, 50.0, 200.0, 20.0);

    // The text of "Label" is found along its line, top to bottom.
    let text = page.doc.children(page.el("a")).next().unwrap();
    let hit = |x: f32, y: f32| page.tree.hit_test(Point::new(x, y));
    assert_eq!(hit(20.0, 45.0), Some(text));
    let r = page.tree.visual_rects(text)[0];
    assert_eq!((r.width, r.height), (20.0, 40.0));
}

/// Ideographs stand upright in vertical text, Latin letters lie; with
/// `text-orientation: upright` letters stand below each other.
#[test]
fn upright_characters_in_vertical_text() {
    use lumen_common::layout::FragmentKind;
    let page = load(
        r#"<!doctype html><style>* { margin: 0 } body { font: 16px/20px X }
div { position: absolute; top: 0; writing-mode: vertical-rl }
</style><div id=a>日ab</div><div id=u style="left: 100px; text-orientation: upright">ab</div>"#,
    );
    let turns = |id: &str| {
        let text = page.doc.children(page.el(id)).next();
        let of = page.tree.fragments.iter().filter(|f| f.node == text);
        of.map(|f| match &f.kind {
            FragmentKind::Text(t) => (t.turn, t.text_range.clone()),
            _ => panic!(),
        })
        .collect::<Vec<_>>()
    };
    assert_eq!(turns("a"), [(0, 0..3), (1, 3..5)]);
    assert_eq!(turns("u"), [(0, 0..1), (0, 1..2)]);
    let text = page.doc.children(page.el("u")).next().unwrap();
    let r = page.tree.visual_rects(text);
    assert!(r[1].y >= r[0].max_y(), "{r:?}");
}
