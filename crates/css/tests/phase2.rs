//! Phase-2 features of `CssEngine`: dynamic pseudo-classes, `:has()`,
//! nesting, incremental restyle, selector/media queries, pseudo-elements and
//! generated content, mixed calc, font-relative units, elliptical radii,
//! color schemes, sheet/import media, grid names, tables and bidi.

use std::sync::Arc;

use lumen_common::dom::{ChangeLog, Document, ElementState, NodeId};
use lumen_common::fakes::{DocBuilder, FixedWidthText};
use lumen_common::geom::Size;
use lumen_common::style::{
    BorderCollapse, CalcLength, CaptionSide, Color, ColorScheme, ComputedStyle, Content,
    ContentItem, CornerRadius, CounterChange, Direction, Display, GridLine, LengthPercentage,
    LengthPercentageAuto, ListStyleType, MediaContext, PseudoElement, StyleDamage, StyleEngine,
    StyleInput, StyleMap, Stylesheet, TableLayout, TrackSize, UnicodeBidi,
};
use lumen_common::text::{FontDescriptor, TextSystem};
use lumen_common::{Error, Url};
use lumen_css::CssEngine;

const RED: Color = Color::rgb(255, 0, 0);
const BLUE: Color = Color::rgb(0, 0, 255);

fn media(width: f32, scheme: ColorScheme) -> MediaContext {
    MediaContext {
        viewport: Size::new(width, 600.0),
        device_pixel_ratio: 1.0,
        color_scheme: scheme,
        scripting: false,
        print: false,
    }
}

fn base() -> Url {
    Url::parse("https://example.com/css/site.css").unwrap()
}

fn sheets(engine: &CssEngine, css: &[&str]) -> Vec<Arc<dyn Stylesheet>> {
    css.iter()
        .map(|c| engine.parse_stylesheet(c, &base(), &[]))
        .collect()
}

fn compute(
    engine: &CssEngine,
    doc: &Document,
    sheets: &[Arc<dyn Stylesheet>],
    m: &MediaContext,
) -> StyleMap {
    engine.compute_styles(&StyleInput {
        document: doc,
        author_sheets: sheets,
        scoped_sheets: &[],
        container_sizes: &NO_SIZES,
        media: m,
        text: &FixedWidthText,
    })
}

fn restyle(
    engine: &CssEngine,
    doc: &Document,
    sheets: &[Arc<dyn Stylesheet>],
    m: &MediaContext,
    styles: &mut StyleMap,
    changes: &ChangeLog,
) -> StyleDamage {
    engine.restyle(
        &StyleInput {
            document: doc,
            author_sheets: sheets,
            scoped_sheets: &[],
            container_sizes: &NO_SIZES,
            media: m,
            text: &FixedWidthText,
        },
        styles,
        changes,
    )
}

fn find(doc: &Document, id: &str) -> NodeId {
    doc.descendants(doc.root())
        .find(|&n| doc.element(n).and_then(|e| e.id()) == Some(id))
        .unwrap_or_else(|| panic!("no element #{id}"))
}

/// `<html><body>` + `inner` + close.
fn page(inner: impl FnOnce(DocBuilder) -> DocBuilder) -> Document {
    let b = DocBuilder::new("https://example.com/index.html")
        .open("html", &[("id", "html")])
        .open("head", &[("id", "head")])
        .close()
        .open("body", &[("id", "body")]);
    inner(b).close().close().finish()
}

struct Styled {
    doc: Document,
    map: StyleMap,
}

impl Styled {
    fn get(&self, id: &str) -> &Arc<ComputedStyle> {
        self.map
            .get(find(&self.doc, id))
            .unwrap_or_else(|| panic!("no style for #{id}"))
    }

    fn pseudo(&self, id: &str, which: PseudoElement) -> Option<&Arc<ComputedStyle>> {
        self.map.pseudo(find(&self.doc, id), which)
    }
}

fn style_m(doc: Document, css: &[&str], m: &MediaContext) -> Styled {
    let engine = CssEngine::new();
    let s = sheets(&engine, css);
    let map = compute(&engine, &doc, &s, m);
    Styled { doc, map }
}

fn style(doc: Document, css: &[&str]) -> Styled {
    style_m(doc, css, &media(800.0, ColorScheme::Light))
}

fn one(tag: &str, attrs: &[(&str, &str)], css: &str) -> Styled {
    let mut all = vec![("id", "x")];
    all.extend_from_slice(attrs);
    style(
        page(|b| {
            b.open("div", &[("id", "parent")])
                .open(tag, &all)
                .text("t")
                .close()
                .close()
        }),
        &[css],
    )
}

// ---------------------------------------------------------------------------
// Selectors: states, :has(), nesting
// ---------------------------------------------------------------------------

fn state_doc() -> Document {
    let mut doc = page(|b| {
        b.open("nav", &[("id", "nav")])
            .open("a", &[("id", "link"), ("href", "/a")])
            .text("a")
            .close()
            .open("a", &[("id", "seen"), ("href", "/b")])
            .open("span", &[("id", "inseen")])
            .text("b")
            .close()
            .close()
            .open("input", &[("id", "field")])
            .close()
            .close()
            .open("section", &[("id", "sec")])
            .open("h2", &[("id", "h")])
            .close()
            .open("p", &[("id", "p1"), ("class", "a")])
            .close()
            .open("p", &[("id", "p2"), ("class", "b")])
            .close()
            .close()
            .open("div", &[("id", "empty")])
            .close()
    });
    let link = find(&doc, "link");
    let seen = find(&doc, "seen");
    let field = find(&doc, "field");
    let h = find(&doc, "h");
    doc.set_hover(Some(link));
    doc.set_focus(Some(field));
    doc.set_element_state(field, ElementState::FOCUS_VISIBLE, true);
    doc.set_target(Some(h));
    doc.set_element_state(seen, ElementState::VISITED, true);
    doc
}

#[test]
fn selector_cases_phase2() {
    let cases: &[(&str, &str, bool)] = &[
        ("a:hover", "link", true),
        ("a:hover", "seen", false),
        ("nav:hover", "nav", true),
        ("body:hover > nav", "nav", true),
        ("input:focus", "field", true),
        ("nav:focus", "nav", false),
        ("nav:focus-within", "nav", true),
        ("section:focus-within", "sec", false),
        (":focus-visible", "field", true),
        (":target", "h", true),
        (":target", "p1", false),
        ("h2:target + p", "p1", true),
        (":active", "link", false),
        ("a:any-link", "seen", true),
        ("a:link", "seen", true),
        ("a:visited", "seen", false),
        ("section:has(.b)", "sec", true),
        ("section:has(> .c)", "sec", false),
        ("h2:has(+ .a)", "h", true),
        ("h2:has(~ .b)", "h", true),
        ("p:has(~ h2)", "p1", false),
        ("body:has(input:focus)", "body", true),
        (":has(> a:hover)", "nav", true),
        ("section:not(:has(div))", "sec", true),
        ("div:empty:not(:has(*))", "empty", true),
        (":dir(ltr)", "p1", true),
        (":dir(rtl)", "p1", false),
        (":is(nav, section) > :first-child", "h", true),
    ];
    assert!(cases.len() >= 20);
    let engine = CssEngine::new();
    let doc = state_doc();
    for &(sel, id, expected) in cases {
        let sheet = engine.parse_stylesheet(&format!("{sel} {{ z-index: 7 }}"), &base(), &[]);
        let map = compute(&engine, &doc, &[sheet], &media(800.0, ColorScheme::Light));
        let got = map.get(find(&doc, id)).unwrap().z_index == Some(7);
        assert_eq!(got, expected, "selector `{sel}` on #{id}");
        // `matches()` agrees with the cascade.
        assert_eq!(
            engine.matches(&doc, find(&doc, id), sel).unwrap(),
            expected,
            "matches({sel})"
        );
    }
}

#[test]
fn nesting_cases() {
    let s = style(
        page(|b| {
            b.open("div", &[("id", "card"), ("class", "card")])
                .open("h3", &[("id", "title")])
                .close()
                .open("p", &[("id", "body-p"), ("class", "x")])
                .close()
                .close()
                .open("p", &[("id", "outside"), ("class", "x")])
                .close()
        }),
        &[
            ".card { color: red; & h3 { z-index: 1 } > .x { z-index: 2 } .x { margin-left: 3px } \
           &.card { padding-left: 4px } @media (min-width: 100px) { & { z-index: 9 } h3 { margin-top: 5px } } \
           width: 10px; :is(nav) & { z-index: 99 } }",
        ],
    );
    assert_eq!(s.get("card").color, RED);
    assert_eq!(s.get("card").padding.left, LengthPercentage::Px(4.0));
    assert_eq!(
        s.get("card").z_index,
        Some(9),
        "nested @media declarations apply to &"
    );
    assert_eq!(
        s.get("card").width,
        LengthPercentageAuto::Px(10.0),
        "declarations after nested rules"
    );
    assert_eq!(s.get("title").z_index, Some(1));
    assert_eq!(s.get("title").margin.top, LengthPercentageAuto::Px(5.0));
    assert_eq!(s.get("body-p").z_index, Some(2));
    assert_eq!(s.get("body-p").margin.left, LengthPercentageAuto::Px(3.0));
    assert_eq!(s.get("outside").z_index, None);
    assert_eq!(s.get("outside").margin.left, LengthPercentageAuto::ZERO);
}

#[test]
fn visited_only_changes_colors() {
    let doc = state_doc();
    let s = style(
        doc,
        &[
            "a:visited { color: rgb(0, 128, 0); background-color: rgb(1, 2, 3); width: 99px; z-index: 5 } a:link { z-index: 3 }",
        ],
    );
    let seen = s.get("seen");
    assert_eq!(seen.color, Color::rgb(0, 128, 0), "visited color applies");
    assert_eq!(seen.background_color, Color::rgb(1, 2, 3));
    assert_eq!(
        seen.width,
        LengthPercentageAuto::Auto,
        "visited non-color ignored"
    );
    assert_eq!(
        seen.z_index,
        Some(3),
        ":link matches visited links for non-color properties"
    );
    assert_eq!(
        s.get("inseen").color,
        Color::rgb(0, 128, 0),
        "inherits the visited color"
    );
    // Scripts are told the colors of any other link.
    let link = s.get("link").color;
    assert_eq!(seen.told().color, link);
    assert_eq!(seen.told().background_color, Color::TRANSPARENT);
    assert_eq!(s.get("inseen").told().color, link);
    assert!(s.get("link").unvisited.is_none());
    let link = s.get("link");
    assert_eq!(link.color, Color::rgb(0, 0, 0xEE), "UA LinkText");
    let ua = style(state_doc(), &[]);
    assert_eq!(
        ua.get("seen").color,
        Color::rgb(0x55, 0x1A, 0x8B),
        "UA VisitedText"
    );
    assert!(ua.get("seen").text_decoration_line.underline);
}

// ---------------------------------------------------------------------------
// select / matches / media_matches
// ---------------------------------------------------------------------------

#[test]
fn select_matches_and_media() {
    let engine = CssEngine::new();
    let doc = state_doc();
    let sec = find(&doc, "sec");
    let all = engine.select(&doc, doc.root(), "p", false).unwrap();
    assert_eq!(all, [find(&doc, "p1"), find(&doc, "p2")]);
    let first = engine.select(&doc, doc.root(), "p, h2", true).unwrap();
    assert_eq!(first, [find(&doc, "h")]);
    assert_eq!(
        engine.select(&doc, sec, ":scope > .b", false).unwrap(),
        [find(&doc, "p2")]
    );
    assert!(
        engine.select(&doc, sec, "nav", false).unwrap().is_empty(),
        "descendants of scope only"
    );
    assert!(
        engine
            .select(&doc, doc.root(), ":visited", false)
            .unwrap()
            .is_empty(),
        "privacy"
    );
    assert!(
        engine
            .select(&doc, doc.root(), "p::before", false)
            .unwrap()
            .is_empty()
    );
    assert!(
        engine
            .matches(&doc, find(&doc, "p1"), "section > .a")
            .unwrap()
    );
    assert!(!engine.matches(&doc, find(&doc, "p1"), ".b").unwrap());
    for bad in ["", "p >", "::", "[x=]", ":bogus", "a,,b"] {
        assert!(
            matches!(
                engine.select(&doc, doc.root(), bad, false),
                Err(Error::Syntax(_))
            ),
            "{bad:?}"
        );
        assert!(
            matches!(engine.matches(&doc, sec, bad), Err(Error::Syntax(_))),
            "{bad:?}"
        );
    }
    let narrow = media(500.0, ColorScheme::Dark);
    assert!(engine.media_matches("(max-width: 600px)", &narrow).unwrap());
    assert!(!engine.media_matches("(min-width: 600px)", &narrow).unwrap());
    assert!(
        engine
            .media_matches("(prefers-color-scheme: dark)", &narrow)
            .unwrap()
    );
    assert!(
        !engine.media_matches("((garbage", &narrow).unwrap(),
        "unparseable → not all"
    );
}

// ---------------------------------------------------------------------------
// Incremental restyle
// ---------------------------------------------------------------------------

fn hover_doc() -> Document {
    page(|b| {
        b.open("div", &[("id", "box")])
            .open("a", &[("id", "a"), ("href", "/x")])
            .text("link")
            .close()
            .open("span", &[("id", "s")])
            .text("s")
            .close()
            .close()
            .open("p", &[("id", "other")])
            .close()
    })
}

/// Style `hover_doc`, hover `#a`, restyle; returns the damage and maps.
fn hover_case(css: &str) -> (StyleDamage, Document, StyleMap, StyleMap) {
    let engine = CssEngine::new();
    let mut doc = hover_doc();
    let s = sheets(&engine, &[css]);
    let m = media(800.0, ColorScheme::Light);
    let before = compute(&engine, &doc, &s, &m);
    let mut map = before.clone();
    doc.set_change_tracking(true);
    doc.set_hover(Some(find(&doc, "a")));
    let changes = doc.take_changes();
    assert!(!changes.is_empty());
    let damage = restyle(&engine, &doc, &s, &m, &mut map, &changes);
    let fresh = compute(&engine, &doc, &s, &m);
    assert_same(&doc, &map, &fresh, css);
    (damage, doc, before, map)
}

/// `:has()` with a sibling-relative argument (Airbnb's universal
/// `:has(+ * .x)`): inserting or removing a sibling between the anchor and
/// the element holding `.b`, or a `.b` under the next sibling, restyles the
/// anchor without restyling every subtree of the parent.
#[test]
fn sibling_has_restyles_the_anchor_on_child_list_changes() {
    let css = ":has(+ * .b) { padding-bottom: 6px } p:has(~ section .b) { margin-left: 3px } \
               .k:has(+ * .b) > :first-child { margin-top: 5px }";
    let engine = CssEngine::new();
    let s = sheets(&engine, &[css]);
    let m = media(800.0, ColorScheme::Light);
    let mut doc = page(|b| {
        b.open("p", &[("id", "x"), ("class", "k")])
            .open("em", &[("id", "first")])
            .close()
            .close()
            .open("section", &[("id", "y")])
            .open("span", &[("id", "s"), ("class", "b")])
            .close()
            .close()
            .open("div", &[("id", "far")])
            .open("em", &[("id", "deep")])
            .close()
            .close()
    });
    let mut map = compute(&engine, &doc, &s, &m);
    let x = find(&doc, "x");
    let first = find(&doc, "first");
    assert_eq!(
        map.get(x).unwrap().padding.bottom,
        LengthPercentage::Px(6.0)
    );
    let margin_top = |map: &StyleMap| map.get(first).unwrap().margin.top;
    assert_eq!(margin_top(&map), LengthPercentageAuto::Px(5.0));
    doc.set_change_tracking(true);
    let body = find(&doc, "body");
    let y = find(&doc, "y");
    let steps: [&dyn Fn(&mut Document); 3] = [
        // A sibling between the anchor and `.b`'s parent.
        &|d: &mut Document| {
            let z = d.create_element("div", Vec::new());
            d.insert_before(body, z, y);
        },
        // Its removal.
        &|d: &mut Document| {
            let z = d.node(x).next_sibling().unwrap();
            d.detach(z);
        },
        // A `.b` under the anchor's next sibling's subtree, deeper.
        &|d: &mut Document| {
            let s = find(d, "s");
            d.detach(s);
        },
    ];
    let expected = [0.0, 5.0, 0.0];
    for (i, step) in steps.iter().enumerate() {
        step(&mut doc);
        let changes = doc.take_changes();
        restyle(&engine, &doc, &s, &m, &mut map, &changes);
        let fresh = compute(&engine, &doc, &s, &m);
        assert_same(&doc, &map, &fresh, &format!("step {i}"));
        assert_eq!(
            margin_top(&map),
            LengthPercentageAuto::Px(expected[i]),
            "step {i}"
        );
    }
    // Back to no match after `.b` left.
    assert_eq!(
        map.get(x).unwrap().padding.bottom,
        LengthPercentage::Px(0.0)
    );
}

#[test]
fn hover_restyle_damage() {
    let (d, doc, before, after) = hover_case("a:hover { color: red }");
    assert_eq!(d, StyleDamage::Repaint);
    let a = find(&doc, "a");
    assert_eq!(after.get(a).unwrap().color, RED);
    for id in ["html", "body", "box", "s", "other"] {
        let n = find(&doc, id);
        assert!(
            Arc::ptr_eq(before.get(n).unwrap(), after.get(n).unwrap()),
            "#{id} untouched"
        );
    }
    let (d, doc, _, after) = hover_case("a:hover { width: 10px } #box:hover span { z-index: 3 }");
    assert_eq!(d, StyleDamage::Relayout);
    assert_eq!(
        after.get(find(&doc, "s")).unwrap().z_index,
        Some(3),
        "descendant invalidation"
    );
    let (d, ..) = hover_case("p { color: blue } a:focus { color: red }");
    assert_eq!(d, StyleDamage::None, "no :hover rules → no work");
    let (d, doc, _, after) = hover_case("a:hover + span { color: red }");
    assert_eq!(d, StyleDamage::Repaint, "sibling invalidation");
    assert_eq!(after.get(find(&doc, "s")).unwrap().color, RED);
    let (d, doc, _, after) = hover_case("div:has(a:hover) { background-color: red }");
    assert_eq!(d, StyleDamage::Repaint, ":has() anchor invalidation");
    assert_eq!(after.get(find(&doc, "box")).unwrap().background_color, RED);
}

fn assert_same(doc: &Document, got: &StyleMap, want: &StyleMap, ctx: &str) {
    for id in doc.ids() {
        let a = got.get(id).map(|s| (**s).clone());
        let b = want.get(id).map(|s| (**s).clone());
        assert_eq!(
            a,
            b,
            "{ctx}: style of node {id:?} {:?}",
            doc.element(id).map(|e| &e.name)
        );
        for k in [
            PseudoElement::Before,
            PseudoElement::After,
            PseudoElement::Marker,
            PseudoElement::FirstLine,
            PseudoElement::FirstLetter,
            PseudoElement::Placeholder,
            PseudoElement::Selection,
        ] {
            let a = got.pseudo(id, k).map(|s| (**s).clone());
            let b = want.pseudo(id, k).map(|s| (**s).clone());
            assert_eq!(a, b, "{ctx}: {k:?} of node {id:?}");
        }
    }
}

/// xorshift64*: deterministic randomness without a crate.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

const PROPERTY_CSS: &str = "
    :root { --gap: 3px; color-scheme: light dark }
    .a { color: red; --gap: 7px }
    .b { margin-left: var(--gap) }
    .a + .b { z-index: 1 }
    .a ~ .c { width: 10px }
    .a .b { padding-left: 2px }
    :hover { background-color: light-dark(rgb(1, 1, 1), rgb(2, 2, 2)) }
    div:hover > p { opacity: 0.5 }
    :focus-within { border-left: 1px solid }
    :focus { outline-color: red; z-index: 4 }
    :target { font-size: 20px }
    section:has(> .a) { text-indent: 5px }
    li:nth-child(odd) { list-style-type: square }
    li:last-child::marker { color: blue }
    :empty { min-height: 1px }
    [data-x] { max-width: 50% }
    p:not(.b)::before { content: \"[\" attr(title) \"]\" counter(c); display: inline-block }
    .c::after { content: none }
    .hide { display: none }
    :link { z-index: 6 }
    a:visited { color: rgb(9, 9, 9) }
    [dir=auto] { unicode-bidi: plaintext }
    ul li:first-child::first-letter { font-weight: bold }
    em { font-size: 2ch }
    input:checked { color: rgb(3, 3, 3) }
    :checked + span { z-index: 8 }
    div:has(> :indeterminate) { opacity: 0.25 }
    :disabled { width: 7px }
    section:enabled, input:enabled { text-indent: 3px }
    p:read-only { padding-top: 1px }
    :read-write ~ em { font-weight: bold }
    :placeholder-shown { background-color: rgb(4, 4, 4) }
    form :default, :default { z-index: 9 }
    div:valid > span { color: rgb(5, 5, 5) }
    :invalid { border-top: 2px solid }
    input:required { margin-top: 1px }
    input:optional { margin-bottom: 2px }
    input::placeholder { color: rgb(6, 6, 6) }
    .a::selection { background-color: rgb(7, 7, 7) }
    div:last-child span, section:first-child em { padding-right: 3px }
    .c + div a, .b ~ section > p { margin-right: 4px }
    :has(+ * .b) { padding-bottom: 6px }
    p:has(~ section .a) { margin-left: 3px }
    div:has(+ .c) span { border-bottom: 3px solid }
    :has(> li:nth-child(2)) { max-height: 40px }
";

const TAGS: &[&str] = &[
    "div", "p", "span", "section", "ul", "li", "a", "em", "input",
];

const FORM_STATES: [ElementState; 8] = [
    ElementState::CHECKED,
    ElementState::INDETERMINATE,
    ElementState::DISABLED,
    ElementState::READ_WRITE,
    ElementState::PLACEHOLDER_SHOWN,
    ElementState::DEFAULT,
    ElementState::VALID,
    ElementState::INVALID,
];
const CLASSES: &[&str] = &["a", "b", "c", "hide", "a b", ""];

fn random_doc(rng: &mut Rng) -> Document {
    let mut b = DocBuilder::new("https://example.com/")
        .open("html", &[("id", "html")])
        .open("head", &[])
        .close()
        .open("body", &[]);
    let mut depth = 0;
    for i in 0..40 {
        let tag = TAGS[rng.below(TAGS.len())];
        let class = CLASSES[rng.below(CLASSES.len())];
        let id = format!("n{i}");
        let mut attrs = vec![("id", id.as_str()), ("class", class)];
        if tag == "a" {
            attrs.push(("href", "/x"));
        }
        if rng.below(5) == 0 {
            attrs.push(("title", "t"));
        }
        if rng.below(8) == 0 {
            attrs.push(("dir", "auto"));
        }
        b = b.open(tag, &attrs);
        depth += 1;
        if rng.below(3) == 0 {
            b = b.text(if rng.below(2) == 0 {
                "hello"
            } else {
                "שלום"
            });
        }
        while depth > 0 && rng.below(3) != 0 {
            b = b.close();
            depth -= 1;
        }
    }
    for _ in 0..depth {
        b = b.close();
    }
    b.close().close().finish()
}

fn random_element(doc: &Document, rng: &mut Rng) -> Option<NodeId> {
    let els: Vec<NodeId> = doc
        .descendants(doc.root())
        .filter(|&n| doc.node(n).is_element())
        .collect();
    (!els.is_empty()).then(|| els[rng.below(els.len())])
}

fn mutate(doc: &mut Document, rng: &mut Rng) {
    let Some(e) = random_element(doc, rng) else {
        return;
    };
    let body = doc.body().unwrap();
    match rng.below(14) {
        0 => doc.set_hover(Some(e)),
        1 => doc.set_focus(Some(e)),
        2 => doc.set_target(Some(e)),
        3 => doc.set_attribute(e, "class", CLASSES[rng.below(CLASSES.len())]),
        4 => {
            if rng.below(2) == 0 {
                doc.set_attribute(e, "data-x", "1");
            } else {
                doc.remove_attribute(e, "data-x");
            }
        }
        5 => {
            let tag = TAGS[rng.below(TAGS.len())];
            let n = doc.create_element(tag, Vec::new());
            doc.set_attribute(n, "class", CLASSES[rng.below(CLASSES.len())]);
            let child = doc.create_element("span", Vec::new());
            doc.append_child(n, child);
            if rng.below(2) == 0 || doc.node(e).first_child().is_none() {
                doc.append_child(e, n);
            } else {
                let first = doc.node(e).first_child().unwrap();
                doc.insert_before(e, n, first);
            }
        }
        6 => {
            if e != body
                && e != doc.document_element().unwrap()
                && !doc.element(e).unwrap().is("head")
            {
                doc.detach(e);
            }
        }
        7 => {
            if let Some(t) = doc.children(e).find(|&c| doc.node(c).is_text()) {
                doc.set_text(t, if rng.below(2) == 0 { "" } else { "abc" });
            } else {
                doc.append_text(e, "x");
            }
        }
        8 => {
            let on = rng.below(2) == 0;
            doc.set_element_state(e, ElementState::VISITED, on);
        }
        9 => doc.set_attribute(
            e,
            "style",
            if rng.below(2) == 0 {
                "--gap: 11px; color: blue"
            } else {
                ""
            },
        ),
        10 => {
            // Move an element elsewhere.
            if let Some(t) = random_element(doc, rng)
                && t != e
                && !doc.ancestors(t).any(|a| a == e)
                && e != body
                && e != doc.document_element().unwrap()
                && !doc.element(e).unwrap().is("head")
            {
                doc.append_child(t, e);
            }
        }
        11 => {
            let f = FORM_STATES[rng.below(FORM_STATES.len())];
            let on = rng.below(2) == 0;
            doc.set_element_state(e, f, on);
        }
        12 => match rng.below(4) {
            0 => doc.set_attribute(e, "placeholder", "hint"),
            1 => doc.set_attribute(e, "placeholder", ""),
            2 => doc.set_attribute(e, "required", ""),
            _ => {
                doc.remove_attribute(e, "required");
                doc.remove_attribute(e, "placeholder");
            }
        },
        _ => doc.set_hover(None),
    }
}

#[test]
fn restyle_equals_full_recompute_randomized() {
    let engine = CssEngine::new();
    let s = sheets(&engine, &[PROPERTY_CSS]);
    let mut seen = [0usize; StyleDamage::Relayout as usize + 1];
    for seed in 0..200u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let m = media(
            800.0,
            if seed % 2 == 0 {
                ColorScheme::Light
            } else {
                ColorScheme::Dark
            },
        );
        let mut doc = random_doc(&mut rng);
        let mut map = compute(&engine, &doc, &s, &m);
        doc.set_change_tracking(true);
        for step in 0..6 {
            for _ in 0..1 + rng.below(3) {
                mutate(&mut doc, &mut rng);
            }
            let changes = doc.take_changes();
            let damage = restyle(&engine, &doc, &s, &m, &mut map, &changes);
            seen[damage as usize] += 1;
            let fresh = compute(&engine, &doc, &s, &m);
            assert_same(
                &doc,
                &map,
                &fresh,
                &format!("seed {seed} step {step} ({damage:?})"),
            );
        }
    }
    // The mutations exercise every damage class.
    assert!(
        [
            StyleDamage::None,
            StyleDamage::Repaint,
            StyleDamage::Relayout
        ]
        .iter()
        .all(|&d| seen[d as usize] > 20),
        "damage counts None/Repaint/Transform/Relayout: {seen:?}"
    );
}

/// `:has()` inside `:is()` and `:not()`, each rule on its own: others in the
/// same sheet would mark what one of them forgets.
#[test]
fn nested_has_restyles_equal_a_full_recompute() {
    let engine = CssEngine::new();
    let m = media(800.0, ColorScheme::Light);
    for selector in [
        ".a:not(:has(.b)) > :not(.c)",
        ".a:not(:has(> .b)) .c",
        ".a:not(:has(+ .b)) *",
        ".a:is(:has(.b), .c) + *",
        ".a:has(.c) > .b:not(:has(span)) > :not(em)",
        ":is(.a > .b:has(.c)) *",
        ":is(.a .b:not(:has([data-x])) > .c)",
        ":is(.a:not(:has(.b > .c)) > :not(.b))::after",
        ":not(:is(.a:has(.b), .c)) > .b",
        ":is(:not(:has(.a)), .b) > span",
        ".a:not(:is(.b:has(:hover))) :first-child",
        "div:not(:is(:not(:has(.a)))) > *",
    ] {
        let s = sheets(
            &engine,
            &[&format!("{selector} {{ content: 'x'; padding-left: 3px }}")],
        );
        for seed in 0..60u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let mut doc = random_doc(&mut rng);
            let mut map = compute(&engine, &doc, &s, &m);
            doc.set_change_tracking(true);
            for step in 0..6 {
                for _ in 0..1 + rng.below(3) {
                    mutate(&mut doc, &mut rng);
                }
                let changes = doc.take_changes();
                restyle(&engine, &doc, &s, &m, &mut map, &changes);
                let fresh = compute(&engine, &doc, &s, &m);
                let context = format!("{selector} seed {seed} step {step}");
                assert_same(&doc, &map, &fresh, &context);
            }
        }
    }
}

/// Sheets the sheet-set property test inserts and removes (with the
/// document's own [`PROPERTY_CSS`]).
const SHEET_POOL: &[&str] = &[
    ".a { color: blue } .b .c { z-index: 3 } :root { font-size: 20px } em { margin-left: 2rem }",
    "@media (min-width: 500px) { .c { width: 5px } } @media (max-width: 500px) { .c { width: 9px } }",
    "section > p::after { content: 'x' } li::marker { color: red } div:has(> span) { padding-left: 3px }",
    ".hide { display: block } .a .hide { display: none } span { --gap: 13px }",
    "a:visited { background-color: rgb(1, 2, 3) } :link { color: rgb(4, 5, 6) }",
    ":root { --gap: 1px; color-scheme: dark } p { margin-top: var(--gap) } input::placeholder { color: blue }",
    "#n3 ~ * { opacity: 0.5 } .a + * .b { z-index: 2 } [title] span { font-weight: bold }",
    ".c [data-x] { min-width: 2px } #n5 li, #n7 > .b { list-style-type: none } :focus-within em { padding-top: 4px }",
    "@media (prefers-color-scheme: dark) { div { border-left: 3px solid } } .b::first-letter { color: red }",
];

/// `restyle_sheets` ≡ `compute_styles` while sheets are inserted, removed
/// and reordered between (and together with) random DOM mutations.
#[test]
fn restyle_sheets_equals_full_recompute_randomized() {
    let engine = CssEngine::new();
    let pool = sheets(&engine, SHEET_POOL);
    let own = sheets(&engine, &[PROPERTY_CSS]);
    let mut seen = [0usize; StyleDamage::Relayout as usize + 1];
    for seed in 0..120u64 {
        let mut rng = Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1);
        let m = media(
            if seed % 3 == 0 { 400.0 } else { 800.0 },
            if seed % 2 == 0 {
                ColorScheme::Light
            } else {
                ColorScheme::Dark
            },
        );
        let mut doc = random_doc(&mut rng);
        let mut set: Vec<Arc<dyn Stylesheet>> = own.clone();
        let mut map = compute(&engine, &doc, &set, &m);
        doc.set_change_tracking(true);
        for step in 0..8 {
            match rng.below(6) {
                0 | 1 => {
                    let s = pool[rng.below(pool.len())].clone();
                    let at = rng.below(set.len() + 1);
                    set.insert(at, s);
                }
                2 if set.len() > 1 => {
                    set.remove(rng.below(set.len()));
                }
                3 if set.len() > 2 => {
                    let (i, j) = (rng.below(set.len()), rng.below(set.len()));
                    set.swap(i, j);
                }
                _ => {}
            }
            for _ in 0..rng.below(3) {
                mutate(&mut doc, &mut rng);
            }
            let changes = doc.take_changes();
            let damage = engine.restyle_sheets(
                &StyleInput {
                    document: &doc,
                    author_sheets: &set,
                    scoped_sheets: &[],
                    container_sizes: &NO_SIZES,
                    media: &m,
                    text: &FixedWidthText,
                },
                &mut map,
                &changes,
            );
            seen[damage as usize] += 1;
            let fresh = compute(&engine, &doc, &set, &m);
            assert_same(
                &doc,
                &map,
                &fresh,
                &format!("seed {seed} step {step} ({damage:?})"),
            );
        }
    }
    assert!(
        [
            StyleDamage::None,
            StyleDamage::Repaint,
            StyleDamage::Relayout
        ]
        .iter()
        .all(|&d| seen[d as usize] > 20),
        "damage counts None/Repaint/Transform/Relayout: {seen:?}"
    );
}

#[test]
fn restyle_inserted_subtree_and_removal() {
    let engine = CssEngine::new();
    let s = sheets(
        &engine,
        &["li:last-child { color: red } .new span { z-index: 2 }"],
    );
    let m = media(800.0, ColorScheme::Light);
    let mut doc = page(|b| {
        b.open("ul", &[("id", "ul")])
            .open("li", &[("id", "l1")])
            .close()
            .open("li", &[("id", "l2")])
            .close()
            .close()
    });
    let mut map = compute(&engine, &doc, &s, &m);
    doc.set_change_tracking(true);
    // A detached subtree built and then inserted records one Children entry.
    let li = doc.create_element("li", Vec::new());
    doc.set_attribute(li, "class", "new");
    let span = doc.create_element("span", Vec::new());
    doc.append_child(li, span);
    let ul = find(&doc, "ul");
    doc.append_child(ul, li);
    let changes = doc.take_changes();
    assert_eq!(
        restyle(&engine, &doc, &s, &m, &mut map, &changes),
        StyleDamage::Relayout
    );
    assert_eq!(map.get(li).unwrap().color, RED);
    assert_eq!(map.get(span).unwrap().z_index, Some(2));
    assert_ne!(
        map.get(find(&doc, "l2")).unwrap().color,
        RED,
        "no longer last"
    );
    doc.detach(li);
    let changes = doc.take_changes();
    restyle(&engine, &doc, &s, &m, &mut map, &changes);
    assert!(
        map.get(li).is_none() && map.get(span).is_none(),
        "removed nodes swept"
    );
    assert_eq!(map.get(find(&doc, "l2")).unwrap().color, RED);
    assert_same(&doc, &map, &compute(&engine, &doc, &s, &m), "after removal");
    doc.recycle(li);
    let changes = doc.take_changes();
    assert_eq!(
        restyle(&engine, &doc, &s, &m, &mut map, &changes),
        StyleDamage::None
    );
}

// ---------------------------------------------------------------------------
// Pseudo-elements and generated content
// ---------------------------------------------------------------------------

#[test]
fn before_after_content_and_counters() {
    let s = style(
        page(|b| {
            b.open("p", &[("id", "x"), ("title", "T")])
                .text("t")
                .close()
                .open("p", &[("id", "y"), ("class", "none")])
                .close()
                .open("div", &[("id", "flex")])
                .close()
        }),
        &[
            "p::before { content: \"x\" attr(title) counter(c) counters(d, \".\", upper-roman) open-quote url(i.png); color: red } \
           p:after { content: no-close-quote; display: none } p.none::before { content: none } \
           p { counter-reset: c 2 d; counter-increment: c; counter-set: e 5 } \
           #flex { display: flex } #flex::before { content: '' } p::selection { color: blue }",
        ],
    );
    let before = s
        .pseudo("x", PseudoElement::Before)
        .expect("::before generated");
    assert_eq!(before.color, RED);
    assert_eq!(before.display, Display::Inline);
    let Content::Items(items) = &before.content else {
        panic!("{:?}", before.content)
    };
    assert_eq!(
        &**items,
        &[
            ContentItem::Text("x".into()),
            ContentItem::Text("T".into()),
            ContentItem::Counter {
                name: "c".into(),
                style: ListStyleType::Decimal
            },
            ContentItem::Counters {
                name: "d".into(),
                separator: ".".into(),
                style: ListStyleType::UpperRoman
            },
            ContentItem::OpenQuote,
            ContentItem::Image(Arc::new(
                Url::parse("https://example.com/css/i.png").unwrap()
            )),
        ]
    );
    assert!(
        s.pseudo("x", PseudoElement::After).is_none(),
        "display: none → no box"
    );
    assert!(
        s.pseudo("y", PseudoElement::Before).is_none(),
        "content: none → no box"
    );
    assert_eq!(
        s.get("x").content,
        Content::Normal,
        "content is Normal on elements"
    );
    let x = s.get("x");
    assert_eq!(
        x.counter_reset.as_deref(),
        Some(
            &[
                CounterChange {
                    name: "c".into(),
                    value: 2
                },
                CounterChange {
                    name: "d".into(),
                    value: 0
                }
            ][..]
        )
    );
    assert_eq!(
        x.counter_increment.as_deref(),
        Some(
            &[CounterChange {
                name: "c".into(),
                value: 1
            }][..]
        )
    );
    assert_eq!(
        x.counter_set.as_deref(),
        Some(
            &[CounterChange {
                name: "e".into(),
                value: 5
            }][..]
        )
    );
    assert_eq!(
        s.pseudo("flex", PseudoElement::Before).unwrap().display,
        Display::Block,
        "::before of a flex container is a blockified flex item"
    );
    assert!(s.pseudo("body", PseudoElement::Before).is_none());
}

#[test]
fn marker_first_line_first_letter_and_quotes() {
    let s = style(
        page(|b| {
            b.open("ul", &[])
                .open("li", &[("id", "li")])
                .text("item")
                .close()
                .close()
                .open("p", &[("id", "p")])
                .text("para")
                .close()
                .open("span", &[("id", "span")])
                .text("inline")
                .close()
                .open("q", &[("id", "q")])
                .text("quote")
                .close()
        }),
        &[
            "li::marker { color: red; content: '-' } p::marker { color: red } \
           p::first-line { font-weight: bold } ::first-letter { font-size: 2em } span::first-line { color: red }",
        ],
    );
    let marker = s
        .pseudo("li", PseudoElement::Marker)
        .expect("marker on list item");
    assert_eq!(marker.color, RED);
    assert_eq!(
        marker.content,
        Content::Items(Arc::from([ContentItem::Text("-".into())]))
    );
    assert!(
        s.pseudo("p", PseudoElement::Marker).is_none(),
        "not a list item"
    );
    assert_eq!(
        s.pseudo("p", PseudoElement::FirstLine)
            .unwrap()
            .font_weight
            .0,
        700
    );
    assert_eq!(
        s.pseudo("p", PseudoElement::FirstLetter).unwrap().font_size,
        32.0
    );
    assert!(
        s.pseudo("span", PseudoElement::FirstLine).is_none(),
        "inline: not a block container"
    );
    assert!(s.pseudo("span", PseudoElement::FirstLetter).is_none());
    let q = s.pseudo("q", PseudoElement::Before).expect("UA q::before");
    assert_eq!(
        q.content,
        Content::Items(Arc::from([ContentItem::OpenQuote]))
    );
    assert!(s.pseudo("q", PseudoElement::After).is_some());
}

// ---------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------

#[test]
fn mixed_calc_is_calc_length() {
    let s = one(
        "div",
        &[],
        "div { width: calc(100% - 20px); max-width: min(100%, 600px); margin-left: max(50% - 20px, 0px); \
         min-width: clamp(100px, 50%, 300px); padding-left: calc(10% + 1em); left: calc(50%) }",
    );
    let x = s.get("x");
    let LengthPercentageAuto::Calc(w) = x.width else {
        panic!("{:?}", x.width)
    };
    assert_eq!((w.px, w.percent), (-20.0, 1.0));
    assert_eq!(w.min_px, 0.0, "width is clamped at 0");
    let LengthPercentageAuto::Calc(m) = x.max_width else {
        panic!("{:?}", x.max_width)
    };
    assert_eq!((m.px, m.percent, m.max_px), (0.0, 1.0, 600.0));
    assert_eq!(m.resolve(1000.0), 600.0);
    assert_eq!(
        x.margin.left,
        LengthPercentageAuto::Calc(CalcLength {
            px: -20.0,
            percent: 0.5,
            min_px: 0.0,
            max_px: f32::INFINITY
        })
    );
    let LengthPercentageAuto::Calc(c) = x.min_width else {
        panic!()
    };
    assert_eq!((c.min_px, c.max_px), (100.0, 300.0));
    assert_eq!(
        x.padding.left,
        LengthPercentage::Calc(CalcLength::linear(16.0, 0.1))
    );
    assert_eq!(x.inset.left, LengthPercentageAuto::Percent(0.5));
}

#[test]
fn ch_and_ex_from_text_system() {
    let s = one(
        "div",
        &[],
        "div { font-family: monospace; font-size: 20px; width: 3ch; height: 2ex; margin-left: calc(1ch + 1px) } \
         #parent { font-size: 10px } div { padding-left: 1ex }",
    );
    let x = s.get("x");
    let desc = FontDescriptor::from_style(x);
    let zero = FixedWidthText.shape("0", &desc).width;
    let xh = FixedWidthText.font_metrics(&desc).x_height;
    assert_eq!(x.width, LengthPercentageAuto::Px(3.0 * zero));
    assert_eq!(x.height, LengthPercentageAuto::Px(2.0 * xh));
    assert_eq!(x.margin.left, LengthPercentageAuto::Px(zero + 1.0));
    assert_eq!(x.padding.left, LengthPercentage::Px(xh));
    let s = one(
        "span",
        &[],
        "#parent { font-size: 10px } span { font-size: 4ex }",
    );
    assert_eq!(
        s.get("x").font_size,
        20.0,
        "font-size ex uses the parent font"
    );
}

#[test]
fn elliptical_and_percentage_radii() {
    let s = one(
        "div",
        &[],
        "div { border-radius: 10px / 20%; border-top-right-radius: 5px 1em; border-bottom-left-radius: 30% }",
    );
    let r = s.get("x").border_radius;
    assert_eq!(
        r[0],
        CornerRadius {
            x: LengthPercentage::Px(10.0),
            y: LengthPercentage::Percent(0.2)
        }
    );
    assert_eq!(
        r[1],
        CornerRadius {
            x: LengthPercentage::Px(5.0),
            y: LengthPercentage::Px(16.0)
        }
    );
    assert_eq!(
        r[2],
        CornerRadius {
            x: LengthPercentage::Px(10.0),
            y: LengthPercentage::Percent(0.2)
        }
    );
    assert_eq!(
        r[3],
        CornerRadius {
            x: LengthPercentage::Percent(0.3),
            y: LengthPercentage::Percent(0.3)
        }
    );
    let s = one(
        "div",
        &[],
        "div { border-radius: 1px 2px 3px 4px / 5px 6px }",
    );
    let r = s.get("x").border_radius;
    assert_eq!(
        r[2],
        CornerRadius {
            x: LengthPercentage::Px(3.0),
            y: LengthPercentage::Px(5.0)
        }
    );
    assert_eq!(
        r[3],
        CornerRadius {
            x: LengthPercentage::Px(4.0),
            y: LengthPercentage::Px(6.0)
        }
    );
}

#[test]
fn color_scheme_light_dark_and_system_colors() {
    let css = ":root { color-scheme: light dark } p { color: light-dark(red, blue); background-color: Canvas } \
               .light { color-scheme: light } .light p { color: light-dark(red, blue) }";
    let doc = || {
        page(|b| {
            b.open("p", &[("id", "p")])
                .close()
                .open("div", &[("class", "light")])
                .open("p", &[("id", "q")])
                .close()
                .close()
                .open("a", &[("id", "a"), ("href", "/")])
                .close()
        })
    };
    let light = style_m(doc(), &[css], &media(800.0, ColorScheme::Light));
    let dark = style_m(doc(), &[css], &media(800.0, ColorScheme::Dark));
    assert_eq!(light.get("p").color, RED);
    assert_eq!(dark.get("p").color, BLUE);
    assert_eq!(light.get("p").background_color, Color::WHITE);
    assert_eq!(dark.get("p").background_color, Color::rgb(0x12, 0x12, 0x12));
    assert_eq!(dark.get("html").color_scheme, ColorScheme::Dark);
    assert_eq!(dark.get("html").color, Color::WHITE, "dark UA text color");
    assert_ne!(
        dark.get("a").color,
        Color::rgb(0, 0, 0xEE),
        "dark UA link color"
    );
    assert_eq!(dark.get("q").color, RED, "color-scheme: light opts out");
    assert_eq!(light.get("html").color_scheme, ColorScheme::Light);
    // Without opting in, a dark preference keeps the light scheme.
    let plain = style_m(
        doc(),
        &["p { color: light-dark(red, blue) }"],
        &media(800.0, ColorScheme::Dark),
    );
    assert_eq!(plain.get("p").color, RED);
    assert_eq!(plain.get("html").color, Color::BLACK);
    // `<meta name=color-scheme>` opts the root in.
    let meta = DocBuilder::new("https://example.com/")
        .open("html", &[("id", "html")])
        .open("head", &[])
        .open(
            "meta",
            &[("name", "color-scheme"), ("content", "dark light")],
        )
        .close()
        .close()
        .open("body", &[("id", "body")])
        .close()
        .close()
        .finish();
    let m = style_m(meta, &[], &media(800.0, ColorScheme::Dark));
    assert_eq!(m.get("body").color_scheme, ColorScheme::Dark);
    assert_eq!(m.get("body").color, Color::WHITE);
}

#[test]
fn import_media_and_sheet_media() {
    let engine = CssEngine::new();
    let sheet = engine.parse_stylesheet(
        "@import url(x.css) print; @import 'y.css'; p { color: red }",
        &base(),
        &[],
    );
    let imports = sheet.imports();
    assert_eq!(imports[0].url.as_str(), "https://example.com/css/x.css");
    assert_eq!(imports[0].media.as_deref(), Some("print"));
    assert_eq!(imports[1].media, None);
    let conditional = engine.parse_stylesheet(
        "p { color: red }",
        &base(),
        &["(max-width: 600px)", "screen"],
    );
    let doc = page(|b| b.open("p", &[("id", "p")]).close());
    let narrow = compute(
        &engine,
        &doc,
        std::slice::from_ref(&conditional),
        &media(500.0, ColorScheme::Light),
    );
    let wide = compute(
        &engine,
        &doc,
        std::slice::from_ref(&conditional),
        &media(800.0, ColorScheme::Light),
    );
    assert_eq!(narrow.get(find(&doc, "p")).unwrap().color, RED);
    assert_eq!(wide.get(find(&doc, "p")).unwrap().color, Color::BLACK);
    let print = engine.parse_stylesheet("p { color: red }", &base(), &["print"]);
    let map = compute(&engine, &doc, &[print], &media(500.0, ColorScheme::Light));
    assert_eq!(map.get(find(&doc, "p")).unwrap().color, Color::BLACK);
}

#[test]
fn grid_names_areas_and_auto_repeat() {
    let s = style(
        page(|b| {
            b.open("div", &[("id", "g")])
                .open("header", &[("id", "hd")])
                .close()
                .open("main", &[("id", "mn")])
                .close()
                .open("nav", &[("id", "nv")])
                .close()
                .close()
                .open("div", &[("id", "auto")])
                .close()
        }),
        &["#g { display: grid; grid-template-columns: [full-start] 100px [content-start] 1fr [content-end] fit-content(200px) [full-end]; \
                grid-template-areas: 'head head head' 'side main main' }
           #hd { grid-area: head } #mn { grid-column: content-start / full-end; grid-row: 2 } #nv { grid-row: side; grid-column: side-start / 2 content-end }
           #auto { display: grid; grid-template-columns: repeat(auto-fill, minmax(100px, 1fr)); grid-template-rows: repeat(auto-fit, 50px) 1fr }"],
    );
    let g = s.get("g");
    assert_eq!(
        g.grid_template_columns[2],
        TrackSize::FitContent(LengthPercentage::Px(200.0))
    );
    let hd = s.get("hd");
    assert_eq!(
        (
            hd.grid_row_start,
            hd.grid_row_end,
            hd.grid_column_start,
            hd.grid_column_end
        ),
        (
            GridLine::Line(1),
            GridLine::Line(2),
            GridLine::Line(1),
            GridLine::Line(4)
        )
    );
    let mn = s.get("mn");
    assert_eq!(
        (mn.grid_column_start, mn.grid_column_end),
        (GridLine::Line(2), GridLine::Line(4))
    );
    assert_eq!(
        (mn.grid_row_start, mn.grid_row_end),
        (GridLine::Line(2), GridLine::Auto)
    );
    let nv = s.get("nv");
    assert_eq!(
        (nv.grid_row_start, nv.grid_row_end),
        (GridLine::Line(2), GridLine::Line(3))
    );
    assert_eq!(
        (nv.grid_column_start, nv.grid_column_end),
        (GridLine::Line(1), GridLine::Implicit(1)),
        "2nd content-end does not exist"
    );
    let a = s.get("auto");
    assert_eq!(
        a.grid_template_columns,
        vec![TrackSize::AutoRepeat {
            fit: false,
            tracks: Arc::from([TrackSize::MinMax(
                Box::new(TrackSize::Px(100.0)),
                Box::new(TrackSize::Fr(1.0))
            )]),
        }]
    );
    assert_eq!(
        a.grid_template_rows,
        vec![
            TrackSize::AutoRepeat {
                fit: true,
                tracks: Arc::from([TrackSize::Px(50.0)])
            },
            TrackSize::Fr(1.0)
        ]
    );
}

#[test]
fn grid_calc_track() {
    let s = style(
        page(|b| b.open("div", &[("id", "g")]).close()),
        &["#g { display: grid; grid-template-columns: calc(100% - 20px) 1fr }"],
    );
    assert_eq!(
        s.get("g").grid_template_columns,
        vec![
            // Track sizes are non-negative, so the cascade clamps at 0.
            TrackSize::Calc(lumen_common::style::CalcLength {
                px: -20.0,
                percent: 1.0,
                min_px: 0.0,
                max_px: f32::INFINITY,
            }),
            TrackSize::Fr(1.0)
        ]
    );
}

#[test]
fn table_properties_and_cellspacing() {
    let s = style(
        page(|b| {
            b.open("table", &[("id", "t"), ("cellspacing", "5")])
                .open("caption", &[("id", "cap")])
                .close()
                .open("tr", &[])
                .open("td", &[("id", "td")])
                .close()
                .close()
                .close()
                .open("table", &[("id", "plain")])
                .close()
        }),
        &[
            "#t { border-collapse: collapse; table-layout: fixed; caption-side: bottom } #plain { border-spacing: 1px 3px }",
        ],
    );
    let t = s.get("t");
    assert_eq!(t.border_collapse, BorderCollapse::Collapse);
    assert_eq!(t.table_layout, TableLayout::Fixed);
    assert_eq!(t.border_spacing, Size::new(5.0, 5.0), "cellspacing hint");
    assert_eq!(
        s.get("td").border_collapse,
        BorderCollapse::Collapse,
        "inherited"
    );
    assert_eq!(s.get("cap").caption_side, CaptionSide::Bottom);
    assert_eq!(s.get("td").table_layout, TableLayout::Auto, "not inherited");
    assert_eq!(s.get("plain").border_spacing, Size::new(1.0, 3.0));
    let ua = style(page(|b| b.open("table", &[("id", "t")]).close()), &[]);
    assert_eq!(
        ua.get("t").border_spacing,
        Size::new(2.0, 2.0),
        "UA default"
    );
}

#[test]
fn direction_and_unicode_bidi() {
    let s = style(
        page(|b| {
            b.open("div", &[("id", "rtl"), ("dir", "rtl")])
                .open("p", &[("id", "inner")])
                .close()
                .close()
                .open("div", &[("id", "auto"), ("dir", "auto")])
                .text("  123 مرحبا")
                .close()
                .open("bdi", &[("id", "bdi")])
                .text("abc")
                .close()
                .open("bdo", &[("id", "bdo"), ("dir", "rtl")])
                .close()
                .open("p", &[("id", "css")])
                .close()
        }),
        &["#css { direction: rtl; unicode-bidi: embed } #rtl { direction: ltr }"],
    );
    assert_eq!(
        s.get("rtl").direction,
        Direction::Ltr,
        "author CSS beats the hint"
    );
    let s2 = style(
        page(|b| {
            b.open("div", &[("id", "rtl"), ("dir", "RTL")])
                .open("p", &[("id", "inner")])
                .close()
                .close()
        }),
        &[],
    );
    assert_eq!(
        s2.get("rtl").direction,
        Direction::Rtl,
        "dir=rtl → direction: rtl"
    );
    assert_eq!(s2.get("inner").direction, Direction::Rtl, "inherited");
    assert_eq!(s2.get("rtl").unicode_bidi, UnicodeBidi::Isolate);
    assert_eq!(
        s.get("auto").direction,
        Direction::Rtl,
        "dir=auto from first strong character"
    );
    assert_eq!(s.get("bdi").direction, Direction::Ltr);
    assert_eq!(s.get("bdi").unicode_bidi, UnicodeBidi::Isolate);
    assert_eq!(s.get("bdo").unicode_bidi, UnicodeBidi::IsolateOverride);
    assert_eq!(s.get("css").direction, Direction::Rtl);
    assert_eq!(s.get("css").unicode_bidi, UnicodeBidi::Embed);
    let x = one(
        "p",
        &[],
        "p { all: initial; direction: rtl } #parent { direction: rtl } #x { all: unset }",
    );
    assert_eq!(
        x.get("x").direction,
        Direction::Rtl,
        "`all` does not reset direction"
    );
}

// ---------------------------------------------------------------------------
// Benchmarks
// ---------------------------------------------------------------------------

fn bench_doc() -> (Document, String) {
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
    css.push_str("p:hover { color: red } section:hover > div { background-color: #eee } .c7:hover span { color: blue }\n");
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
    (b.close().close().finish(), css)
}

/// 5,000 elements × 2,000 rules (< 100 ms) and hover restyles (< 5 ms) in
/// release. Run: `cargo test -p lumen-css --release -- --ignored --nocapture`.
#[test]
#[ignore]
fn bench_compute_and_hover_restyle() {
    let (mut doc, css) = bench_doc();
    let engine = CssEngine::new();
    let s = vec![engine.parse_stylesheet(&css, &base(), &[])];
    let m = media(1280.0, ColorScheme::Light);
    let t0 = std::time::Instant::now();
    let mut map = compute(&engine, &doc, &s, &m);
    let full = t0.elapsed();
    doc.set_change_tracking(true);
    let ps: Vec<NodeId> = doc.elements_by_tag("p").collect();
    let mut worst = std::time::Duration::ZERO;
    let mut damages = Vec::new();
    for (i, &p) in ps.iter().enumerate().step_by(ps.len() / 20) {
        doc.set_hover(Some(p));
        let changes = doc.take_changes();
        let t = std::time::Instant::now();
        let d = restyle(&engine, &doc, &s, &m, &mut map, &changes);
        worst = worst.max(t.elapsed());
        damages.push((i, d));
    }
    let elements = doc.ids().filter(|&id| doc.element(id).is_some()).count();
    println!("{elements} elements, 2000 rules: compute {full:?}, worst hover restyle {worst:?}");
    assert!(elements >= 5000);
    assert!(
        damages.iter().all(|(_, d)| *d == StyleDamage::Repaint),
        "{damages:?}"
    );
    assert_same(&doc, &map, &compute(&engine, &doc, &s, &m), "bench");
    if !cfg!(debug_assertions) {
        assert!(full.as_millis() < 100, "compute took {full:?}");
        assert!(worst.as_micros() < 5000, "hover restyle took {worst:?}");
    }
}

static NO_SIZES: std::sync::LazyLock<
    std::collections::HashMap<lumen_common::dom::NodeId, lumen_common::style::ContainerSize>,
> = std::sync::LazyLock::new(std::collections::HashMap::new);
