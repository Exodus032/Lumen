//! Style sheets, selectors and values over damaged input.

use std::collections::HashMap;

use lumen_common::Url;
use lumen_common::dom::{Document, HtmlParser, NodeId};
use lumen_common::fakes::FixedWidthText;
use lumen_common::geom::Size;
use lumen_common::style::{Color, ColorScheme, MediaContext, StyleEngine, StyleInput, StyleMap};
use lumen_css::CssEngine;
use lumen_damage::{Check, Meter};
use lumen_html::Html5everParser;

#[global_allocator]
static METER: Meter = Meter;

const PAGE: &str = r#"<!DOCTYPE html><html class="a b"><body id=i style="--x: 1px; color: red"><div class="a"><p class=b k=x>one<span>two</span></p>
<p>three<input type=checkbox checked></p></div><ul><li><li class=c><a href="/x">x</a></ul><table><td>1</table></body></html>"#;

const RULES: &str = r#"@charset "utf-8"; @import url("a.css") layer(l) supports(display: grid) screen and (min-width: 9px);
@layer base, l; @namespace svg url(http://www.w3.org/2000/svg);
:root { --a: 1px; --b: calc(var(--a) * 2); --c: var(--d, var(--b)); --e: { x: y } }
html .a > p.b[k="x" i]:not(:first-child, .c) ~ p::before, a:is(:hover, :focus-visible):nth-child(2n + 1 of .c) { content: "\201C" attr(k) counter(n, upper-roman); }
.a { margin: -1px auto 2em; font: italic bold 12px/1.5 "A B", serif; background: url(x.png) no-repeat center / cover, linear-gradient(45deg, red, rgb(0 0 0 / 50%) 20%); &:hover { color: blue } .c & { width: 1px } }
.b { width: calc(100% - (var(--b) + 3 * 2vw)); transform: translate(10%, 1px) rotate(.5turn) matrix3d(1,0,0,0,0,1,0,0,0,0,1,0,0,0,0,1); clip-path: path("M0 0L9 9z"); }
.c { grid-template: "a b" 1fr "c ." minmax(1px, 2fr) / repeat(auto-fill, minmax(10px, 1fr)) [x] 2em; animation: k 1s steps(3, jump-end) infinite; transition: all .2s cubic-bezier(.1,.7,1,.1); }
li { color: color-mix(in oklch, red 20%, light-dark(#fff, hsl(from red h s l))); width: clamp(1px, 5%, min(9px, 2em)); height: round(up, sin(30deg) * 9px, 2px); }
@media (400px <= width < 900px) and (not print), print { p { color: green !important } }
@supports (display: grid) and (not (color: x)) { p { display: grid } }
@container n (min-width: 1px) and style(--a: 1px) { p { gap: 1cqw } }
@font-face { font-family: F; src: local("G"), url(f.woff2) format("woff2"); unicode-range: U+0-7F, U+4??; font-weight: 100 900 }
@keyframes k { from { left: 0 } 33.3%, 50% { left: 9px; easing: linear(0, .5 20%, 1) } to { left: 5px } }
@property --p { syntax: "<length> | auto"; inherits: true; initial-value: 0px }
@counter-style t { system: fixed; symbols: a b } @page :first { margin: 1in } @scope (.a) to (.c) { p { color: red } }
"#;

const WORDS: &[&str] = &[
    "{",
    "}",
    "(",
    ")",
    "[",
    "]",
    ";",
    ":",
    ",",
    "/*",
    "*/",
    "\"",
    "url(",
    "var(--a)",
    "var(--x,",
    "calc(",
    "min(",
    "env(x",
    ":not(",
    ":is(",
    ":has(",
    ":where(",
    "::slotted(",
    ":host(",
    ":nth-child(",
    ">",
    "~",
    "+",
    "&",
    "*",
    "|",
    "!important",
    "@media ",
    "@supports ",
    "@layer ",
    "@container ",
    "@scope",
    "inherit",
    "revert-layer",
    "%",
    "px",
    "fr",
    "e99",
    "NaN",
    "infinity",
    "-->",
    "<!--",
    "--a: var(--b)",
    "--b: var(--a)var(--a)",
    "color-mix(in hsl, ",
    "repeat(9999, ",
    "rgb(",
    "from ",
];

fn document() -> Document {
    let url = Url::parse("https://a.example/").expect("a URL");
    Html5everParser::new().parse(PAGE.as_bytes(), None, &url, false)
}

fn sheet(css: &str) {
    styled(&document(), css);
}

fn styled(doc: &Document, css: &str) -> StyleMap {
    let engine = CssEngine::new();
    let base = Url::parse("https://a.example/s.css").expect("a URL");
    let sheets = [engine.parse_stylesheet(css, &base, &["screen"])];
    sheets[0].imports();
    sheets[0].font_faces();
    let media = MediaContext {
        viewport: Size::new(800.0, 600.0),
        device_pixel_ratio: 1.0,
        color_scheme: ColorScheme::Light,
        scripting: false,
        print: false,
    };
    let styles = engine.compute_styles(&StyleInput {
        document: doc,
        author_sheets: &sheets,
        scoped_sheets: &[],
        container_sizes: &HashMap::new(),
        media: &media,
        text: &FixedWidthText,
    });
    engine.motion_targets(&styles);
    styles
}

/// The background of the first `<p>` in `body` with the sheet `css`, on a
/// thread like a tab's.
fn background(body: &str, css: &str) -> Color {
    std::thread::scope(|scope| {
        let run = || {
            let url = Url::parse("https://a.example/").expect("a URL");
            let doc = Html5everParser::new().parse(body.as_bytes(), None, &url, false);
            let styles = styled(&doc, css);
            let p = doc
                .descendants(NodeId::ROOT)
                .find(|&n| doc.element(n).is_some_and(|e| e.is("p")))
                .expect("a paragraph");
            styles.get(p).expect("its style").background_color
        };
        let tab = std::thread::Builder::new().stack_size(64 << 20);
        tab.spawn_scoped(scope, run)
            .expect("a thread")
            .join()
            .expect("no panic")
    })
}

const RED: Color = Color::rgb(255, 0, 0);

/// Each of these ran out of stack, which ends the process.
#[test]
fn references_without_an_end_are_invalid() {
    let css = "p { background: attr(x type(*), red) }";
    assert_eq!(background("<p x='attr(x type(*))'>", css), RED);
    let many = 30_000;
    let attributes: String = (0..many)
        .map(|i| format!(" x{i}='attr(x{} type(*))'", i + 1))
        .collect();
    let css = "p { background: attr(x0 type(*), red) }";
    assert_eq!(background(&format!("<p{attributes}>"), css), RED);
    let customs: String = (0..many)
        .map(|i| format!("--v{i}: var(--v{}); ", i + 1))
        .collect();
    background("<p>", &format!("p {{ {customs} background: var(--v0) }}"));
    // As far as anyone goes they work.
    let customs: String = (0..100)
        .map(|i| format!("--v{i}: var(--v{}); ", i + 1))
        .collect();
    let css = format!("p {{ {customs} --v100: red; background: var(--v0) }}");
    assert_eq!(background("<p>", &css), RED);
}

/// (2^30 calls.)
#[test]
fn functions_that_double_come_to_an_end() {
    let functions: String = (0..30)
        .map(|i| {
            format!(
                "@function --f{i}() {{ --l: --f{0}() --f{0}(); \
                 result: if(style(--l: q): blue; else: red) }} ",
                i + 1
            )
        })
        .collect();
    let end = "@function --f30() { result: red }";
    background(
        "<p>",
        &format!("{functions} {end} p {{ background: --f0() }}"),
    );
    let css = format!("{functions} {end} p {{ background: --f25() }}");
    assert_eq!(background("<p>", &css), RED);
}

/// A sum is as deep a tree as it is long.
#[test]
fn endless_sums_are_invalid() {
    let more = " + 1".repeat(400_000);
    let css =
        format!("p {{ background: red; background: rgb(from currentcolor calc(r{more}) 0 0) }}");
    assert_eq!(background("<p>", &css), RED);
    let more = " + 1%".repeat(400_000);
    background("<p>", &format!("p {{ width: calc(1px{more}) }}"));
    // Put into each other: 2,500 million operands.
    let (size, sizes) = (" + 1em".repeat(4_000), " + size".repeat(4_000));
    background(
        "<p>",
        &format!("p {{ width: calc-size(calc(1em{size}), size{sizes}) }}"),
    );
}

/// Each `&` stands for everything around it: 2^60 selectors.
#[test]
fn nested_rules_that_double_are_dropped() {
    let css = format!(
        "p {{ background: red; {} background: blue; {} }}",
        "& & {".repeat(60),
        "}".repeat(60)
    );
    assert_eq!(background("<p>", &css), RED);
    let css = format!(
        "p {{ {} color: blue {} }}",
        "& &::cue {".repeat(60),
        "}".repeat(60)
    );
    background("<p>", &css);
    let nested = "p { p & { div &, & { &:not(b) { background: red } } } }";
    assert_eq!(background("<p>", nested), Color::TRANSPARENT);
    assert_eq!(
        background(
            "<div>x</div>x<p>",
            "body { & > p { &, a & { background: red } } }"
        ),
        RED
    );
}

/// 15 of 200 siblings are more choices than can be tried.
#[test]
fn siblings_are_not_tried_in_every_combination() {
    let body = format!("{}<p>", "<i></i>".repeat(200));
    let css = format!("b ~ {} p {{ background: red }}", "i ~ ".repeat(15));
    assert_eq!(background(&body, &css), Color::TRANSPARENT);
    let css = format!("{} p {{ background: red }}", "i ~ ".repeat(15));
    assert_eq!(background(&body, &css), RED);
    // What a sibling of the parent says counts for every child.
    let body = format!("<b></b><div>{}<p>", "<i></i>".repeat(20));
    assert_eq!(
        background(&body, "b ~ div > i ~ i + p { background: red }"),
        RED
    );
    assert_eq!(background(&body, "b ~ * i ~ p { background: red }"), RED);
    assert_eq!(
        background(&body, "u ~ div > i ~ p { background: red }"),
        Color::TRANSPARENT
    );
    // And none is a level on the stack.
    let body = format!("{}<p>", "<i></i>".repeat(3_000));
    let css = format!("{} p {{ background: red }}", "i + ".repeat(3_000));
    assert_eq!(background(&body, &css), RED);
}

const SELECTORS: &[&str] = &[
    r#"html .a > p.b[k="x" i]:not(:first-child, .c) ~ p, a:is(:hover, :any-link):nth-child(2n + 1 of .c)"#,
    "ul:has(> li + .c a) :nth-last-of-type(-n+3), svg|*, *|p, [k~=x], [k|=x][k^=x][k$=x][k*=x], #i\\69 ",
];

const VALUES: &[&str] = &[
    "background: url(x.png) no-repeat center / cover, conic-gradient(from 1turn at 5% 6px, red, #0f08 50%)",
    "grid-area: 1 / span 2 / x / auto; font: small-caps 700 condensed 1.2em/2 a, b",
    "transform: perspective(9px) rotate3d(1, 1, 0, 45deg); filter: drop-shadow(1px 2px 3px red) blur(2px)",
    "border-image: linear-gradient(red, blue) 30% fill / 1 / 2 round; mask: url(#a) luminance",
    "width: calc((1px + 2em) * pow(2, 3) / 4 - max(1vw, 2%)); color: oklab(from red l a b / 5%)",
    "offset-path: path('M0 0 A1 1 0 0 1 9 9'); shape-outside: polygon(0 0, 9px 1%, 3px 3px)",
    "transition: width 1s ease-in-out 2s, left .1s linear(0, 1); --a: { b: [c] }",
];

fn block(text: &str) {
    let engine = CssEngine::new();
    for descriptors in [false, true] {
        let decls = engine.cssom_parse(text, descriptors, descriptors);
        let written = engine.cssom_serialize(&decls);
        for decl in decls.iter().take(20) {
            engine.cssom_value(&decls, &decl.name);
        }
        engine.cssom_value(&decls, "background");
        // What was written is read again.
        engine.cssom_parse(&written, descriptors, descriptors);
    }
    let base = Url::parse("https://a.example/s.css").expect("a URL");
    engine.parse_font_face(text, &base);
    let (name, value) = text.split_once(':').unwrap_or(("width", text));
    engine.declaration_valid(name, value);
    engine.parse_color(value, Color::rgb(1, 2, 3));
}

#[test]
fn nested_mixes_are_parsed_once() {
    // (Twice per level, these 40 would take days.)
    let mix = "color-mix(in hsl, ".repeat(40);
    let engine = CssEngine::new();
    for text in [
        format!("(color: {mix}"),
        format!("(color: {mix}red{})", ", blue)".repeat(40)),
    ] {
        engine.supports(&text);
    }
}

#[test]
fn variables_that_double_stay_small() {
    let mut css = "p { --v0: aaaaaaaaaaaaaaaa;".to_owned();
    for i in 1..60 {
        css.push_str(&format!("--v{i}: var(--v{0}) var(--v{0});", i - 1));
    }
    css.push_str("content: var(--v59) }");
    sheet(&css);
}

lumen_damage::checks! {
    sheets => Check::texts(&[RULES])
        .words(WORDS)
        .longest(60_000)
        .stack(4096)
        .time(5000)
        .memory(128)
        .quick(250)
        .run_text(sheet);
    selectors => Check::texts(SELECTORS)
        .words(WORDS)
        .longest(20_000)
        .stack(4096)
        .time(5000)
        .quick(1000)
        .run_text(|text| {
            let doc = document();
            let engine = CssEngine::new();
            for node in doc.descendants(NodeId::ROOT) {
                if doc.element(node).is_some() && engine.matches(&doc, node, text).is_err() {
                    break;
                }
            }
        });
    values => Check::texts(VALUES)
        .words(WORDS)
        .longest(20_000)
        .stack(4096)
        .time(5000)
        .quick(1000)
        .run_text(block);
    queries => Check::texts(&[
            "screen and (400px <= width < 90em), not print and (orientation: landscape)",
            "(display: grid) and (not (color: x)) or selector(a > b)",
        ])
        .words(WORDS)
        .longest(20_000)
        .stack(4096)
        .quick(2000)
        .run_text(|text| {
            let engine = CssEngine::new();
            let media = MediaContext {
                viewport: Size::new(800.0, 600.0),
                device_pixel_ratio: 1.0,
                color_scheme: ColorScheme::Light,
                scripting: false,
                print: false,
            };
            let _ = engine.media_matches(text, &media);
            engine.supports(text);
        });
}
