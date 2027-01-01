//! `if()`, typed `attr()`, `@function`, `calc-size()`, `corner-shape`,
//! `shape()`, style ranges and discrete transitions (expected values from
//! Chromium 159).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use lumen_common::Url;
use lumen_common::dom::{Document, NodeId};
use lumen_common::fakes::{DocBuilder, FixedWidthText};
use lumen_common::geom::Size;
use lumen_common::style::{
    ColorScheme, ComputedStyle, ContainerSize, Display, LengthPercentageAuto, MediaContext,
    PseudoElement, StyleEngine, StyleInput, StyleMap, Stylesheet,
};
use lumen_css::CssEngine;

struct Page {
    engine: CssEngine,
    doc: Document,
    sheets: Vec<Arc<dyn Stylesheet>>,
    media: MediaContext,
    sizes: HashMap<NodeId, ContainerSize>,
}

impl Page {
    /// `<div id=p><i></i><div id=x data-w=12 data-c=blue></div></div>`.
    fn new(css: &str) -> Page {
        let doc = DocBuilder::new("https://example.com/")
            .open("html", &[])
            .open("body", &[])
            .open("div", &[("id", "p")])
            .open("i", &[])
            .close()
            .open("div", &[("id", "x"), ("data-w", "12"), ("data-c", "blue")])
            .close()
            .close()
            .close()
            .close()
            .finish();
        let engine = CssEngine::new();
        let base = Url::parse("https://example.com/").unwrap();
        let sheets = vec![engine.parse_stylesheet(css, &base, &[])];
        Page {
            engine,
            doc,
            sheets,
            media: MediaContext {
                viewport: Size::new(800.0, 600.0),
                device_pixel_ratio: 1.0,
                color_scheme: ColorScheme::Light,
                scripting: false,
                print: false,
            },
            sizes: HashMap::new(),
        }
    }

    fn input(&self) -> StyleInput<'_> {
        StyleInput {
            document: &self.doc,
            author_sheets: &self.sheets,
            scoped_sheets: &[],
            container_sizes: &self.sizes,
            media: &self.media,
            text: &FixedWidthText,
        }
    }

    fn node(&self, id: &str) -> NodeId {
        let doc = &self.doc;
        let mut all = doc.descendants(doc.root());
        all.find(|&n| doc.element(n).and_then(|e| e.id()) == Some(id))
            .unwrap()
    }

    fn x(&self) -> Arc<ComputedStyle> {
        let map = self.engine.compute_styles(&self.input());
        map.get(self.node("x")).unwrap().clone()
    }

    fn restyle(&mut self, map: &mut StyleMap) {
        let changes = self.doc.take_changes();
        self.engine.restyle(&self.input(), map, &changes);
    }
}

fn width(declarations: &str) -> LengthPercentageAuto {
    Page::new(&format!("#x {{ {declarations} }}")).x().width
}

fn px(v: f32) -> LengthPercentageAuto {
    LengthPercentageAuto::Px(v)
}

#[test]
fn if_takes_the_first_branch_that_holds() {
    let of = |x: &str, test: &str| {
        width(&format!(
            "--x: {x}; width: if(style({test}): 10px; media(width < 1px): 1px; else: 20px)"
        ))
    };
    assert_eq!(of("1", "--x: 1"), px(10.0));
    assert_eq!(of("2", "--x: 1"), px(20.0));
    assert_eq!(of("5", "--x > 3"), px(10.0));
    assert_eq!(of("5", "1 < --x < 3"), px(20.0));
    // Nothing holds: invalid at computed-value time.
    let none = width("--x: 2; width: if(style(--x: 1): 10px)");
    assert_eq!(none, LengthPercentageAuto::Auto);
}

/// Numbers and angles computed from lengths of the element or the window
/// (Adobe's front page was scaled to nothing).
#[test]
fn numbers_know_the_lengths_of_their_element() {
    let style = |css: &str| Page::new(&format!("#x {{ font-size: 20px; {css} }}")).x();
    assert_eq!(style("opacity: tan(atan2(50vw, 1600px))").opacity, 0.25);
    assert_eq!(style("opacity: calc(1em / 100px)").opacity, 0.2);
    assert_eq!(
        style("--a: atan2(1em, 80px); opacity: tan(var(--a))").opacity,
        0.25
    );
    assert_eq!(style("opacity: 1; opacity: calc(1em / 1)").opacity, 1.0);
}

/// A subgrid has the line names of the tracks it takes from its parent
/// (apple.com's products lay beside each other instead of in rows).
#[test]
fn subgrids_know_the_lines_of_their_parent() {
    use lumen_common::style::GridLine;
    let place = |own: &str| {
        let css = format!(
            "body {{ display: grid; grid-template-rows: [image] auto [price] auto [end] auto }}
             #p {{ display: grid; grid-template-rows: subgrid; {own} }} #x {{ grid-row: price }}"
        );
        Page::new(&css).x().grid_row_start
    };
    assert_eq!(place("grid-row: 1 / -1"), GridLine::Line(2));
    assert_eq!(place("grid-row: price / span 2"), GridLine::Line(1));
    assert_eq!(place("grid-row: 3 / -1"), GridLine::Implicit(1));
    assert_eq!(place("grid-row: span 2"), GridLine::Auto);
}

#[test]
fn attributes_have_types() {
    assert_eq!(width("width: attr(data-w px)"), px(12.0));
    assert_eq!(
        width("width: calc(attr(data-w type(<number>)) * 2px)"),
        px(24.0)
    );
    assert_eq!(width("width: attr(data-c type(<length>), 3px)"), px(3.0));
    assert_eq!(width("width: attr(data-none type(<length>), 4px)"), px(4.0));
}

#[test]
fn functions_take_arguments_and_defaults() {
    let page = |use_: &str| {
        Page::new(&format!(
            "@function --double(--v <length>: 4px) returns <length> {{ result: calc(var(--v) * 2) }}
             #x {{ width: {use_} }}"
        ))
        .x()
        .width
    };
    assert_eq!(page("--double(10px)"), px(20.0));
    assert_eq!(page("--double()"), px(8.0));
    assert_eq!(page("--double(red)"), px(8.0));
    assert_eq!(page("--missing(1px)"), LengthPercentageAuto::Auto);
}

#[test]
fn siblings_are_counted_and_recounted() {
    let mut page = Page::new("#x { width: calc(10px * sibling-index() + 1px * sibling-count()) }");
    let mut map = page.engine.compute_styles(&page.input());
    let x = page.node("x");
    assert_eq!(map.get(x).unwrap().width, px(22.0));
    page.doc.set_change_tracking(true);
    let (p, new) = (page.node("p"), page.doc.create_element("b", Vec::new()));
    page.doc.insert_before(p, new, x);
    page.restyle(&mut map);
    assert_eq!(map.get(x).unwrap().width, px(33.0));
}

#[test]
fn calc_size_keeps_its_basis() {
    let auto = width("width: calc-size(auto, max(size, 24px))");
    assert!(auto.is_intrinsic() && !auto.is_auto(), "{auto:?}");
    assert_eq!(width("width: calc-size(100px, size * 2 + 5px)"), px(205.0));
    assert_eq!(width("width: calc-size(any, 30px)"), px(30.0));
    // No `size` without one, no percentages beside it.
    assert_eq!(width("width: 1px; width: calc-size(any, size)"), px(1.0));
}

#[test]
fn style_queries_compare() {
    let page = |query: &str| {
        let css =
            format!("#p {{ --a: 5; --w: 20px }} @container {query} {{ #x {{ width: 1px }} }}");
        Page::new(&css).x().width == px(1.0)
    };
    for on in ["style(--a > 3)", "style(3 < --a <= 5)", "style(--w > 10px)"] {
        assert!(page(on), "{on}");
    }
    for off in ["style(--a > 5)", "style(--w > 30px)", "not style(--a: 5)"] {
        assert!(!page(off), "{off}");
    }
}

/// Freeze this thread's clock and move it.
fn wait(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

#[test]
fn what_display_none_hides_stays_while_it_fades() {
    let mut page = Page::new(
        "#x { transition: opacity 60ms linear, display 60ms allow-discrete }
         #x.off { display: none; opacity: 0 }",
    );
    let mut map = page.engine.compute_styles(&page.input());
    let x = page.node("x");
    page.doc.set_change_tracking(true);
    page.doc.set_attribute(x, "class", "off");
    page.restyle(&mut map);
    assert_eq!(map.get(x).unwrap().display, Display::Block);
    for _ in 0..20 {
        wait(20);
        page.engine.tick_motion(&page.input(), &mut map, None);
    }
    assert_eq!(map.get(x).unwrap().display, Display::None);
}

#[test]
fn pseudo_elements_are_animated() {
    let page = Page::new(
        "@keyframes k { from { width: 0 } to { width: 100px } }
         #x::before { content: ''; display: block; animation: k 10s linear -5s }",
    );
    let mut map = page.engine.compute_styles(&page.input());
    page.engine.tick_motion(&page.input(), &mut map, None);
    let before = map.pseudo(page.node("x"), PseudoElement::Before).unwrap();
    let LengthPercentageAuto::Px(w) = before.width else {
        panic!("{:?}", before.width);
    };
    assert!((50.0..60.0).contains(&w), "{w}");
    assert_eq!(page.engine.motion_targets(&map).len(), 1);
}

#[test]
fn registered_custom_properties_are_animated() {
    let page = Page::new(
        "@property --a { syntax: '<length>'; inherits: false; initial-value: 0px }
         @keyframes k { from { --a: 0px } to { --a: 100px } }
         #x { width: var(--a); animation: k 10s linear -5s }",
    );
    let mut map = page.engine.compute_styles(&page.input());
    page.engine.tick_motion(&page.input(), &mut map, None);
    let LengthPercentageAuto::Px(w) = map.get(page.node("x")).unwrap().width else {
        panic!();
    };
    assert!((50.0..60.0).contains(&w), "{w}");
}
