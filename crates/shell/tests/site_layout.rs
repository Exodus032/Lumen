//! Layout, fonts and animation behavior that public sites depend on, through
//! the real pipeline; every expected number is Chrome's for the same page.

mod support;

use support::Page;

const RECTS: &str = "window.box = i => { const r = document.getElementById(i).getBoundingClientRect(); \
     return [r.x, r.y, r.width, r.height].map(Math.round).join(); }; \
     window.size = i => box(i).split(',').slice(2).join('x'); 0";

fn page(style: &str, body: &str) -> Page {
    let page = Page::open(&format!(
        "<!doctype html><style>body{{margin:0;font:16px/20px Arial;width:600px}}{style}</style>{body}"
    ));
    page.eval(RECTS);
    page
}

fn check(page: &Page, cases: &[(&str, &str)]) {
    for (code, want) in cases {
        assert_eq!(&page.eval(code), want, "{code}");
    }
}

const LONG: &str =
    "a rather long piece of text that would be much wider than the container when it does not wrap";

/// Flex and grid containers sized by their content stop at the space there
/// is, however wide their unwrapped items.
#[test]
fn centered_rows_and_grids_shrink_to_fit() {
    let page = page(
        ".c{display:flex;flex-direction:column;align-items:center}.r{display:flex;gap:30px}",
        &format!(
            "<div class=c><div class=r id=a><div id=a1>{LONG}</div><div>{LONG}</div></div></div>\
             <div class=c><div id=g style='display:grid;grid-template-columns:3fr 2fr'>\
             <div>short</div><div>{LONG}</div></div></div>\
             <div class=c><div class=r id=w><div style='flex:none;width:900px;height:9px'></div></div></div>"
        ),
    );
    check(
        &page,
        &[
            (
                "box('a').split(',')[0] + ' ' + box('a').split(',')[2]",
                "0 600",
            ),
            ("box('g').split(',')[2]", "600"),
            // Not below what cannot shrink.
            ("box('w').split(',')[2]", "900"),
        ],
    );
    page.close();
}

/// Rows of a subgrid are the parent grid's: cards line up.
#[test]
fn subgrids_share_the_tracks_of_their_grid() {
    let page = page(
        ".g{display:grid;gap:10px;grid-template-columns:repeat(3,1fr)}\
         .s{display:grid;grid-template-rows:subgrid;grid-row:span 3}h3,p{margin:0;font:inherit}",
        "<div class=g><div class=s id=x><h3 id=x1>Title that is long enough to wrap onto two lines here</h3>\
         <p id=x2>text</p><a id=x3>go</a></div>\
         <div class=s style='padding:7px;border:1px solid'><h3>Short</h3>\
         <p>text that is longer and wraps in the narrow column for sure</p><a id=y3>go</a></div>\
         <div class=s style=row-gap:0><h3>T</h3><p>p</p><a id=z3>go</a></div></div>\
         <div class=g style='grid-template-columns:auto 1fr'>\
         <div style='display:grid;grid-template-columns:subgrid;grid-column:1/3'><b id=p>aaaa</b><b id=q>b</b></div></div>",
    );
    check(
        &page,
        &[
            ("size('x')", "193x148"),
            ("box('x1')", "0,0,193,40"),
            ("box('x2')", "0,50,193,60"),
            ("box('x3')", "0,120,193,28"),
            ("box('y3').split(',')[1]", "120"),
            ("size('p') + ' ' + size('q')", "36x20 554x20"),
        ],
    );
    page.close();
}

/// `min()`, `max()` and `clamp()` of lengths against the same percentage.
#[test]
fn comparison_functions_mix_percentages_and_lengths() {
    let page = page(
        "div{height:10px}",
        "<div id=a style='width:min(100%,calc(100% - 50px))'></div>\
         <div id=b style='width:clamp(10px,100%,calc(100% - 30px))'></div>\
         <div style='display:grid;height:300px;grid-template-rows:clamp(67px,100%,calc(100% - 67px)) 1fr'>\
         <div id=c style=height:auto></div><div id=d style=height:auto></div></div>",
    );
    check(
        &page,
        &[
            ("size('a') + ' ' + size('b')", "550x10 570x10"),
            ("size('c') + ' ' + size('d')", "600x233 600x67"),
        ],
    );
    page.close();
}

/// A size-contained box is as if empty; skipped contents take no space.
#[test]
fn contained_boxes_ignore_their_contents() {
    let page = page(
        "",
        "<div id=a style=contain:size>x<br>y</div>\
         <div id=b style='contain:size;contain-intrinsic-size:80px 70px'>x</div>\
         <div id=c style=content-visibility:hidden>x<br>y</div>\
         <div id=d hidden=until-found>x<br>y</div>\
         <div id=e style='contain:layout;margin:20px'><p id=f>x</p></div>",
    );
    check(
        &page,
        &[
            (
                "['a', 'b', 'c', 'd'].map(size).join()",
                "600x0,600x70,600x0,600x0",
            ),
            (
                "getComputedStyle(document.getElementById('d')).display",
                "block",
            ),
            // Margins do not collapse through a formatting context.
            ("size('e')", "560x52"),
        ],
    );
    page.close();
}

/// A table's box includes its captions, which widen it, and does not depend
/// on its own position.
#[test]
fn table_rects_include_captions() {
    let page = page(
        "table{border:2px solid;border-spacing:3px;margin:5px}td{padding:1px}",
        "<table id=a><caption>cap</caption><tr><td id=td>x</table>\
         <table id=b style=position:relative><caption>cap</caption><tr><td>x</table>",
    );
    check(
        &page,
        &[
            ("box('a') + ' ' + box('td')", "5,5,26,52 10,30,16,22"),
            ("size('b')", "26x52"),
            (
                "t = document.getElementById('a'); [t.offsetHeight, t.clientHeight, t.clientTop].join()",
                "52,52,2",
            ),
        ],
    );
    page.close();
}

/// `<br>` breaks the text of an anonymous flex item, tabs have the width
/// asked for, and pseudo-element boxes are not the element's.
#[test]
fn inline_details_match() {
    let page = page(
        "#p::before{content:'';position:absolute;left:300px;top:200px;width:50px;height:50px}",
        "<div id=a style=display:flex>one<br>two</div>\
         <p style='font-family:Courier New;tab-size:4;white-space:pre;margin:0'><span id=t>&#9;a&#9;b</span></p><a id=p>link</a>",
    );
    check(
        &page,
        &[
            ("size('a')", "600x40"),
            ("box('t').split(',')[2]", "86"),
            ("box('p').split(',')[0]", "0"),
        ],
    );
    page.close();
}

const WIDTHS: &str = "window.w = (css, attrs = '') => { document.body.innerHTML = \
     `<span id=m ${attrs} style='font-size:40px;${css}'>Width of text</span>`; \
     return document.getElementById('m').getBoundingClientRect().width; }; 0";

/// Family names other systems have are skipped, `src: local()` finds
/// installed fonts, and generic families follow the language.
#[test]
fn font_families_resolve_as_on_windows() {
    let page = page(
        "@font-face{font-family:L;src:local(Consolas)}\
         @font-face{font-family:M;src:local(Consolas);size-adjust:200%}",
        "",
    );
    page.eval(WIDTHS);
    check(
        &page,
        &[
            (
                "w('font-family:ui-sans-serif,system-ui') === w('font-family:Segoe UI')",
                "true",
            ),
            (
                "w('font-family:-apple-system,Menlo,Impact') === w('font-family:Impact')",
                "true",
            ),
            (
                "w('font-family:sans-serif', 'lang=ja') === w('font-family:Yu Gothic')",
                "true",
            ),
            (
                "w('font-family:sans-serif', 'lang=en') === w('font-family:Arial')",
                "true",
            ),
            (
                "w('font-family:monospace', 'lang=ru') === w('font-family:Courier New')",
                "true",
            ),
            ("w('font-family:L'); 0", "0"),
        ],
    );
    let mut same = String::new();
    for _ in 0..500 {
        same = page.eval(
            "c = w('font-family:Consolas'); [w('font-family:L') === c, \
             Math.abs(w('font-family:M') - 2 * c) < 1].join()",
        );
        if same == "true,true" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(same, "true,true");
    page.close();
}

/// Variable fonts are drawn at the font size on their optical size axis,
/// unless `font-optical-sizing` or `font-variation-settings` (of the element,
/// then of the rule) say otherwise. The font: `a` is 600 units wide, by
/// `wght` 400–900 up to 200 more, by `opsz` 14–40 down to 300 less, bent by an
/// `avar` table.
#[test]
fn variable_fonts_follow_size_and_settings() {
    let font: String = include_bytes!("../../text/tests/fixtures/Axes.ttf")
        .iter()
        .map(|b| format!("%{b:02X}"))
        .collect();
    let src = format!("src:url(data:font/ttf,{font});font-weight:100 900");
    let page = page(
        &format!(
            "@font-face{{font-family:X;{src}}}\
             @font-face{{font-family:V;{src};font-variation-settings:'opsz' 30}}\
             span{{font-family:X}}"
        ),
        "",
    );
    page.eval(
        "window.w = css => { document.body.innerHTML = `<span id=m style='${css}'>aaaaaaaaaa</span>`; \
         return Math.round(document.getElementById('m').getBoundingClientRect().width); }; 0",
    );
    for family in ["X", "V"] {
        // (Until it is loaded the fallback font: 355 px.)
        let width = format!("w('font-size:80px;font-family:{family}')");
        for _ in 0..500 {
            if page.eval(&width) != "355" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    let cases = [
        ("font-size:8px", 56),
        ("font-size:14px", 84),
        ("font-size:20px", 99),
        ("font-size:80px", 240),
        ("font-size:80px;font-optical-sizing:none", 480),
        ("font-size:80px;font-variation-settings:\"opsz\" 30", 286),
        (
            "font-size:80px;font-variation-settings:\"opsz\" 14,\"wght\" 900",
            640,
        ),
        (
            "font-size:80px;font-variation-settings:\"wght\" 500;font-weight:900",
            272,
        ),
        ("font-size:80px;font-variation-settings:\"opsz\" 200", 240),
        ("font-size:80px;font-weight:700", 336),
        ("font-variation-settings:\"opsz\" 30;font:80px X", 240),
        ("font-size:80px;font-family:V", 286),
        (
            "font-size:80px;font-family:V;font-variation-settings:\"opsz\" 14",
            480,
        ),
    ];
    for (css, width) in cases {
        assert_eq!(
            page.eval(&format!("w('{css}')")),
            width.to_string(),
            "{css}"
        );
    }
    page.close();
}

/// A fallback font makes a line of `line-height: normal` taller.
#[test]
fn fallback_fonts_widen_normal_lines() {
    let page = page(
        "div{line-height:normal}",
        "<div id=a>abc</div><div id=b lang=ja>\u{65e5}\u{672c}</div>\
         <div id=c lang=ja style=line-height:20px>\u{65e5}\u{672c}</div>",
    );
    check(
        &page,
        &[("['a', 'b', 'c'].map(size).join()", "600x18,600x26,600x20")],
    );
    page.close();
}

/// Animations stand still during a task, and `onfinish` runs, also for
/// animations of no duration.
#[test]
fn animations_advance_between_tasks_and_finish() {
    let page = page(
        "@keyframes k{to{opacity:0}}#a{animation:k 1s linear infinite}",
        "<div id=a>x</div>",
    );
    check(
        &page,
        &[(
            "s = getComputedStyle(document.getElementById('a')); v = []; \
             for (let i = 0; i < 4; i++) { v.push(s.opacity); \
             const t = performance.now(); while (performance.now() - t < 20); } \
             new Set(v).size",
            "1",
        )],
    );
    page.eval(
        "done = 0; for (const d of [0, 10]) { \
         document.body.animate([], { duration: d }).onfinish = () => { done++; }; } 0",
    );
    let mut done = String::new();
    for _ in 0..500 {
        done = page.eval("done");
        if done == "2" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(done, "2");
    page.close();
}
