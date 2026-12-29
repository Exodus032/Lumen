//! What public sites depend on, on minimal pages through the real pipeline;
//! every expected value is Chrome's for the same page.

mod support;

use support::Page;

fn page(style: &str, body: &str) -> Page {
    Page::open(&format!(
        "<!doctype html><style>body{{margin:0;font:16px/20px Arial;width:600px}}{style}</style>{body}"
    ))
}

fn check(page: &Page, cases: &[(&str, &str)]) {
    for (code, want) in cases {
        let got = page.eval(&format!("String((0, eval)({code:?}))"));
        assert_eq!(&got.replace("\\\"", "\""), want, "{code}");
    }
}

/// `calc()` of angles, times and percentages is computed like that of lengths
/// (Tailwind writes every angle and duration so).
#[test]
fn calc_works_with_angles_and_times() {
    let page = page(
        "#a{width:200px;height:20px;background:linear-gradient(calc(25deg * 2),red,blue);transform:rotate(calc(90deg / 2));transition-duration:calc(100ms * 2);transition-delay:calc(1s / 4);color:hsl(calc(60deg * 2) 100% 50%);filter:hue-rotate(calc(.25turn * 2))}",
        "<div id=a></div>",
    );
    check(
        &page,
        &[
            (
                "getComputedStyle(a).backgroundImage",
                "linear-gradient(50deg, rgb(255, 0, 0), rgb(0, 0, 255))",
            ),
            (
                "getComputedStyle(a).transform.slice(0, 16)",
                "matrix(0.707107,",
            ),
            ("getComputedStyle(a).transitionDuration", "0.2s"),
            ("getComputedStyle(a).transitionDelay", "0.25s"),
            ("getComputedStyle(a).color", "rgb(0, 255, 0)"),
            ("getComputedStyle(a).filter", "hue-rotate(180deg)"),
        ],
    );
    page.close();
}

/// `border-block-*` and `border-inline-*` set both sides (Tailwind's `border-x`).
#[test]
fn logical_border_shorthands() {
    let page = page(
        "#a{border-block-width:3px;border-block-style:solid;border-inline-width:2px 5px;border-inline-style:solid;border-inline-color:red blue}",
        "<div id=a>x</div>",
    );
    check(
        &page,
        &[
            ("a.offsetHeight", "26"),
            ("a.clientWidth", "593"),
            ("getComputedStyle(a).borderLeftColor", "rgb(255, 0, 0)"),
            (
                "getComputedStyle(a).borderRight",
                "5px solid rgb(0, 0, 255)",
            ),
            ("getComputedStyle(a).borderTopWidth", "3px"),
        ],
    );
    page.close();
}

/// `min()`/`max()`/`clamp()` of lengths with different percentages depend on the
/// container: neither side always wins.
#[test]
fn min_and_max_of_different_percentages() {
    let page = page(
        ".b{height:10px}.w{width:600px}.n{width:200px}.m{width:min(50%, 25% + 100px)}.x{width:max(50%, 25% + 100px)}.c{width:clamp(10%, 50% - 150px, 40%)}.p{padding-left:max(10%, 5% + 20px)}",
        "<div class=w><div class='b m' id=wm></div><div class='b x' id=wx></div><div class='b c' id=wc></div><div class='b p' id=wp><div id=wq class=b></div></div></div><div class=n><div class='b m' id=nm></div><div class='b x' id=nx></div><div class='b c' id=nc></div><div class='b p' id=np><div id=nq class=b></div></div></div>",
    );
    check(
        &page,
        &[
            ("wm.offsetWidth", "250"),
            ("wx.offsetWidth", "300"),
            ("wc.offsetWidth", "150"),
            ("wq.offsetWidth", "540"),
            ("nm.offsetWidth", "100"),
            ("nx.offsetWidth", "150"),
            ("nc.offsetWidth", "20"),
            ("nq.offsetWidth", "170"),
        ],
    );
    page.close();
}

/// A preserved tab ends at the next multiple of `tab-size` spaces of its font,
/// wherever the text before it ends.
#[test]
fn tab_stops_are_multiples_of_spaces() {
    let page = page(
        "pre{margin:0;font:16px Arial}",
        "<pre id=a>a&Tab;b\nlonger text&Tab;b\n&Tab;b</pre><pre id=c style='tab-size:3'>a&Tab;b</pre><pre id=d style='tab-size:50px'>abc&Tab;b</pre>",
    );
    check(
        &page,
        &[
            (
                "at = (e, i) => { const r = document.createRange(); r.setStart(e.firstChild, i); r.setEnd(e.firstChild, i + 1); return Math.round(r.getBoundingClientRect().x); }; at(a, 2)",
                "36",
            ),
            ("at(a, 16)", "107"),
            ("at(a, 19)", "36"),
            ("at(c, 2)", "13"),
            ("at(d, 4)", "50"),
        ],
    );
    page.close();
}

/// In quirks mode a line takes the height of its text, not of the block's font
/// (Hacker News' rows).
#[test]
fn quirky_lines_of_small_text() {
    let page = Page::open(
        "<body style='margin:0;font:16px/normal Arial;width:300px'><div id=a><span style='font-size:8px'>small</span><br><span style='font-size:8px'>small</span> </div><div id=b><span style='font-size:8px'>small</span></div>",
    );
    check(
        &page,
        &[
            ("document.compatMode", "BackCompat"),
            ("a.offsetHeight / b.offsetHeight", "2"),
            ("b.offsetHeight < 12", "true"),
        ],
    );
    page.close();
}

/// A range over part of a text node has the boxes of that part, as high as the
/// text.
#[test]
fn ranges_inside_a_text_node() {
    let page = page(
        "",
        "<div id=a style='width:100px;font:20px/40px Courier New'>abcd efgh ijkl</div>",
    );
    check(
        &page,
        &[
            (
                "r = document.createRange(); r.setStart(a.firstChild, 5); r.setEnd(a.firstChild, 7); (e=>{const r=e.getBoundingClientRect();return [r.x,r.y,r.width,r.height].map(Math.round).join()})(r)",
                "0,48,24,23",
            ),
            ("r.setEnd(a.firstChild, 12); r.getClientRects().length", "2"),
            (
                "(e=>{const r=e.getBoundingClientRect();return [r.x,r.y,r.width,r.height].map(Math.round).join()})(r)",
                "0,48,48,63",
            ),
            ("r.collapse(true); r.getClientRects().length", "1"),
            (
                "r.selectNodeContents(a.firstChild); (e=>{const r=e.getBoundingClientRect();return [r.x,r.y,r.width,r.height].map(Math.round).join()})(r)",
                "0,8,48,103",
            ),
        ],
    );
    page.close();
}

/// What a script writes is in the document, and its ids are globals, when the
/// script goes on.
#[test]
fn written_markup_exists_at_once() {
    let page = Page::open(
        "<!doctype html><body><script>document.write('<p id=x>hi</p>'); at_once = !!document.getElementById('x') && x.textContent;</script><p>",
    );
    check(
        &page,
        &[("at_once", "hi"), ("x.nextElementSibling.localName", "p")],
    );
    page.close();
}

/// `min-width`/`max-width` apply before the ratio gives the other size.
#[test]
fn aspect_ratio_follows_the_limited_size() {
    let page = page(
        ".f{display:flex;align-items:flex-start;width:400px}.i{aspect-ratio:2}",
        "<div class=f><div class=i id=a style='width:300px;max-width:100px'></div><div class=i id=b style='width:20px;min-width:60px;flex:none'></div></div><div class=i id=c style='max-width:120px'></div><div style='position:relative;height:200px'><div class=i id=d style='position:absolute;height:100px;max-height:40px'></div></div>",
    );
    check(
        &page,
        &[
            ("a.offsetWidth + 'x' + a.offsetHeight", "100x50"),
            ("b.offsetWidth + 'x' + b.offsetHeight", "60x30"),
            ("c.offsetWidth + 'x' + c.offsetHeight", "120x60"),
            ("d.offsetWidth + 'x' + d.offsetHeight", "80x40"),
        ],
    );
    page.close();
}

/// Mouse and keyboard events keep their members on the prototype: serializing
/// one is not circular through `view`.
#[test]
fn events_own_only_is_trusted() {
    let page = page("", "<p>");
    check(
        &page,
        &[
            (
                "JSON.stringify(new MouseEvent('click', { view: window, clientX: 5 }))",
                "{\"isTrusted\":false}",
            ),
            (
                "Object.keys(new KeyboardEvent('keydown', { key: 'a' })).join()",
                "isTrusted",
            ),
            ("new MouseEvent('click', { clientX: 5 }).clientX", "5"),
        ],
    );
    page.close();
}

/// Forms, selects, style declarations and media lists iterate.
#[test]
fn collections_are_iterable() {
    let page = page(
        "",
        "<style media='screen, print'>i{}</style><form id=f><input name=a><select name=b id=s><option>1<option>2</select></form><div id=d style='color:red;top:1px'></div>",
    );
    check(
        &page,
        &[
            ("[...f].map(e => e.name).join()", "a,b"),
            ("[...s].map(o => o.text).join()", "1,2"),
            ("[...d.style].join()", "color,top"),
            ("[...document.styleSheets[1].media].join()", "screen,print"),
        ],
    );
    page.close();
}

/// Styles read right after rules changed have them (css-in-js measures so).
#[test]
fn changed_rules_apply_to_the_next_read() {
    let page = page("", "<style id=s>#a{width:10px}</style><div id=a></div>");
    check(
        &page,
        &[
            (
                "s.sheet.insertRule('#a{width:70px}', 1); a.offsetWidth",
                "70",
            ),
            (
                "s.sheet.cssRules[1].style.width = '80px'; getComputedStyle(a).width",
                "80px",
            ),
            (
                "s.sheet.deleteRule(1); a.getBoundingClientRect().width",
                "10",
            ),
            (
                "c = new CSSStyleSheet(); document.adoptedStyleSheets = [c]; c.insertRule('#a{width:90px}'); a.clientWidth",
                "90",
            ),
            ("document.adoptedStyleSheets.pop(); a.offsetWidth", "10"),
            (
                "c.replaceSync('#a{width:95px}'); document.adoptedStyleSheets.push(c); a.offsetWidth",
                "95",
            ),
        ],
    );
    page.close();
}

/// `ascent-override` and friends set the font's line box, `size-adjust` its size.
#[test]
fn font_metrics_overrides() {
    let page = page(
        "@font-face{font-family:P;src:local(Arial)}@font-face{font-family:A;src:local(Arial);ascent-override:200%}@font-face{font-family:D;src:local(Arial);ascent-override:100%;descent-override:50%;line-gap-override:0%}@font-face{font-family:L;src:local(Arial);ascent-override:100%;descent-override:20%;line-gap-override:80%}@font-face{font-family:S;src:local(Arial);size-adjust:200%}div{font-size:20px;line-height:normal}",
        "<div style='font-family:P'><span id=P>text</span></div><div style='font-family:A'><span id=A>text</span></div><div style='font-family:D'><span id=D>text</span></div><div style='font-family:L'><span id=L>text</span></div><div style='font-family:S'><span id=S>text</span></div>",
    );
    check(
        &page,
        &[
            (
                "P.offsetHeight + ' ' + P.parentNode.offsetHeight + ' ' + P.offsetWidth",
                "22 23 32",
            ),
            (
                "A.offsetHeight + ' ' + A.parentNode.offsetHeight + ' ' + A.offsetWidth",
                "44 45 32",
            ),
            (
                "D.offsetHeight + ' ' + D.parentNode.offsetHeight + ' ' + D.offsetWidth",
                "30 30 32",
            ),
            (
                "L.offsetHeight + ' ' + L.parentNode.offsetHeight + ' ' + L.offsetWidth",
                "24 40 32",
            ),
            (
                "S.offsetHeight + ' ' + S.parentNode.offsetHeight + ' ' + S.offsetWidth",
                "44 45 64",
            ),
        ],
    );
    page.close();
}

/// `Element.animate()` shows the values between its keyframes, at any time asked
/// for, above inline styles, and nothing of them after `cancel()`.
#[test]
fn scripted_animations_interpolate() {
    let page = page("div{height:10px;opacity:.3}", "<div id=a></div>");
    check(
        &page,
        &[
            (
                "at = (kf, opts, t, p) => { const x = a.animate(kf, opts); x.pause(); x.currentTime = t; const v = p.split(' ').map(p => getComputedStyle(a).getPropertyValue(p)).join('|'); x.cancel(); return v; }; at([{ opacity: 0 }, { opacity: 1 }], 1000, 250, 'opacity')",
                "0.25",
            ),
            (
                "at({ transform: ['translateX(0px)', 'translateX(100px)'] }, 1000, 750, 'transform')",
                "matrix(1, 0, 0, 1, 75, 0)",
            ),
            ("at({ opacity: [0, 1, .5] }, 1000, 750, 'opacity')", "0.75"),
            (
                "at([{ opacity: 0, easing: 'steps(2)' }, { opacity: 1 }], 1000, 700, 'opacity')",
                "0.5",
            ),
            (
                "at({ opacity: [0, 1] }, { duration: 1000, iterations: 2.5, direction: 'alternate', fill: 'both' }, 9000, 'opacity')",
                "0.5",
            ),
            (
                "at({ borderRadius: ['0px', '20px'], filter: ['blur(0px)', 'blur(10px)'], boxShadow: ['0 0 0 red', '10px 10px 10px red'], fontSize: ['10px', '20px'] }, 1000, 500, 'border-top-left-radius filter box-shadow font-size')",
                "10px|blur(5px)|rgb(255, 0, 0) 5px 5px 5px 0px|15px",
            ),
            (
                "at({ position: ['relative', 'absolute'] }, 1000, 250, 'position')",
                "relative",
            ),
            (
                "at({ opacity: [0, 1] }, { duration: 1000, composite: 'add' }, 500, 'opacity')",
                "0.8",
            ),
            ("at({ width: ['100px'] }, 1000, 1000, 'opacity')", "0.3"),
            (
                "x = a.animate({ opacity: [0, .4] }, { duration: 1000, fill: 'forwards' }); x.finish(); a.style.opacity = '.9'; getComputedStyle(a).opacity + ' ' + x.playState + ' ' + a.getAttribute('style')",
                "0.4 finished opacity: 0.9;",
            ),
            (
                "x.cancel(); getComputedStyle(a).opacity + ' ' + a.getAnimations().length",
                "0.9 0",
            ),
        ],
    );
    page.close();
}

/// `getAnimations()` has the CSS animations and transitions of an element
/// (component libraries wait for them before they remove it).
#[test]
fn running_transitions_are_animations() {
    let page = page(
        "#a{height:10px;transition:opacity 5s}@keyframes k{to{color:red}}#b{animation:k 5s}",
        "<div id=a></div><div id=b></div>",
    );
    check(
        &page,
        &[
            (
                "getComputedStyle(a).opacity; a.style.opacity = 0; a.getAnimations().map(x => x.constructor.name + ' ' + x.transitionProperty + ' ' + x.playState).join()",
                "CSSTransition opacity running",
            ),
            (
                "b.getAnimations().map(x => x.constructor.name + ' ' + x.animationName + ' ' + x.effect.getTiming().duration).join()",
                "CSSAnimation k 5000",
            ),
            ("document.getAnimations().length", "2"),
            (
                "a.getAnimations()[0].finish(); getComputedStyle(a).opacity + ' ' + a.getAnimations().length",
                "0 0",
            ),
        ],
    );
    page.close();
}

/// The easing of a CSS animation goes from keyframe to keyframe.
#[test]
fn keyframes_ease_one_by_one() {
    let page = page(
        "@keyframes k{0%{left:0}50%{left:100px;animation-timing-function:linear}100%{left:0}}div{position:relative;animation:k 1000s steps(2,end) -250s paused}#b{animation-delay:-750s}",
        "<div id=a>a</div><div id=b>b</div>",
    );
    check(
        &page,
        &[
            ("getComputedStyle(a).left", "50px"),
            ("getComputedStyle(b).left", "50px"),
        ],
    );
    page.close();
}

/// The serialized `animation` shorthand parses again: later writes to the same
/// `style` count.
#[test]
fn inline_animations_change_again() {
    let page = page(".spins { animation: k 9s }", "<div id=a></div>");
    check(
        &page,
        &[
            // (Script stops what a rule started.)
            (
                "a.className = 'spins'; const before = getComputedStyle(a).animationName; a.style.animation = 'none'; const after = getComputedStyle(a).animationName; a.className = ''; before + ' ' + after",
                "k none",
            ),
            (
                "a.setAttribute('style', 'animation: 0.4s ease 0s 1 normal none running k; width: 1px'); a.style.animation = 'none'; a.style.length + ' ' + getComputedStyle(a).animationName",
                "12 none",
            ),
            (
                "a.style.animation = ''; a.getAttribute('style')",
                "width: 1px;",
            ),
        ],
    );
    page.close();
}
