//! Style sheets, selectors and values over damaged input.

use std::collections::HashMap;

use lumen_common::Url;
use lumen_common::dom::{Document, HtmlParser, NodeId};
use lumen_common::fakes::FixedWidthText;
use lumen_common::geom::Size;
use lumen_common::style::{Color, ColorScheme, MediaContext, StyleEngine, StyleInput};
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
    let doc = document();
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
        document: &doc,
        author_sheets: &sheets,
        scoped_sheets: &[],
        container_sizes: &HashMap::new(),
        media: &media,
        text: &FixedWidthText,
    });
    engine.motion_targets(&styles);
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
