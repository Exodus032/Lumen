//! Whole pages with damaged markup and styles: parsed, styled, laid out.

use std::collections::HashMap;
use std::sync::Arc;

use lumen_common::Url;
use lumen_common::dom::HtmlParser;
use lumen_common::fakes::FixedWidthText;
use lumen_common::geom::{Point, Size};
use lumen_common::layout::{ImageMap, LayoutEngine, LayoutInput};
use lumen_common::style::{ColorScheme, MediaContext, StyleEngine, StyleInput, Stylesheet};
use lumen_css::CssEngine;
use lumen_damage::{Check, Meter};
use lumen_html::Html5everParser;
use lumen_layout::TaffyLayout;

#[global_allocator]
static METER: Meter = Meter;

const PAGE: &str = r#"<!DOCTYPE html><style>
.f { display: flex; flex-wrap: wrap; gap: 5px 2% } .f > * { flex: 1 1 100px; min-width: 0 }
.g { display: grid; grid-template-columns: repeat(auto-fill, minmax(50px, 1fr)) 2fr; grid-auto-flow: dense }
.s { grid-column: 2 / span 3; display: grid; grid-template-columns: subgrid }
.c { columns: 3 80px; column-gap: 1em; height: 200px } .a { position: absolute; inset: 10% auto 0 5px; width: 50% }
.k { position: sticky; top: 0 } .l { float: left; width: 30%; shape-outside: circle() } .v { writing-mode: vertical-rl }
table { border-collapse: collapse; table-layout: fixed; width: 100% } td { padding: 1px 2em; vertical-align: middle }
.t { transform: rotate(30deg) scale(2); overflow: scroll; max-height: 50px } .r { aspect-ratio: 2 / 1; width: min-content }
p::before { content: "x" counter(n); counter-increment: n } p::first-letter { float: left; font-size: 3em }
</style><div class=f><div>one two three</div><div class=l>float</div><input value=1><button>b</button></div>
<div class=g><p class=s><span>1</span><span>2</span></p><p>two</p><img width=30 height=20 alt=x></div>
<div class=c><p>some words to break in columns, some more<br>and more</p><div class=a>abs</div></div>
<table><caption>c</caption><tr><td rowspan=2>1</td><td colspan=3>2</td></tr><tr><td>3</td></tr></table>
<div class=t dir=rtl>&#x5D0;&#x5D1; abc<ul><li>1<li>2</ul></div><div class=v>vertical</div><div class=r></div>
<select><option>a</select><textarea rows=2></textarea><details open><summary>s</summary>d</details><p class=k>end</p>
<math display=block><mo>(</mo><mfrac><mi>a</mi><msqrt><mi>b</mi></msqrt></mfrac><mo>)</mo><munderover><mo>∑</mo><mi>i</mi><mn>9</mn></munderover>
<mmultiscripts><mi>X</mi><mi>a</mi><mi>b</mi><mprescripts/><mi>c</mi><mi>d</mi></mmultiscripts><mover><mrow><mi>a</mi></mrow><mo>→</mo></mover>
<mtable><mtr><mtd><mn>1</mn></mtd></mtr></mtable><mroot><mi>x</mi><mspace width=1em /></mroot></math>"#;

const WORDS: &[&str] = &[
    "<math>",
    "<mrow>",
    "<msup>",
    "<mo>",
    "<munder>",
    "scriptlevel=99",
    "minsize=1e9em",
    "<div class=f>",
    "<div class=g>",
    "<div class=c>",
    "<div class=a>",
    "<div class=l>",
    "<div class=v>",
    "<div class=t>",
    "<p class=s>",
    "</div>",
    "<table>",
    "<td>",
    "<tr>",
    "<span>",
    "display: ",
    "contents",
    "inline-flex",
    "table-cell",
    "inline-block",
    "none",
    "float: left;",
    "position: fixed;",
    "width: ",
    "height: 100%;",
    "1e9px",
    "-5px",
    "1000000%",
    "calc(1px / 0)",
    "span 99999",
    "rowspan=65534",
    "colspan=1000",
    "min-content",
    "max-content",
    "fit-content",
    "auto",
    "0",
    "1fr",
    "columns: 1000;",
    "margin: -1e30px;",
    "font-size: 1e30px;",
    "line-height: 0;",
    "overflow: hidden;",
    "contain: strict;",
    "\u{202E}",
    " ",
    "\u{AD}",
];

fn page(html: &str) {
    let url = Url::parse("https://a.example/").expect("a URL");
    let doc = Html5everParser::new().parse(html.as_bytes(), None, &url, false);
    let engine = CssEngine::new();
    let sheets: Vec<Arc<dyn Stylesheet>> = doc
        .descendants(doc.root())
        .filter(|&n| doc.element(n).is_some_and(|e| e.is("style")))
        .map(|n| engine.parse_stylesheet(&doc.text_content(n), &url, &[]))
        .collect();
    let viewport = Size::new(800.0, 600.0);
    let styles = engine.compute_styles(&StyleInput {
        document: &doc,
        author_sheets: &sheets,
        scoped_sheets: &[],
        media: &MediaContext {
            viewport,
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: false,
        },
        container_sizes: &HashMap::new(),
        text: &FixedWidthText,
    });
    let tree = TaffyLayout::new().layout(&LayoutInput {
        document: &doc,
        styles: &styles,
        viewport,
        text: &FixedWidthText,
        images: &ImageMap::new(),
        css_images: None,
        videos: lumen_common::media::empty_video_map(),
    });
    for at in 0..5 {
        tree.hit_test(Point::new(at as f32 * 170.0, at as f32 * 90.0));
    }
}

/// Each level more than doubled the work.
#[test]
fn grids_in_subgrids_in_grids_are_quick() {
    let style = "<style>.g { display: grid } .s { grid-column: 2 / span 3; display: grid; \
                 grid-template-columns: subgrid }</style>";
    let start = std::time::Instant::now();
    page(&format!(
        "{style}{}",
        "<div class=g><div class=s>x".repeat(24)
    ));
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
}

lumen_damage::checks! {
    pages => Check::texts(&[PAGE])
        .words(WORDS)
        .longest(12_000)
        .stack(64 << 10)
        .time(8000)
        .memory(256)
        .quick(150)
        .run_text(page);
}
