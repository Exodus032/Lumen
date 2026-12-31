//! Element geometry as script sees it, through the real pipeline; every
//! expected number is Chrome's for the same page and viewport.

mod support;

use support::Page;

fn check(page: &Page, cases: &[(&str, &str)]) {
    for (code, want) in cases {
        assert_eq!(&page.eval(code), want, "{code}");
    }
}

/// An `<svg>` clips (it may shrink as a flex item); with a `viewBox` alone
/// it has no width of its own.
#[test]
fn svgs_shrink_in_flex_rows() {
    let page = Page::open(
        "<!doctype html><style>body{margin:0}div{display:flex;width:200px}</style>\
         <div style=width:12px;height:12px><svg id=a viewBox='0 0 64 100' style='flex:1 1 0%'></svg></div>\
         <div><svg id=b viewBox='0 0 10 10'></svg></div>\
         <div style=width:50px><svg id=c width=40 height=20></svg><b style='flex:none;width:50px'>x</b></div>\
         <div style=width:50px><svg id=d width=40 height=20 style=overflow:visible></svg><b style='flex:none;width:50px'>x</b></div>\
         <div style=float:left;width:auto><svg id=e viewBox='0 0 10 5'></svg></div>",
    );
    let size = |id: &str| {
        page.eval(&format!(
            "(() => {{ const r = document.getElementById('{id}').getBoundingClientRect(); \
             return r.width + 'x' + r.height; }})()"
        ))
    };
    let sizes = ["a", "b", "c", "d", "e"].map(size);
    assert_eq!(sizes, ["12x12", "200x200", "0x20", "40x20", "0x0"]);
}

/// Vertical percentage offsets of relative inline-level boxes and floats
/// resolve against a definite containing block height and are `auto`
/// otherwise (an image grid shows one part of a picture per tile).
#[test]
fn relative_inline_boxes_resolve_vertical_percentages() {
    let page = Page::open(
        "<!doctype html><style>body{margin:0}.w{width:100px;height:80px;position:relative}\
         img{width:400%;height:400%}.w>*{position:relative;left:-100%}</style>\
         <div class=w><img style=top:-100%></div>\
         <div class=w><b style='display:inline-block;bottom:50%'>x</b></div>\
         <div class=w><i style='display:block;float:left;width:9px;height:25%;top:100%'></i>x</div>\
         <div class=w style=height:auto><img style='top:-100%;height:20px'></div>\
         <div class=w style='font:16px/80px serif'><span id=s style=left:0;top:0>x</span></div>\
         <div class=w style='font:16px/80px serif'><span id=t style=left:0;top:-50%>x</span></div>",
    );
    let rel = "(i => { const e = document.querySelectorAll('.w')[i], c = e.firstElementChild, \
               r = c.getBoundingClientRect(), p = e.getBoundingClientRect(); \
               return [r.x - p.x, r.y - p.y, r.width, r.height].join(); })";
    check(
        &page,
        &[
            (&format!("{rel}(0)"), "-100,-80,400,320"),
            (&format!("{rel}(1).split(',')[1]"), "-40"),
            (&format!("{rel}(2)"), "-100,80,9,20"),
            (&format!("{rel}(3)"), "-100,0,400,20"),
            (
                "['s', 't'].map(i => document.getElementById(i)).map(e => \
                 e.getBoundingClientRect().y - e.parentNode.getBoundingClientRect().y).reduce((a, b) => a - b) + ''",
                "40",
            ),
        ],
    );
    page.close();
}

/// `offset*` and `client*` are layout geometry: no transform, no scrolling.
#[test]
fn offsets_ignore_transforms_and_scrolling() {
    let page = Page::open(
        "<!doctype html><style>body{margin:0}\
         #p{position:relative;margin:20px;border:3px solid;padding:5px;width:300px;height:100px;overflow:auto}\
         #st{position:sticky;top:0;height:10px;width:20px}#k{height:40px;width:50px;margin-top:200px}\
         #t{transform:scale(.5) translate(10px,10px);width:100px;height:60px}#in{width:10px;height:10px}\
         #f{position:fixed;top:30px;left:400px;width:50px;height:9px}#tb{border-spacing:2px}td{padding:1px}</style>\
         <div id=p><div id=st></div><div id=k></div><div style=height:300px></div></div>\
         <div id=t><div id=in></div></div><div id=f></div>\
         <table id=tb><tr><td id=td><div id=c>x</div></table><div style=height:3000px></div>",
    );
    page.eval(
        "window.o = i => { const e = document.getElementById(i), p = e.offsetParent; \
         return [e.offsetLeft, e.offsetTop, e.offsetWidth, e.offsetHeight, e.clientWidth, \
         e.clientHeight, p && (p.id || p.tagName)].join(); }; 0",
    );
    let fixed = [
        ("o('p')", "20,20,316,116,310,110,BODY"),
        ("o('k')", "5,215,50,40,50,40,p"),
        ("o('t')", "0,156,100,60,100,60,BODY"),
        ("o('in')", "0,0,10,10,10,10,t"),
        ("o('f')", "400,30,50,9,50,9,"),
    ];
    check(&page, &fixed);
    check(
        &page,
        &[
            ("o('st')", "5,5,20,10,20,10,p"),
            ("o('td').split(',')[6]", "tb"),
        ],
    );
    page.eval("document.getElementById('p').scrollTop = 60; scrollTo(0, 50); 0");
    check(&page, &fixed);
    // Stuck inside the scroller's padding.
    check(&page, &[("o('st')", "5,65,20,10,20,10,p")]);
    page.close();
}

/// Sticky boxes that are children of the scroller stay all the way through
/// its content, inside its padding.
#[test]
fn sticky_children_of_a_scroller_stay() {
    let page = Page::open(
        "<!doctype html><style>body{margin:0}.s{width:200px;height:100px;overflow:auto;padding:10px 6px 14px;margin:10px;border:2px solid}\
         .s>*{position:sticky;height:10px}</style><div class=s id=s><div id=t style=top:0></div>\
         <div style=height:500px;position:static></div><div id=b style=bottom:0></div></div>",
    );
    let at = "s = document.getElementById('s'); s.scrollTop = Y; \
              ['t', 'b'].map(i => document.getElementById(i).getBoundingClientRect().y \
              - s.getBoundingClientRect().y).join()";
    check(
        &page,
        &["0", "30", "200", "9999"]
            .map(|y| at.replace('Y', y))
            .each_ref()
            .map(|c| (c.as_str(), "12,102")),
    );
    page.close();
}

const SVG: &str = r#"<!doctype html><meta charset=utf-8><body style="margin:0"><style>
#csst{transform:translate(5px,3px) rotate(90deg)}#hid{display:none}#cr{r:9px}</style>
<svg id=s1 width=200 height=100 viewBox="0 0 100 50" style="display:block;margin:20px;border:3px solid;padding:4px"><defs><rect id=d1 width=5 height=5 /></defs>
<g id=g transform="translate(10,5)"><rect id=r width=20 height=10 /><circle id=c cx=40 cy=10 r=5 stroke=red /><g id=g2 transform="rotate(45) scale(2)"><rect id=r2 x=1 y=1 width=6 height=2 /></g></g>
<path id=p1 d="M10 40c10 -20 20 20 30 0"/><path id=p2 d="M60 40a5 8 30 1 0 10 0z"/><path id=p3 d="M80 10 q5 20 10 0 t5 5 s3 9 1 2 M99 1"/>
<rect id=csst width=10 height=4 /><rect id=hid width=10 height=4 /><circle id=cr cx=5 cy=5 /><use id=u href=#d1 x=30 y=30 /></svg>
<svg id=s2 width=300 height=100 viewBox="0 0 100 100" preserveAspectRatio="xMinYMid slice"><rect id=q x=10% y=10 width=50% height=1em /><svg id=n x=20 y=10 width=50 height=20 viewBox="0 0 10 10"><rect id=nr x=1 y=1 width=2 height=2 /></svg></svg>
<svg id=s3 width=300 height=100 style="transform:scale(2);transform-origin:0 0;position:absolute;left:500px;top:300px"><rect id=r3 x=10 y=10 width=5 height=5 /><text id=t x=100 y=50 text-anchor=middle font-size=20 font-family=Arial>Hello <tspan>you</tspan></text></svg>"#;

/// Boxes and matrices of shapes inside an SVG image, which charts turn
/// pointer positions into data with (`d3.pointer`).
#[test]
fn svg_shapes_have_boxes_and_matrices() {
    let page = Page::open(SVG);
    page.eval(
        "window.n = x => Math.round(x * 100) / 100; \
         window.e = i => document.getElementById(i); \
         window.box = b => [b.x, b.y, b.width, b.height].map(n).join(); \
         window.m = m => [m.a, m.b, m.c, m.d, m.e, m.f].map(n).join(); 0",
    );
    // (id, getBBox, getBoundingClientRect, getCTM, getScreenCTM)
    let shapes = [
        (
            "s1",
            "-4,-4,103,54.24",
            "20,20,214,114",
            "2,0,0,2,0,0",
            "2,0,0,2,27,27",
        ),
        ("d1", "0,0,5,5", "0,0,0,0", "2,0,0,2,0,0", "2,0,0,2,27,27"),
        (
            "g",
            "-2.83,0,47.83,15",
            "41.34,37,95.66,30",
            "2,0,0,2,20,10",
            "2,0,0,2,47,37",
        ),
        (
            "c",
            "35,5,10,10",
            "117,47,20,20",
            "2,0,0,2,20,10",
            "2,0,0,2,47,37",
        ),
        (
            "r2",
            "1,1,6,2",
            "41.34,42.66,22.63,22.63",
            "2.83,2.83,-2.83,2.83,20,10",
            "2.83,2.83,-2.83,2.83,47,37",
        ),
        (
            "p1",
            "10,34.23,30,11.55",
            "47,95.45,60,23.09",
            "2,0,0,2,0,0",
            "2,0,0,2,27,27",
        ),
        (
            "p2",
            "58.21,40,11.79,10.24",
            "143.42,107,23.58,20.48",
            "2,0,0,2,0,0",
            "2,0,0,2,27,27",
        ),
        (
            "p3",
            "80,1,19,19",
            "187,29,38,38",
            "2,0,0,2,0,0",
            "2,0,0,2,27,27",
        ),
        (
            "csst",
            "0,0,10,4",
            "29,33,8,20",
            "0,2,-2,0,10,6",
            "0,2,-2,0,37,33",
        ),
        ("hid", "0,0,0,0", "0,0,0,0", "2,0,0,2,0,0", "2,0,0,2,27,27"),
        (
            "cr",
            "-4,-4,18,18",
            "19,19,36,36",
            "2,0,0,2,0,0",
            "2,0,0,2,27,27",
        ),
        (
            "u",
            "30,30,5,5",
            "87,87,10,10",
            "2,0,0,2,0,0",
            "2,0,0,2,27,27",
        ),
        (
            "q",
            "10,10,50,16",
            "30,84,150,48",
            "3,0,0,3,0,-100",
            "3,0,0,3,0,54",
        ),
        (
            "n",
            "1,1,2,2",
            "111,90,12,12",
            "6,0,0,6,105,-70",
            "6,0,0,6,105,84",
        ),
        (
            "nr",
            "1,1,2,2",
            "111,90,12,12",
            "2,0,0,2,35,10",
            "6,0,0,6,105,84",
        ),
        (
            "r3",
            "10,10,5,5",
            "520,320,10,10",
            "1,0,0,1,0,0",
            "2,0,0,2,500,300",
        ),
    ];
    for (id, bbox, rect, ctm, screen) in shapes {
        let got = page.eval(&format!(
            "[box(e('{id}').getBBox()), box(e('{id}').getBoundingClientRect()), \
             m(e('{id}').getCTM()), m(e('{id}').getScreenCTM())].join(' ')"
        ));
        assert_eq!(got, [bbox, rect, ctm, screen].join(" "), "{id}");
    }
    check(
        &page,
        &[
            ("n(e('p2').getTotalLength()).toFixed(1)", "36.8"),
            (
                "p = e('p1').getPointAtLength(7); [n(p.x), n(p.y)].join()",
                "14.4,34.7",
            ),
            (
                "p = e('s1').createSVGPoint(); p.x = 100; p.y = 80; \
                 p = p.matrixTransform(e('g2').getScreenCTM().inverse()); [n(p.x), n(p.y)].join()",
                "16.97,-1.77",
            ),
            (
                "p = {x: 5, y: 5}; [e('r').isPointInFill(p), e('c').isPointInFill(p)].join()",
                "true,false",
            ),
            // Middle-anchored text around x = 100, 20 px Arial.
            (
                "b = e('t').getBBox(); [n(b.x + b.width / 2), b.y, b.height].join()",
                "100,32,22",
            ),
            (
                "[e('t').getNumberOfChars(), e('t').getCharNumAtPosition({x: 100, y: 50})].join()",
                "9,4",
            ),
        ],
    );
    page.close();
}

/// `transform.baseVal` is live: dragging code moves shapes through it.
#[test]
fn svg_transform_lists_write_the_attribute() {
    let page = Page::open(SVG);
    page.eval(
        "window.g = document.getElementById('r2'); window.l = g.transform.baseVal; \
         window.t = document.getElementById('s1').createSVGTransform(); t.setTranslate(3, 4); \
         l.insertItemBefore(t, 0); 0",
    );
    check(
        &page,
        &[
            ("g.getAttribute('transform')", "translate(3 4)"),
            (
                "l.getItem(0).setTranslate(5, 6); g.getAttribute('transform')",
                "translate(5 6)",
            ),
            (
                "t.matrix.e = 7; g.getAttribute('transform')",
                "matrix(1 0 0 1 7 6)",
            ),
            // The list takes a copy of an item it (or another list) has.
            (
                "l.initialize(t); t.setRotate(90, 1, 2); g.getAttribute('transform')",
                "matrix(1 0 0 1 7 6)",
            ),
            (
                "l.getItem(0).setRotate(90, 1, 2); g.getAttribute('transform')",
                "rotate(90 1 2)",
            ),
            (
                "g.setAttribute('transform', 'translate(1) scale(2)'); \
                 [...g.transform.baseVal].map(t => t.type).join() + ' ' + g.transform.baseVal.consolidate().matrix.a",
                "2,3 2",
            ),
            (
                "g.setAttribute('transform', 'nonsense(1)'); g.transform.baseVal.numberOfItems",
                "0",
            ),
        ],
    );
    page.close();
}

/// `offsetX`: from the nearest box (an inline element is none, an SVG image
/// is one), unscaled, less the target's border.
#[test]
fn event_offsets_are_relative_to_the_nearest_box() {
    let page = Page::open(
        "<!doctype html><style>body{margin:0}#d{margin:30px;padding:7px;border:5px solid;width:300px}\
         #v{position:absolute;left:40px;top:200px;border:4px solid}\
         #t{transform:scale(2);transform-origin:0 0;position:absolute;left:20px;top:400px;width:50px;height:20px}</style>\
         <div id=d>text <span id=s>span <b id=b>bold</b></span></div>\
         <svg id=v width=100 height=50><rect id=r x=20 y=10 width=50 height=30 /></svg><div id=t></div>",
    );
    let at = |id: &str, x: i32, y: i32| {
        page.eval(&format!(
            "v = new MouseEvent('click', {{clientX: {x}, clientY: {y}, bubbles: true}}); \
             document.getElementById('{id}').dispatchEvent(v); [v.offsetX, v.offsetY].join()"
        ))
    };
    assert_eq!(at("d", 102, 52), "67,17");
    assert_eq!(at("s", 102, 52), "72,22");
    assert_eq!(at("b", 118, 52), "88,22");
    assert_eq!(at("r", 89, 229), "45,25");
    assert_eq!(at("t", 70, 420), "25,10");
    page.close();
}

/// Images, videos and the like have a client size without a block box, which
/// players and canvas libraries go by.
#[test]
fn inline_replaced_elements_have_a_client_size() {
    let page = Page::open(
        "<!doctype html><img width=30 height=20><video width=300></video>\
         <canvas width=50 height=40 style='padding:1px;border:2px solid'></canvas>\
         <iframe width=300 height=100></iframe><svg width=24 height=16></svg><span>abc</span>",
    );
    assert_eq!(
        page.eval(
            "[...document.body.children].map(e => e.clientWidth + 'x' + e.clientHeight).join()"
        ),
        "30x20,300x150,52x42,300x100,24x16,0x0"
    );
}

/// An intersection observer finds its targets though an earlier one watched
/// them with a root that was not looked for yet (Reddit's gallery hid the
/// picture that shows).
#[test]
fn observers_of_the_same_targets_do_not_disturb_each_other() {
    let page = Page::open(
        "<!doctype html><style>body{margin:0}div{width:300px;height:50px;overflow:hidden}\
         p{margin:0;height:50px}</style><div id=one><div id=two><p id=t>t</div></div>",
    );
    let seen = page.run(
        "const seen = [], all = [null, one, two].map(root => new Promise(done => \
         new IntersectionObserver(list => { seen.push(list[0].isIntersecting); done(); }, { root }).observe(t))); \
         await Promise.all(all); return seen.join();",
    );
    assert_eq!(seen, "true,true,true");
    page.close();
}
