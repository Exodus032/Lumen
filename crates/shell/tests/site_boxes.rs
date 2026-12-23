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
