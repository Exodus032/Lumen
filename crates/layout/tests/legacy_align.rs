//! Legacy HTML alignment end to end (real parsing and cascade): `<center>` and
//! `align=` center block-level children such as tables, and percentage
//! columns widen auto-width tables — Google's legacy homepage search form.

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::dom::{Document, HtmlParser, NodeId};
use lumen_common::fakes::FixedWidthText;
use lumen_common::geom::{Rect, Size};
use lumen_common::image::DecodedImage;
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
    load_with(html, &[])
}

/// With pictures: the id of each `<img>` and its size.
fn load_with(html: &str, pictures: &[(&str, u32, u32)]) -> Page {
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
    let mut images = ImageMap::new();
    for &(id, w, h) in pictures {
        let of = |n: &NodeId| doc.element(*n).is_some_and(|e| e.id() == Some(id));
        let node = doc.descendants(doc.root()).find(of).expect("an img");
        let pixels = vec![0; (w * h * 4) as usize];
        images.insert(node, Arc::new(DecodedImage::raster(w, h, pixels)));
    }
    let tree = TaffyLayout::new().layout(&LayoutInput {
        document: &doc,
        styles: &styles,
        viewport: VIEWPORT,
        text: &FixedWidthText,
        images: &images,
        css_images: None,
        videos: lumen_common::media::empty_video_map(),
    });
    Page { doc, tree }
}

#[test]
fn center_and_align_place_block_children() {
    let page = load(
        r#"<!doctype html>
<style>body { margin: 0 } .w { width: 100px; height: 10px }</style>
<center><form><table id="t" cellpadding="0" cellspacing="0"><tr><td>
  <div style="width:200px;height:10px"></div></td></tr></table></form></center>
<div align="center"><div id="c" class="w"></div>
  <div style="text-align:left"><div id="reset" class="w"></div></div></div>
<div align="right"><div id="r" class="w"></div></div>
<div style="text-align:center"><div id="plain" class="w"></div></div>
<div align="center"><div id="auto" class="w" style="margin-left:auto;margin-right:0"></div></div>"#,
    );
    // Inherited through `<form>`, `-webkit-center` centers the table.
    let t = page.rect("t");
    assert_eq!((t.x, t.width), (540.0, 200.0));
    assert_eq!(page.rect("c").x, 590.0);
    assert_eq!(page.rect("reset").x, 0.0, "text-align:left stops it");
    assert_eq!(page.rect("r").x, 1180.0);
    assert_eq!(
        page.rect("plain").x,
        0.0,
        "plain center only aligns inline content"
    );
    assert_eq!(page.rect("auto").x, 1180.0, "auto margins win");
}

/// Google's legacy homepage form: a centred box between two 25 % columns.
#[test]
fn percentage_columns_widen_auto_table() {
    let page = load(
        r#"<!doctype html>
<style>body { margin: 0 }</style>
<center><form><table id="t" cellpadding="0" cellspacing="0"><tr valign="top">
  <td id="l" width="25%">&nbsp;</td>
  <td id="m" align="center" nowrap><div id="box" style="display:inline-block;width:500px;height:20px"></div></td>
  <td id="adv" width="25%" nowrap><a>Advanced search</a></td>
</tr></table></form></center>
<table id="full" cellpadding="0" cellspacing="0"><tr><td width="100%">x</td><td>yy</td></tr></table>"#,
    );
    // Non-percentage content (500 px) gets the remaining 50 %.
    let t = page.rect("t");
    assert_eq!((t.x, t.width), (140.0, 1000.0));
    assert_eq!((page.rect("l").x, page.rect("l").width), (140.0, 250.0));
    assert_eq!((page.rect("m").x, page.rect("m").width), (390.0, 500.0));
    assert_eq!(page.rect("box").x, 390.0);
    assert_eq!((page.rect("adv").x, page.rect("adv").width), (890.0, 250.0));
    // 100 % next to other content: as wide as the containing block.
    assert_eq!(page.rect("full").width, VIEWPORT.width);
}

#[test]
fn ruby_sits_above_its_base() {
    let page = load(
        "<!doctype html><style>body{margin:0;line-height:20px} rt{line-height:10px}</style>\
         <p id=p style='margin:0'>x<ruby id=r><span id=b>ab</span><rp>(</rp><rt id=t>annotation</rt>\
         <rp>)</rp></ruby><span id=y>y</span></p>\
         <p style='margin:0'><ruby style='ruby-position:under'><span id=b2>ab</span>\
         <rt id=t2>c</rt></ruby></p>",
    );
    let (b, t, y) = (page.rect("b"), page.rect("t"), page.rect("y"));
    assert!((t.max_y() - b.y).abs() < 1.5, "{t:?} above {b:?}");
    // The column is as wide as the wider of the two, the base in its middle.
    assert!(t.width > b.width && y.x >= t.max_x() - 0.1);
    let middle = |r: Rect| r.x + r.width / 2.0;
    assert!((middle(b) - middle(t)).abs() < 0.6);
    assert_eq!(b.y, y.y, "one baseline");
    assert!(page.rect("p").height > 20.0, "the line grows");
    let (b, t) = (page.rect("b2"), page.rect("t2"));
    assert!((t.y - b.max_y()).abs() < 1.5, "{t:?} below {b:?}");
}

#[test]
fn br_clears_floats() {
    let page = load(
        "<!doctype html><style>body{margin:0;line-height:20px} i{float:left;width:9px;height:50px}\
         b{float:right;width:9px;height:90px}</style>\
         <i></i><b></b><span id=a>a</span><br clear=left><span id=c>c</span>\
         <br clear=all><span id=d>d</span><br><span id=e>e</span>",
    );
    let y = |id| page.rect(id).y - page.rect("a").y;
    assert_eq!([y("c"), y("d"), y("e")], [50.0, 90.0, 110.0]);
}

#[test]
fn legends_and_frames() {
    let page = load(
        "<!doctype html><style>body{margin:0;line-height:20px}</style>\
         <fieldset id=f style='margin:0;padding:5px;border:2px solid'>\
         <legend id=l style='padding:0'>abc</legend><div id=d>x</div></fieldset>\
         <iframe id=i width=100></iframe>",
    );
    let (f, l, d) = (page.rect("f"), page.rect("l"), page.rect("d"));
    assert_eq!(l.y, f.y, "in the upper border");
    assert!(l.width < f.width / 2.0, "as wide as its text");
    assert_eq!(d.y, l.max_y() + 5.0);
    assert!(
        page.rect("i").height >= 150.0,
        "a frame has no ratio of its own"
    );
}

/// The legend of a fieldset that lays out its children as items is none of
/// them (the colours to choose from in IKEA's lists).
#[test]
fn legends_are_no_items() {
    let page = load(
        "<!doctype html><style>body,fieldset{margin:0;line-height:20px}i{flex:none;width:40px;height:30px}\
         fieldset{border:0;padding:5px;gap:10px;width:300px}legend{padding:0;flex-basis:100%}</style>\
         <fieldset style='display:flex;flex-wrap:wrap'><legend id=l>abc</legend><i id=a></i><i id=b></i></fieldset>\
         <fieldset style='display:grid;grid-template-columns:100px 100px'><legend id=m>abc</legend>\
         <i id=c></i><i id=d></i></fieldset>",
    );
    for (legend, first, second, step) in [("l", "a", "b", 50.0), ("m", "c", "d", 110.0)] {
        let (legend, first, second) = (page.rect(legend), page.rect(first), page.rect(second));
        assert!(legend.width < 100.0, "as wide as its text");
        assert_eq!((first.x, first.y), (legend.x, legend.max_y() + 5.0));
        assert_eq!((second.x, second.y), (first.x + step, first.y));
    }
}

/// An item over several rows makes those higher that no item of fewer rows
/// has given a height (IKEA's gallery).
#[test]
fn rows_with_a_height_grow_last() {
    let page = load(
        "<!doctype html><style>div{display:grid;grid-template-columns:50px 50px}</style>\
         <div><i id=a style='grid-area:1/1/3/2;height:100px'></i>\
         <i id=b style='grid-area:1/2/4/3;height:200px'></i>\
         <i id=c style='grid-area:3/1/6/2;height:30px'></i></div>",
    );
    assert_eq!(page.rect("c").y - page.rect("a").y, 100.0);
}

/// In quirks mode the browser's own margins are none at the edges of a cell
/// (below only a paragraph's), and the height of a cell counts its padding.
#[test]
fn quirky_margins_and_cell_heights() {
    let table = "<table cellspacing=0 cellpadding=0><tr><td id=c><center><p id=p>x</p></center></td>\
         <td><ul id=u><li>y</li></ul></td></tr><tr><td id=h height=50 style='padding:5px'>z</td></tr></table>";
    let quirks = load(&format!("<body>{table}"));
    let (cell, p, list) = (quirks.rect("c"), quirks.rect("p"), quirks.rect("u"));
    assert_eq!(list.y, cell.y);
    assert_eq!(cell.height, list.height + 16.0);
    assert_eq!(p.y, cell.y + 8.0);
    assert_eq!(quirks.rect("h").height, 50.0);
    let standard = load(&format!("<!DOCTYPE html><body>{table}"));
    assert_eq!(standard.rect("u").y, standard.rect("c").y + 16.0);
    assert_eq!(standard.rect("h").height, 60.0);
}

/// In quirks mode percentages of a height pass by boxes that have none (the
/// cookie window of Tumblr, written into an empty frame), and the body fills
/// the window.
#[test]
fn quirky_percentage_heights() {
    let body = "<body style='margin: 10px'><div><section>\
         <div id=a style='height: 50%'></div></section></div>\
         <div style='height: 200px; padding: 5px'><p style='margin: 0'><i id=b style='display: block; height: 50%'></i></p></div>\
         <div style='display: flex'><b id=c style='height: 50%'></b></div>";
    let room = VIEWPORT.height - 20.0;
    let quirks = load(body);
    assert_eq!(quirks.rect("a").height, room / 2.0);
    assert_eq!(quirks.rect("b").height, 100.0);
    assert_eq!(quirks.rect("c").height, 0.0);
    assert_eq!(
        load("<body id=o style='margin: 10px'>").rect("o").height,
        room
    );
    let standard = load(&format!("<!DOCTYPE html>{body}"));
    assert_eq!(standard.rect("a").height, 0.0);
    assert_eq!(standard.rect("b").height, 0.0);
}

/// `align-content` of a block does not push what is too tall out at the top
/// (Bing's camera icon).
#[test]
fn block_content_too_tall_starts_at_the_start() {
    for (value, y) in [("center", 0.0), ("end", 0.0)] {
        let page = load(&format!(
            "<!DOCTYPE html><div id=o style='height: 24px; align-content: {value}'>\
             <p id=i style='margin: 0; height: 54px'></p></div>"
        ));
        assert_eq!(page.rect("i").y - page.rect("o").y, y, "{value}");
    }
}

/// `calc-size(auto, size)` is `auto`, also where that stretches.
#[test]
fn automatic_calc_size_stretches() {
    let page = load(
        "<!DOCTYPE html><div style='display: grid; width: 600px; grid-template-columns: 50px 1fr'>\
         <p></p><div id=i style='width: calc-size(auto, size)'>x</div></div>",
    );
    assert_eq!(page.rect("i").width, 550.0);
}

/// What is in a positioned box begins and ends where the box does, not at
/// whole pixels.
#[test]
fn positioned_boxes_lay_out_their_contents_in_their_own_size() {
    let page = load(
        "<!DOCTYPE html><div style='position: absolute; left: 0.25px; top: 56.75px; \
         width: 100.5px; height: 46.5px; padding: 0.5px'><p id=i style='margin: 0; height: 100%'>x</p></div>",
    );
    let i = page
        .tree
        .fragments
        .iter()
        .find(|f| f.node == Some(page.el("i")));
    let r = i.expect("a box").exact_rect();
    assert_eq!((r.x, r.y, r.width, r.height), (0.75, 57.25, 100.5, 46.5));
}

/// A box as wide as its text does not break it, whatever part of a pixel the
/// text ends at, also where the box is laid out on its own (Pinterest's
/// "Sign up", the footers of Facebook and Instagram).
#[test]
fn text_fits_the_box_it_gave_its_width() {
    for i in 0..40 {
        let page = load(&format!(
            "<!DOCTYPE html><div style='position: absolute; display: flex; letter-spacing: {}px'>\
             <div id=a style='position: relative; overflow: hidden; padding: 0 0.3px; line-height: 20px'>Sign up</div>\
             <div id=b style='line-height: 20px'><span style='display: inline-block'>or log in</span></div></div>",
            i as f32 * 0.0037
        ));
        assert_eq!(
            (page.rect("a").height, page.rect("b").height),
            (20.0, 20.0),
            "{i}"
        );
    }
}

/// The natural ratio of a picture is its content box's, also in a flex
/// container and with `box-sizing: border-box` (sizes from Chromium; the
/// logo of Shaka Player's demo).
#[test]
fn padded_pictures_keep_their_ratio_as_flex_items() {
    let page = load_with(
        "<!DOCTYPE html><style>* { box-sizing: border-box } div { display: flex; height: 62px; \
         align-items: center } img { flex-shrink: 0; max-height: 80%; padding: 0 16px }</style>\
         <div><img id=a></div><div><img id=b style='box-sizing: content-box'></div>\
         <div><img id=c style='padding: 8px 0'></div>",
        &[("a", 200, 80), ("b", 200, 80), ("c", 200, 80)],
    );
    let size = |id| {
        let r = page
            .tree
            .first_fragment_for(page.el(id))
            .unwrap()
            .exact_rect();
        (r.width.round(), r.height.round())
    };
    assert_eq!(
        [size("a"), size("b"), size("c")],
        [(156.0, 50.0), (156.0, 50.0), (84.0, 50.0)]
    );
}

/// An empty inline element between blocks has a place and no size (spiegel.de
/// watches one to know whether the page is scrolled; numbers from Chromium).
#[test]
fn empty_inline_boxes_between_blocks_have_a_place() {
    let page = load(
        "<!DOCTYPE html><style>body { margin: 8px } .b { height: 30px }</style>\
         <div class=b></div><span id=a></span><div class=b></div>\
         <div style='padding: 5px'><span id=b></span></div>\
         <div style='text-align: center; width: 100px'><span id=c></span></div>\
         <div class=b style='margin-bottom: 20px'></div> <span id=d></span>\
         <div class=b id=e style='margin-top: 20px'></div>\
         <div style='position: relative'><span id=f></span><div style='position: absolute'></div></div>",
    );
    let at = |id| {
        let r = page.rect(id);
        (r.x, r.y, r.width, r.height)
    };
    assert_eq!(at("a"), (8.0, 38.0, 0.0, 0.0));
    assert_eq!(at("b"), (13.0, 73.0, 0.0, 0.0));
    assert_eq!(at("c"), (58.0, 78.0, 0.0, 0.0));
    assert_eq!(at("d"), (8.0, 128.0, 0.0, 0.0));
    assert_eq!(page.rect("e").y, 128.0);
    assert_eq!(at("f"), (8.0, 158.0, 0.0, 0.0));
}

/// An inline box that ends right after a `<br>` ends on the line of that
/// (sizes from Chromium).
#[test]
fn inline_boxes_end_on_the_line_of_their_last_break() {
    let page = load(
        "<!DOCTYPE html><p><span id=a>abc</span></p>\
         <p><span id=b style='padding-right: 10px'>abc<br></span>de<i id=c></i></p>\
         <p><span id=d>de</span></p>",
    );
    let (a, b) = (page.rect("a"), page.rect("b"));
    assert_eq!((b.width, b.height), (a.width + 10.0, a.height));
    assert_eq!(page.rect("c").x, page.rect("d").max_x());
}

/// Form controls with a percentage width make room for their neighbours in a
/// row, buttons do not (sizes from Chromium; Nike's search field covered the
/// icon after it).
#[test]
fn controls_of_percentage_width_shrink_in_a_row() {
    let page = load(
        "<!DOCTYPE html><style>* { box-sizing: border-box } .c { display: flex; width: 100px } \
         .c div { width: 60px; flex: none } .w { width: 100% } .m { width: calc(50% + 50px) }</style>\
         <div class=c><div></div><input id=a class=w></div><div class=c><div></div><input id=b class=m></div>\
         <div class=c><div></div><select id=c class=w><option>x</select></div>\
         <div class=c><div></div><textarea id=d class=w></textarea></div>\
         <div class=c><div></div><input id=e type=submit value='aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa' class=w></div>",
    );
    let widths = ["a", "b", "c", "d", "e"].map(|id| page.rect(id).width);
    assert_eq!(widths, [40.0, 50.0, 40.0, 40.0, 100.0]);
}

/// A slider drawn by the page is as wide as Chromium's own while its parent
/// is sized (Twitch's volume).
#[test]
fn styled_sliders_have_a_width_of_their_own() {
    let page = load(
        "<!DOCTYPE html><style>input { width: 100%; margin: 0; appearance: none } .f { display: flex }</style>\
         <div class=f><div><input type=range id=a></div></div>\
         <div class=f style='width: 110px'><div><input type=range id=b></div></div>\
         <div class=f style='width: 90px'><div class=f><div><input type=range id=d></div></div></div>\
         <div class=f style='width: 60px'><input type=range id=c><b style='width: 40px; flex: none'></b></div>",
    );
    assert_eq!(
        ["a", "b", "c", "d"].map(|id| page.rect(id).width),
        [129.0, 110.0, 20.0, 90.0]
    );
}

/// `line-clamp` counts the lines of a block alone in the box (IMDb's reviews
/// were shown in full).
#[test]
fn line_clamp_counts_the_lines_of_its_only_block() {
    let text = "word ".repeat(60);
    let clamp = "display: -webkit-box; -webkit-line-clamp: 3; -webkit-box-orient: vertical; \
                 overflow: hidden; width: 200px; line-height: 20px";
    let page = load(&format!(
        "<!DOCTYPE html><div id=a style='{clamp}'>{text}</div>\
         <div id=b style='{clamp}'><div><div>{text}</div></div></div>"
    ));
    assert_eq!((page.rect("a").height, page.rect("b").height), (60.0, 60.0));
}

/// Form controls fill their grid areas (sizes from Chromium).
#[test]
fn controls_stretch_in_a_grid() {
    let page = load(
        "<!DOCTYPE html><style>div { display: grid; grid-template: 50px / 100px }</style>\
         <div><input id=a></div><div><select id=b></select></div><div><textarea id=c></textarea></div>\
         <div><input type=submit id=d></div><div><input type=color id=e></div>",
    );
    let size = |id| (page.rect(id).width, page.rect(id).height);
    for id in ["a", "b", "c", "d"] {
        assert_eq!(size(id), (100.0, 50.0), "{id}");
    }
    assert_eq!(size("e"), (50.0, 27.0));
}

/// Items placed by a name the grid does not have share an area behind it
/// (Bing's search field is as tall as the copy of its text there).
#[test]
fn unknown_grid_areas_are_one_implicit_area() {
    let page = load(
        "<!DOCTYPE html><style>body { margin: 0 } div { display: grid; width: 300px } p { margin: 0; \
         height: 20px }</style><div id=g><p id=a style='grid-area: x'></p><p id=b style='grid-area: x'></p></div>\
         <div style='grid-template-columns: 50px 50px'><p id=c style='grid-column: x'></p><p id=d style='grid-column: -1 y'></p></div>",
    );
    assert_eq!(page.rect("g").height, 20.0);
    assert_eq!(page.rect("a"), page.rect("b"));
    assert_eq!((page.rect("c").x, page.rect("d").x), (233.0, 0.0));
}

/// Six columns of `16.6667%` are no wider than what they are in
/// (Rightmove's footer).
#[test]
fn columns_of_a_rounded_share_fit_in_a_row() {
    let page = load(&format!(
        "<!DOCTYPE html><style>p {{ float: left; margin: 0; width: 16.6667% }}</style>\
         <div style='width: 1256px'><p id=a>x</p>{}<p id=b>x</p></div>",
        "<p>x</p>".repeat(4)
    ));
    assert_eq!(page.rect("a").y, page.rect("b").y);
}

/// `fit-content` of a flex box is no wider than there is room (Netflix's
/// footer).
#[test]
fn fit_content_of_flex_boxes_stays_in() {
    let page = load(
        "<!DOCTYPE html><div style='display: flex; flex-direction: column; width: 300px'>\
         <div id=a style='display: flex; flex-wrap: wrap; width: fit-content'>\
         <p style='flex: 0 0 200px'>x</p><p style='flex: 0 0 200px'>x</p></div></div>\
         <div style='width: 300px'><div id=b style='display: flex; flex-wrap: wrap; width: fit-content'>\
         <p style='flex: 0 0 200px'>x</p><p style='flex: 0 0 200px'>x</p></div></div>",
    );
    assert_eq!(page.rect("a").width, 300.0);
    assert_eq!(page.rect("b").width, 300.0);
}

/// A picture with a ratio but no size, as wide as a column that is as wide
/// as it: 300px at most.
#[test]
fn pictures_with_only_a_ratio_size_their_column() {
    let page = load(
        "<!DOCTYPE html><div style='display: grid; justify-content: center; width: 250px'>\
         <svg id=a viewBox='0 0 300 100' style='width: 100%'></svg></div>\
         <div style='display: grid; justify-content: start; width: 900px'>\
         <svg id=b viewBox='0 0 300 100' style='width: 100%'></svg></div>",
    );
    assert_eq!(page.rect("a").width, 250.0);
    assert_eq!(page.rect("b").width, 300.0);
}

/// Boxes that hold their margins in, too, make what they are in smaller with
/// a negative one (GitLab's side bar).
#[test]
fn negative_margins_of_flex_boxes_count_in_widths() {
    let page = load(
        "<!DOCTYPE html><div id=o style='width: max-content'>\
         <div style='display: flex; width: 240px; margin-left: -8px'>x</div></div>",
    );
    assert_eq!(page.rect("o").width, 232.0);
}

/// `width` of a `border-box` cell has its padding in it.
#[test]
fn border_box_cells() {
    let page = load(
        "<!DOCTYPE html><style>td { box-sizing: border-box; padding: 0 20px }</style>\
         <table cellspacing=0 style='width: 400px'><tr><td id=a style='width: 100px'>x</td><td>y</td></tr></table>",
    );
    assert_eq!(page.rect("a").width, 100.0);
}

/// A positioned button with a ratio fills its insets like any box (the play
/// buttons over BBC's video cards).
#[test]
fn positioned_button_with_a_ratio() {
    let page = load(
        "<!DOCTYPE html><div style='position: relative; width: 300px; height: 160px'>\
         <button id=b style='position: absolute; inset: 0; aspect-ratio: 2; border: 0; padding: 0'></button></div>",
    );
    assert_eq!(page.rect("b").width, 300.0);
    assert_eq!(page.rect("b").height, 150.0);
}

/// The limits of a flex item do not count its margins (the pictures of
/// Google's consent windows were squeezed).
#[test]
fn margins_are_outside_the_limits_of_flex_items() {
    let page = load(
        "<!DOCTYPE html><div id=c style='display: flex; flex-direction: column; width: 300px'>\
         <div id=i style='max-height: 64px; min-height: 40px; margin: 12px 0'>\
         <p style='height: 60px; margin: 0'></p></div></div>",
    );
    assert_eq!(page.rect("i").height, 60.0);
    assert_eq!(page.rect("c").height, 84.0);
}

/// Boxes without an area do not make the page scroll (livescore.com).
#[test]
fn empty_boxes_add_no_overflow() {
    let page = |size: &str| {
        load(&format!(
            "<!DOCTYPE html><body style='margin: 0'><div style='position: absolute; left: 1340px; {size}'></div>"
        ))
    };
    assert_eq!(
        page("width: 0; height: 40px").tree.document_size.width,
        1280.0
    );
    assert_eq!(
        page("width: 30px; height: 0").tree.document_size.width,
        1280.0
    );
    assert_eq!(
        page("width: 9px; height: 9px").tree.document_size.width,
        1349.0
    );
}

/// A body with its own scroll container (the root has an overflow as well)
/// keeps what sticks out of it from the document.
#[test]
fn a_scrolling_body_holds_its_overflow() {
    let width = |style: &str| {
        load(&format!(
            "<!DOCTYPE html><html style='overflow-x: hidden'><body style='margin: 0; {style}'>\
             <div style='margin: 0 -35px'>x</div>"
        ))
        .tree
        .document_size
        .width
    };
    assert_eq!(width(""), 1315.0);
    assert_eq!(width("overflow-x: hidden"), 1280.0);
}

#[test]
fn positioned_inputs_with_a_ratio_take_their_size_from_their_insets() {
    let page = load(
        "<!DOCTYPE html><div style='position: relative; width: 300px; height: 160px'>\
         <input id=a style='position: absolute; top: 0; bottom: 0; aspect-ratio: 9/16; padding: 0; border: 0'>\
         <input id=b style='position: absolute; left: 0; right: 0; aspect-ratio: 2/1; padding: 0; border: 0'></div>",
    );
    let size = |id: &str| (page.rect(id).width, page.rect(id).height);
    assert_eq!(size("a"), (90.0, 160.0));
    assert_eq!(size("b"), (300.0, 150.0));
}

/// A box as wide as its content has room for the floats beside its text
/// (the "[show]" of a table heading), a block below them does not add.
#[test]
fn floats_before_text_widen_a_box_that_fits_its_content() {
    let float = "<span style='float: right; width: 50px; height: 9px'></span>";
    let width = |html: &str| {
        load(&format!(
            "<!DOCTYPE html><div style='display: table'><b id=t style='display: block'>{html}</b></div>"
        ))
        .rect("t")
        .width
    };
    let text = width("some words");
    assert_eq!(width(&format!("{float}some words")), text + 50.0);
    assert_eq!(width(&format!("some words{float}")), text + 50.0);
    assert_eq!(
        width(&format!(
            "{float}<div style='overflow: hidden'>some words</div>"
        )),
        text + 50.0
    );
    assert_eq!(width(&format!("{float}<div>some words</div>")), text);
}

/// Cells ask for a width; a table that is narrower gives them less, down to
/// their content or `min-width`.
#[test]
fn a_table_is_as_wide_as_it_says_whatever_its_cells_ask() {
    let widths = |cells: &[&str]| {
        let cells: String = cells
            .iter()
            .enumerate()
            .map(|(i, style)| format!("<td id=c{i} style='padding: 0; {style}'>a"))
            .collect();
        let page = load(&format!(
            "<!DOCTYPE html><table id=t cellspacing=0 style='width: 200px'><tr>{cells}</table>"
        ));
        let mut out = vec![page.rect("t").width];
        out.extend((0..3).map(|i| page.rect(&format!("c{i}")).width));
        out
    };
    let w = "width: 150px";
    assert_eq!(widths(&["width: 50%", w, w]), [200.0, 100.0, 50.0, 50.0]);
    let min = "min-width: 80px";
    assert_eq!(widths(&[min, min, w])[..3], [200.0, 80.0, 80.0]);
}

/// Widths that were measured add up to the box made for them: the last item
/// does not wrap.
#[test]
fn a_flex_row_as_wide_as_its_items_is_one_line() {
    for size in [15, 17, 19] {
        let page = load(&format!(
            "<!DOCTYPE html><div style='display: inline-flex'><div id=u style='display: flex; flex-wrap: wrap; \
             column-gap: 1.3em; font-size: {size}px'><b>About</b><b>Academics</b><b id=l>Research & Medicine</b></div></div>"
        ));
        assert_eq!(page.rect("l").y, page.rect("u").y, "{size}px");
    }
}

#[test]
fn grid_lines_and_repeats_take_calc() {
    let page = load(
        "<!DOCTYPE html><div style='display: grid; width: 400px; grid-template-columns: repeat(calc(2 * 2), 1fr)'>\
         <p id=a style='grid-column: 1 / span calc(1 + 2)'></p></div>",
    );
    assert_eq!(page.rect("a").width, 300.0);
}

/// The first cell of a right-to-left row is its rightmost one.
#[test]
fn cells_go_from_right_to_left() {
    let page = load("<!DOCTYPE html><table dir=rtl cellspacing=0><tr><td id=a>a<td id=b>b</table>");
    assert!(page.rect("a").x > page.rect("b").x);
}

/// `tr::before` is a cell of its own (the row numbers of Wikipedia's lists).
#[test]
fn generated_cells_take_a_column() {
    let page = load(
        "<!DOCTYPE html><style>td { padding: 0 } tr::before { content: ''; display: table-cell; padding: 0 20px }</style>\
         <table id=t cellspacing=0><tr><td id=a>a</table>",
    );
    assert_eq!(page.rect("a").x, page.rect("t").x + 40.0);
}

/// Space above the body of a table: `tbody::before`.
#[test]
fn generated_rows_take_their_height() {
    let page = load(
        "<!DOCTYPE html><style>td { padding: 0 } tbody::before { content: ''; display: block; height: 30px }</style>\
         <table id=t cellspacing=0><tr><td id=a>a</table>",
    );
    assert_eq!(page.rect("a").y, page.rect("t").y + 30.0);
}

/// A fixed table of a share of its container has no width of its own:
/// what shrinks to fit around it takes the space there is.
#[test]
fn fixed_tables_of_a_share_fill_the_space() {
    let page = load(
        "<!DOCTYPE html><div style='width: 300px'><div style='float: left'>\
         <table id=t style='table-layout: fixed; width: 100%'><tr><td>a</table></div></div>",
    );
    assert_eq!(page.rect("t").width, 300.0);
}

/// An icon as tall as its line box's block is as wide as its ratio says,
/// and so is the box that shrinks to fit it.
#[test]
fn icons_of_a_share_of_the_height_have_their_width() {
    let page = load(
        "<!DOCTYPE html><span id=s style='display: inline-block; height: 40px'>\
         <svg id=i viewBox='0 0 2 1' style='height: 100%'></svg></span>",
    );
    assert_eq!(page.rect("i").width, 80.0);
    assert_eq!(page.rect("s").width, 80.0);
}
