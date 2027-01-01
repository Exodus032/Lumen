//! CSS `zoom` through the real pipeline: what script interfaces report and
//! where things are. Every expected value is Chromium's (version 159) for the
//! same page.

mod support;

use support::Page;

fn page(body: &str) -> Page {
    let page = Page::open(&format!(
        "<!doctype html><meta charset=utf-8><style>body{{margin:0;font:16px/20px Arial;width:800px}}\
         .box{{width:100px;height:50px}}</style>{body}"
    ));
    page.eval(
        "window.$ = i => document.getElementById(i);\
         window.r = i => { const b = $(i).getBoundingClientRect(); return [b.x, b.y, b.width, b.height].map(v => +v.toFixed(3)).join(' '); };\
         window.o = i => { const e = $(i); return [e.offsetLeft, e.offsetTop, e.offsetWidth, e.offsetHeight].join(' '); };\
         window.c = i => { const e = $(i); return [e.clientLeft, e.clientTop, e.clientWidth, e.clientHeight].join(' '); };\
         window.s = i => { const e = $(i); return [e.scrollLeft, e.scrollTop, e.scrollWidth, e.scrollHeight].join(' '); };\
         window.cs = (i, ...p) => { const c = getComputedStyle($(i)); return p.map(k => c.getPropertyValue(k)).join(' | '); }; 0",
    );
    page
}

fn check(page: Page, cases: &[(&str, &str)]) {
    for (code, want) in cases {
        let got = page.eval(&format!("String((0, eval)({code:?}))"));
        assert_eq!(&got.replace("\\\"", "\""), want, "{code}");
    }
    page.close();
}

#[test]
fn values() {
    let set = |v: &str| {
        format!(
            "(a.style.zoom = '', a.style.zoom = '{v}', [a.style.zoom, cs('a', 'zoom', 'width'), a.currentCSSZoom, r('a')].join(';'))"
        )
    };
    let cases = [
        ("2", "2;2 | 100px;6;0 0 600 300"),
        ("50%", "50%;0.5 | 100px;1.5;0 0 150 75"),
        ("normal", "normal;1 | 100px;3;0 0 300 150"),
        ("reset", ";1 | 100px;3;0 0 300 150"),
        ("0", "0;1 | 100px;3;0 0 300 150"),
        ("-1", ";1 | 100px;3;0 0 300 150"),
        ("calc(1 + 1)", "calc(2);2 | 100px;6;0 0 600 300"),
        ("calc(50% + 50%)", "calc(100%);1 | 100px;3;0 0 300 150"),
        ("inherit", "inherit;3 | 100px;9;0 0 900 450"),
        ("2px", ";1 | 100px;3;0 0 300 150"),
    ]
    .map(|(v, want)| (set(v), want));
    let cases: Vec<(&str, &str)> = cases.iter().map(|(c, w)| (&**c, *w)).collect();
    check(
        page("<div style='zoom:3'><div id=a class=box></div></div>"),
        &cases,
    );
}

/// Boxes are zoomed through the tree; each interface of an element counts in
/// its own px, rectangles in those of the page.
#[test]
fn geometry() {
    check(
        page(
            "<div id=a class=box style='zoom:2'><div id=b style='zoom:1.5;width:20px;height:10px;border:1px solid;padding:2px;margin:3px'></div></div>\
             <div id=p style='zoom:2;position:absolute;left:10px;top:105px;border:2px solid;width:200px;height:100px'>\
             <div id=q style='zoom:1.5;position:absolute;left:20px;top:10px;width:10px;height:10px'></div>\
             <div id=t style='position:absolute;left:20px;top:30px;width:10px;height:10px'></div></div>",
        ),
        &[
            (
                "[r('a'), o('a'), c('a'), s('a')].join()",
                "0 9 200 100,0 5 100 50,0 0 100 50,0 0 100 50",
            ),
            (
                "[r('b'), b.offsetWidth, c('b'), s('b'), b.currentCSSZoom].join()",
                "9 9 78 48,26,1 1 24 14,0 0 24 14,3",
            ),
            (
                "cs('b', 'width', 'height', 'border-top-width', 'padding-top', 'margin-left', 'font-size', 'line-height')",
                "20px | 10px | 1px | 2px | 3px | 16px | 20px",
            ),
            (
                "[o('q'), r('q'), cs('q', 'left', 'top', 'right', 'bottom')].join()",
                "20 10 10 10,84 244 30 30,20px | 10px | 103.333px | 46.6667px",
            ),
            (
                "[o('t'), t.offsetParent.id, cs('t', 'right', 'bottom')].join()",
                "20 30 10 10,p,170px | 60px",
            ),
        ],
    );
}

#[test]
fn units_and_inheritance() {
    check(
        page(
            "<style>@property --l{syntax:'<length>';inherits:true;initial-value:0px}</style>\
             <div style='zoom:2;font-size:20px'><div id=b style='width:10em'></div><div id=c style='width:10rem'></div>\
             <div id=e style='width:50%'></div><div id=f style='width:calc(50% + 10px)'></div><div id=i style='width:10lh'></div></div>\
             <div style='zoom:2;letter-spacing:3px;word-spacing:4px;line-height:30px;text-indent:5px;border-spacing:6px;text-shadow:1px 2px 3px red;text-underline-offset:3px;stroke-width:4px;-webkit-text-stroke-width:1px'><div id=j style='zoom:2'>abc def</div></div>\
             <div style='zoom:2;width:100px;padding:10px'><div id=k style='zoom:2;width:inherit;padding:inherit;height:10px'></div></div>\
             <div style='zoom:2;font-size:10px;--l:2em'><div id=l style='zoom:2;width:var(--l);height:1px'></div></div>",
        ),
        &[
            (
                "['b','c','e','f','i'].map(i => $(i).getBoundingClientRect().width + ' ' + cs(i, 'width')).join()",
                "400 200px,320 160px,400 200px,420 210px,400 200px",
            ),
            ("$('j').getBoundingClientRect().height", "120"),
            (
                "cs('j', 'letter-spacing', 'word-spacing', 'line-height', 'text-indent', 'border-spacing', 'text-shadow', 'text-underline-offset', 'stroke-width', '-webkit-text-stroke-width')",
                "3px | 4px | 30px | 5px | 6px | rgb(255, 0, 0) 1px 2px 3px | 3px | 4px | 1px",
            ),
            (
                "[$('k').offsetWidth, $('k').getBoundingClientRect().width, cs('k', 'width')].join()",
                "120,480,100px",
            ),
            (
                "[cs('l', 'width', '--l'), $('l').getBoundingClientRect().width].join()",
                "20px | 20px,80",
            ),
        ],
    );
}

/// Borders and outlines are whole pixels after zooming.
#[test]
fn borders() {
    check(
        page(
            "<div id=a class=box style='zoom:1.5;border:1px solid'></div><div id=b class=box style='zoom:.5;border:1px solid'></div>\
             <div id=c class=box style='zoom:2;border:.5px solid'></div>\
             <div id=d class=box style='zoom:1.5;border:thin solid;outline:3px solid;outline-offset:-3px;border-radius:5px'></div>",
        ),
        &[
            (
                "[r('a'), o('a'), c('a'), cs('a', 'border-top-width')].join()",
                "0 0 152 77,0 0 101 51,1 1 100 50,0.666667px",
            ),
            (
                "[r('b'), o('b'), cs('b', 'border-top-width')].join()",
                "0 77 52 27,0 154 104 54,2px",
            ),
            (
                "[r('c'), cs('c', 'border-top-width')].join()",
                "0 104 202 102,0.5px",
            ),
            (
                "cs('d', 'outline-width', 'outline-offset', 'border-radius')",
                "2.66667px | -2.66667px | 5px",
            ),
        ],
    );
}

#[test]
fn pictures_and_controls() {
    let size = "(i => { const b = $(i).getBoundingClientRect(); return [b.width, b.height, $(i).offsetWidth, $(i).offsetHeight, cs(i, 'width', 'height')].join(' '); })";
    let cases = [
        ("a", "80 60 40 30 40px | 30px"),
        ("b", "150 75 300 150 300px | 150px"),
        ("d", "40 30 20 15 20px | 15px"),
        ("i", "80 60 40 30 40px | 30px"),
        ("e", "26 26 13 13 13px | 13px"),
        ("f", "258 32 129 16 129px | 16px"),
        ("g", "320 32 160 16 160px | 16px"),
        ("h", "100 54 50 27 50px | 27px"),
    ]
    .map(|(i, want)| (format!("{size}('{i}')"), want));
    let mut cases: Vec<(&str, &str)> = cases.iter().map(|(c, w)| (&**c, *w)).collect();
    cases.push(("[i.width, i.height, i.naturalWidth].join()", "40,30,40"));
    check(
        page(
            "<canvas id=a width=40 height=30 style='zoom:2'></canvas><video id=b style='zoom:.5'></video>\
             <canvas id=d width=40 height=30 style='zoom:2;width:20px'></canvas>\
             <img id=i src=\"data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' width='40' height='30'/>\" style='zoom:2'>\
             <input type=checkbox id=e style='zoom:2'><input type=range id=f style='zoom:2'><progress id=g style='zoom:2'></progress><input type=color id=h style='zoom:2'>",
        ),
        &cases,
    );
}

/// An SVG image is zoomed as a whole; `zoom` inside of it does nothing.
#[test]
fn inline_svg() {
    let m = "(i => { const m = $(i).getScreenCTM(), n = $(i).getCTM(); return [m.a, m.d, m.e, m.f, n.a, n.e, r(i), $(i).currentCSSZoom].join(); })";
    let cases = [
        ("s", "2,2,0,0,1,0,0 0 200 200,2"),
        ("a", "2,2,0,0,1,0,20 20 40 40,2"),
        ("c", "2,2,10,10,1,5,40 40 20 20,2"),
        ("v", "4,4,0,200,2,0,40 240 80 80,2"),
        ("z", "1,1,0,400,1,0,10 410 20 20,2"),
    ]
    .map(|(i, want)| (format!("{m}('{i}')"), want));
    let mut cases: Vec<(&str, &str)> = cases.iter().map(|(c, w)| (&**c, *w)).collect();
    cases.push((
        "(b => [b.x, b.y, b.width, b.height].join())($('a').getBBox())",
        "10,10,20,20",
    ));
    cases.push(("cs('a', 'stroke-width')", "2px"));
    check(
        page(
            "<style>svg{display:block}</style>\
             <svg id=s width=100 height=100 style='zoom:2'><rect id=a x=10 y=10 width=20 height=20 stroke=red stroke-width=2 /><g transform='translate(5 5)'><circle id=c r=5 cx=20 cy=20 /></g></svg>\
             <svg width=100 height=100 viewBox='0 0 50 50' style='zoom:2'><rect id=v x=10 y=10 width=20 height=20 /></svg>\
             <svg width=100 height=100><rect id=z style='zoom:2' x=10 y=10 width=20 height=20 /></svg>",
        ),
        &cases,
    );
}

#[test]
fn scrolling() {
    check(
        page(
            "<div id=a style='zoom:2;width:100px;height:50px;overflow:scroll;scrollbar-width:none'><div id=b style='width:300px;height:400px'></div><div id=c style='height:10px'></div></div>\
             <div id=p style='width:200px;height:100px;overflow:scroll;scrollbar-width:none'><div id=q style='zoom:2;width:300px;height:400px'></div></div>",
        ),
        &[
            (
                "(a.scrollTop = 33, a.scrollLeft = 7.3, [s('a'), c('a'), $('b').getBoundingClientRect().y].join())",
                "7.5 33 300 410,0 0 100 50,-66",
            ),
            ("(a.scrollTo(0, 1e6), s('a'))", "0 360 300 410"),
            (
                "(a.scrollTo({ top: 10 }), a.scrollBy(0, 5), [s('a'), r('b')].join())",
                "0 15 300 410,0 -30 600 800",
            ),
            ("($('c').scrollIntoView(), a.scrollTop)", "360"),
            (
                "(p.scrollTop = 33, [s('p'), s('q')].join())",
                "0 33 600 800,0 0 300 400",
            ),
        ],
    );
}

/// Container queries and units see the container before zooming, media
/// queries nothing of it.
#[test]
fn queries() {
    check(
        page(
            "<style>.q{width:1px}@container (min-width:150px){.q{width:2px}}@container (min-width:250px){.q{width:3px}}.u{width:50cqw}\
             .m{height:1px}@media (min-width:5000px){.m{height:2px}}</style>\
             <div style='container-type:inline-size;zoom:2;width:200px'><div class=q id=a></div><div class=u id=b></div><div class=u id=c style='zoom:2'></div></div>\
             <div style='container-type:inline-size;width:200px'><div class=q id=e style='zoom:2'></div><div class=u id=f style='zoom:2'></div></div>\
             <div style='zoom:.1'><div class=m id=m></div></div>",
        ),
        &[
            (
                "['a','b','c','e','f'].map(i => cs(i, 'width') + ' ' + $(i).getBoundingClientRect().width).join()",
                "2px 4,100px 200,100px 400,2px 4,100px 200",
            ),
            (
                "cs('m', 'height') + matchMedia(`(width:${innerWidth}px)`).matches",
                "0.9375pxtrue",
            ),
        ],
    );
}

#[test]
fn rows_and_grids_and_looks() {
    check(
        page(
            "<div style='zoom:2;display:flex;gap:10px;width:200px'><div id=a style='flex:0 0 50px;height:5px'></div><div id=b style='flex:1'></div></div>\
             <div id=g style='zoom:2;display:grid;grid-template-columns:50px 1fr minmax(20px,30px);gap:5px;width:200px'><i id=c></i><i id=d></i><i id=e></i></div>\
             <div id=p class=box style='zoom:2;box-shadow:1px 2px 3px 4px red;filter:blur(2px);transform:matrix(1,0,0,1,10,20);transform-origin:5px 6px;background-position:3px 4px;background-size:10px 20px;clip-path:inset(1px 2px);background-image:linear-gradient(red 10px,blue 20px);columns:3 50px;scroll-margin:5px'></div>",
        ),
        &[
            (
                "['a','b','c','d','e'].map(r).join()",
                "0 0 100 10,120 0 280 10,0 10 100 0,110 10 220 0,340 10 60 0",
            ),
            (
                "cs('g', 'grid-template-columns', 'column-gap')",
                "50px 110px 30px | 5px",
            ),
            ("r('p')", "20 50 200 100"),
            (
                "cs('p', 'box-shadow', 'filter', 'transform', 'transform-origin', 'background-position', 'background-size', 'clip-path', 'background-image', 'column-width', 'scroll-margin-top')",
                "rgb(255, 0, 0) 1px 2px 3px 4px | blur(2px) | matrix(1, 0, 0, 1, 10, 20) | 5px 6px | 3px 4px | 10px 20px | inset(1px 2px) | linear-gradient(rgb(255, 0, 0) 10px, rgb(0, 0, 255) 20px) | 50px | 5px",
            ),
        ],
    );
}

/// `display: none` and `contents` have no box to be zoomed; shadow trees and
/// pseudo-elements multiply like children.
#[test]
fn current_zoom() {
    check(
        page(
            "<div id=n style='display:none;zoom:2'><div id=m></div></div><div id=c style='display:contents;zoom:2'><div id=i class=box></div></div>\
             <div id=h style='zoom:2'><div id=l class=box></div></div>\
             <style>#p::before{content:'';display:block;zoom:2;width:10px;height:10px}</style><div id=p style='zoom:2'></div>",
        ),
        &[
            (
                "['n', 'm', 'c', 'i'].map($).map(e => e.currentCSSZoom).join()",
                "1,1,1,2",
            ),
            ("r('i')", "0 0 200 100"),
            (
                "(h.attachShadow({ mode: 'open' }).innerHTML = '<div style=\"zoom:2\"><slot></slot></div>', l.currentCSSZoom + ' ' + r('l'))",
                "4 0 100 400 200",
            ),
            (
                "$('p').getBoundingClientRect().height + getComputedStyle(p, '::before').width",
                "4010px",
            ),
            (
                "(d => (d.style.zoom = 2, d.currentCSSZoom))(document.createElement('div'))",
                "1",
            ),
        ],
    );
}

#[test]
fn animations_and_events() {
    check(
        page(
            "<div id=a class=box style='zoom:2'></div><div id=e class=box style='zoom:2;position:absolute;left:10px;top:200px;border:1px solid'></div>\
             <div id=t class=box style='zoom:1;transition:zoom 1s linear'></div>",
        ),
        &[
            (
                "(x => (x.pause(), x.currentTime = 500, [r('a'), cs('a', 'transform', 'width'), x.cancel()].join()))(a.animate([{ transform: 'translateX(0)', width: '100px' }, { transform: 'translateX(100px)', width: '200px' }], 1000))",
                "100 0 300 100,matrix(1, 0, 0, 1, 50, 0) | 150px,",
            ),
            (
                "(x => (x.pause(), x.currentTime = 250, [r('a'), cs('a', 'zoom'), x.cancel()].join()))(a.animate([{ zoom: 1 }, { zoom: 3 }], 1000))",
                "0 0 150 75,1.5,",
            ),
            (
                "(cs('t', 'zoom'), t.style.zoom = 3, (x => (x.pause(), x.currentTime = 500, x.transitionProperty + cs('t', 'zoom')))(t.getAnimations()[0]))",
                "zoom2",
            ),
            (
                "(e.onclick = v => window.seen = [v.offsetX, v.offsetY], e.dispatchEvent(new MouseEvent('click', { clientX: 60, clientY: 430 })), seen.join())",
                "38,28",
            ),
        ],
    );
}
