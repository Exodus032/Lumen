//! The tables of `tests/interfaces` in the real pipeline, against the rows
//! Chromium answered the same way (`diff.py --record`).

mod support;

use std::sync::Arc;
use std::time::Duration;

use lumen_common::display::DisplayItem;
use lumen_common::fakes::MapFetcher;
use lumen_common::msg::EngineEvent;
use lumen_common::style::Color;
use support::Page;

const BODY: &str = r#"<div id="main" class="box wide"><p class="lead">Hello <b>big</b> world</p><p>second</p><!--note-->
<ul id="list"><li>one</li><li class="on">two</li><li>three</li><li>4</li></ul>
<svg id="pic" width="10" height="10"><circle r="3"></circle></svg>
<a href="/x" title="go">link</a><input id="field" value="7"><table><tr><td>10</td><td>20</td><td>-5.5</td></tr></table></div>
<div id="work"></div>"#;

/// Run the table `script` and compare its rows with `expected`.
fn table(script: &str, expected: &str) {
    check(&Page::open(&document(script)), expected);
}

fn document(script: &str) -> String {
    format!(
        "<!doctype html><html><head><title>case</title></head><body>{BODY}\
         <script>{}</script><script>{script}</script><script>{}</script></body></html>",
        include_str!("../../../tests/interfaces/harness.js"),
        include_str!("../../../tests/interfaces/start.js"),
    )
}

fn check(page: &Page, expected: &str) {
    let compare = format!(
        "(() => {{ if (!results.length || results.at(-1)[0] !== 'table finished') return 'running';\
         const got = new Map(results);\
         return {expected}.filter(([k, v]) => JSON.stringify(got.get(k)) !== JSON.stringify(v))\
           .map(([k, v]) => k + '\\n  want ' + JSON.stringify(v) + '\\n  got  ' + JSON.stringify(got.get(k))).join('\\n'); }})()"
    );
    for _ in 0..2000 {
        let differences = page.eval(&compare);
        if differences != "running" {
            assert_eq!(differences.replace("\\n", "\n"), "");
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("the table never finished");
}

macro_rules! tables {
    ($($name:ident: $file:literal,)*) => {$(
        #[test]
        fn $name() {
            table(
                include_str!(concat!("../../../tests/interfaces/", $file, ".js")),
                include_str!(concat!("../../../tests/interfaces/expected/", $file, ".json")),
            );
        }
    )*};
}

/// (A `data:` document has no databases.)
#[test]
fn indexed_db_records() {
    let script = include_str!("../../../tests/interfaces/records.js");
    let web = MapFetcher::new().with("https://a.test/", "text/html", document(script));
    let page = Page::visit(Arc::new(web), "https://a.test/");
    check(
        &page,
        include_str!("../../../tests/interfaces/expected/records.json"),
    );
}

tables! {
    element_members: "elements",
    internals_and_form_associated_elements: "internals",
    nested_and_at_rules: "rules",
    typed_om: "typed",
    matrices: "matrix",
    observables: "observable",
    shadow_roots: "shadow",
    scrolling: "scroll",
    events_and_element_timing: "events",
    scroll_timelines: "timelines",
    svg_animations: "smil",
}

/// Evaluate `source` until it is `want`.
fn until(page: &Page, source: &str, want: &str) {
    let mut last = String::new();
    for _ in 0..1000 {
        last = page.eval(source);
        if last == want {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("{source}\n  want {want}\n  got  {last}");
}

const OBSERVE: &str = "<script>const seen = {};\
    for (const type of ['largest-contentful-paint', 'layout-shift', 'longtask', 'first-input', 'event'])\
      new PerformanceObserver(l => (seen[type] ||= []).push(...l.getEntries())).observe({ type, buffered: true, durationThreshold: 16 });\
    const last = type => (seen[type] || []).at(-1);</script>";

#[test]
fn observers_hear_of_paints_shifts_and_long_tasks() {
    let page = Page::open(&format!(
        "<!doctype html><body style='margin:0'><p id=first>some text</p><div id=box style='width:300px;height:300px;background:red'></div>{OBSERVE}"
    ));
    until(&page, "last('largest-contentful-paint')?.id", "first");
    page.eval("{ const b = document.createElement('p'); b.id = 'second'; b.style.fontSize = '50px'; b.textContent = 'much larger text'; document.body.append(b); } 0");
    until(
        &page,
        "last('largest-contentful-paint').element.id",
        "second",
    );
    page.eval(
        "seen['layout-shift'] = []; document.getElementById('first').style.height = '200px'; 0",
    );
    until(
        &page,
        "(e => e && [e.value > 0.01, e.value < 1, e.hadRecentInput, e.sources.some(s => s.node.id === 'box' && s.currentRect.y > s.previousRect.y)].join())(last('layout-shift')) || ''",
        "true,true,false,true",
    );
    page.eval("setTimeout(() => { const end = performance.now() + 80; while (performance.now() < end); }, 0); 0");
    until(
        &page,
        "seen.longtask?.some(e => e.duration >= 79 && e.name === 'self')",
        "true",
    );
    page.close();
}

#[test]
fn events_are_counted_and_timed() {
    let page = Page::open(&format!(
        "<!doctype html><body>{OBSERVE}<script>addEventListener('keydown', () => {{ const end = performance.now() + 40; while (performance.now() < end); }});</script>"
    ));
    page.tab(false);
    until(&page, "last('first-input')?.name", "keydown");
    until(
        &page,
        "(e => e && [e.duration >= 40, e.processingEnd - e.processingStart >= 39, e.interactionId > 0, e.duration % 8].join())(seen.event?.find(e => e.name === 'keydown')) || ''",
        "true,true,true,0",
    );
    assert_eq!(
        page.eval("[performance.eventCounts.get('keydown'), performance.eventCounts.get('click'), performance.interactionCount].join()"),
        "1,0,1"
    );
    page.close();
}

/// Frames until one paints (or does not) a highlight in these colors.
fn painted(page: &Page, background: Color, text: Color, want: bool) {
    page.until(|e| {
        let EngineEvent::FrameReady(frame) = e else {
            return false;
        };
        let items = &frame.display_list.items;
        let rect = items
            .iter()
            .any(|i| matches!(i, DisplayItem::Rect { color, .. } if *color == background));
        let glyphs = items
            .iter()
            .any(|i| matches!(i, DisplayItem::Glyphs { color, .. } if *color == text));
        rect == want && glyphs == want
    });
}

#[test]
fn custom_highlights_paint_their_ranges() {
    // (It looks at what its own process has made: a page in another shows
    // only pixels here.)
    if lumen_shell::site_processes::wanted() {
        return;
    }
    let page = Page::open(
        "<!doctype html><style>::highlight(mark) { background-color: rgb(1, 2, 3); color: rgb(4, 5, 6) }</style><p id=p>one two three</p>",
    );
    let (back, text) = (Color::rgb(1, 2, 3), Color::rgb(4, 5, 6));
    page.eval(
        "range = new Range(); node = document.getElementById('p').firstChild; range.setStart(node, 4); range.setEnd(node, 7);\
         CSS.highlights.set('mark', new Highlight(range)); 0",
    );
    painted(&page, back, text, true);
    assert_eq!(
        page.eval("[CSS.highlights.size, CSS.highlights.get('mark').has(range), getComputedStyle(p, '::highlight(mark)').color].join('|')"),
        "1|true|rgb(4, 5, 6)"
    );
    page.eval("CSS.highlights.delete('mark'); 0");
    painted(&page, back, text, false);
    page.close();
}

#[test]
fn policy_violations_are_reported_to_observers() {
    let page = Page::open(
        "<!doctype html><meta http-equiv=Content-Security-Policy content=\"img-src 'none'\"><script>started = 1</script><img src=https://a.example/early.png>",
    );
    page.eval("seen = []; new ReportingObserver(l => seen.push(...l), { buffered: true }).observe(); new Image().src = 'https://a.example/late.png'; 0");
    until(
        &page,
        "seen.map(r => [r.type, r.body.effectiveDirective, r.body.blockedURL].join(' ')).join()",
        "csp-violation img-src https://a.example/early.png,csp-violation img-src https://a.example/late.png",
    );
    page.close();
}
