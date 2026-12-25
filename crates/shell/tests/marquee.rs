//! `<marquee>` through the real pipeline: where its content is and how fast it
//! moves (Chrome's numbers for the same page).

mod support;

use support::Page;

const PAGE: &str = "<!doctype html><style>body{margin:0;width:400px}span{display:inline-block;width:100px;height:20px}.w span{width:600px}</style>\
<marquee id=plain><span></span></marquee><marquee id=right direction=right><span></span></marquee>\
<marquee id=down direction=down height=50><span></span></marquee><marquee id=there behavior=alternate><span></span></marquee>\
<marquee id=wide class=w behavior=alternate><span></span></marquee><marquee id=slide behavior=slide scrollamount=400><span></span></marquee>\
<marquee id=slow scrollamount=2 scrolldelay=20><span></span></marquee><marquee id=once loop=1 scrollamount=400><span></span></marquee>\
<marquee id=narrow width=200 bgcolor=red><span></span></marquee><div style='height:3000px'></div><marquee id=far><span></span></marquee>\
<script>const at = id => { const m = document.getElementById(id), r = m.getBoundingClientRect(), s = m.firstElementChild.getBoundingClientRect(); return [s.x - r.x, s.y - r.y]; };\
const later = ms => new Promise(r => setTimeout(r, ms)), near = (a, b, by) => Math.abs(a - b) <= by;\
const IDS = ['plain', 'right', 'down', 'there', 'wide', 'slide', 'slow', 'once', 'narrow'];\
let result = '';\
(async () => {\
  while (at('plain')[0] < 1 || at('plain')[0] >= 400) await later(5);\
  const t0 = performance.now(), before = IDS.map(at);\
  await later(500);\
  const t = (performance.now() - t0) / 1000, after = IDS.map(at);\
  result = IDS.map((id, k) => id + ' ' + before[k].map((v, i) => Math.round((after[k][i] - v) / t))).join(' ') + ' | ' + at('slide')[0] + ' ' + at('once')[0];\
})();</script>";

fn done(page: &Page, source: &str) -> String {
    for _ in 0..2000 {
        let r = page.eval(source);
        if !r.trim_matches('"').is_empty() {
            return r.trim_matches('"').to_owned();
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("{source} stays empty");
}

#[test]
fn contents_move_as_the_attributes_say() {
    let page = Page::open(PAGE);
    let result = done(&page, "result");
    let (speeds, ends) = result.split_once(" | ").unwrap();
    let words: Vec<&str> = speeds.split(' ').collect();
    for (k, x, y) in [
        ("plain", -71, 0),
        ("right", 71, 0),
        ("down", 0, 71),
        ("there", -71, 0),
        ("wide", -71, 0),
        ("slow", -24, 0),
        ("narrow", -71, 0),
    ] {
        let at = words.iter().position(|w| *w == k).unwrap();
        let (a, b) = words[at + 1].split_once(',').unwrap();
        let (a, b): (i32, i32) = (a.parse().unwrap(), b.parse().unwrap());
        assert!((a - x).abs() <= 8 && (b - y).abs() <= 8, "{k}: {result}");
    }
    assert_eq!(ends, "0 -100", "one pass, then it stays");
}

#[test]
fn it_is_an_element_like_others_and_stops() {
    let page = Page::open(PAGE);
    done(&page, "result");
    assert_eq!(
        page.eval("(() => { const m = document.getElementById('plain'), s = getComputedStyle(m); return [s.display, s.overflow, s.width, s.whiteSpace, getComputedStyle(document.getElementById('down')).whiteSpace, m.shadowRoot, m.innerHTML, m.firstChild.assignedSlot, document.getAnimations().length, m.getAnimations({ subtree: true }).length, document.getElementById('narrow').offsetWidth].join(); })()"),
        "inline-block,hidden,400px,nowrap,normal,,<span></span>,,0,0,200"
    );
    page.eval("result = ''; (async () => { const m = document.getElementById('plain'); m.stop(); await later(50); const a = at('plain')[0]; await later(200); const b = at('plain')[0]; m.start(); await later(200); result = [a === b, at('plain')[0] < b].join(); })(); 0");
    assert_eq!(done(&page, "result"), "true,true");
    // New content is moved, and other attributes start again.
    page.eval("result = ''; (async () => { const m = document.getElementById('plain'); m.innerHTML = '<b>new</b>'; m.direction = 'right'; await later(100); const a = at('plain')[0]; await later(200); result = [a < 0 || a < 60, at('plain')[0] > a].join(); })(); 0");
    assert_eq!(done(&page, "result"), "true,true");
}

/// Out of sight nothing runs, and it is where it would be when it is seen.
#[test]
fn it_rests_out_of_sight() {
    let page = Page::open(PAGE);
    done(&page, "result");
    page.eval("result = ''; (async () => { const a = at('far')[0]; await later(300); result = String(near(at('far')[0], a, 0)); })(); 0");
    assert_eq!(done(&page, "result"), "true");
    page.eval("result = ''; (async () => { document.getElementById('far').scrollIntoView(); await later(300); const a = at('far')[0]; await later(200); result = String(at('far')[0] < a && a < 380); })(); 0");
    assert_eq!(done(&page, "result"), "true");
}
