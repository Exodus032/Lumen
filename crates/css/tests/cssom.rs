//! CSSOM declaration blocks (`el.style`, `rule.style`) against Chrome's
//! serialization: shorthand folding, component order, priorities, value
//! canonicalisation and `getPropertyValue` of shorthands. Expected strings
//! were recorded from headless Chromium.

use lumen_common::style::CssDecl;
use lumen_css::cssom::{expand, parse_block, serialize, value};

fn css(text: &str) -> String {
    serialize(&parse_block(text, false, false))
}

fn check(cases: &[(&str, &str)]) {
    for (input, want) in cases {
        assert_eq!(css(input), *want, "{input}");
    }
}

#[test]
fn box_and_border_shorthands_fold() {
    check(&[
        ("margin: 1px 2px 1px 2px", "margin: 1px 2px;"),
        ("margin: 1px 2px 3px 2px", "margin: 1px 2px 3px;"),
        (
            "margin-left:4px; margin-top:1px; margin-right:2px; margin-bottom:3px",
            "margin: 1px 2px 3px 4px;",
        ),
        (
            "margin-top:1px; margin-right:2px; margin-bottom:1px",
            "margin-top: 1px; margin-right: 2px; margin-bottom: 1px;",
        ),
        ("top:0;right:auto;bottom:0;left:auto", "inset: 0px auto;"),
        (
            "margin-inline-start: 1px; margin-inline-end: 1px",
            "margin-inline: 1px;",
        ),
        ("border: 1px solid red", "border: 1px solid red;"),
        (
            "border: none",
            "border-width: medium; border-style: none; border-color: currentcolor; border-image: none;",
        ),
        (
            "border: 1px solid red; border-left-color: blue",
            "border-width: 1px; border-style: solid; border-color: red red red blue; border-image: none;",
        ),
        (
            "border-top: 1px solid red; border-right: 1px solid red; border-bottom: 1px solid red; border-left: 1px solid red",
            "border-width: 1px; border-style: solid; border-color: red;",
        ),
        (
            "border-width: 1px; border-style: solid; border-color: red; border-image: none",
            "border: 1px solid red;",
        ),
        (
            "border-block: 1px solid red; border-block-end-color: blue",
            "border-block-start: 1px solid red; border-block-end: 1px solid blue;",
        ),
        (
            "border-left: thick double #00ff00",
            "border-left: thick double rgb(0, 255, 0);",
        ),
        (
            "border-radius: 1px 2px 3px 4px / 5px",
            "border-radius: 1px 2px 3px 4px / 5px;",
        ),
        (
            "border-top-left-radius: 1px; border-top-right-radius: 1px; border-bottom-right-radius: 1px; border-bottom-left-radius: 1px 2px",
            "border-radius: 1px / 1px 1px 1px 2px;",
        ),
        (
            "border-image: url(a.png) 30 round",
            "border-image: url(\"a.png\") 30 / 1 / 0 round;",
        ),
        (
            "border: 1px solid red; border-image: url(a.png) 30",
            "border-width: 1px; border-style: solid; border-color: red; border-image: url(\"a.png\") 30 / 1 / 0 stretch;",
        ),
        ("outline: 1px solid red", "outline: 1px solid red;"),
        (
            "outline: medium none currentcolor",
            "outline: medium none currentcolor;",
        ),
        ("outline: none", "outline: none;"),
        ("column-rule: none", "column-rule: medium;"),
    ]);
}

#[test]
fn layered_and_font_shorthands_order_components_like_chrome() {
    check(&[
        (
            "background: url(a.png) no-repeat center / cover, linear-gradient(red, blue)",
            "background: url(\"a.png\") center center / cover no-repeat, linear-gradient(red, blue);",
        ),
        (
            "background: #fff url(a.png) left top no-repeat",
            "background: url(\"a.png\") left top no-repeat rgb(255, 255, 255);",
        ),
        (
            "background: content-box red",
            "background: content-box red;",
        ),
        (
            "background: url(a) 0 0 / 10px",
            "background: url(\"a\") 0px 0px / 10px auto;",
        ),
        (
            "background-color: red; background-image: none; background-position: 0% 0%; background-size: auto; background-repeat: repeat; background-attachment: scroll; background-origin: padding-box; background-clip: border-box",
            "background: none 0% 0% / auto repeat scroll padding-box border-box red;",
        ),
        (
            "mask: url(a.png) no-repeat center / contain",
            "mask: url(\"a.png\") center center / contain no-repeat;",
        ),
        (
            "font: italic bold 12px/1.5 \"Helvetica Neue\", sans-serif",
            "font: italic bold 12px / 1.5 \"Helvetica Neue\", sans-serif;",
        ),
        (
            "font: small-caps 700 1em/normal serif",
            "font: small-caps 700 1em serif;",
        ),
        (
            "font: normal normal 400 16px/20px Georgia",
            "font: 400 16px / 20px Georgia;",
        ),
        (
            "font: 12px serif; font-stretch: 75%",
            "font: condensed 12px serif;",
        ),
        (
            "font: 12px serif; font-variant-ligatures: none",
            "font-style: normal; font-variant: none; font-size-adjust: none; font-language-override: normal; font-kerning: auto; font-optical-sizing: auto; font-feature-settings: normal; font-variation-settings: normal; font-weight: normal; font-stretch: normal; font-size: 12px; line-height: normal; font-family: serif;",
        ),
        (
            "list-style: square url(a.png) inside",
            "list-style: inside url(\"a.png\") square;",
        ),
        ("list-style: none inside", "list-style: inside none;"),
        (
            "text-decoration: underline dotted red",
            "text-decoration: underline dotted red;",
        ),
        ("text-decoration: solid", "text-decoration: none;"),
        (
            "transition: all 1s, color 2s linear 1s",
            "transition: 1s, color 2s linear 1s;",
        ),
        (
            "transition: transform 500ms cubic-bezier(.25,.1,.25,1) 0s",
            "transition: transform 500ms cubic-bezier(0.25, 0.1, 0.25, 1);",
        ),
        (
            "animation: spin 1s linear infinite",
            "animation: 1s linear 0s infinite normal none running spin;",
        ),
        (
            "animation: none",
            "animation: auto ease 0s 1 normal none running none;",
        ),
    ]);
}

#[test]
fn flex_grid_and_keyword_pair_shorthands_fold() {
    check(&[
        ("flex: 1", "flex: 1 1 0%;"),
        ("flex: none", "flex: 0 0 auto;"),
        ("flex: 10px", "flex: 1 1 10px;"),
        ("flex: 2 2 calc(10px + 5%)", "flex: 2 2 calc(5% + 10px);"),
        (
            "flex-direction: column; flex-wrap: nowrap",
            "flex-flow: column;",
        ),
        ("flex-flow: row wrap", "flex-flow: wrap;"),
        ("grid-row-start: 1; grid-row-end: 3", "grid-row: 1 / 3;"),
        ("grid-area: a / b / a / b", "grid-area: a / b;"),
        ("grid-area: 1 / 2 / auto / auto", "grid-area: 1 / 2;"),
        (
            "grid-template: \"a b\" 10px \"c d\" 20px / 1fr 2fr",
            "grid-template: \"a b\" 10px \"c d\" 20px / 1fr 2fr;",
        ),
        (
            "grid-template-rows: 10px; grid-template-columns: 20px; grid-template-areas: none",
            "grid-template: 10px / 20px;",
        ),
        ("grid: auto-flow / 1fr 1fr", "grid: none / 1fr 1fr;"),
        (
            "grid: 10px / auto-flow 20px",
            "grid: 10px / auto-flow 20px;",
        ),
        ("row-gap: 1px; column-gap: 1px", "gap: 1px;"),
        ("grid-gap: 5px", "gap: 5px;"),
        ("columns: auto 3", "columns: 3;"),
        (
            "place-content: space-between center",
            "place-content: space-between center;",
        ),
        (
            "overflow-x: scroll; overflow-y: scroll",
            "overflow: scroll;",
        ),
        (
            "white-space-collapse: preserve; text-wrap-mode: nowrap",
            "white-space: pre;",
        ),
        ("container-name: a; container-type: normal", "container: a;"),
        ("border-spacing: 2px 4px", "border-spacing: 2px 4px;"),
    ]);
}

#[test]
fn priorities_duplicates_and_substitutions() {
    check(&[
        (
            "padding: 1px !important; padding-left: 2px",
            "padding: 1px !important;",
        ),
        (
            "padding: 1px !important; padding-left: 2px !important",
            "padding: 1px 1px 1px 2px !important;",
        ),
        (
            "margin-top:1px !important; margin-right:1px; margin-bottom:1px; margin-left:1px",
            "margin-right: 1px; margin-bottom: 1px; margin-left: 1px; margin-top: 1px !important;",
        ),
        ("width: 10px; width: 20px", "width: 20px;"),
        (
            "width: 10px !important; width: 20px",
            "width: 10px !important;",
        ),
        ("color: red !IMPORTANT", "color: red !important;"),
        ("MARGIN: 1PX", "margin: 1px;"),
        (
            "margin: 1px; margin-left: var(--x)",
            "margin-top: 1px; margin-right: 1px; margin-bottom: 1px; margin-left: var(--x);",
        ),
        ("margin: var(--m)", "margin: var(--m);"),
        ("margin: inherit", "margin: inherit;"),
        (
            "margin-top: inherit; margin-right: 1px; margin-bottom: 1px; margin-left: 1px",
            "margin-top: inherit; margin-right: 1px; margin-bottom: 1px; margin-left: 1px;",
        ),
        (
            "margin-top: unset; margin-right: unset; margin-bottom: unset; margin-left: unset",
            "margin: unset;",
        ),
        ("--x: foo  bar", "--x: foo  bar;"),
        ("word-wrap: break-word", "overflow-wrap: break-word;"),
        ("-webkit-appearance: none", "appearance: none;"),
    ]);
}

#[test]
fn values_canonicalise() {
    check(&[
        ("width: 0", "width: 0px;"),
        ("width: 1E2px", "width: 100px;"),
        ("width: 1234567px", "width: 1.23457e+06px;"),
        ("margin-left: -0px", "margin-left: 0px;"),
        ("width: calc(100% + -10px)", "width: calc(100% - 10px);"),
        ("width: calc(1em + 1px + 2em)", "width: calc(3em + 1px);"),
        ("width: clamp(1px, 2px, 3px)", "width: calc(2px);"),
        ("width: max(10%, 10px)", "width: max(10%, 10px);"),
        ("opacity: .5", "opacity: 0.5;"),
        ("z-index: 2147483648", "z-index: 2147483647;"),
        ("display: block flow", "display: block;"),
        ("color: rgba(0 0 0 / 0.123)", "color: rgba(0, 0, 0, 0.12);"),
        ("color: rgb(1.5, 2.5, 3.5)", "color: rgb(2, 3, 4);"),
        ("color: CanvasText", "color: canvastext;"),
        (
            "font-family: 'A', 'B C', d e, \"f\"",
            "font-family: A, \"B C\", \"d e\", f;",
        ),
        (
            "font-family: \"sans-serif\"",
            "font-family: \"sans-serif\";",
        ),
        ("content: 'it''s'", "content: \"it\" \"s\";"),
        (
            "background-image: url(data:image/png;base64,AAA=)",
            "background-image: url(\"data:image/png;base64,AAA=\");",
        ),
        (
            "background-image: linear-gradient(180deg, red, blue)",
            "background-image: linear-gradient(red, blue);",
        ),
        (
            "background-image: image-set(\"a.png\" 1x, \"b.png\" 2x)",
            "background-image: image-set(url(\"a.png\") 1x, url(\"b.png\") 2x);",
        ),
        (
            "transform: translate3d(0,0,0) translateX(0) skew(10deg, 0)",
            "transform: translate3d(0px, 0px, 0px) translateX(0px) skew(10deg, 0deg);",
        ),
        (
            "filter: drop-shadow(0 0 2px red)",
            "filter: drop-shadow(red 0px 0px 2px);",
        ),
        (
            "box-shadow: inset 0 1px 2px rgba(0,0,0,.1), 0 0 0 1px #000",
            "box-shadow: rgba(0, 0, 0, 0.1) 0px 1px 2px inset, rgb(0, 0, 0) 0px 0px 0px 1px;",
        ),
        (
            "clip-path: ellipse(10px 20px at center)",
            "clip-path: ellipse(10px 20px at center center);",
        ),
        (
            "transform-origin: bottom right",
            "transform-origin: right bottom;",
        ),
        (
            "background-position: right 10px bottom",
            "background-position: right 10px bottom;",
        ),
        ("background-size: auto auto", "background-size: auto;"),
        ("aspect-ratio: 16 / 9 auto", "aspect-ratio: auto 16 / 9;"),
        ("counter-increment: a", "counter-increment: a 1;"),
        (
            "grid-template-areas: \"a  b\" \". c\"",
            "grid-template-areas: \"a b\" \". c\";",
        ),
        (
            "font-feature-settings: \"liga\" 1",
            "font-feature-settings: \"liga\";",
        ),
        ("stroke-dasharray: 1 2", "stroke-dasharray: 1, 2;"),
        (
            "transition-timing-function: ease-in, steps(4, end), linear(0, 1)",
            "transition-timing-function: ease-in, steps(4), linear(0 0%, 1 100%);",
        ),
        ("animation-name: \"spin\"", "animation-name: spin;"),
    ]);
}

#[test]
fn longhands_and_shorthands_read_like_chrome() {
    let block = parse_block("background: url(a.png) red; margin: var(--m)", false, false);
    assert_eq!(value(&block, "background-repeat").0, "initial");
    assert_eq!(value(&block, "background-position").0, "initial");
    assert_eq!(value(&block, "background-color").0, "red");
    assert_eq!(value(&block, "background").0, "url(\"a.png\") red");
    assert_eq!(value(&block, "margin-top").0, "");
    assert_eq!(value(&block, "margin").0, "var(--m)");
    assert_eq!(block.len(), 13);
    let block = parse_block(
        "font: 12px serif; flex: 1; transition: opacity 1s",
        false,
        false,
    );
    assert_eq!(value(&block, "line-height").0, "normal");
    assert_eq!(value(&block, "flex-basis").0, "0%");
    assert_eq!(value(&block, "transition-delay").0, "0s");
    assert_eq!(block.len(), 19 + 3 + 5);
    let block = parse_block("margin: 1px; margin-top: 2px !important", false, false);
    assert_eq!(value(&block, "margin"), (String::new(), false));
    let block = parse_block("padding: 1px !important", false, false);
    assert_eq!(value(&block, "padding"), ("1px".to_owned(), true));
}

/// `setProperty` replaces longhands in place (`style.margin = '1px';
/// style.marginLeft = '2px'` → `margin: 1px 1px 1px 2px`), rejects invalid
/// values and keeps quirks-mode unitless lengths as pixels.
#[test]
fn set_property_expands_and_replaces_in_place() {
    let mut list: Vec<CssDecl> = Vec::new();
    let mut set = |name: &str, v: &str, important: bool| {
        for (name, value) in expand(name, v, false, false).unwrap_or_default() {
            let d = CssDecl {
                name,
                value,
                important,
            };
            match list.iter_mut().find(|x| x.name == d.name) {
                Some(x) => *x = d,
                None => list.push(d),
            }
        }
        serialize(&list)
    };
    assert_eq!(set("margin", "1px", false), "margin: 1px;");
    assert_eq!(set("margin-left", "2px", false), "margin: 1px 1px 1px 2px;");
    assert_eq!(
        set("margin-top", "3px", true),
        "margin-top: 3px !important; margin-right: 1px; margin-bottom: 1px; margin-left: 2px;"
    );
    assert!(set("border", "1px solid red", false).ends_with("border: 1px solid red;"));
    assert_eq!(
        set("border-top-width", "2px", false)
            .split("; ")
            .skip(4)
            .collect::<Vec<_>>()
            .join("; "),
        "border-width: 2px 1px 1px; border-style: solid; border-color: red; border-image: none;"
    );
    assert_eq!(expand("width", "10", false, false), None);
    assert_eq!(expand("display", "bogus", false, false), None);
    assert_eq!(
        expand("width", "10", true, false),
        Some(vec![("width".to_owned(), "10px".to_owned())])
    );
}

/// Colors outside a style sheet (a canvas): `currentcolor` is the one given,
/// `light-dark()` belongs to properties.
#[test]
fn colors_parse_on_their_own() {
    use lumen_common::style::{Color, StyleEngine};
    let engine = lumen_css::CssEngine::new();
    let red = engine.parse_color("red", Color::BLACK).unwrap().0;
    let parse = |text: &str| engine.parse_color(text, red).map(|(c, _)| c);
    assert_eq!(parse("CurrentColor"), Some(red));
    assert_eq!(parse("#f00"), Some(red));
    for bad in ["light-dark(red, blue)", "red;", "inherit", "", "url(x)"] {
        assert_eq!(parse(bad), None, "{bad}");
    }
}
