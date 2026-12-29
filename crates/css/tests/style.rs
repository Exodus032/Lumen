//! End-to-end tests of `CssEngine` through the `StyleEngine` contract, with
//! documents built by `fakes::DocBuilder`.

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::dom::{Document, ElementState, NodeId};
use lumen_common::fakes::DocBuilder;
use lumen_common::fakes::FixedWidthText;
use lumen_common::geom::{Edges, Size};
use lumen_common::style::{
    AppliedDecoration, BorderStyle, CalcLength, Color, ColorScheme, ComputedStyle, CornerRadius,
    Cursor, DecorationThickness, Display, Float, FontFamily, FontStyle, FontWeight, GridLine,
    LengthPercentage, LengthPercentageAuto, LineHeight, ListStyleType, MediaContext, Overflow,
    PointerEvents, Position, StyleEngine, StyleInput, StyleMap, Stylesheet, TextAlign,
    TextDecorationLine, TextDecorationStyle, TrackSize, Transform, TransformOrigin,
    UnderlinePosition, VerticalAlign, WhiteSpace,
};
use lumen_css::CssEngine;

const RED: Color = Color::rgb(255, 0, 0);
const GREEN: Color = Color::rgb(0, 128, 0);
const BLUE: Color = Color::rgb(0, 0, 255);

fn media(width: f32) -> MediaContext {
    MediaContext {
        viewport: Size::new(width, 600.0),
        device_pixel_ratio: 1.0,
        color_scheme: ColorScheme::Light,
        scripting: false,
        print: false,
    }
}

fn compute(
    engine: &CssEngine,
    doc: &Document,
    sheets: &[Arc<dyn Stylesheet>],
    media: &MediaContext,
) -> StyleMap {
    engine.compute_styles(&StyleInput {
        document: doc,
        author_sheets: sheets,
        scoped_sheets: &[],
        container_sizes: &NO_SIZES,
        media,
        text: &FixedWidthText,
    })
}

struct Styled {
    doc: Document,
    map: StyleMap,
}

impl Styled {
    fn node(&self, id: &str) -> NodeId {
        find(&self.doc, id)
    }

    fn get(&self, id: &str) -> &Arc<ComputedStyle> {
        self.map
            .get(self.node(id))
            .unwrap_or_else(|| panic!("no style for #{id}"))
    }
}

fn find(doc: &Document, id: &str) -> NodeId {
    doc.descendants(doc.root())
        .find(|&n| doc.element(n).and_then(|e| e.id()) == Some(id))
        .unwrap_or_else(|| panic!("no element #{id}"))
}

fn style_with(engine: &CssEngine, doc: Document, css: &[&str], width: f32) -> Styled {
    let base = Url::parse("https://example.com/css/site.css").unwrap();
    let sheets: Vec<_> = css
        .iter()
        .map(|c| engine.parse_stylesheet(c, &base, &[]))
        .collect();
    let map = compute(engine, &doc, &sheets, &media(width));
    Styled { doc, map }
}

fn style(doc: Document, css: &[&str]) -> Styled {
    style_with(&CssEngine::new(), doc, css, 800.0)
}

/// `<html><body>` + `inner` + close.
fn page(inner: impl FnOnce(DocBuilder) -> DocBuilder) -> Document {
    let b = DocBuilder::new("https://example.com/index.html")
        .open("html", &[("id", "html")])
        .open("head", &[("id", "head")])
        .open("title", &[("id", "title")])
        .text("T")
        .close()
        .close()
        .open("body", &[("id", "body")]);
    inner(b).close().close().finish()
}

/// A single element `<tag id=x attrs>` inside a `<div id=parent>`.
fn one(tag: &str, attrs: &[(&str, &str)], css: &str) -> Styled {
    let mut all = vec![("id", "x")];
    all.extend_from_slice(attrs);
    let doc = page(|b| {
        b.open("div", &[("id", "parent")])
            .open(tag, &all)
            .text("t")
            .close()
            .close()
    });
    style(doc, &[css])
}

fn px(v: f32) -> LengthPercentageAuto {
    LengthPercentageAuto::Px(v)
}

// ---------------------------------------------------------------------------
// Selector matching
// ---------------------------------------------------------------------------

fn selector_doc() -> Document {
    DocBuilder::new("https://example.com/")
        .open("html", &[("id", "html")])
        .open(
            "body",
            &[("id", "body"), ("class", "main"), ("lang", "en-US")],
        )
        .open(
            "div",
            &[
                ("id", "d1"),
                ("class", "a b"),
                ("data-x", "foo bar"),
                ("title", "Hello World"),
            ],
        )
        .open("p", &[("id", "p1"), ("class", "first")])
        .text("one")
        .close()
        .open("p", &[("id", "p2"), ("class", "second")])
        .close()
        .open("span", &[("id", "s1")])
        .close()
        .open("p", &[("id", "p3")])
        .close()
        .close()
        .open("ul", &[("id", "list")])
        .open("li", &[("id", "li1")])
        .close()
        .open("li", &[("id", "li2"), ("class", "odd")])
        .close()
        .open("li", &[("id", "li3")])
        .close()
        .open("li", &[("id", "li4"), ("class", "odd")])
        .close()
        .open("li", &[("id", "li5")])
        .close()
        .close()
        .open("a", &[("id", "link"), ("href", "/x")])
        .close()
        .open("a", &[("id", "anchor"), ("name", "top")])
        .close()
        .open("div", &[("id", "empty")])
        .close()
        .open(
            "input",
            &[("id", "cb"), ("type", "CheckBox"), ("checked", "")],
        )
        .close()
        .open("input", &[("id", "dis"), ("disabled", "")])
        .close()
        .open("section", &[("id", "sec")])
        .open("h2", &[("id", "h")])
        .close()
        .open("div", &[("id", "deep")])
        .open("div", &[("id", "deeper")])
        .open("em", &[("id", "em")])
        .close()
        .close()
        .close()
        .close()
        .close()
        .close()
        .finish()
}

#[test]
fn selector_matching_table() {
    let cases: &[(&str, &str, bool)] = &[
        ("p", "p1", true),
        ("P", "p1", true),
        ("div", "p1", false),
        ("*", "p1", true),
        ("*|p", "p1", true),
        ("#p1", "p1", true),
        ("#P1", "p1", false),
        (".first", "p1", true),
        (".a.b", "d1", true),
        (".a.c", "d1", false),
        ("div.a#d1", "d1", true),
        ("[data-x]", "d1", true),
        ("[DATA-X]", "d1", true),
        ("[data-x=\"foo bar\"]", "d1", true),
        ("[data-x~=bar]", "d1", true),
        ("[data-x~=ba]", "d1", false),
        ("[data-x^=fo]", "d1", true),
        ("[data-x$=ar]", "d1", true),
        ("[data-x*=\"o b\"]", "d1", true),
        ("[data-x=\"FOO BAR\"]", "d1", false),
        ("[data-x=\"FOO BAR\" i]", "d1", true),
        ("[lang|=en]", "body", true),
        ("[lang|=US]", "body", false),
        ("input[type=checkbox]", "cb", true),
        ("div p", "p1", true),
        ("div > p", "p1", true),
        ("body > p", "p1", false),
        ("body p", "p1", true),
        ("html div p", "p1", true),
        ("p + p", "p2", true),
        ("p + p", "p3", false),
        ("p ~ p", "p3", true),
        ("span + p", "p3", true),
        (".first ~ span", "s1", true),
        (".second + .first", "p1", false),
        (":root", "html", true),
        (":root", "body", false),
        ("li:first-child", "li1", true),
        ("li:first-child", "li2", false),
        ("li:last-child", "li5", true),
        ("em:only-child", "em", true),
        ("p:only-child", "p1", false),
        ("li:nth-child(2n)", "li2", true),
        ("li:nth-child(2n)", "li3", false),
        ("li:nth-child(odd)", "li3", true),
        ("li:nth-child(-n+2)", "li2", true),
        ("li:nth-child(-n+2)", "li3", false),
        ("li:nth-last-child(2)", "li4", true),
        ("li:nth-child(2 of .odd)", "li4", true),
        ("li:nth-child(1 of .odd)", "li4", false),
        ("p:first-of-type", "p1", true),
        ("p:last-of-type", "p3", true),
        ("span:only-of-type", "s1", true),
        ("p:nth-of-type(2)", "p2", true),
        ("p:nth-last-of-type(1)", "p3", true),
        (":not(p)", "s1", true),
        (":not(p)", "p1", false),
        ("p:not(.first, .second)", "p3", true),
        ("p:not(.first, .second)", "p2", false),
        (":is(span, em)", "s1", true),
        (":is(span, :bogus)", "s1", true),
        (":where(#d1) p", "p1", true),
        ("a:link", "link", true),
        ("a:link", "anchor", false),
        (":any-link", "link", true),
        ("a:visited", "link", false),
        ("a:hover", "link", false),
        ("p::before", "p1", false),
        (":empty", "empty", true),
        (":empty", "d1", false),
        (":checked", "cb", true),
        (":disabled", "dis", true),
        (":enabled", "cb", true),
        (":enabled", "dis", false),
        (":lang(en)", "p1", true),
        (":lang(fr)", "p1", false),
        ("section div em", "em", true),
        ("section > em", "em", false),
        ("#sec > div > div > em", "em", true),
        ("section > div em", "em", true),
        ("h2 + div > div > em", "em", true),
        ("h2 ~ em", "em", false),
        (".main #d1 > .first", "p1", true),
        ("ul li:nth-child(3)", "li3", true),
        ("ul > li.odd:last-of-type", "li4", false),
        (":popover-open", "cb", true),
        (":popover-open", "dis", false),
    ];
    assert!(cases.len() >= 40);
    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/").unwrap();
    let mut doc = selector_doc();
    // Form states come from flags set by the page (PLAN.md §9.2).
    let cb = find(&doc, "cb");
    doc.set_element_state(cb, ElementState::CHECKED, true);
    doc.set_element_state(cb, ElementState::POPOVER_OPEN, true);
    let dis = find(&doc, "dis");
    doc.set_element_state(dis, ElementState::DISABLED, true);
    for &(sel, id, expected) in cases {
        let sheet = engine.parse_stylesheet(&format!("{sel} {{ z-index: 7 }}"), &base, &[]);
        let map = compute(&engine, &doc, &[sheet], &media(800.0));
        let got = map.get(find(&doc, id)).unwrap().z_index == Some(7);
        assert_eq!(got, expected, "selector `{sel}` on #{id}");
    }
}

#[test]
fn fullscreen_pseudo_classes_follow_the_element_state() {
    use lumen_common::style::StyleEngine;
    let engine = CssEngine::new();
    let mut doc = selector_doc();
    let cb = find(&doc, "cb");
    assert!(!engine.matches(&doc, cb, ":fullscreen").unwrap());
    doc.set_element_state(cb, ElementState::FULLSCREEN, true);
    assert!(engine.matches(&doc, cb, ":fullscreen").unwrap());
    assert!(engine.matches(&doc, cb, ":-webkit-full-screen").unwrap());
}

#[test]
fn quirks_mode_class_matching_is_case_insensitive() {
    let mut doc = page(|b| b.open("p", &[("id", "x"), ("class", "Foo")]).close());
    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/").unwrap();
    let sheet = engine.parse_stylesheet(".foo { z-index: 1 }", &base, &[]);
    let map = compute(&engine, &doc, std::slice::from_ref(&sheet), &media(800.0));
    assert_eq!(map.get(find(&doc, "x")).unwrap().z_index, None);
    doc.quirks_mode = lumen_common::dom::QuirksMode::Quirks;
    let map = compute(&engine, &doc, &[sheet], &media(800.0));
    assert_eq!(map.get(find(&doc, "x")).unwrap().z_index, Some(1));
}

/// Atomic CSS (`.dir.atm_x`, a class on every element plus a rare one) and
/// descendant selectors keep matching exactly the elements they should
/// (the rule index buckets by the rarest class and rejects selectors whose
/// ancestor classes are missing), also in quirks mode.
#[test]
fn atomic_class_and_descendant_rules_match() {
    let mut doc = page(|b| {
        b.open("div", &[("id", "outer"), ("class", "dir Outer")])
            .open("section", &[("id", "mid"), ("class", "dir")])
            .open("p", &[("id", "x"), ("class", "dir atm_a")])
            .close()
            .open("p", &[("id", "w"), ("class", "w")])
            .close()
            .close()
            .close()
            .open("p", &[("id", "y"), ("class", "dir atm_a")])
            .close()
    });
    let css = ".dir.atm_a { z-index: 1 } .dir.atm_b { z-index: 2 } \
               .dir.mid { z-index: 3 } .Outer .atm_a { order: 4 } \
               .outer .atm_a { opacity: 0.5 } section > .atm_a { order: 5 } \
               .Outer > .atm_a { opacity: 0.25 } \
               section > .atm_a ~ .w { z-index: 7 } .Outer .atm_a + .w { order: 9 } \
               .nope > .atm_a ~ .w { opacity: 0.1 }";
    let s = style(doc.clone(), &[css]);
    for id in ["x", "y"] {
        assert_eq!(s.get(id).z_index, Some(1), "{id}");
    }
    assert_eq!(s.get("x").order, 4);
    assert_eq!(s.get("y").order, 0);
    assert_eq!(s.get("x").opacity, 1.0);
    assert_eq!(s.get("y").opacity, 1.0);
    // Ancestors past a sibling combinator (`.p > .a ~ .b`).
    assert_eq!(s.get("w").z_index, Some(7));
    assert_eq!(s.get("w").order, 9);
    assert_eq!(s.get("w").opacity, 1.0);
    doc.quirks_mode = lumen_common::dom::QuirksMode::Quirks;
    let s = style(doc, &[css]);
    assert_eq!(s.get("x").opacity, 0.5);
    assert_eq!(s.get("y").opacity, 1.0);
}

/// `stroke-width` from classes: lengths and unitless numbers, inherited.
#[test]
fn stroke_width_cascades_and_inherits() {
    let doc = page(|b| {
        b.open("div", &[("id", "g"), ("class", "g")])
            .open("span", &[("id", "child")])
            .close()
            .open("span", &[("id", "own"), ("class", "n")])
            .close()
            .close()
            .open("p", &[("id", "none")])
            .close()
    });
    let s = style(
        doc,
        &[".g { stroke-width: 0.094px } .n { stroke-width: 2 }"],
    );
    assert_eq!(s.get("g").stroke_width, Some(0.094));
    assert_eq!(s.get("child").stroke_width, Some(0.094));
    assert_eq!(s.get("own").stroke_width, Some(2.0));
    assert_eq!(s.get("none").stroke_width, None);
}

/// `contain`, the specified `color-scheme` and template line names are
/// kept for `getComputedStyle`; `color-scheme` inherits, `contain` does not.
#[test]
fn contain_color_scheme_and_line_names_are_kept() {
    use lumen_common::style::{ColorSchemeSpec as S, Contain as C};
    let s = one(
        "div",
        &[],
        "#parent { color-scheme: dark light only; contain: layout paint;
                   display: grid; grid-template-columns: [a] 10px [b c] 1fr;
                   grid-template-rows: repeat(2, [r] 5px) }
         #x { contain: strict }",
    );
    let p = s.get("parent");
    assert_eq!(p.contain, C(C::LAYOUT | C::PAINT));
    assert_eq!(
        p.color_scheme_spec,
        S(S::LIGHT | S::DARK | S::ONLY | S::DARK_FIRST)
    );
    let names = p.grid_template_line_names.as_deref().expect("line names");
    let cols: Vec<(&str, i16)> = names.columns.iter().map(|(n, l)| (&**n, *l)).collect();
    assert_eq!(cols, [("a", 1), ("b", 2), ("c", 2)]);
    let rows: Vec<(&str, i16)> = names.rows.iter().map(|(n, l)| (&**n, *l)).collect();
    assert_eq!(rows, [("r", 1), ("r", 2)]);
    let x = s.get("x");
    assert_eq!(x.contain, C(C::STRICT));
    assert_eq!(x.color_scheme_spec, p.color_scheme_spec);
    assert_eq!(x.grid_template_line_names, None);
}

/// `border-image` and its longhands compute; `border` resets them.
#[test]
fn border_image_shorthand_and_longhands() {
    use lumen_common::style::{BorderImageLength as B, BorderImageSource, LengthPercentage as LP};
    let doc = page(|b| {
        ["short", "long", "reset", "plain"]
            .into_iter()
            .fold(b, |b, id| {
                b.open("div", &[("id", id), ("class", id)]).close()
            })
    });
    let s = style(
        doc,
        &[
            ".short { border-image: linear-gradient(red, blue) 0 128 0 0 fill / 2 / 3px stretch } \
           .long { border-image-source: url(frame.png); border-image-slice: 30%; \
                   border-image-width: auto 10px; border-image-outset: 1 } \
           .reset { border-image: url(a.png) 10; border: 1px solid }",
        ],
    );
    let short = s.get("short").border_image.clone().expect("short");
    assert!(matches!(short.source, Some(BorderImageSource::Gradient(_))));
    assert_eq!(
        short.slice,
        [
            B::Number(0.0),
            B::Number(128.0),
            B::Number(0.0),
            B::Number(0.0)
        ]
    );
    assert!(short.fill);
    assert_eq!(short.width, [B::Number(2.0); 4]);
    assert_eq!(short.outset, [B::Length(LP::Px(3.0)); 4]);
    let long = s.get("long").border_image.clone().expect("long");
    match &long.source {
        Some(BorderImageSource::Url(u, _)) => {
            assert_eq!(u.as_str(), "https://example.com/css/frame.png")
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(long.slice, [B::Length(LP::Percent(0.3)); 4]);
    assert_eq!(
        long.width,
        [
            B::Auto,
            B::Length(LP::Px(10.0)),
            B::Auto,
            B::Length(LP::Px(10.0))
        ]
    );
    assert_eq!(long.outset, [B::Number(1.0); 4]);
    assert!(
        s.get("reset")
            .border_image
            .as_ref()
            .is_none_or(|b| b.source.is_none())
    );
    assert!(s.get("plain").border_image.is_none());
}

/// `scrollbar-width`, and the hiding forms of `::-webkit-scrollbar`
/// (`display: none`, a zero width or height) as the same thing; other
/// scrollbar styling leaves the scrollbars alone and styles nothing else.
#[test]
fn hidden_webkit_scrollbars_mean_scrollbar_width_none() {
    use lumen_common::style::ScrollbarWidth;
    let doc = page(|b| {
        ["sw", "wk", "zero", "styled", "plain"]
            .into_iter()
            .fold(b, |b, id| {
                b.open("div", &[("id", id), ("class", id)]).close()
            })
    });
    let s = style(
        doc,
        &[".sw { scrollbar-width: none } \
           .wk::-webkit-scrollbar { display: none } \
           .zero::-webkit-scrollbar { width: 0; background: transparent } \
           .styled::-webkit-scrollbar { width: 8px; display: block } \
           .styled::-webkit-scrollbar-thumb { display: none }"],
    );
    assert_eq!(s.get("sw").scrollbar_width, ScrollbarWidth::None);
    assert_eq!(s.get("wk").scrollbar_width, ScrollbarWidth::None);
    assert_eq!(s.get("zero").scrollbar_width, ScrollbarWidth::None);
    assert_eq!(s.get("styled").scrollbar_width, ScrollbarWidth::Auto);
    assert_eq!(s.get("styled").display, s.get("plain").display);
    assert_eq!(s.get("plain").scrollbar_width, ScrollbarWidth::Auto);
}

/// `visible` beside a scrolling axis computes to `auto`, as in Chrome;
/// `clip` stays (`overflow-x: scroll; overflow-y: clip` is "scroll clip").
#[test]
fn visible_overflow_beside_a_scrolling_axis_computes_to_auto() {
    use lumen_common::style::Overflow;
    let doc = page(|b| {
        ["x", "y", "clip", "both"].into_iter().fold(b, |b, id| {
            b.open("div", &[("id", id), ("class", id)]).close()
        })
    });
    let s = style(
        doc,
        &[".x { overflow-x: hidden } .y { overflow-y: scroll } \
           .clip { overflow-x: scroll; overflow-y: clip } .both { overflow: visible clip }"],
    );
    let pair = |id| (s.get(id).overflow_x, s.get(id).overflow_y);
    assert_eq!(pair("x"), (Overflow::Hidden, Overflow::Auto));
    assert_eq!(pair("y"), (Overflow::Auto, Overflow::Scroll));
    assert_eq!(pair("clip"), (Overflow::Scroll, Overflow::Clip));
    assert_eq!(pair("both"), (Overflow::Visible, Overflow::Clip));
}

// ---------------------------------------------------------------------------
// Cascade
// ---------------------------------------------------------------------------

/// Elements inside `display: none` have no style in the map, but the engine
/// computes one on demand (`getComputedStyle`), inheriting through the
/// unstyled ancestors, without touching the map.
#[test]
fn undisplayed_elements_get_styles_on_demand() {
    let engine = CssEngine::new();
    let doc = page(|b| {
        b.open("div", &[("id", "hidden")])
            .open("section", &[("id", "mid")])
            .open("p", &[("id", "leaf")])
            .text("t")
            .close()
            .close()
            .close()
    });
    let css = "#hidden { display: none; color: rgb(255, 0, 0) } #mid { font-size: 20px } \
               p { color: blue; margin-top: 2em }";
    let mut s = style_with(&engine, doc, &[css], 800.0);
    let (mid, leaf) = (s.node("mid"), s.node("leaf"));
    assert!(s.map.get(mid).is_none() && s.map.get(leaf).is_none());
    let base = Url::parse("https://example.com/css/site.css").unwrap();
    let sheets = vec![engine.parse_stylesheet(css, &base, &[])];
    let m = media(800.0);
    let input = StyleInput {
        document: &s.doc,
        author_sheets: &sheets,
        scoped_sheets: &[],
        container_sizes: &NO_SIZES,
        media: &m,
        text: &FixedWidthText,
    };
    let leaf_style = engine
        .undisplayed_style(&input, &mut s.map, leaf)
        .expect("leaf style");
    assert_eq!(leaf_style.color, BLUE);
    assert_eq!(leaf_style.font_size, 20.0);
    assert_eq!(leaf_style.margin.top, px(40.0));
    assert_eq!(leaf_style.display, Display::Block);
    let mid_style = engine
        .undisplayed_style(&input, &mut s.map, mid)
        .expect("mid style");
    assert_eq!(mid_style.color, RED);
    assert!(s.map.get(leaf).is_none(), "the map is left as it was");
}

#[test]
fn specificity_order_and_important() {
    let s = one(
        "p",
        &[("class", "c")],
        "#x { color: red } .c { color: blue }",
    );
    assert_eq!(s.get("x").color, RED, "id beats class");
    let s = one(
        "p",
        &[("class", "c")],
        ".c { color: red } .c { color: blue }",
    );
    assert_eq!(s.get("x").color, BLUE, "later wins");
    let s = one(
        "p",
        &[("class", "c")],
        "p.c { color: red } .c { color: blue }",
    );
    assert_eq!(
        s.get("x").color,
        RED,
        "more specific wins regardless of order"
    );
    let s = one(
        "p",
        &[("class", "c")],
        "p { color: red !important } #x { color: blue }",
    );
    assert_eq!(s.get("x").color, RED, "!important beats specificity");
    let s = style(
        page(|b| b.open("p", &[("id", "x")]).close()),
        &[
            "p { color: red !important }",
            "p { color: blue !important }",
        ],
    );
    assert_eq!(s.get("x").color, BLUE, "later sheet wins among important");
}

#[test]
fn inline_style_cascade() {
    let s = one(
        "p",
        &[("style", "color: green; margin-left: 3px")],
        "#x { color: red; margin-left: 9px }",
    );
    assert_eq!(s.get("x").color, GREEN);
    assert_eq!(s.get("x").margin.left, px(3.0));
    let s = one(
        "p",
        &[("style", "color: green")],
        "#x { color: red !important }",
    );
    assert_eq!(
        s.get("x").color,
        RED,
        "author !important beats inline normal"
    );
    let s = one(
        "p",
        &[("style", "color: green !important")],
        "#x { color: red !important }",
    );
    assert_eq!(s.get("x").color, GREEN, "inline !important wins");
}

#[test]
fn ua_important_beats_author_important() {
    let s = one(
        "input",
        &[("type", "hidden")],
        "input { display: block !important }",
    );
    assert_eq!(s.get("x").display, Display::None);
}

#[test]
fn css_wide_keywords() {
    let s = one("h1", &[], "h1 { font-size: 10px } h1 { font-size: revert }");
    assert_eq!(s.get("x").font_size, 32.0, "revert → UA value");
    let s = one("div", &[], "div { display: revert }");
    assert_eq!(s.get("x").display, Display::Block);
    let s = one("span", &[], "span { display: revert }");
    assert_eq!(s.get("x").display, Display::Inline, "no UA rule → unset");
    let s = one(
        "p",
        &[],
        "#parent { border: 4px solid red; color: blue; margin-left: 7px } #x { border-top: inherit; margin-left: inherit; color: initial; }",
    );
    let x = s.get("x");
    assert_eq!(x.border_width.top, 4.0);
    assert_eq!(x.border_style.top, BorderStyle::Solid);
    assert_eq!(x.border_color.top, RED);
    assert_eq!(x.margin.left, px(7.0));
    assert_eq!(x.color, Color::BLACK);
    let s = one(
        "p",
        &[],
        "#parent { color: blue; padding-left: 5px } #x { color: unset; padding-left: unset; margin-top: unset }",
    );
    let x = s.get("x");
    assert_eq!(x.color, BLUE, "unset inherits inherited properties");
    assert_eq!(x.padding.left, LengthPercentage::ZERO);
    assert_eq!(
        x.margin.top,
        LengthPercentageAuto::ZERO,
        "unset beats UA p margin"
    );
}

#[test]
fn invalid_declarations_are_dropped_individually() {
    let s = one(
        "p",
        &[],
        "p { color: red; width: bogus; height: 10px; margin: 1px 2px 3px 4px 5px; padding-top: 3px; colr: blue; font-size: -3px }",
    );
    let x = s.get("x");
    assert_eq!(x.color, RED);
    assert_eq!(x.width, LengthPercentageAuto::Auto);
    assert_eq!(x.height, px(10.0));
    assert_eq!(
        x.margin.top,
        px(16.0),
        "invalid margin shorthand keeps UA 1em"
    );
    assert_eq!(x.padding.top, LengthPercentage::Px(3.0));
    assert_eq!(x.font_size, 16.0);
}

#[test]
fn whole_rule_dropped_on_invalid_selector() {
    let s = one(
        "p",
        &[],
        "p, p:unknown { color: red } p { margin-left: 2px }",
    );
    assert_eq!(s.get("x").color, Color::BLACK);
    assert_eq!(s.get("x").margin.left, px(2.0));
}

// ---------------------------------------------------------------------------
// Inheritance and units
// ---------------------------------------------------------------------------

/// `pointer-events` parses `none`, the SVG keywords,
/// inherits, and ignores unknown values.
#[test]
fn pointer_events_parse_and_inherit() {
    let s = one("span", &[], "#parent { pointer-events: none }");
    assert_eq!(s.get("parent").pointer_events, PointerEvents::None);
    assert_eq!(s.get("x").pointer_events, PointerEvents::None, "inherited");
    let s = one(
        "span",
        &[],
        "#parent { pointer-events: none } #x { pointer-events: visiblePainted }",
    );
    assert_eq!(s.get("x").pointer_events, PointerEvents::VisiblePainted);
    let s = one(
        "span",
        &[],
        "#x { pointer-events: none; pointer-events: bogus }",
    );
    assert_eq!(s.get("x").pointer_events, PointerEvents::None);
}

#[test]
fn inheritance_and_em_chains() {
    let doc = page(|b| {
        b.open("div", &[("id", "d")])
            .open("p", &[("id", "p")])
            .open("span", &[("id", "s")])
            .text("x")
            .close()
            .close()
            .close()
    });
    let s = style(
        doc,
        &[
            "html { font-size: 10px } body { font-size: 20px; color: red } div { font-size: 1.5em; line-height: 1.5 } \
           p { font-size: 2em; margin-top: 1em; padding-left: 2rem; text-indent: 1ex } span { font-size: 50% }",
        ],
    );
    assert_eq!(s.get("body").font_size, 20.0);
    assert_eq!(s.get("d").font_size, 30.0);
    let p = s.get("p");
    assert_eq!(p.font_size, 60.0);
    assert_eq!(
        p.margin.top,
        px(60.0),
        "em on non-font properties uses own font-size"
    );
    assert_eq!(
        p.padding.left,
        LengthPercentage::Px(20.0),
        "rem uses root font-size"
    );
    assert_eq!(p.text_indent, LengthPercentage::Px(30.0));
    assert_eq!(p.color, RED, "color inherits");
    assert_eq!(
        p.line_height,
        LineHeight::Number(1.5),
        "unitless line-height inherits as number"
    );
    assert_eq!(s.get("s").font_size, 30.0);
    assert_eq!(s.get("s").color, RED);
    assert_eq!(
        s.get("d").margin.top,
        LengthPercentageAuto::ZERO,
        "margin does not inherit"
    );

    let doc = page(|b| {
        b.open("div", &[("id", "d")])
            .open("p", &[("id", "p")])
            .close()
            .close()
    });
    let s = style(
        doc,
        &["div { font-size: 20px; line-height: 150% } p { font-size: 10px }"],
    );
    assert_eq!(s.get("d").line_height, LineHeight::Px(30.0));
    assert_eq!(
        s.get("p").line_height,
        LineHeight::Px(30.0),
        "percent line-height inherits as px"
    );
}

#[test]
fn units() {
    let s = style_with(
        &CssEngine::new(),
        page(|b| b.open("div", &[("id", "x")]).close()),
        &[
            "div { width: 50vw; height: 10vh; min-width: 1in; max-width: 72pt; margin: 1cm 10mm 1pc 2vmin; font-size: 12pt; min-height: 2ch }",
        ],
        1000.0,
    );
    let x = s.get("x");
    assert_eq!(x.width, px(500.0));
    assert_eq!(x.height, px(60.0));
    assert_eq!(x.min_width, px(96.0));
    assert_eq!(x.max_width, px(96.0));
    assert_eq!(x.font_size, 16.0);
    assert_eq!(x.min_height, px(16.0), "ch ≈ 0.5em");
    let cm = 96.0 / 2.54;
    assert!(matches!(x.margin.top, LengthPercentageAuto::Px(v) if (v - cm).abs() < 1e-3));
    assert!(matches!(x.margin.right, LengthPercentageAuto::Px(v) if (v - cm).abs() < 1e-3));
    assert_eq!(x.margin.bottom, px(16.0));
    assert_eq!(x.margin.left, px(12.0));
}

#[test]
fn root_rem_all_and_vendor_prefixes() {
    let doc = page(|b| {
        b.open("p", &[("id", "x")])
            .close()
            .open("p", &[("id", "y")])
            .close()
    });
    let s = style(
        doc,
        &[
            "html { font-size: 10px; padding-left: 2rem } #x { color: red; all: unset } #y { -webkit-flex-grow: 2; -webkit-border-radius: 3px; -moz-border-radius: 4px; -webkit-bogus: 1 }",
        ],
    );
    assert_eq!(
        s.get("html").padding.left,
        LengthPercentage::Px(20.0),
        "rem on the root uses its own font-size"
    );
    let x = s.get("x");
    assert_eq!(x.display, Display::Inline, "all: unset resets UA display");
    assert_eq!(x.margin.top, LengthPercentageAuto::ZERO);
    assert_eq!(x.color, Color::BLACK, "all: unset inherits color");
    let y = s.get("y");
    assert_eq!(y.flex_grow, 2.0);
    assert_eq!(y.border_radius, [CornerRadius::px(3.0); 4]);
}

/// Typed arithmetic: a length divided by a length is a number (fluid type
/// scales: anthropic.com's headings fell back to the inherited 16px).
#[test]
fn calc_length_over_length_is_a_number() {
    // 800 px viewport: 20 + 2 × 410 / 1530 (lengths multiply before the
    // length divisor, and through `var()`).
    let fluid = 20.0 + 2.0 * 410.0 / 1530.0;
    for css in [
        "div { font-size: clamp(20px, 20px + 2px * (100vw - 390px) / (1920px - 390px), 22px) }",
        "div { --lo: 20px; --hi: 22px; font-size: clamp(var(--lo), var(--lo) + (var(--hi) - var(--lo)) * (100vw - 390px) / (1920px - 390px), var(--hi)) }",
    ] {
        let size = one("div", &[], css).get("x").font_size;
        assert!((size - fluid).abs() < 0.01, "{css}: {size}");
    }
    let s = one(
        "div",
        &[],
        "div { font-size: calc(10px * (100vw / 400px)); width: calc(100px * (50px / 25px)) }",
    );
    assert_eq!(s.get("x").font_size, 20.0);
    assert_eq!(s.get("x").width, px(200.0));
    for invalid in ["calc(2 / 4px)", "calc(2px * 3px)", "calc(1px / 2px / 3px)"] {
        let s = one("div", &[], &format!("div {{ width: {invalid} }}"));
        assert_eq!(s.get("x").width, LengthPercentageAuto::Auto, "{invalid}");
    }
}

#[test]
fn calc_values() {
    let s = one(
        "div",
        &[],
        "div { font-size: 10px; width: calc(10px + 2em); height: calc(50%); padding-left: calc(2 * (1rem - 4px)); \
         margin-left: calc(100% - 80px); max-width: min(50%, 300px); min-width: max(10px, 3em); line-height: calc(1 + 0.5); \
         font-weight: calc(300 + 400) }",
    );
    let x = s.get("x");
    assert_eq!(x.width, px(30.0));
    assert_eq!(x.height, LengthPercentageAuto::Percent(0.5));
    assert_eq!(x.padding.left, LengthPercentage::Px(24.0));
    assert_eq!(
        x.margin.left,
        LengthPercentageAuto::Calc(CalcLength::linear(-80.0, 1.0)),
        "mixed px/% kept as CalcLength"
    );
    assert_eq!(
        x.max_width,
        LengthPercentageAuto::Calc(CalcLength {
            px: 0.0,
            percent: 0.5,
            min_px: f32::NEG_INFINITY,
            max_px: 300.0
        }),
        "min(%, px) → upper clamp"
    );
    assert_eq!(x.min_width, px(30.0));
    assert_eq!(x.line_height, LineHeight::Number(1.5));
    assert_eq!(x.font_weight, FontWeight(700));
}

#[test]
fn colors() {
    let s = one(
        "div",
        &[],
        "div { color: rgb(10 20 30 / 50%); background-color: hsl(120deg, 100%, 25%); border: 1px solid; \
         border-left-color: #0f08; text-decoration: underline currentColor }",
    );
    let x = s.get("x");
    assert_eq!(x.color, Color::rgba(10, 20, 30, 128));
    assert_eq!(x.background_color, Color::rgb(0, 128, 0));
    assert_eq!(
        x.border_color.top, x.color,
        "border-color defaults to currentColor"
    );
    assert_eq!(x.border_color.left, Color::rgba(0, 255, 0, 0x88));
    assert_eq!(x.text_decoration_color, x.color);
    let s = one(
        "div",
        &[],
        "#parent { color: blue } div { color: currentColor; background-color: currentcolor }",
    );
    assert_eq!(s.get("x").color, BLUE);
    assert_eq!(s.get("x").background_color, BLUE);
}

#[test]
fn font_weight_and_families() {
    let doc = page(|b| {
        b.open("b", &[("id", "b")])
            .open("strong", &[("id", "strong")])
            .open("span", &[("id", "light"), ("class", "l")])
            .close()
            .close()
            .close()
    });
    let s = style(
        doc,
        &[
            ".l { font-weight: lighter; font-family: 'Helvetica Neue', Open Sans, monospace, sans-serif; font-style: oblique 10deg }",
        ],
    );
    assert_eq!(s.get("b").font_weight, FontWeight::BOLD);
    assert_eq!(
        s.get("strong").font_weight,
        FontWeight(900),
        "bolder of 700"
    );
    let l = s.get("light");
    assert_eq!(l.font_weight, FontWeight(700), "lighter of 900");
    assert_eq!(
        &*l.font_family,
        &[
            FontFamily::Named("Helvetica Neue".into()),
            FontFamily::Named("Open Sans".into()),
            FontFamily::Monospace,
            FontFamily::SansSerif,
        ]
    );
    assert_eq!(l.font_style, FontStyle::Oblique);
    assert!(
        Arc::ptr_eq(&s.get("b").font_family, &s.get("body").font_family),
        "family list shared"
    );
}

// ---------------------------------------------------------------------------
// UA stylesheet
// ---------------------------------------------------------------------------

#[test]
fn ua_defaults() {
    let doc = page(|b| {
        b.open("h1", &[("id", "h1")])
            .text("Title")
            .close()
            .open("a", &[("id", "a"), ("href", "/x")])
            .open("span", &[("id", "in-a")])
            .text("link")
            .close()
            .close()
            .open("ul", &[("id", "ul")])
            .open("li", &[("id", "li")])
            .open("ol", &[("id", "ol")])
            .open("li", &[("id", "li2")])
            .close()
            .close()
            .close()
            .close()
            .open("pre", &[("id", "pre")])
            .close()
            .open("table", &[("id", "table")])
            .open("tbody", &[])
            .open("tr", &[])
            .open("th", &[("id", "th")])
            .close()
            .close()
            .close()
            .close()
            .open("p", &[("id", "p"), ("hidden", "")])
            .close()
            .open("em", &[("id", "em")])
            .close()
            .open("hr", &[("id", "hr")])
            .close()
    });
    let s = style(doc, &[]);
    let h1 = s.get("h1");
    assert_eq!(h1.display, Display::Block);
    assert_eq!(h1.font_size, 32.0);
    assert_eq!(h1.font_weight, FontWeight::BOLD);
    assert!(matches!(h1.margin.top, LengthPercentageAuto::Px(v) if (v - 21.44).abs() < 1e-3));
    let a = s.get("a");
    assert_eq!(a.color, Color::rgb(0, 0, 0xEE));
    assert!(a.text_decoration_line.underline);
    assert_eq!(a.cursor, Cursor::Pointer);
    let inner = s.get("in-a");
    assert!(inner.text_decoration_line.is_none(), "not inherited");
    let drawn = inner.decorations.as_deref().expect("propagated");
    assert!(drawn.len() == 1 && drawn[0].line.underline);
    assert_eq!(drawn[0].color, Color::rgb(0, 0, 0xEE));
    assert_eq!(s.get("head").display, Display::None);
    assert!(
        s.map.get(s.node("title")).is_none(),
        "descendant of display:none has no style"
    );
    assert_eq!(s.get("html").display, Display::Block);
    assert_eq!(s.get("body").margin, Edges::all(px(8.0)));
    assert_eq!(s.get("ul").padding.left, LengthPercentage::Px(40.0));
    assert_eq!(s.get("ul").margin.top, px(16.0));
    assert_eq!(s.get("li").display, Display::ListItem);
    assert_eq!(s.get("li").list_style_type, ListStyleType::Disc);
    assert_eq!(s.get("ol").list_style_type, ListStyleType::Decimal);
    assert_eq!(
        s.get("ol").margin.top,
        LengthPercentageAuto::ZERO,
        "nested lists have no margin"
    );
    assert_eq!(s.get("pre").white_space, WhiteSpace::Pre);
    assert_eq!(&*s.get("pre").font_family, &[FontFamily::Monospace]);
    assert_eq!(s.get("table").display, Display::Table);
    assert_eq!(s.get("th").display, Display::TableCell);
    assert_eq!(s.get("th").text_align, TextAlign::Center);
    assert_eq!(s.get("th").font_weight, FontWeight::BOLD);
    assert_eq!(s.get("p").display, Display::None, "[hidden]");
    assert_eq!(s.get("em").font_style, FontStyle::Italic);
    let hr = s.get("hr");
    assert_eq!(hr.border_width, Edges::all(1.0));
    assert_eq!(hr.border_style, Edges::all(BorderStyle::Inset));
    assert_eq!(hr.border_color.top, Color::rgb(128, 128, 128));
    assert_eq!(hr.margin.left, LengthPercentageAuto::Auto);
}

#[test]
fn style_map_invariant() {
    let doc = page(|b| {
        b.open("div", &[("id", "none"), ("style", "display: none")])
            .open("p", &[("id", "hidden-child")])
            .text("x")
            .close()
            .close()
            .open("p", &[("id", "shown")])
            .text("y")
            .close()
    });
    let s = style(doc, &[]);
    assert_eq!(
        s.get("none").display,
        Display::None,
        "display:none element itself has a style"
    );
    assert!(s.map.get(s.node("hidden-child")).is_none());
    let shown = s.node("shown");
    let text = s.doc.children(shown).next().unwrap();
    assert!(s.map.get(text).is_none(), "text nodes have no own style");
    assert!(Arc::ptr_eq(
        s.map.style_for(&s.doc, text).unwrap(),
        s.get("shown")
    ));
    assert!(s.map.get(NodeId::ROOT).is_none());
    assert_eq!(s.map.len(), s.doc.len());
}

// ---------------------------------------------------------------------------
// Custom properties
// ---------------------------------------------------------------------------

#[test]
fn custom_properties_and_var() {
    let doc = page(|b| {
        b.open("div", &[("id", "d")])
            .open("p", &[("id", "p")])
            .text("x")
            .close()
            .open("p", &[("id", "q"), ("class", "q")])
            .text("x")
            .close()
            .close()
    });
    let s = style(
        doc,
        &[
            ":root { --main: red; --pad: 4px; --Case: blue; --w: 10px } \
           div { --inner: var(--main); color: green } \
           #p { color: var(--inner); padding: var(--pad) calc(var(--pad) * 2); width: calc(var(--w) * 3); \
                background-color: var(--missing, var(--also-missing, rgb(0 0 255))); border-top-color: var(--case, red) } \
           .q { color: var(--missing); margin-left: 5px; margin-left: var(--missing); text-align: var(--Case, left) }",
        ],
    );
    let p = s.get("p");
    assert_eq!(p.color, RED, "var through inherited custom property");
    assert_eq!(p.padding.top, LengthPercentage::Px(4.0));
    assert_eq!(p.padding.right, LengthPercentage::Px(8.0));
    assert_eq!(p.padding.left, LengthPercentage::Px(8.0));
    assert_eq!(p.width, px(30.0));
    assert_eq!(p.background_color, BLUE, "nested fallbacks");
    assert_eq!(
        p.border_color.top, RED,
        "custom property names are case-sensitive"
    );
    let q = s.get("q");
    assert_eq!(
        q.color, GREEN,
        "invalid at computed time → inherit for inherited props"
    );
    assert_eq!(
        q.margin.left,
        LengthPercentageAuto::ZERO,
        "invalid at computed time → initial"
    );
    assert_eq!(
        q.text_align,
        TextAlign::Start,
        "--Case=blue is not a text-align: unset"
    );
}

#[test]
fn var_cycles() {
    let s = one(
        "p",
        &[],
        "p { --a: var(--b); --b: var(--a); --c: var(--c); --d: 3px; --e: var(--d); \
           color: var(--a, green); background-color: var(--c, blue); margin-left: var(--e) }",
    );
    let x = s.get("x");
    assert_eq!(x.color, GREEN);
    assert_eq!(x.background_color, BLUE);
    assert_eq!(x.margin.left, px(3.0));
}

#[test]
fn var_in_shorthands_and_wide_custom() {
    let s = one(
        "p",
        &[],
        "#parent { --b: 2px dashed; --gone: 1px } p { --gone: initial; border: var(--b) red; margin: var(--gone, 9px) 0 }",
    );
    let x = s.get("x");
    assert_eq!(x.border_width, Edges::all(2.0));
    assert_eq!(x.border_style, Edges::all(BorderStyle::Dashed));
    assert_eq!(x.border_color, Edges::all(RED));
    assert_eq!(x.margin.top, px(9.0));
    assert_eq!(x.margin.left, LengthPercentageAuto::ZERO);
}

// ---------------------------------------------------------------------------
// Media queries
// ---------------------------------------------------------------------------

#[test]
fn media_query_toggles_with_viewport() {
    let engine = CssEngine::new();
    let css = &[
        "p { color: red } @media (max-width: 600px) { p { color: blue } } @media print { p { color: green } } \
                 @media screen and (min-width: 700px) { p { margin-left: 1px } }",
    ];
    let narrow = style_with(
        &engine,
        page(|b| b.open("p", &[("id", "x")]).close()),
        css,
        500.0,
    );
    assert_eq!(narrow.get("x").color, BLUE);
    assert_eq!(narrow.get("x").margin.left, LengthPercentageAuto::ZERO);
    let wide = style_with(
        &engine,
        page(|b| b.open("p", &[("id", "x")]).close()),
        css,
        800.0,
    );
    assert_eq!(wide.get("x").color, RED);
    assert_eq!(wide.get("x").margin.left, px(1.0));
}

#[test]
fn supports_and_layers() {
    let s = one(
        "p",
        &[],
        "@supports (display: grid) { p { color: red } } @supports (display: nonsense) { p { color: blue } } \
         @layer base { p { margin-left: 3px } } @font-face { font-family: X; src: url(x.woff) } p { z-index: 2 }",
    );
    assert_eq!(s.get("x").color, RED);
    assert_eq!(s.get("x").margin.left, px(3.0));
    assert_eq!(s.get("x").z_index, Some(2));
}

#[test]
fn import_urls_are_reported() {
    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/css/site.css").unwrap();
    let sheet = engine.parse_stylesheet(
        "@import url(\"reset.css\"); @import '/print.css' print; p { color: red }",
        &base,
        &[],
    );
    let urls: Vec<String> = sheet.imports().iter().map(|i| i.url.to_string()).collect();
    assert_eq!(
        urls,
        [
            "https://example.com/css/reset.css",
            "https://example.com/print.css"
        ]
    );
    let media: Vec<Option<String>> = sheet.imports().into_iter().map(|i| i.media).collect();
    assert_eq!(media, [None, Some("print".to_owned())]);
    assert_eq!(sheet.origin(), lumen_common::style::StyleOrigin::Author);
}

// ---------------------------------------------------------------------------
// Shorthands
// ---------------------------------------------------------------------------

#[test]
fn box_shorthands() {
    let s = one(
        "div",
        &[],
        "div { margin: 1px 2px 3px; padding: 5% 6px; inset: 1px auto; border-width: 1px 2px; border-style: solid none; \
         border-radius: 3px 50%; position: relative; margin-inline: auto }",
    );
    let x = s.get("x");
    assert_eq!(
        x.margin,
        Edges::new(
            px(1.0),
            LengthPercentageAuto::Auto,
            px(3.0),
            LengthPercentageAuto::Auto
        )
    );
    assert_eq!(
        x.padding,
        Edges::new(
            LengthPercentage::Percent(0.05),
            LengthPercentage::Px(6.0),
            LengthPercentage::Percent(0.05),
            LengthPercentage::Px(6.0)
        )
    );
    assert_eq!(
        x.inset,
        Edges::new(
            px(1.0),
            LengthPercentageAuto::Auto,
            px(1.0),
            LengthPercentageAuto::Auto
        )
    );
    assert_eq!(
        x.border_width,
        Edges::new(1.0, 0.0, 1.0, 0.0),
        "width zeroed where style is none"
    );
    assert_eq!(x.border_radius[0], CornerRadius::px(3.0));
    assert_eq!(
        x.border_radius[1],
        CornerRadius {
            x: LengthPercentage::Percent(0.5),
            y: LengthPercentage::Percent(0.5)
        },
        "percentages are kept for the painter"
    );
}

#[test]
fn border_shorthands() {
    let s = one(
        "div",
        &[],
        "div { border: 5px; border-top: 2px dotted green; border-left: thick double }",
    );
    let x = s.get("x");
    assert_eq!(
        x.border_width,
        Edges::new(2.0, 0.0, 0.0, 5.0),
        "no style → 0; thick = 5"
    );
    assert_eq!(
        x.border_style,
        Edges::new(
            BorderStyle::Dotted,
            BorderStyle::None,
            BorderStyle::None,
            BorderStyle::Double
        )
    );
    assert_eq!(x.border_color.top, GREEN);
    assert_eq!(x.border_color.left, Color::BLACK);
    let s = one("div", &[], "div { border-style: solid }");
    assert_eq!(
        s.get("x").border_width,
        Edges::all(3.0),
        "medium initial width"
    );
    let s = one(
        "div",
        &[("style", "width: 40px; height: 40px; border-radius: 50%")],
        "",
    );
    assert_eq!(
        s.get("x").border_radius,
        [CornerRadius {
            x: LengthPercentage::Percent(0.5),
            y: LengthPercentage::Percent(0.5)
        }; 4]
    );
}

#[test]
fn font_shorthand() {
    let s = one(
        "p",
        &[],
        "#parent { font-size: 20px } p { font-weight: 100; font: italic bold 1.5em/2 \"Fira Sans\", serif }",
    );
    let x = s.get("x");
    assert_eq!(x.font_style, FontStyle::Italic);
    assert_eq!(x.font_weight, FontWeight::BOLD);
    assert_eq!(x.font_size, 30.0);
    assert_eq!(x.line_height, LineHeight::Number(2.0));
    assert_eq!(
        &*x.font_family,
        &[FontFamily::Named("Fira Sans".into()), FontFamily::Serif]
    );
    let s = one("p", &[], "p { line-height: 3; font: 12px monospace }");
    assert_eq!(
        s.get("x").line_height,
        LineHeight::Normal,
        "font resets line-height"
    );
    assert_eq!(s.get("x").font_weight, FontWeight::NORMAL);
}

#[test]
fn flex_and_grid_shorthands() {
    let doc = page(|b| {
        b.open("div", &[("id", "c")])
            .open("span", &[("id", "i1")])
            .close()
            .open("span", &[("id", "i2")])
            .close()
            .open("span", &[("id", "i3")])
            .close()
            .close()
            .open("div", &[("id", "g")])
            .open("span", &[("id", "gi")])
            .close()
            .close()
    });
    let s = style(
        doc,
        &[
            "#c { display: flex; flex-flow: column wrap; gap: 4px 2%; place-content: center space-between; align-items: baseline } \
           #i1 { flex: 1 } #i2 { flex: none; align-self: flex-end; order: -1 } #i3 { flex: 2 3 10px } \
           #g { display: grid; grid-template-columns: 100px repeat(2, 1fr minmax(10px, auto)) 20%; grid-template-rows: auto min-content } \
           #gi { grid-area: 2 / span 2 / auto / -1; justify-self: center }",
        ],
    );
    let c = s.get("c");
    assert_eq!(c.display, Display::Flex);
    assert_eq!(c.flex_direction, lumen_common::style::FlexDirection::Column);
    assert_eq!(c.flex_wrap, lumen_common::style::FlexWrap::Wrap);
    assert_eq!(c.row_gap, LengthPercentage::Px(4.0));
    assert_eq!(c.column_gap, LengthPercentage::Percent(0.02));
    assert_eq!(
        c.align_content,
        lumen_common::style::ContentDistribution::Center
    );
    assert_eq!(
        c.justify_content,
        lumen_common::style::ContentDistribution::SpaceBetween
    );
    assert_eq!(c.align_items, lumen_common::style::ItemAlignment::Baseline);
    let i1 = s.get("i1");
    assert_eq!(
        (i1.flex_grow, i1.flex_shrink, i1.flex_basis),
        (1.0, 1.0, LengthPercentageAuto::Percent(0.0))
    );
    assert_eq!(i1.display, Display::Block, "flex items are blockified");
    let i2 = s.get("i2");
    assert_eq!(
        (i2.flex_grow, i2.flex_shrink, i2.flex_basis),
        (0.0, 0.0, LengthPercentageAuto::Auto)
    );
    assert_eq!(
        i2.align_self,
        Some(lumen_common::style::ItemAlignment::FlexEnd)
    );
    assert_eq!(i2.order, -1);
    let i3 = s.get("i3");
    assert_eq!(
        (i3.flex_grow, i3.flex_shrink, i3.flex_basis),
        (2.0, 3.0, px(10.0))
    );
    let g = s.get("g");
    assert_eq!(
        g.grid_template_columns,
        vec![
            TrackSize::Px(100.0),
            TrackSize::Fr(1.0),
            TrackSize::MinMax(Box::new(TrackSize::Px(10.0)), Box::new(TrackSize::Auto)),
            TrackSize::Fr(1.0),
            TrackSize::MinMax(Box::new(TrackSize::Px(10.0)), Box::new(TrackSize::Auto)),
            TrackSize::Percent(0.2),
        ]
    );
    assert_eq!(
        g.grid_template_rows,
        vec![TrackSize::Auto, TrackSize::MinContent]
    );
    let gi = s.get("gi");
    assert_eq!(gi.grid_row_start, GridLine::Line(2));
    assert_eq!(gi.grid_column_start, GridLine::Span(2));
    assert_eq!(gi.grid_row_end, GridLine::Auto);
    assert_eq!(gi.grid_column_end, GridLine::Line(-1));
}

#[test]
fn misc_shorthands() {
    let s = one(
        "ul",
        &[],
        "ul { list-style: square inside; overflow: hidden auto; background: url(img/bg.png) no-repeat center / cover, #abc; \
         text-decoration: line-through overline }",
    );
    let x = s.get("x");
    assert_eq!(x.list_style_type, ListStyleType::Square);
    assert_eq!(
        x.list_style_position,
        lumen_common::style::ListStylePosition::Inside
    );
    assert_eq!(
        (x.overflow_x, x.overflow_y),
        (Overflow::Hidden, Overflow::Auto)
    );
    assert_eq!(x.background_color, Color::rgb(0xAA, 0xBB, 0xCC));
    assert_eq!(
        x.background_image.as_ref().map(Url::as_str),
        Some("https://example.com/css/img/bg.png")
    );
    assert_eq!(
        x.text_decoration_line,
        TextDecorationLine {
            underline: false,
            overline: true,
            line_through: true
        }
    );
    let s = one("ul", &[], "ul { list-style: none; background: none }");
    assert_eq!(s.get("x").list_style_type, ListStyleType::None);
    assert_eq!(s.get("x").background_color, Color::TRANSPARENT);
    let s = one("ul", &[], "ul { overflow: scroll }");
    assert_eq!(
        (s.get("x").overflow_x, s.get("x").overflow_y),
        (Overflow::Scroll, Overflow::Scroll)
    );
}

// ---------------------------------------------------------------------------
// Computed-value fixups
// ---------------------------------------------------------------------------

#[test]
fn blockification_and_positioning() {
    let s = one("span", &[], "span { float: left }");
    assert_eq!(s.get("x").display, Display::Block);
    let s = one(
        "span",
        &[],
        "span { position: absolute; float: right; display: inline-flex }",
    );
    assert_eq!(s.get("x").float, Float::None);
    assert_eq!(s.get("x").display, Display::Flex);
    assert_eq!(s.get("x").position, Position::Absolute);
    let s = one("span", &[], "span { display: inline }");
    assert_eq!(s.get("x").display, Display::Inline);
    let s = style(page(|b| b), &["html { display: inline }"]);
    assert_eq!(s.get("html").display, Display::Block, "root is blockified");
}

/// The items of a flex or grid container are its children's, too, where these
/// are `display: contents` (slots: microsoft.com's carousel).
#[test]
fn blockification_reaches_through_display_contents() {
    let doc = || {
        page(|b| {
            b.open("div", &[("id", "outer")])
                .open("div", &[("id", "c1")])
                .open("div", &[("id", "c2")])
                .open("span", &[("id", "item")])
                .close()
                .close()
                .close()
                .close()
        })
    };
    let contents = "#c1, #c2 { display: contents }";
    for (display, item) in [
        ("flex", Display::Block),
        ("inline-grid", Display::Block),
        ("block", Display::Inline),
        ("contents", Display::Inline),
    ] {
        let s = style(
            doc(),
            &[contents, &format!("#outer {{ display: {display} }}")],
        );
        assert_eq!(s.get("item").display, item, "in {display}");
    }
}

/// `width=0` is a width (spacer and tracking pictures); of tables and cells it
/// is none.
#[test]
fn zero_size_attributes() {
    for (tag, zero) in [("img", true), ("iframe", true), ("table", false)] {
        let s = one(tag, &[("width", "0")], "");
        let width = s.get("x").width;
        assert_eq!(
            width == LengthPercentageAuto::Px(0.0),
            zero,
            "{tag}: {width:?}"
        );
    }
}

#[test]
fn text_decoration_propagation() {
    let doc = page(|b| {
        b.open("p", &[("id", "p")])
            .open("span", &[("id", "inline")])
            .close()
            .open("span", &[("id", "ib")])
            .close()
            .open("span", &[("id", "fl")])
            .close()
            .close()
    });
    let s = style(
        doc,
        &[
            "p { font-size: 20px; text-decoration: underline wavy 10%; text-underline-offset: 2px; color: red } \
           #inline { text-decoration: none; color: blue; font-size: 10px } \
           #ib { display: inline-block } #fl { float: left; text-decoration: line-through double }",
        ],
    );
    let p = s.get("p");
    assert_eq!(p.text_decoration_style, TextDecorationStyle::Wavy);
    assert_eq!(
        p.text_decoration_thickness,
        DecorationThickness::Length(LengthPercentage::Percent(0.1))
    );
    let inline = s.get("inline");
    assert!(inline.text_decoration_line.is_none());
    let [outer] = inline.decorations.as_deref().expect("propagated") else {
        panic!("`none` cannot remove the ancestor's decoration");
    };
    assert_eq!(
        *outer,
        AppliedDecoration {
            line: p.text_decoration_line,
            style: TextDecorationStyle::Wavy,
            color: RED,
            thickness: p.text_decoration_thickness,
            underline_offset: Some(LengthPercentage::Px(2.0)),
            underline_position: UnderlinePosition::Auto,
            skip_ink: true,
            font_size: 20.0,
        },
        "every value is the decorating box's"
    );
    assert!(
        s.get("ib").decorations.is_none(),
        "no propagation into inline-blocks"
    );
    let own = s.get("fl").decorations.as_deref().expect("its own");
    assert!(own.len() == 1 && own[0].line.line_through && !own[0].line.underline);
}

#[test]
fn vertical_align_and_spacing() {
    let s = one(
        "span",
        &[],
        "span { font-size: 10px; line-height: 20px; vertical-align: 50%; letter-spacing: 0.1em; word-spacing: normal; white-space: pre-line }",
    );
    let x = s.get("x");
    assert_eq!(x.vertical_align, VerticalAlign::Px(10.0));
    assert_eq!(x.letter_spacing, 1.0);
    assert_eq!(x.word_spacing, 0.0);
    assert_eq!(x.white_space, WhiteSpace::PreLine);
    let s = one("sub", &[], "");
    assert_eq!(s.get("x").vertical_align, VerticalAlign::Sub);
    assert!((s.get("x").font_size - 16.0 / 1.2).abs() < 1e-3);
}

#[test]
fn presentational_hints() {
    let doc = page(|b| {
        b.open(
            "table",
            &[
                ("id", "t"),
                ("width", "80%"),
                ("border", "1"),
                ("cellpadding", "4"),
                ("bgcolor", "#ff0000"),
            ],
        )
        .open("tr", &[])
        .open(
            "td",
            &[
                ("id", "td"),
                ("align", "right"),
                ("valign", "top"),
                ("nowrap", ""),
            ],
        )
        .open(
            "font",
            &[
                ("id", "f"),
                ("color", "blue"),
                ("size", "+1"),
                ("face", "Verdana"),
            ],
        )
        .close()
        .close()
        .open("td", &[("id", "td2"), ("bgcolor", "00ff00")])
        .close()
        .close()
        .close()
    });
    let s = style(doc, &["#td2 { background-color: red }"]);
    let t = s.get("t");
    assert_eq!(t.width, LengthPercentageAuto::Percent(0.8));
    assert_eq!(t.background_color, RED);
    assert_eq!(t.border_style.top, BorderStyle::Outset);
    assert_eq!(t.border_width.top, 1.0);
    let td = s.get("td");
    assert_eq!(td.text_align, TextAlign::WebkitRight);
    assert_eq!(td.vertical_align, VerticalAlign::Top);
    assert_eq!(td.white_space, WhiteSpace::Nowrap);
    assert_eq!(td.padding.left, LengthPercentage::Px(4.0));
    assert_eq!(td.border_style.top, BorderStyle::Inset);
    let f = s.get("f");
    assert_eq!(f.color, BLUE);
    assert_eq!(f.font_size, 18.0);
    assert_eq!(&*f.font_family, &[FontFamily::Named("Verdana".into())]);
    assert_eq!(
        s.get("td2").background_color,
        RED,
        "author rules beat hints"
    );
}

// ---------------------------------------------------------------------------
// Style sharing
// ---------------------------------------------------------------------------

#[test]
fn style_sharing() {
    let doc = page(|b| {
        b.open("div", &[("id", "d1")])
            .open("p", &[("id", "a")])
            .text("1")
            .close()
            .open("p", &[("id", "b")])
            .text("2")
            .close()
            .open("p", &[("id", "c"), ("class", "x")])
            .close()
            .open("p", &[("id", "d"), ("style", "color: red")])
            .close()
            .open("p", &[("id", "e"), ("style", "color: red")])
            .close()
            .close()
            .open("div", &[("id", "d2")])
            .open("p", &[("id", "cousin")])
            .close()
            .close()
    });
    let s = style(
        doc,
        &[".x { color: blue } p:first-child { margin-left: 1px }"],
    );
    assert!(!Arc::ptr_eq(s.get("a"), s.get("b")), "first-child differs");
    let s2 = style(
        page(|b| {
            b.open("div", &[("id", "d1")])
                .open("p", &[("id", "a")])
                .close()
                .open("p", &[("id", "b")])
                .close()
                .open("p", &[("id", "c"), ("class", "x")])
                .close()
                .open("p", &[("id", "d"), ("style", "color: red")])
                .close()
                .open("p", &[("id", "e"), ("style", "color: red")])
                .close()
                .close()
                .open("div", &[("id", "d2")])
                .open("p", &[("id", "cousin")])
                .close()
                .close()
        }),
        &[".x { color: blue }"],
    );
    assert!(
        Arc::ptr_eq(s2.get("a"), s2.get("b")),
        "identical siblings share"
    );
    assert!(!Arc::ptr_eq(s2.get("a"), s2.get("c")));
    assert!(
        Arc::ptr_eq(s2.get("d"), s2.get("e")),
        "same inline style shares"
    );
    assert!(Arc::ptr_eq(s2.get("d1"), s2.get("d2")));
    assert!(
        Arc::ptr_eq(s2.get("a"), s2.get("cousin")),
        "cousins share via shared parent style"
    );
    assert_eq!(s2.get("c").color, BLUE);
    let _ = s;
}

#[test]
fn foreign_sheets_are_ignored() {
    #[derive(Debug)]
    struct Foreign;
    impl lumen_common::style::Stylesheet for Foreign {
        fn origin(&self) -> lumen_common::style::StyleOrigin {
            lumen_common::style::StyleOrigin::Author
        }
        fn imports(&self) -> Vec<lumen_common::style::StyleImport> {
            Vec::new()
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }
    let doc = page(|b| b.open("p", &[("id", "x")]).close());
    let engine = CssEngine::new();
    let map = compute(&engine, &doc, &[Arc::new(Foreign)], &media(800.0));
    assert_eq!(map.get(find(&doc, "x")).unwrap().display, Display::Block);
}

// ---------------------------------------------------------------------------
// Benchmark
// ---------------------------------------------------------------------------

/// Style 5,000 elements against 2,000 rules; target < 100 ms in release.
/// Run: `cargo test -p lumen-css --release -- --ignored --nocapture`.
#[test]
#[ignore]
fn bench_5000_elements_2000_rules() {
    let mut css = String::new();
    for i in 0..2000 {
        match i % 5 {
            0 => css.push_str(&format!(
                ".c{i} {{ color: #{:06x}; margin: {}px }}\n",
                i * 97 % 0xFFFFFF,
                i % 20
            )),
            1 => css.push_str(&format!(
                "div.c{} > p.c{i} {{ padding: 1px {}px }}\n",
                i - 1,
                i % 7
            )),
            2 => css.push_str(&format!(
                "#id{i} span {{ font-weight: bold; font-size: {}px }}\n",
                10 + i % 10
            )),
            3 => css.push_str(&format!(
                "section .c{i}:nth-child(2n+1) {{ border: 1px solid red }}\n"
            )),
            _ => css.push_str(&format!(
                "[data-k=\"v{i}\"] li:not(.c{i}) {{ text-decoration: underline }}\n"
            )),
        }
    }
    let mut b = DocBuilder::new("https://example.com/")
        .open("html", &[])
        .open("body", &[]);
    let mut count = 2;
    while count < 5000 {
        let sec = format!("c{}", count % 2000);
        b = b.open("section", &[("class", &sec)]);
        for j in 0..9 {
            let id = format!("id{}", (count + j) % 2000);
            let class = format!("c{} c{}", (count + j) % 2000, (count * 7 + j) % 2000);
            b = b
                .open("div", &[("class", &class), ("id", &id)])
                .open("p", &[("class", &class)])
                .text("t")
                .close();
            b = b.open("span", &[]).text("s").close().close();
        }
        b = b.close();
        count += 1 + 9 * 3;
    }
    let doc = b.close().close().finish();
    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/").unwrap();
    let t0 = std::time::Instant::now();
    let sheet = engine.parse_stylesheet(&css, &base, &[]);
    let parse = t0.elapsed();
    let t1 = std::time::Instant::now();
    let map = compute(&engine, &doc, &[sheet], &media(1280.0));
    let compute = t1.elapsed();
    let elements = doc.ids().filter(|&id| doc.element(id).is_some()).count();
    let distinct: std::collections::HashSet<_> = doc
        .ids()
        .filter_map(|id| map.get(id))
        .map(|s| Arc::as_ptr(s) as usize)
        .collect();
    println!(
        "{elements} elements, 2000 rules: parse {parse:?}, compute {compute:?}, {} distinct styles",
        distinct.len()
    );
    assert!(elements >= 5000);
    if !cfg!(debug_assertions) {
        assert!(compute.as_millis() < 100, "compute took {compute:?}");
    }
}

/// Wikipedia's (Vector 2022 / Codex) icon pattern: a colored box masked by
/// an SVG, with the `mask-*` geometry behind `@supports (mask-image)`.
#[test]
fn mask_image_and_layer_geometry() {
    use lumen_common::style::{LayerGeometry, LayerSize, MaskImage};
    let css = "\
        .icon { -webkit-mask-image: url(data:image/png;base64,AAAA); mask-image: url(data:image/png;base64,AAAA);\
                width: 20px; height: 20px; background-color: #202122 }\
        @supports not ((-webkit-mask-image: none) or (mask-image: none)) { .icon { background-color: red } }\
        @supports (-webkit-mask-image: none) or (mask-image: none) {\
          .icon { -webkit-mask-position: center; mask-position: center; mask-repeat: no-repeat;\
                  --fs: 1rem; mask-size: calc(max(calc(var(--fs) + 4px), 10px)) } }\
        .icon.search { -webkit-mask-image: url(\"data:image/svg+xml;utf8,<svg xmlns=\\\"http://www.w3.org/2000/svg\\\"/>\") }";
    let s = one("span", &[("class", "icon search")], css);
    let x = s.get("x");
    assert_eq!(x.background_color, Color::rgb(0x20, 0x21, 0x22));
    let url = x.mask_image.url().expect("mask url");
    assert_eq!(url.scheme(), "data");
    assert!(url.as_str().starts_with("data:image/svg+xml;utf8,"));
    assert_eq!(
        *x.mask_geometry(),
        LayerGeometry {
            // One value: the height is `auto` (keeps the aspect ratio).
            size: LayerSize::Explicit(px(20.0), LengthPercentageAuto::Auto),
            position_x: LengthPercentage::Percent(0.5),
            position_y: LengthPercentage::Percent(0.5),
            repeat_x: false,
            repeat_y: false,
            density: 1.0,
        }
    );
    // Not inherited; the initial value keeps the geometry unallocated.
    let parent = s.get("parent");
    assert_eq!(parent.mask_image, MaskImage::None);
    assert!(parent.mask_geometry.is_none() && parent.background_geometry.is_none());

    // Shorthands, edge offsets, `none`, unsupported images.
    let s = one(
        "span",
        &[],
        "span { mask: url(m.svg) right 4px bottom / contain repeat-x luminance; \
                background: url(b.png) no-repeat right 3px top 25% / 10px auto #fff }",
    );
    let x = s.get("x");
    assert_eq!(
        x.mask_image.url().map(Url::as_str),
        Some("https://example.com/css/m.svg")
    );
    assert_eq!(
        *x.mask_geometry(),
        LayerGeometry {
            size: LayerSize::Contain,
            position_x: LengthPercentage::Calc(CalcLength::linear(-4.0, 1.0)),
            position_y: LengthPercentage::Percent(1.0),
            repeat_x: true,
            repeat_y: false,
            density: 1.0,
        }
    );
    assert_eq!(x.background_color, Color::WHITE);
    assert_eq!(
        x.background_image.as_ref().map(Url::as_str),
        Some("https://example.com/css/b.png")
    );
    assert_eq!(
        *x.background_geometry(),
        LayerGeometry {
            size: LayerSize::Explicit(px(10.0), LengthPercentageAuto::Auto),
            position_x: LengthPercentage::Calc(CalcLength::linear(-3.0, 1.0)),
            position_y: LengthPercentage::Percent(0.25),
            repeat_x: false,
            repeat_y: false,
            density: 1.0,
        }
    );
    for (value, expected) in [
        ("none", MaskImage::None),
        ("element(#x)", MaskImage::Unsupported),
        ("url(#clip)", MaskImage::Unsupported),
    ] {
        let s = one("span", &[], &format!("span {{ mask-image: {value} }}"));
        assert_eq!(s.get("x").mask_image, expected, "{value}");
    }
    let s = one(
        "span",
        &[],
        "span { mask-image: linear-gradient(black, transparent) }",
    );
    assert!(
        matches!(&s.get("x").mask_image, MaskImage::Gradient(g) if g.stops.len() == 2),
        "{:?}",
        s.get("x").mask_image
    );
    let s = one(
        "span",
        &[],
        "span { mask-image: image-set(\"a.jxl\" type(\"image/jxl\"), \"b.avif\" 1x type(\"image/avif\"), \"c.png\") }",
    );
    assert_eq!(
        s.get("x").mask_image.url().map(Url::as_str),
        Some("https://example.com/css/b.avif")
    );
    let s = one(
        "span",
        &[],
        "span { -webkit-mask-image: image-set(\"a.svg\" 1x, \"b.svg\" 2x); background-position: 10px 50% }",
    );
    let x = s.get("x");
    assert_eq!(
        x.mask_image.url().map(Url::as_str),
        Some("https://example.com/css/a.svg")
    );
    assert_eq!(
        x.background_geometry().position_x,
        LengthPercentage::Px(10.0)
    );
    assert_eq!(
        x.background_geometry().position_y,
        LengthPercentage::Percent(0.5)
    );
}

// ---------------------------------------------------------------------------
// Transforms (axis-aligned subset)
// ---------------------------------------------------------------------------

fn transform_of(css: &str) -> Option<Transform> {
    one("div", &[], &format!("#x {{ font-size: 10px; {css} }}"))
        .get("x")
        .transform
}

fn tf(sx: f32, sy: f32, tx: LengthPercentage, ty: LengthPercentage) -> Option<Transform> {
    Some(Transform {
        scale_x: sx,
        scale_y: sy,
        translate_x: tx,
        translate_y: ty,
    })
}

#[test]
fn transform_functions_compose_into_scale_and_translation() {
    use LengthPercentage::{Percent, Px};
    assert_eq!(transform_of(""), None);
    assert_eq!(transform_of("transform: none"), None);
    assert_eq!(
        transform_of("transform: translateY(-100%)"),
        tf(1.0, 1.0, Px(0.0), Percent(-1.0))
    );
    assert_eq!(
        transform_of("transform: translate(3px, 2em)"),
        tf(1.0, 1.0, Px(3.0), Px(20.0))
    );
    assert_eq!(
        transform_of("transform: translate(50%)"),
        tf(1.0, 1.0, Percent(0.5), Px(0.0))
    );
    assert_eq!(
        transform_of("transform: translateX(calc(50% + 4px))"),
        tf(
            1.0,
            1.0,
            LengthPercentage::Calc(CalcLength::linear(4.0, 0.5)),
            Px(0.0)
        )
    );
    assert_eq!(
        transform_of("transform: scale(2)"),
        tf(2.0, 2.0, Px(0.0), Px(0.0))
    );
    assert_eq!(
        transform_of("transform: scale(150%, 0.5) scaleX(2) scaleY(4)"),
        tf(3.0, 2.0, Px(0.0), Px(0.0))
    );
    // Later translations are scaled by the scales before them.
    assert_eq!(
        transform_of("transform: translateX(10px) scale(2) translate(5px, 10%)"),
        tf(2.0, 2.0, Px(20.0), Percent(0.2))
    );
    assert_eq!(
        transform_of("transform: TranslateX(1px)"),
        tf(1.0, 1.0, Px(1.0), Px(0.0))
    );
    // Not inherited.
    let s = one("div", &[], "#parent { transform: scale(2) }");
    assert_eq!(s.get("x").transform, None);
    assert!(s.get("parent").transform.is_some());
}

#[test]
fn transform_functions_beyond_scale_and_translate() {
    use LengthPercentage::Px;
    // Rotations, skews and perspective draw as identity (the element still
    // gets a transform: stacking context, containing block); 3D and matrix
    // functions keep their 2D translation and axis scale.
    for (css, want) in [
        ("rotate(45deg)", tf(1.0, 1.0, Px(0.0), Px(0.0))),
        (
            "translateX(10px) rotate(1turn)",
            tf(1.0, 1.0, Px(10.0), Px(0.0)),
        ),
        ("skew(10deg, 5deg)", tf(1.0, 1.0, Px(0.0), Px(0.0))),
        (
            "matrix(1, 0, 0, 1, 10, 10)",
            tf(1.0, 1.0, Px(10.0), Px(10.0)),
        ),
        ("matrix(2, 0, 0, 3, 0, 0)", tf(2.0, 3.0, Px(0.0), Px(0.0))),
        (
            "matrix(0.7, 0.7, -0.7, 0.7, 5, 6)",
            tf(1.0, 1.0, Px(5.0), Px(6.0)),
        ),
        (
            "matrix3d(1,0,0,0,0,1,0,0,0,0,1,0,7,8,9,1)",
            tf(1.0, 1.0, Px(7.0), Px(8.0)),
        ),
        ("translate3d(1px, 2px, 3px)", tf(1.0, 1.0, Px(1.0), Px(2.0))),
        ("translate3d(0,455.5px,0)", tf(1.0, 1.0, Px(0.0), Px(455.5))),
        ("translateZ(4px)", tf(1.0, 1.0, Px(0.0), Px(0.0))),
        ("scale3d(1, 2, 3)", tf(1.0, 2.0, Px(0.0), Px(0.0))),
        ("rotateX(10deg) scale(2)", tf(2.0, 2.0, Px(0.0), Px(0.0))),
        ("perspective(100px)", tf(1.0, 1.0, Px(0.0), Px(0.0))),
    ] {
        let s = one("div", &[], &format!("#x {{ transform: {css} }}"));
        assert_eq!(s.get("x").transform, want, "{css}");
    }
    // Mirroring is part of the matrix; the box keeps its size.
    for (css, sx) in [("scaleX(-1)", 1.0), ("scale(2, -1)", 2.0)] {
        let s = one(
            "div",
            &[],
            &format!("#x {{ transform: scale(3) }} #x {{ transform: {css} }}"),
        );
        assert_eq!(s.get("x").transform, tf(sx, 1.0, Px(0.0), Px(0.0)), "{css}");
        assert!(s.get("x").transform_matrix.is_some(), "{css}");
    }
    // Invalid syntax drops the declaration: the earlier one stays.
    for css in [
        "translate(10px, 20px, 30px)",
        "translateX(red)",
        "scale()",
        "wobble(2)",
        "translateX(1px) 5px",
        "none scale(2)",
    ] {
        let s = one(
            "div",
            &[],
            &format!("#x {{ transform: scale(3) }} #x {{ transform: {css} }}"),
        );
        assert_eq!(s.get("x").transform.map(|t| t.scale_x), Some(3.0), "{css}");
    }
}

#[test]
fn transform_origin_keywords_and_lengths() {
    use LengthPercentage::{Percent, Px};
    let origin = |css: &str| {
        let o = one(
            "div",
            &[],
            &format!("#x {{ font-size: 10px; transform-origin: {css} }}"),
        )
        .get("x")
        .transform_origin;
        (o.x, o.y)
    };
    let initial = one("div", &[], "").get("x").transform_origin;
    assert_eq!(initial, TransformOrigin::CENTER);
    assert_eq!(origin("left"), (Percent(0.0), Percent(0.5)));
    assert_eq!(origin("bottom"), (Percent(0.5), Percent(1.0)));
    assert_eq!(origin("top left"), (Percent(0.0), Percent(0.0)));
    assert_eq!(origin("right center"), (Percent(1.0), Percent(0.5)));
    assert_eq!(origin("center top"), (Percent(0.5), Percent(0.0)));
    assert_eq!(origin("0 0"), (Px(0.0), Px(0.0)));
    assert_eq!(origin("10px 2em"), (Px(10.0), Px(20.0)));
    assert_eq!(origin("25% bottom 4px"), (Percent(0.25), Percent(1.0)));
    // Invalid: keeps the initial value.
    for bad in ["top 10px", "10px left", "left right", "top bottom", "red"] {
        assert_eq!(
            one("div", &[], &format!("#x {{ transform-origin: {bad} }}"))
                .get("x")
                .transform_origin,
            TransformOrigin::CENTER,
            "{bad}"
        );
    }
}

// ---------------------------------------------------------------------------
// box-shadow / intrinsic sizes
// ---------------------------------------------------------------------------

#[test]
fn box_shadow_computes_each_layer() {
    let s = one(
        "div",
        &[],
        "div { color: red; box-shadow: 0 2px 4px #000, inset 1px 1px currentColor; }",
    );
    let sh = &s.get("x").box_shadow;
    assert_eq!(sh.len(), 2);
    assert_eq!(
        (sh[0].offset_x, sh[0].offset_y, sh[0].blur, sh[0].spread),
        (0.0, 2.0, 4.0, 0.0)
    );
    assert!(!sh[0].inset);
    assert_eq!(sh[0].color, Color::BLACK);
    assert!(sh[1].inset);
    assert_eq!((sh[1].offset_x, sh[1].offset_y), (1.0, 1.0));
    assert_eq!(sh[1].color, RED, "currentColor resolves against `color`");

    let none = one("div", &[], "div { box-shadow: none }");
    assert!(none.get("x").box_shadow.is_empty());

    let invalid = one("div", &[], "div { box-shadow: 0 0 -1px red }");
    assert!(
        invalid.get("x").box_shadow.is_empty(),
        "a negative blur radius makes the declaration invalid"
    );
    let one_length = one("div", &[], "div { box-shadow: 1px red }");
    assert!(one_length.get("x").box_shadow.is_empty());
}

#[test]
fn intrinsic_sizes_compute() {
    let s = one(
        "div",
        &[],
        "div { width: fit-content; height: max-content; min-width: min-content }",
    );
    let style = s.get("x");
    assert_eq!(style.width, LengthPercentageAuto::FitContent);
    assert_eq!(style.height, LengthPercentageAuto::MaxContent);
    assert_eq!(style.min_width, LengthPercentageAuto::MinContent);
}

static NO_SIZES: std::sync::LazyLock<
    std::collections::HashMap<lumen_common::dom::NodeId, lumen_common::style::ContainerSize>,
> = std::sync::LazyLock::new(std::collections::HashMap::new);

#[test]
fn multicol_properties() {
    let s = one(
        "div",
        &[],
        "div { columns: 3 200px; column-gap: 12px; column-rule: 2px dashed blue; \
         column-fill: auto; column-span: all; break-inside: avoid }",
    );
    let c = s.get("x");
    assert_eq!(c.column_count, 3);
    assert_eq!(c.column_width, LengthPercentageAuto::Px(200.0));
    assert_eq!(c.column_gap, LengthPercentage::Px(12.0));
    assert!(!c.column_gap_normal);
    assert_eq!(c.column_rule_width, 2.0);
    assert_eq!(c.column_rule_style, BorderStyle::Dashed);
    assert_eq!(c.column_rule_color, BLUE);
    assert!(c.column_fill_auto);
    assert!(c.column_span_all);
    assert!(c.break_inside_avoid);

    // Longhands, `normal` gap and the initial values of the reset shorthands.
    let s = one(
        "div",
        &[],
        "div { column-count: 2; column-width: auto; column-gap: normal; \
         column-rule: none; column-span: none; break-inside: auto; column-fill: balance }",
    );
    let c = s.get("x");
    assert_eq!(c.column_count, 2);
    assert_eq!(c.column_width, LengthPercentageAuto::Auto);
    assert_eq!(c.column_gap, LengthPercentage::ZERO);
    assert!(c.column_gap_normal);
    assert_eq!(c.column_rule_width, 3.0);
    assert_eq!(c.column_rule_style, BorderStyle::None);
    assert!(!c.column_fill_auto);
    assert!(!c.column_span_all);
    assert!(!c.break_inside_avoid);

    // `columns: 3` leaves the width `auto`; the unitless count is not a width.
    let s = one("div", &[], "div { columns: 3 }");
    let c = s.get("x");
    assert_eq!(c.column_count, 3);
    assert_eq!(c.column_width, LengthPercentageAuto::Auto);
    assert!(c.column_gap_normal);

    // `-webkit-` aliases (Guardian/Wikipedia footer link lists).
    let s = one(
        "div",
        &[],
        "div { -webkit-column-count: 2; -webkit-column-gap: 8px; -webkit-columns: 4 }",
    );
    let c = s.get("x");
    assert_eq!(c.column_count, 4, "the later `columns` shorthand wins");
    assert_eq!(c.column_gap, LengthPercentage::Px(8.0));
    assert!(!c.column_gap_normal);
}

#[test]
fn line_height_units() {
    // `FixedWidthText` normal line height is ascent (.8) + descent (.2) +
    // line gap (.2) = 1.2em.
    let s = one(
        "div",
        &[],
        "div { font-size: 20px; width: 10lh; height: 2lh; margin-top: calc(1lh + 5px) }",
    );
    let d = s.get("x");
    assert_eq!(d.width, px(240.0), "lh = the element's normal line height");
    assert_eq!(d.height, px(48.0));
    assert_eq!(d.margin.top, px(29.0));

    // A declared line-height is what `lh` refers to.
    let s = one(
        "div",
        &[],
        "div { font-size: 20px; line-height: 2; width: 10lh }",
    );
    assert_eq!(s.get("x").width, px(400.0));
    let s = one(
        "div",
        &[],
        "div { font-size: 20px; line-height: 30px; width: 10lh }",
    );
    assert_eq!(s.get("x").width, px(300.0));
    let s = one(
        "div",
        &[],
        "div { font-size: 20px; line-height: 150%; width: 10lh }",
    );
    assert_eq!(s.get("x").width, px(300.0), "percent of font-size");

    // `lh` also in `font-size` refers to the parent's line height.
    let s = one(
        "div",
        &[],
        "#parent { font-size: 10px; line-height: 3 } div { font-size: 2lh }",
    );
    assert_eq!(s.get("x").font_size, 60.0);

    // `rlh` uses the root element's used line height, whatever the element's
    // own font size.
    let doc = page(|b| {
        b.open("div", &[("id", "x")])
            .open("span", &[("id", "y")])
            .close()
            .close()
    });
    let s = style(
        doc,
        &["html { font-size: 20px; line-height: 1.5 } span { font-size: 5px; width: 10rlh }"],
    );
    assert_eq!(s.get("y").width, px(300.0));
    // Without a declared root line-height: the root's normal one.
    let doc = page(|b| b.open("div", &[("id", "x")]).close());
    let s = style(doc, &["html { font-size: 20px } #x { width: 10rlh }"]);
    assert_eq!(s.get("x").width, px(240.0));
}

#[test]
fn modern_color_origins() {
    use lumen_common::style::{ColorOrigin, ColorSlot, ColorSpace};

    let origin = |css: &str| -> Option<ColorOrigin> {
        let s = one("div", &[], &format!("div {{ color: {css} }}"));
        s.get("x").color_origin(ColorSlot::Color)
    };
    // `color-mix()` keeps the mixing space.
    let o = origin("color-mix(in srgb, red 50%, blue)").unwrap();
    assert_eq!(o.space, ColorSpace::Srgb);
    assert_eq!(o.channels, [0.5, 0.0, 0.5]);
    assert_eq!(o.alpha, 1.0);
    let o = origin("color-mix(in oklch, red 50%, blue)").unwrap();
    assert_eq!(o.space, ColorSpace::Oklch);
    assert!((o.channels[1] - 0.285_457).abs() < 1e-3, "{o:?}");
    // `hsl`/`hwb` mixes serialize as sRGB (Chrome).
    let o = origin("color-mix(in hsl, red 50%, blue)").unwrap();
    assert_eq!(o.space, ColorSpace::Srgb);
    assert_eq!(o.channels, [1.0, 0.0, 1.0]);
    // Relative colors keep their function's space; `rgb(from …)` is
    // non-legacy sRGB.
    let o = origin("oklch(from red l c h)").unwrap();
    assert_eq!(o.space, ColorSpace::Oklch);
    assert!((o.channels[0] - 0.627_966).abs() < 1e-3, "{o:?}");
    let o = origin("rgb(from red r g b)").unwrap();
    assert_eq!((o.space, o.channels), (ColorSpace::Srgb, [1.0, 0.0, 0.0]));
    let o = origin("lab(from red l a b)").unwrap();
    assert_eq!(o.space, ColorSpace::Lab);
    // `color()` keeps its space.
    let o = origin("color(display-p3 1 0 0)").unwrap();
    assert_eq!(
        (o.space, o.channels),
        (ColorSpace::DisplayP3, [1.0, 0.0, 0.0])
    );
    let o = origin("color(srgb 0.5 0 0.5)").unwrap();
    assert_eq!((o.space, o.channels), (ColorSpace::Srgb, [0.5, 0.0, 0.5]));
    // Legacy syntaxes have no origin.
    assert_eq!(origin("rgb(1, 2, 3)"), None);
    assert_eq!(origin("hsl(120 50% 50%)"), None);
    assert_eq!(origin("#123456"), None);
    // `currentcolor`-based properties inherit the `color` origin.
    let s = one(
        "div",
        &[],
        "div { color: color-mix(in srgb, red 50%, blue); border: 1px solid currentColor }",
    );
    let d = s.get("x");
    assert_eq!(
        d.color_origin(ColorSlot::BorderTop),
        d.color_origin(ColorSlot::Color)
    );
    // `background-color` keeps its own space.
    let s = one(
        "div",
        &[],
        "div { color: red; background-color: color(display-p3 0 1 0) }",
    );
    let d = s.get("x");
    assert_eq!(
        d.color_origin(ColorSlot::BackgroundColor).map(|o| o.space),
        Some(ColorSpace::DisplayP3)
    );
    // The rendering color stays sRGB.
    assert_eq!(d.background_color, Color::rgb(0, 255, 0));
    // `inherit` copies the origin.
    let s = one(
        "div",
        &[],
        "#parent { color: oklch(0.7 0.1 200) } #x { color: inherit }",
    );
    assert_eq!(
        s.get("parent")
            .color_origin(ColorSlot::Color)
            .map(|o| o.space),
        Some(ColorSpace::Oklch),
        "parent"
    );
    assert_eq!(
        s.get("x").color_origin(ColorSlot::Color).map(|o| o.space),
        Some(ColorSpace::Oklch)
    );
}

#[test]
fn grid_shorthand_longhands_and_areas() {
    let s = one("div", &[], "div { grid-area: 1 / 2 / 3 / 4 }");
    let d = s.get("x");
    assert_eq!(d.grid_row_start, GridLine::Line(1));
    assert_eq!(d.grid_column_start, GridLine::Line(2));
    assert_eq!(d.grid_row_end, GridLine::Line(3));
    assert_eq!(d.grid_column_end, GridLine::Line(4));

    let s = one("div", &[], "div { grid-row: 2 / span 3 }");
    let d = s.get("x");
    assert_eq!(d.grid_row_start, GridLine::Line(2));
    assert_eq!(d.grid_row_end, GridLine::Span(3));

    // Named lines are kept for CSSOM even when they cannot be resolved.
    let s = one("div", &[], "div { grid-area: header }");
    let d = s.get("x");
    assert_eq!(d.grid_line_name(0).map(|n| &*n.text), Some("header"));
    assert!(d.grid_line_name(0).unwrap().lone);
    assert_eq!(d.grid_line_name(1).map(|n| &*n.text), Some("header"));
    assert_eq!(d.grid_line_name(2).map(|n| &*n.text), Some("header"));
    assert_eq!(d.grid_line_name(3).map(|n| &*n.text), Some("header"));

    let s = one("div", &[], "div { grid-row-start: span 2 foo }");
    let d = s.get("x");
    assert_eq!(d.grid_line_name(0).map(|n| &*n.text), Some("span 2 foo"));
    assert_eq!(d.grid_row_start, GridLine::Span(2));

    // `grid-template-areas` keeps its rows.
    let s = one(
        "div",
        &[],
        "div { grid-template-areas: \"header header\" \"sidebar main\" }",
    );
    assert_eq!(
        &*s.get("x").grid_template_areas,
        &[
            std::sync::Arc::from("header header"),
            std::sync::Arc::from("sidebar main")
        ][..]
    );
    let s = one("div", &[], "div { grid-template-areas: none }");
    assert!(s.get("x").grid_template_areas.is_empty());

    // Wide keywords clear them.
    let s = one("div", &[], "div { grid-area: foo; grid-area: initial }");
    assert_eq!(s.get("x").grid_line_name(0), None);
}

// ---------------------------------------------------------------------------
// Printing
// ---------------------------------------------------------------------------

#[test]
fn print_media_break_and_color_adjust_properties() {
    let engine = CssEngine::new();
    let doc = page(|b| {
        b.open("div", &[("id", "a")])
            .open("p", &[("id", "b")])
            .text("t")
            .close()
            .close()
            .open("h2", &[("id", "c")])
            .text("t")
            .close()
    });
    let css = "@media print { #a { color: rgb(0, 128, 0) } }
        #a { -webkit-print-color-adjust: exact; page-break-before: always; break-after: avoid-page }
        #c { break-before: column; page-break-after: left; page-break-inside: avoid }";
    let base = Url::parse("https://example.com/").unwrap();
    let sheets = vec![engine.parse_stylesheet(css, &base, &[])];
    let screen = compute(&engine, &doc, &sheets, &media(800.0));
    let print = compute(
        &engine,
        &doc,
        &sheets,
        &MediaContext {
            print: true,
            ..media(720.0)
        },
    );
    let (a, b, c) = (find(&doc, "a"), find(&doc, "b"), find(&doc, "c"));
    assert_eq!(screen.get(a).unwrap().color, Color::BLACK);
    assert_eq!(print.get(a).unwrap().color, GREEN);
    let a = print.get(a).unwrap();
    assert!(a.print_color_adjust_exact);
    assert!(print.get(b).unwrap().print_color_adjust_exact, "inherited");
    assert!(!print.get(c).unwrap().print_color_adjust_exact);
    use lumen_common::style::BreakBetween;
    assert_eq!(
        (a.break_before, a.break_after),
        (BreakBetween::Page, BreakBetween::Avoid)
    );
    let c = print.get(c).unwrap();
    assert_eq!(
        (c.break_before, c.break_after),
        (BreakBetween::Auto, BreakBetween::Page)
    );
    assert!(c.break_inside_avoid);
    assert_eq!(
        print.get(b).unwrap().break_before,
        BreakBetween::Auto,
        "not inherited"
    );
}

#[test]
fn page_rules_give_size_and_margins() {
    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/").unwrap();
    let printing = MediaContext {
        print: true,
        ..media(720.0)
    };
    let page_style = |css: &[&str]| {
        let sheets: Vec<_> = css
            .iter()
            .map(|c| engine.parse_stylesheet(c, &base, &[]))
            .collect();
        engine.page_style(&sheets, &printing, 800.0)
    };
    let s = page_style(&["@page { size: A4 landscape; margin: 1in 10% }"]);
    let a4 = s.size.unwrap();
    assert!(
        (a4.width - 1122.52).abs() < 0.1 && (a4.height - 793.7).abs() < 0.1,
        "{a4:?}"
    );
    assert_eq!(
        s.margins,
        Edges::new(Some(96.0), Some(80.0), Some(96.0), Some(80.0))
    );
    // Later rules win per descriptor; selectors (`:first`) and other media
    // are ignored; an orientation alone turns the settings' paper.
    let s = page_style(&[
        "@page { margin: 0 } @page :first { margin: 5in } @media screen { @page { size: 3in } }",
        "@page { size: landscape; margin-left: 2cm } @media print { @page { margin-top: 12pt } }",
    ]);
    assert_eq!((s.size, s.landscape), (None, Some(true)));
    let left = 2.0 * 96.0 / 2.54;
    assert_eq!(
        s.margins,
        Edges::new(Some(16.0), Some(0.0), Some(0.0), Some(left))
    );
    let s = page_style(&["@page { size: 5in 4in }"]);
    assert_eq!(s.size, Some(Size::new(480.0, 384.0)));
    assert_eq!(
        page_style(&["@page { size: bogus; margin: auto }"]),
        Default::default()
    );
}

/// A layer's own rules come after the layers in it, wherever they stand, and
/// before the next layer (Notion's fonts; numbers from Chromium).
#[test]
fn a_layer_is_ranked_with_the_layers_in_it() {
    let order = |css: &str| one("div", &[], css).get("x").order;
    let inside_first = "@layer a { @layer t { div { order: 1 } } div { order: 2 } }";
    assert_eq!(order(inside_first), 2);
    assert_eq!(
        order("@layer a { @scope (div) { @layer t { :scope { order: 1 } } :scope { order: 2 } } }"),
        2
    );
    assert_eq!(
        order("@layer a, b; @layer b { div { order: 2 } } @layer a.t { div { order: 1 } }"),
        2
    );
    assert_eq!(
        order("@layer a { @layer t { div { order: 1 !important } } div { order: 2 !important } }"),
        1
    );
}
