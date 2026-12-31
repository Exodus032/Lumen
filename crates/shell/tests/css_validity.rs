//! Script and the style engine through the real pipeline: `CSS.supports`
//! answers like the style sheets' `@supports`, inline style writes with
//! values the property rejects are dropped (the earlier value stands), and
//! `<link media="print">` loads so the async-CSS idiom switches it on.
use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::msg::{EngineCommand, EngineEvent, LoadKind, TabId};
use lumen_common::{EngineServices, Size, Url};

/// Only `seen.example` was visited.
struct Seen;

impl lumen_common::dom::VisitedLinks for Seen {
    fn is_visited(&self, url: &Url) -> bool {
        url.as_str().contains("seen.example/")
    }
}

const PAGE: &str = r#"<!doctype html><div id="d"></div>
<script>
const d = document.getElementById('d');
const out = [];
d.style.width = '100px'; d.style.width = 10; out.push(d.style.width);
d.style.display = 'grid'; d.style.display = 'bogus'; out.push(d.style.display);
d.style.zIndex = '1.5'; out.push(d.style.zIndex || 'none');
d.style.backgroundImage = 'url(data:image/png;base64,iVBORw0KGgo=)'; out.push(d.style.backgroundImage.length > 0);
d.style.clipPath = "path('M0 0 L10 0 L10 10 Z')"; out.push(d.style.clipPath.length > 0);
d.style.setProperty('--x', 'anything at all'); out.push(d.style.getPropertyValue('--x'));
d.style.cssText = 'color: red; width: foo; height: 5px'; out.push(d.style.cssText);
out.push(CSS.supports('display', 'grid'), CSS.supports('display: grid'), CSS.supports('(display: bogus)'),
  CSS.supports('bogus-prop', '1'), CSS.supports('selector(a > b)'), CSS.supports('color', 'var(--c)'));
document.title = out.join('|');
</script>"#;

#[test]
fn script_sees_the_style_engines_grammar() {
    assert_eq!(
        run_page(PAGE).as_deref(),
        Some(
            "100px|grid|none|true|true|anything at all|color: red; height: 5px;\
             |true|true|false|false|true|true"
        )
    );
}

/// ASOS loads its header icons' sheet with `media="print"
/// onload="this.media='all'"`: the print sheet must load and fire `load`,
/// and applies as soon as its media changes (no refetch, no unstyled frame).
const PRINT_LINK: &str = r#"<!doctype html><p id="a">x</p>
<link rel="stylesheet" href="data:text/css,p{color:rgb(1,2,3)}" media="print"
  onload="this.media='all'; document.title = 'loaded ' + getComputedStyle(document.getElementById('a')).color">"#;

#[test]
fn print_media_links_load_and_can_be_switched_on() {
    assert_eq!(run_page(PRINT_LINK).as_deref(), Some("loaded rgb(1, 2, 3)"));
}

/// `getComputedStyle` gives a rendered block's margins and padding as used
/// px (`auto`, percentages); inline and unrendered boxes keep `auto`.
const USED_EDGES: &str = r#"<!doctype html><body style="margin:0">
<div style="width:300px"><div id="d" style="width:100px;margin:0 auto;padding:10%"></div></div>
<span id="s" style="margin:auto">x</span><div id="h" style="display:none;margin:auto"></div>
<script>
const c = getComputedStyle(document.getElementById('d'));
document.title = [c.marginLeft, c.marginTop, c.paddingTop, c.margin, c.padding,
  getComputedStyle(document.getElementById('s')).marginLeft,
  getComputedStyle(document.getElementById('h')).marginLeft].join('|');
</script>"#;

#[test]
fn computed_margins_and_padding_are_used_values() {
    assert_eq!(
        run_page(USED_EDGES).as_deref(),
        Some("70px|0px|30px|0px 70px|30px|auto|auto")
    );
}

/// `getComputedStyle` insets of positioned boxes are Chrome's resolved
/// values (expected string from Chromium at 800×600): absolutely
/// positioned and fixed boxes give the used distances of their margin box
/// from the containing block's padding box (`auto`, percentages,
/// `anchor()`), relative ones resolve percentages and give `auto` as the
/// opposite side negated, sticky ones keep `auto`, static ones the
/// computed value; the `auto` insets of a box in a `position-area` are 0.
const USED_INSETS: &str = r#"<!doctype html><body style="margin:0">
<div id="cb" style="position:relative;margin:30px 0 0 40px;width:400px;height:300px;border:5px solid;padding:10px">
<div id="a" style="position:absolute;width:50px;height:20px"></div>
<div id="b" style="position:absolute;top:10%;left:25%;width:50px;height:20px;margin:3px 4px"></div>
<div id="c" style="position:absolute;bottom:7px;right:9px;width:50px;height:20px"></div>
<div id="r" style="position:relative;top:10%;left:5px;width:50px;height:20px"></div>
<div id="s" style="position:sticky;top:5px;width:50px;height:20px"></div>
<div id="t" style="top:5px;left:10%;width:50px;height:20px"></div>
</div>
<div id="n" style="anchor-name:--n;margin-left:100px;width:60px;height:10px"></div>
<div id="p" style="position:fixed;position-anchor:--n;bottom:anchor(top);left:anchor(right);width:30px;height:20px"></div>
<div id="q" style="position:absolute;position-anchor:--n;position-area:bottom span-right;width:60px;height:20px;margin-top:4px"></div>
<script>
const v = (id, p) => getComputedStyle(document.getElementById(id))[p];
document.title = [v('a','top'), v('a','right'), v('b','top'), v('b','left'), v('b','bottom'), v('c','top'), v('c','left'),
  v('c','inset'), v('r','bottom'), v('r','right'), v('s','top'), v('s','bottom'), v('t','left'), v('p','bottom'), v('p','top'),
  v('p','left'), v('p','insetInlineEnd'), v('q','inset')].join('|');
</script>"#;

#[test]
fn positioned_insets_are_used_values() {
    assert_eq!(
        run_page(USED_INSETS).as_deref(),
        Some(
            "10px|360px|32px|105px|262px|293px|361px|293px 9px 7px 361px|-30px|-5px|5px|auto\
             |10%|240px|340px|160px|610px|0px"
        )
    );
}

/// An inline element around a block measures the block-in-inline box (as
/// wide as its container), not its empty line fragments; `flex` serializes.
const BLOCK_IN_INLINE: &str = r#"<!doctype html><body style="margin:0">
<x-wrap id="w"><nav style="display:flex;width:300px;height:40px"></nav></x-wrap>
<x-far id="f"><x-near><i style="display:contents"><nav style="height:30px"></nav></i></x-near></x-far>
<div style="width:200px;padding:0 20px;transform:scale(.5);transform-origin:0 0"><x-wrap id="t"><p>a</p></x-wrap></div>
<script>
const w = document.getElementById('w'), r = w.getBoundingClientRect();
const t = document.getElementById('t').getBoundingClientRect();
const f = document.getElementById('f').getBoundingClientRect();
document.title = [r.width, r.height, w.offsetWidth, getComputedStyle(w).flex, f.width, f.height, t.x, t.width].join('|');
</script>"#;

#[test]
fn inline_elements_measure_their_block_children() {
    assert_eq!(
        run_page(BLOCK_IN_INLINE).as_deref(),
        Some("800|40|800|0 1 auto|800|30|10|100")
    );
}

/// Script focus with no earlier pointer input shows the focus ring
/// (`:focus-visible`), as in Chrome: consent dialogs focus their button.
const SCRIPT_FOCUS: &str = r#"<!doctype html><button id="b">Accept</button><button id="c">No</button>
<script>
const b = document.getElementById('b'), c = document.getElementById('c');
b.focus();
const first = b.matches(':focus-visible');
c.focus();
document.title = [first, c.matches(':focus-visible'), b.matches(':focus-visible')].join('|');
</script>"#;

#[test]
fn script_focus_without_pointer_input_is_focus_visible() {
    assert_eq!(run_page(SCRIPT_FOCUS).as_deref(), Some("true|true|false"));
}

/// `grid-template-columns`/`-rows` resolve to the used track sizes of a
/// rendered grid and stay the computed value otherwise (Chrome).
const GRID_TRACKS: &str = r#"<!doctype html><body style="margin:0">
<div id="g" style="display:grid;grid-template-columns:1fr 2fr;width:300px"><i>a</i><i>b</i></div>
<div id="n" style="display:none;grid-template-columns:1fr 1fr"></div>
<script>
const g = getComputedStyle(document.getElementById('g'));
const n = getComputedStyle(document.getElementById('n'));
document.title = [g.gridTemplateColumns, g.getPropertyValue('grid-template-rows'), n.gridTemplateColumns].join('|');
</script>"#;

#[test]
fn grid_templates_resolve_to_used_tracks() {
    let title = run_page(GRID_TRACKS).expect("title");
    let parts: Vec<&str> = title.split('|').collect();
    assert_eq!((parts[0], parts[2]), ("100px 200px", "1fr 1fr"));
    assert!(
        parts[1].ends_with("px") && !parts[1].contains(' '),
        "{title}"
    );
}

/// A grid or flex container stretched by its block parent takes its height
/// from `aspect-ratio`; the resolved `height` is the layout size even when
/// a transform scales the box; the ratio prints as written (`8 / 5`).
const ASPECT_RATIO: &str = r#"<!doctype html><body style="margin:0">
<div style="width:400px"><div id="g" style="display:grid;aspect-ratio:8/5;overflow:hidden"><div style="height:50px"></div></div></div>
<div style="width:400px"><div id="f" style="display:flex;aspect-ratio:16/9;transform:scale(.5)"><div style="height:50px"></div></div></div>
<script>
const g = document.getElementById('g'), f = document.getElementById('f');
document.title = [g.getBoundingClientRect().height, getComputedStyle(g).aspectRatio, f.getBoundingClientRect().height, getComputedStyle(f).height, getComputedStyle(f).aspectRatio].join('|');
</script>"#;

#[test]
fn aspect_ratio_containers_size_from_a_stretched_width() {
    assert_eq!(
        run_page(ASPECT_RATIO).as_deref(),
        Some("250|8 / 5|112.5|225px|16 / 9")
    );
}

/// Table cells separated by a comment share one anonymous table row, and a
/// fixed box shrink-wraps a flex child to the viewport, not to its
/// max-content width (GitHub's cookie banner).
const BANNER_LAYOUT: &str = r#"<!doctype html><body style="margin:0">
<div id="f" style="position:fixed;bottom:0;left:0"><div style="display:flex">
<div><span id="a" style="display:table-cell;width:40px">i</span> <!-- icon -->
<p id="b" style="display:table-cell;margin:0">aaaa bbbb cccc dddd eeee ffff gggg hhhh iiii jjjj kkkk llll mmmm nnnn oooo pppp qqqq rrrr ssss tttt uuuu vvvv wwww xxxx yyyy zzzz aaaa bbbb cccc dddd eeee ffff gggg hhhh iiii jjjj kkkk llll mmmm nnnn oooo pppp qqqq rrrr ssss tttt uuuu vvvv wwww xxxx yyyy zzzz</p></div>
</div></div>
<script>
const r = id => document.getElementById(id).getBoundingClientRect();
document.title = [r('f').width, r('a').top === r('b').top].join('|');
</script>"#;

#[test]
fn comment_between_cells_and_fixed_flex_shrink_to_fit() {
    assert_eq!(run_page(BANNER_LAYOUT).as_deref(), Some("800|true"));
}

/// A grid item with `min-width: max-content` keeps its text on one line
/// (its auto track is at least the max-content width).
const MIN_MAX_CONTENT: &str = r#"<!doctype html><body style="margin:0">
<div style="display:grid;grid-template-columns:1fr auto;width:120px">
<span>a long label that takes the room</span><span id="t" style="display:flex;min-width:max-content">Jump to</span></div>
<span id="one" style="white-space:nowrap">Jump to</span>
<script>
const t = document.getElementById('t').getBoundingClientRect(), one = document.getElementById('one').getBoundingClientRect();
document.title = String(Math.round(t.width) === Math.round(one.width));
</script>"#;

#[test]
fn min_width_max_content_grid_items_do_not_wrap() {
    assert_eq!(run_page(MIN_MAX_CONTENT).as_deref(), Some("true"));
}

/// Standard base64 (test pages embed font files).
fn base64(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() {
                ABC[(n >> (18 - 6 * i) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    out
}

/// Script `FontFace`s render once loaded and added to `document.fonts`,
/// from bytes and from a `url()` source; `document.fonts` also lists the
/// sheet's `@font-face` rules.
#[test]
fn script_font_faces_render_once_added() {
    let Ok(font) = std::fs::read(r"C:\Windows\Fonts\impact.ttf") else {
        return; // No Impact on this system.
    };
    let b64 = base64(&font);
    let page = format!(
        r#"<!doctype html><style>@font-face {{ font-family: Unused; src: url(https://example.invalid/none.woff2); }}</style>
<span id="a" style="font: 40px Probe, monospace">MMMMMMMM</span><br>
<span id="b" style="font: 40px Probe2, monospace">MMMMMMMM</span>
<script>
const w = id => document.getElementById(id).getBoundingClientRect().width;
const before = [w('a'), w('b')];
const bytes = Uint8Array.from(atob('{b64}'), c => c.charCodeAt(0));
const one = new FontFace('Probe', bytes);
const two = new FontFace('Probe2', 'url(data:font/ttf;base64,{b64})');
document.fonts.add(one);
document.fonts.add(two);
Promise.all([one.loaded, two.loaded]).then(() => {{
  document.title = [one.status, two.status, w('a') !== before[0], w('b') !== before[1], document.fonts.size, [...document.fonts][0].family].join('|');
}}, e => {{ document.title = 'failed ' + e; }});
</script>"#
    );
    assert_eq!(
        run_page(&page).as_deref(),
        Some("loaded|loaded|true|true|3|Unused")
    );
}

/// Load `page` as a `data:` URL; its title once script sets one.
fn run_page(page: &str) -> Option<String> {
    let services = EngineServices {
        fetcher: Arc::new(lumen_net::NetFetcher::new()),
        html: Arc::new(lumen_html::Html5everParser::new()),
        style: Arc::new(lumen_css::CssEngine::new()),
        text: Arc::new(lumen_text::LumenTextSystem::new()),
        layout: Arc::new(lumen_layout::TaffyLayout::new()),
        display: Arc::new(lumen_paint::Painter::new()),
        images: lumen_shell::isolate::images(env!("CARGO_BIN_EXE_lumen")),
        script: Some(Arc::new(lumen_script::ScriptEngine::new())),
        media: Arc::new(lumen_common::fakes::NoMedia),
        canvas: Arc::new(lumen_common::fakes::NoCanvas),
        visited: Arc::new(Seen),
        prefs: Arc::default(),
    };
    let (tx_sink, rx) = std::sync::mpsc::channel();
    let tx = lumen_shell::site_processes::engines(services, env!("CARGO_BIN_EXE_lumen")).spawn(
        TabId(1),
        Arc::new(lumen_common::fakes::ChannelSink(tx_sink)),
    );
    tx.send(EngineCommand::Resize {
        viewport: Size::new(800.0, 600.0),
        scale: 1.0,
    })
    .unwrap();
    let encoded: String = page
        .chars()
        .map(|c| match c {
            '#' => "%23".to_owned(),
            '%' => "%25".to_owned(),
            '\n' => "%0A".to_owned(),
            ' ' => "%20".to_owned(),
            c => c.to_string(),
        })
        .collect();
    tx.send(EngineCommand::Navigate {
        url: Url::parse(&format!("data:text/html,{encoded}")).unwrap(),
        kind: LoadKind::Normal,
        post: None,
        initiator: lumen_common::net::Initiator::Browser,
    })
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut title = None;
    while title.is_none() && Instant::now() < deadline {
        if let Ok((_, EngineEvent::TitleChanged(t))) = rx.recv_timeout(Duration::from_millis(200))
            && !t.is_empty()
        {
            title = Some(t);
        }
    }
    let _ = tx.send(EngineCommand::Shutdown);
    title
}

/// Rules of a sheet made or changed by script are read as written: a
/// shorthand with `var()` before one of its longhands is not lost (the font
/// of Reddit's buttons).
const SCRIPT_SHEETS: &str = r#"<!doctype html><style>div{font:600 12px/16px serif}</style>
<style id="own">.o{font:var(--no);line-height:20px}</style>
<div><button class="a"></button><button class="o"></button><button class="i"></button></div>
<script>
const sheet = new CSSStyleSheet();
sheet.replaceSync('.a{font:var(--no);line-height:20px}');
document.adoptedStyleSheets = [sheet];
const own = document.getElementById('own').sheet;
own.insertRule('.i{font:var(--no);line-height:22px}');
const fonts = () => [...document.querySelectorAll('button')].map(b => {
  const s = getComputedStyle(b);
  return [s.fontSize, s.fontWeight, s.lineHeight].join(' ');
}).join('|');
const before = fonts();
sheet.cssRules[0].style.fontSize = '9px';
document.title = before + '#' + fonts();
</script>"#;

#[test]
fn rules_of_script_keep_shorthands_with_variables() {
    let title = run_page(SCRIPT_SHEETS).unwrap();
    let (before, after) = title.split_once('#').unwrap();
    assert_eq!(before, "12px 600 20px|12px 600 20px|12px 600 22px");
    assert!(after.starts_with("9px "), "{after}");
}

/// Scripts cannot find out which links were visited: a visited one, what is
/// in it, its pseudo-elements and its transitions answer like any other.
const HISTORY: &str = r#"<!doctype html><style>
a{color:rgb(1,1,1);transition:color .02s,border-color .02s;border:1px solid}
a:visited{color:rgb(9,9,9);background-color:rgb(8,8,8)} a::before{content:'x'}
a:visited b{color:rgb(7,7,7)} i{outline:1px solid;fill:currentColor}
</style>
<a href="https://seen.example/"><b>b</b><i>i</i><u>u</u></a>
<a href="https://other.example/"><b>b</b><i>i</i><u>u</u></a>
<a href="https://other.example/2" id="late"><b>b</b><i>i</i><u>u</u></a>
<script>
let events = 0;
for (const type of ['transitionrun', 'transitionstart', 'transitionend']) addEventListener(type, () => events++, true);
const every = s => ['color', 'backgroundColor', 'borderTopColor', 'borderLeftColor', 'outlineColor', 'fill', 'stroke',
  'caretColor', 'columnRuleColor', 'textDecorationColor', 'textEmphasisColor', 'webkitTextFillColor'].map(name => s[name]).join(';');
const told = a => [getComputedStyle(a), getComputedStyle(a, '::before'), ...[...a.children].map(c => getComputedStyle(c))].map(every).join();
const [seen, other, late] = document.links;
const same = told(seen) === told(other);
const color = getComputedStyle(seen).color + getComputedStyle(seen.children[2]).color;
document.body.offsetWidth;
requestAnimationFrame(() => requestAnimationFrame(() => {
  late.href = 'https://seen.example/2';
  const now = told(late) === told(other) && !late.matches(':visited') && !document.querySelector(':visited');
  setTimeout(() => { document.title = [same, color, now, events, document.getAnimations().length].join('|'); }, 150);
}));
</script>"#;

#[test]
fn scripts_do_not_learn_which_links_were_visited() {
    assert_eq!(
        run_page(HISTORY).as_deref(),
        Some("true|rgb(1, 1, 1)rgb(1, 1, 1)|true|0|0")
    );
}
