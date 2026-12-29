//! Boxes sized by their contents, end to end (real parsing and cascade).
//! Every number is Chromium's for the same page; the boxes have fixed sizes,
//! so no font matters.

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::dom::{Document, HtmlParser, NodeId};
use lumen_common::fakes::FixedWidthText;
use lumen_common::geom::{Rect, Size};
use lumen_common::layout::{ImageMap, LayoutEngine, LayoutInput, LayoutTree};
use lumen_common::style::{ColorScheme, MediaContext, StyleEngine, StyleInput, Stylesheet};
use lumen_css::CssEngine;
use lumen_html::Html5everParser;
use lumen_layout::TaffyLayout;

const VIEWPORT: Size = Size::new(1280.0, 800.0);

struct Page {
    doc: Document,
    tree: LayoutTree,
}

impl Page {
    fn el(&self, id: &str) -> NodeId {
        let doc = &self.doc;
        doc.descendants(doc.root())
            .find(|&n| doc.element(n).is_some_and(|e| e.id() == Some(id)))
            .unwrap_or_else(|| panic!("no #{id}"))
    }

    fn rect(&self, id: &str) -> Rect {
        self.tree.first_fragment_for(self.el(id)).unwrap().rect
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
    Page { doc, tree }
}

const BASE: &str = "<!DOCTYPE html><style>body { margin: 0 } \
    div, span, a, i { font-size: 0; line-height: 0 } b { display: block; height: 1px } \
    .w { width: 90px; height: 10px } .n { width: 44px; height: 10px } i { display: block }</style>";

fn check(html: &str, expected: &[(&str, [f32; 4])]) {
    let page = load(&format!("{BASE}{html}"));
    for &(id, want) in expected {
        let r = page.rect(id);
        let got = [r.x, r.y, r.width, r.height];
        let near = got.iter().zip(want).all(|(a, b)| (a - b).abs() < 0.6);
        assert!(near, "#{id}: {got:?}, Chromium: {want:?}");
    }
}

/// Percentages in a float or an inline block refer to the width its
/// contents gave it (they were `auto`: rust-lang.org's underlines).
#[test]
fn percentages_in_shrink_to_fit_boxes() {
    let parts = "<b class=w></b><b id=p1 style='width: 50%'></b><b id=p2 style='width: 120%'></b>\
        <b id=p3 style='max-width: 50%'></b><b id=p4 style='min-width: 120%'></b>";
    for outer in ["float: left", "display: inline-block", "position: absolute"] {
        check(
            &format!("<div id=f style='{outer}'>{parts}</div>"),
            &[
                ("f", [0.0, 0.0, 90.0, 14.0]),
                ("p1", [0.0, 10.0, 45.0, 1.0]),
                ("p2", [0.0, 11.0, 108.0, 1.0]),
                ("p3", [0.0, 12.0, 45.0, 1.0]),
                ("p4", [0.0, 13.0, 108.0, 1.0]),
            ],
        );
    }
}

/// A row that is as high as its contents is no basis for percentages, though
/// its own container centres it (Wikipedia's logo).
#[test]
fn percentage_heights_in_rows_that_are_not_stretched() {
    let row = "<div id=r style='display: flex'><a id=r1 style='height: 100%'>\
        <i class=n style='height: 20px'></i></a><i class=n style='height: 44px'></i></div>";
    check(
        &format!("<div style='display: flex; align-items: center; height: 60px'>{row}</div>"),
        &[
            ("r", [0.0, 8.0, 88.0, 44.0]),
            ("r1", [0.0, 8.0, 44.0, 20.0]),
        ],
    );
    check(
        &format!("<div style='display: flex; height: 60px'>{row}</div>"),
        &[("r1", [0.0, 0.0, 44.0, 60.0])],
    );
}

/// `flex: 1` items count with their contents where the container is sized by
/// them, clipped or not (GitHub's release name was 0 px wide).
#[test]
fn growing_items_give_their_container_their_contents_width() {
    check(
        "<div style='float: left'><div id=g style='display: flex'>\
         <a id=g1 style='flex: 1 1 0px; min-width: 0; overflow: hidden'><i class=w></i></a>\
         <a id=g2 style='flex-shrink: 0'><i class=n></i></a></div></div>",
        &[
            ("g", [0.0, 0.0, 134.0, 10.0]),
            ("g1", [0.0, 0.0, 90.0, 10.0]),
            ("g2", [90.0, 0.0, 44.0, 10.0]),
        ],
    );
    check(
        "<div id=h style='float: left; display: flex'><a id=h1 style='flex: 1 1 0'><i class=w></i></a>\
         <a id=h2 style='flex: 3'><i class=n></i></a></div>",
        &[
            ("h", [0.0, 0.0, 134.0, 10.0]),
            ("h2", [90.0, 0.0, 44.0, 10.0]),
        ],
    );
}

/// Flex items with `aspect-ratio`: they do not shrink below what the ratio
/// makes of their height (The Verge's thumbnails), and a `max-width` alone
/// is no size (Stripe's cards wrapped).
#[test]
fn aspect_ratio_items() {
    check(
        "<div style='display: flex; width: 100px'>\
         <div id=a style='contain: inline-size; height: 75px; aspect-ratio: 1'></div><i class=w></i></div>",
        &[("a", [0.0, 0.0, 75.0, 75.0])],
    );
    check(
        "<div style='display: flex; flex-wrap: wrap; gap: 16px; width: 1214px'>\
         <div id=c1 style='display: flex; flex: 1; aspect-ratio: 816/676; max-width: 816px; \
         flex-basis: calc(66.666% - 8px)'></div><div id=c2 style='display: flex; flex: 1; \
         aspect-ratio: 400/676; max-width: 400px; flex-basis: calc(33.333% - 8px)'></div></div>",
        &[
            ("c1", [0.0, 0.0, 801.3, 670.4]),
            ("c2", [817.3, 0.0, 396.7, 670.4]),
        ],
    );
}

/// An absolutely positioned inline box stands where `text-align` starts the
/// line it is alone on (Apple's videos); a block-level one at the edge.
#[test]
fn static_positions_follow_text_align() {
    let at = |align: &str, tag: &str| {
        let page = load(&format!(
            "{BASE}<div style='text-align: {align}; position: relative; width: 400px; height: 30px'>\
             <{tag} id=s style='position: absolute; width: 100px; height: 20px'></{tag}></div>"
        ));
        page.rect("s").x
    };
    assert_eq!(at("center", "span"), 200.0);
    assert_eq!(at("right", "span"), 400.0);
    assert_eq!(at("left", "span"), 0.0);
    assert_eq!(at("center", "div"), 0.0);
}

/// Only an inline block that clips sits on its bottom edge; an inline flex
/// container keeps the baseline of its items (Wikipedia's menu buttons).
#[test]
fn clipped_inline_flex_keeps_its_baseline() {
    let height = |display: &str| {
        let page = load(&format!(
            "{BASE}<div id=o style='font-size: 20px; line-height: 20px'>x<a style='display: {display}; \
             align-items: flex-end; overflow: hidden; height: 32px; font-size: 20px; line-height: 20px'>x</a></div>"
        ));
        page.rect("o").height
    };
    assert_eq!(height("inline-flex"), 32.0);
    assert!(height("inline-block") > 33.0);
}

/// Limited quirks mode has the line height quirk: a line with only a picture
/// is as high as the picture (DuckDuckGo's plain results).
#[test]
fn limited_quirks_lines_have_no_strut() {
    let tall = |doctype: &str| {
        let page = load(&format!(
            "{doctype}<style>i {{ display: inline-block; width: 16px; height: 16px; vertical-align: middle }}</style>\
             <div id=l style='font-size: 14px; line-height: 23px'><i></i></div>"
        ));
        page.rect("l").height
    };
    let limited = "<!DOCTYPE html PUBLIC '-//W3C//DTD XHTML 1.0 Transitional//EN' \
        'http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd'>";
    assert_eq!(tall(limited), 16.0);
    assert!(tall("<!DOCTYPE html>") > 20.0);
}

/// `<input type=range>` styled by the page: the thumb stands in the track,
/// which is centred in the control (they were not there at all).
#[test]
fn styled_sliders_have_a_thumb_in_their_track() {
    let page = load(&format!(
        "{BASE}<style>input {{ display: block; margin: 0; appearance: none; width: 200px; height: 30px }}
         input::-webkit-slider-runnable-track {{ height: 4px; background: #ccc }}
         input::-webkit-slider-thumb {{ appearance: none; width: 20px; height: 12px; \
         margin-top: -4px; background: red }}</style><input id=s type=range value=30>
         <input dir=rtl type=range value=30 style='position: absolute; top: 100px; left: 0'>"
    ));
    let at = |width: f32, height: f32| {
        let found = page.tree.fragments.iter().map(|f| f.rect);
        found
            .filter(|r| r.width == width && r.height == height)
            .map(|r| (r.x, r.y))
            .collect::<Vec<_>>()
    };
    assert_eq!(page.rect("s"), Rect::new(0.0, 0.0, 200.0, 30.0));
    assert_eq!(at(200.0, 4.0), [(0.0, 13.0), (0.0, 113.0)], "tracks");
    // 30 % of 180 px, from the right in the second.
    assert_eq!(at(20.0, 12.0), [(54.0, 9.0), (126.0, 109.0)], "thumbs");
}

/// Controls the page takes the look of (Chromium's sizes).
#[test]
fn sizes_of_controls_without_their_native_look() {
    let page = load(&format!(
        "{BASE}<style>input {{ display: block; margin: 0 }}</style>\
         <input id=c type=checkbox style='appearance: none'>\
         <input id=n type=checkbox>\
         <input id=s type=search style='width: 100px; padding: 5px; border: 1px solid'>"
    ));
    assert_eq!(page.rect("c").size(), Size::new(0.0, 0.0));
    assert_eq!(page.rect("n").size(), Size::new(13.0, 13.0));
    assert_eq!(page.rect("s").width, 100.0, "border-box");
}

/// A float behind a full line whose last space hangs stands below the line
/// (it was not placed at all).
#[test]
fn floats_after_a_full_line_are_placed() {
    let page = load(&format!(
        "{BASE}<style>div {{ width: 400px }} b {{ display: inline-block; width: 100%; height: 20px;
           vertical-align: top }}
         .f {{ float: right; width: 30px; height: 10px; margin: 5px 0 2px }}</style>
         <div id=one style='display: flow-root'><b></b> <a class=f id=a></a> </div>
         <div style='display: flow-root'><b></b> <a class=f id=c></a><a class=f id=d></a> </div>
         <div style='display: flow-root'><b></b><a class=f id=e></a></div>"
    ));
    assert_eq!(page.rect("a"), Rect::new(370.0, 25.0, 30.0, 10.0));
    assert_eq!(page.rect("one").height, 37.0, "it contains the float");
    assert_eq!(page.rect("c"), Rect::new(370.0, 62.0, 30.0, 10.0));
    assert_eq!(page.rect("d"), Rect::new(340.0, 62.0, 30.0, 10.0));
    assert_eq!(page.rect("e"), Rect::new(370.0, 99.0, 30.0, 10.0));
}

/// The explicit grid has at least the tracks of `grid-template-areas`
/// (Chromium's numbers; everything stood in one column).
#[test]
fn template_areas_make_tracks() {
    let page = load(&format!(
        "{BASE}<style>div {{ width: 600px; display: grid;            grid-template-areas: 'title button' 'subtitle low' }}
         b {{ grid-area: title }} i {{ height: 10px }}</style>
         <div style='grid-template-columns: 100px'><b></b><i id=a></i><i id=b></i></div>
         <div style='grid-template-columns: 100px; grid-auto-columns: 50px'><b></b><i id=c></i></div>
         <div style='grid-template-columns: 100px; grid-template-rows: 20px'>           <b></b><i id=d style='grid-column: -2'></i><i id=e></i></div>"
    ));
    assert_eq!(page.rect("a"), Rect::new(100.0, 0.0, 500.0, 10.0));
    assert_eq!(page.rect("b"), Rect::new(0.0, 10.0, 100.0, 10.0));
    assert_eq!(page.rect("c"), Rect::new(100.0, 20.0, 50.0, 10.0));
    assert_eq!(page.rect("d"), Rect::new(100.0, 30.0, 500.0, 10.0));
    assert_eq!(page.rect("e"), Rect::new(0.0, 50.0, 100.0, 10.0));
}

/// The breaks Chromium chooses: `balance` leaves the least sum of squares
/// free, in the first paragraph; `pretty` ends no paragraph with a short
/// single word and changes no line before its last four.
#[test]
fn breaks_of_balanced_and_pretty_text() {
    let lines = |style: &str, text: &str| {
        let words: Vec<String> = (text.split(' '))
            .map(|w| match w {
                "br" => "<br>".to_owned(),
                w => format!("<i style='width: {w}0px'></i>"),
            })
            .collect();
        // (Without spaces: an atom may be broken after.)
        let page = load(&format!(
            "{BASE}<style>i {{ display: inline-block; height: 10px; vertical-align: top }}</style>\
             <div style='width: 100px; line-height: 10px; text-wrap: {style}'>{}</div>",
            words.concat()
        ));
        let mut widths: Vec<(f32, f32)> = Vec::new();
        for f in page.tree.fragments.iter().filter(|f| f.rect.height == 10.0) {
            if f.style.display != lumen_common::style::Display::InlineBlock {
                continue;
            }
            match widths.last_mut() {
                Some((y, w)) if *y == f.rect.y => *w += f.rect.width,
                _ => widths.push((f.rect.y, f.rect.width)),
            }
        }
        (widths.iter())
            .map(|(_, w)| (w / 10.0).to_string())
            .collect::<Vec<_>>()
            .join(" ")
    };
    assert_eq!(lines("wrap", "4 3 3 2"), "10 2");
    assert_eq!(lines("pretty", "4 3 3 2"), "7 5");
    assert_eq!(lines("balance", "4 3 3 2"), "7 5");
    // Two words, or one of a third of the width: nothing to do.
    assert_eq!(lines("pretty", "4 3 3 1 1"), "10 2");
    assert_eq!(lines("pretty", "4 3 3 4"), "10 4");
    // The line before gives as little as it can.
    assert_eq!(lines("pretty", "4 2 2 1 2"), "8 3");
    assert_eq!(lines("balance", "4 2 2 1 2"), "6 5");
    // Only the first paragraph is balanced.
    assert_eq!(lines("balance", "4 3 3 2 br 4 3 3 2"), "7 5 10 2");
    // Balanced up to six lines.
    let long = |n: usize| ["5 5"; 9][..n].join(" ") + " 2";
    assert_eq!(lines("balance", &long(6)), "10 10 10 10 10 10 2");
    assert_eq!(lines("balance", &long(5)), "10 10 10 10 5 7");
    assert_eq!(lines("pretty", &long(6)), "10 10 10 10 10 5 7");
}

/// Rows of `fit-content()`: a definite minimum height is what an item asks
/// for, and items over several rows do not grow one that is full
/// (Chromium's numbers; lichess.org's news stood 95 px too low).
#[test]
fn fit_content_rows() {
    let rows = |rows: &str, over: u32, style: &str| {
        let page = load(&format!(
            "{BASE}<style>i {{ display: block }}</style>
             <div style='display: grid; row-gap: 15px; grid-template-rows: {rows}'>
             <i style='grid-area: 1/1/3; height: {over}px'></i>
             <u id=a style='display: block; grid-area: 1/2; {style}'><i style='height: 800px'></i></u>
             <u id=b style='display: block; grid-area: 2/2; overflow: hidden'><i style='height: 200px'></i></u></div>"
        ));
        (page.rect("a").height, page.rect("b").height)
    };
    let least = "min-height: 224px";
    assert_eq!(
        rows(
            "fit-content(0px)",
            428,
            "min-height: 224px; overflow: hidden"
        ),
        (224.0, 200.0)
    );
    assert_eq!(rows("fit-content(0px)", 428, least), (224.0, 200.0));
    assert_eq!(rows("fit-content(300px)", 428, least), (300.0, 200.0));
    // What is missing is shared.
    assert_eq!(
        rows("fit-content(0px) fit-content(200px)", 499, least),
        (254.0, 230.0)
    );
}

/// Controls stand between their insets like any box (since Chromium 150), and
/// are none of the boxes of a table.
#[test]
fn controls_fill_their_insets() {
    let place = |tag: &str, style: &str| {
        let page = load(&format!(
            "{BASE}<div style='position: relative; width: 300px; height: 60px'>\
             <{tag} id=c style='padding: 0; border: 0; margin: 0; {style}'></div>"
        ));
        page.rect("c")
    };
    for tag in ["button", "input", "select", "textarea", "input type=button"] {
        let whole = place(tag, "position: absolute; inset: 0");
        assert_eq!(whole, Rect::new(0.0, 0.0, 300.0, 60.0), "{tag}");
        let cell = place(tag, "display: table-cell; width: 50%; height: 50px");
        assert_eq!(cell.size(), Size::new(150.0, 50.0), "{tag}");
    }
    assert!(place("button", "position: absolute; top: 0; left: 0").width < 50.0);
    let picture = place("canvas", "display: table-cell; width: 50%; height: 50px");
    assert_eq!(picture.size(), Size::new(150.0, 50.0));
}

/// An `<svg>` without a `viewBox` has no ratio.
#[test]
fn svgs_without_a_view_box_have_no_ratio() {
    let page = load(&format!(
        "{BASE}<style>svg {{ display: block }}</style><svg id=a style='height: 48px'></svg>\
         <svg id=b style='width: 48px'></svg><svg id=c viewBox='0 0 20 10' style='height: 48px'></svg>\
         <svg id=d width=40 height=20 style='height: 40px'></svg>"
    ));
    let size = |id: &str| (page.rect(id).width, page.rect(id).height);
    assert_eq!(size("a"), (300.0, 48.0));
    assert_eq!(size("b"), (48.0, 150.0));
    assert_eq!(size("c"), (96.0, 48.0));
}

/// Sizes from contents: a query container has none, whatever its `width`;
/// `max-width: max-content` limits; a percentage height is known in the only
/// row of a grid with a height.
#[test]
fn sizes_from_contents_of_containers_limits_and_rows() {
    let page = load(&format!(
        "{BASE}<style>s {{ display: inline-block; width: 157px; height: 10px }}
         .o {{ width: min-content }} .f {{ display: flex; width: 700px }}</style>
         <div class=o id=a><div style='width: 100%; container-type: inline-size'><s></s></div></div>
         <div class=o id=b style='display: grid'><div style='width: 100%; container-type: inline-size;
           padding: 0 5px'><s></s></div></div>
         <div class=f><div id=c style='flex: 1; max-width: max-content'><s></s></div>\
           <div id=d style='flex: 2; min-width: 0'></div></div>
         <div class=f><div id=e style='flex: 1; max-width: min-content'><s></s><s></s></div></div>
         <div class=f style='height: 40px; align-items: center'><div id=g style='display: grid;
           height: 26px; place-items: center'><svg id=h viewBox='0 0 100 20' width='100%'
           height='100%'></svg></div></div>"
    ));
    let width = |id: &str| page.rect(id).width;
    assert_eq!(width("a"), 0.0);
    assert_eq!(width("b"), 10.0);
    assert_eq!((width("c"), width("d")), (157.0, 543.0));
    assert_eq!(width("e"), 157.0);
    assert_eq!((width("g"), width("h")), (130.0, 130.0));
}

/// The text of a button taller than it stands on the line of the text beside
/// it, in flow, in a flex row and when the button is reused.
#[test]
fn tall_buttons_share_the_baseline_of_their_text() {
    let page = load(&format!(
        "{BASE}<style>button {{ padding: 0; border: 0; margin: 0; width: 50px; height: 50px }}
         div, button, span {{ font: 16px/20px serif }} em {{ display: block }}</style>
         <div id=a><button id=b>x</button><span>y</span></div>
         <div id=c><button id=d style='overflow: hidden'><em>x</em></button><span>y</span></div>
         <div id=e style='display: flex; align-items: baseline'><button id=f>x</button><span id=g>y</span></div>"
    ));
    for (line, button) in [("a", "b"), ("c", "d"), ("e", "f")] {
        assert_eq!(page.rect(line).height, 50.0, "{line}");
        assert_eq!(page.rect(button).y, page.rect(line).y, "{button}");
    }
    assert_eq!(page.rect("g").y, page.rect("e").y + 15.0);
}

/// Columns are balanced in a flex and a grid item too (openai.com's footer
/// had everything in the first one).
#[test]
fn columns_of_items_are_balanced() {
    for display in ["block", "flex", "grid"] {
        let page = load(&format!(
            "{BASE}<style>p {{ margin: 0; height: 100px; break-inside: avoid }}</style>
             <div id=o style='display: {display}; width: 424px'>
             <div id=m style='columns: 2; column-gap: 24px; flex: 1'><div><p><p></div>\
             <div><p id=c><p id=d></div></div></div>"
        ));
        assert_eq!(page.rect("o").height, 200.0, "{display}");
        assert_eq!(page.rect("m").height, 200.0, "{display}");
        assert_eq!(
            page.rect("c"),
            Rect::new(224.0, 0.0, 200.0, 100.0),
            "{display}"
        );
        assert_eq!(page.rect("d").y, 100.0, "{display}");
    }
}

/// Columns are even below a given height or limit too, unless `column-fill`
/// says otherwise or they do not fit (Chromium's numbers).
#[test]
fn columns_with_a_height_are_balanced() {
    let columns = |style: &str| {
        let page = load(&format!(
            "{BASE}<style>i {{ height: 20px }}</style><div id=m style='columns: 2; \
             column-gap: 20px; width: 420px; {style}'><i id=a></i><i id=b></i><i id=c></i>\
             <i id=d></i></div>"
        ));
        let at = |id: &str| (page.rect(id).x, page.rect(id).y);
        (page.rect("m").height, at("b"), at("c"), at("d"))
    };
    let even = ((0.0, 20.0), (220.0, 0.0), (220.0, 20.0));
    let one = ((0.0, 20.0), (0.0, 40.0), (0.0, 60.0));
    let each = ((220.0, 0.0), (440.0, 0.0), (660.0, 0.0));
    for (style, height, places) in [
        ("height: 300px", 300.0, even),
        ("height: 300px; column-fill: auto", 300.0, one),
        ("height: 30px", 30.0, each),
        ("max-height: 30px", 30.0, each),
        ("min-height: 100px", 100.0, even),
        ("max-height: 200px; column-fill: auto", 80.0, one),
    ] {
        let (h, b, c, d) = columns(style);
        assert_eq!((h, (b, c, d)), (height, places), "{style}");
    }
}
