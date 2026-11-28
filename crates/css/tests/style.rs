//! End-to-end tests of `CssEngine` through the `StyleEngine` contract, with
//! documents built by `fakes::DocBuilder`.

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::dom::{Document, NodeId};
use lumen_common::fakes::DocBuilder;
use lumen_common::fakes::FixedWidthText;
use lumen_common::geom::{Edges, Size};
use lumen_common::style::{
    BorderStyle, Color, ColorScheme, ComputedStyle, CornerRadius, Cursor, Display, Float,
    FontFamily, FontStyle, FontWeight, GridLine, LengthPercentage, LengthPercentageAuto,
    LineHeight, ListStyleType, MediaContext, Overflow, Position, StyleEngine, StyleInput, StyleMap,
    Stylesheet, TextAlign, TextDecorationLine, TrackSize, VerticalAlign, WhiteSpace,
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
    ];
    assert!(cases.len() >= 40);
    let engine = CssEngine::new();
    let base = Url::parse("https://example.com/").unwrap();
    let doc = selector_doc();
    for &(sel, id, expected) in cases {
        let sheet = engine.parse_stylesheet(&format!("{sel} {{ z-index: 7 }}"), &base, &[]);
        let map = compute(&engine, &doc, &[sheet], &media(800.0));
        let got = map.get(find(&doc, id)).unwrap().z_index == Some(7);
        assert_eq!(got, expected, "selector `{sel}` on #{id}");
    }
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

// ---------------------------------------------------------------------------
// Cascade
// ---------------------------------------------------------------------------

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
            "html { font-size: 10px; padding-left: 2rem } #x { color: red; all: unset } #y { -webkit-flex-grow: 2; -moz-border-radius: 3px; -webkit-bogus: 1 }",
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
        LengthPercentageAuto::Percent(0.9),
        "mixed px/% approximated via viewport width"
    );
    assert_eq!(
        x.max_width,
        px(300.0),
        "min() compares with % estimated against the viewport"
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
            ".l { font-weight: lighter; font-family: 'Helvetica Neue', Open Sans, ui-monospace, sans-serif; font-style: oblique 10deg }",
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
    assert!(
        s.get("in-a").text_decoration_line.underline,
        "decoration propagates"
    );
    assert_eq!(s.get("in-a").text_decoration_color, Color::rgb(0, 0, 0xEE));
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
    assert!(
        x.border_radius[1].x.resolve(0.0) > 1000.0,
        "50% without a known size → clamped-by-painter radius"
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
    assert_eq!(s.get("x").border_radius, [CornerRadius::px(20.0); 4]);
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
            "p { text-decoration: underline; color: red } #inline { text-decoration: none; color: blue } \
           #ib { display: inline-block } #fl { float: left; text-decoration: line-through }",
        ],
    );
    let inline = s.get("inline");
    assert!(
        inline.text_decoration_line.underline,
        "`none` cannot remove ancestor decoration"
    );
    assert_eq!(
        inline.text_decoration_color, RED,
        "decoration keeps the decorating box's color"
    );
    assert!(
        s.get("ib").text_decoration_line.is_none(),
        "no propagation into inline-blocks"
    );
    let fl = s.get("fl");
    assert!(!fl.text_decoration_line.underline && fl.text_decoration_line.line_through);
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
    assert_eq!(td.text_align, TextAlign::Right);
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
