//! Box geometry public sites depend on: every page of
//! `fixtures/site_boxes.txt` lays out as in Chrome (the rectangles of its
//! elements with an `id`, one per line box).

mod support;

use support::Page;

const BOXES: &str = "[...document.querySelectorAll('[id]')].map(e => e.id + ' ' + \
     [...e.getClientRects()].map(r => [r.x, r.y, r.width, r.height].map(Math.round).join()).join(' '))\
     .join(' | ')";

#[test]
fn boxes_are_where_chrome_puts_them() {
    let mut wrong = String::new();
    for case in include_str!("fixtures/site_boxes.txt")
        .split("=== ")
        .skip(1)
    {
        let case = case.replace("\r\n", "\n");
        let (name, rest) = case.split_once('\n').unwrap();
        let (html, want) = rest.split_once("\n---\n").unwrap();
        let page = Page::open(html);
        let got = page.eval(BOXES);
        page.close();
        let (want, got): (Vec<_>, Vec<_>) = (
            want.trim_end().split(" | ").collect(),
            got.split(" | ").collect(),
        );
        assert_eq!(got.len(), want.len(), "{name}: {got:?}");
        for (got, want) in got.iter().zip(&want).filter(|(g, w)| g != w) {
            wrong += &format!("{name}: {got}, not {want}\n");
        }
    }
    assert!(wrong.is_empty(), "\n{wrong}");
}

/// What escapes an `overflow` box when it is painted takes clicks outside of
/// it: popups in a wrapper without a size (Google's consent dialog).
#[test]
fn popups_take_clicks_outside_their_clipping_wrapper() {
    let hit = |wrapper: &str, popup: &str| {
        let page = Page::open(&format!(
            "<!doctype html><body style='margin:0'><p id=page style='height:400px;margin:0'>x</p>
             <div style='{wrapper}'><div><section><div style='{popup}'><b id=popup style='display:block;height:100px'>x</b></div></section></div></div>"
        ));
        let hit = page.eval("document.elementFromPoint(20, 20).id");
        page.close();
        hit
    };
    let fixed = "position:fixed;top:0;left:0;overflow:auto;width:100px;height:100px";
    let absolute = "position:absolute;top:0;left:0;width:100px";
    for (wrapper, popup, id) in [
        ("overflow:hidden", fixed, "popup"),
        ("overflow:hidden", absolute, "popup"),
        ("overflow:clip", fixed, "popup"),
        ("overflow:hidden;position:relative", fixed, "popup"),
        (
            "overflow:hidden;position:absolute;top:0;left:0",
            absolute,
            "page",
        ),
        (
            "overflow:hidden;position:absolute;top:0;height:0;transform:scale(1)",
            fixed,
            "page",
        ),
    ] {
        assert_eq!(hit(wrapper, popup), id, "{wrapper}: {popup}");
    }
}

/// Where boxes overlap, the one painted on top takes the click (as in
/// Chromium).
#[test]
fn clicks_follow_the_painting_order() {
    for (html, id) in [
        // `z-index` is for positioned boxes and flex or grid items.
        (
            "<div id=a style='z-index:-1;opacity:.8;height:40px'></div>",
            "a",
        ),
        (
            "<div style='display:grid'><div id=a style='z-index:-1;height:40px'></div></div>",
            "",
        ),
        (
            "<div style='display:flex'><div id=a style='z-index:1;width:40px;height:40px'></div><div id=b style='width:40px;height:40px;margin-left:-40px'></div></div>",
            "a",
        ),
        // Items paint one after the other, over the blocks after them.
        (
            "<div style='display:flex;height:0'><div id=a style='width:40px;height:40px'></div></div><div id=b style='height:40px'></div>",
            "a",
        ),
        (
            "<div style='display:flex'><div id=a style='width:40px;height:40px;font-size:40px'>xx</div><div id=b style='width:40px;height:40px;margin-left:-40px'></div></div>",
            "b",
        ),
        // Outside the curve of a corner is outside.
        (
            "<div id=a style='width:60px;height:60px;border-radius:50%'></div>",
            "outer",
        ),
        (
            "<div style='width:60px;height:60px;border-radius:50%;overflow:hidden'><div id=a style='height:60px'></div></div>",
            "outer",
        ),
    ] {
        let page = Page::open(&format!(
            "<!doctype html><body style='margin:0'><div id=outer>{html}</div>"
        ));
        let hit = page.eval("document.elementFromPoint(4, 4).id");
        page.close();
        assert_eq!(hit, id, "{html}");
    }
}
