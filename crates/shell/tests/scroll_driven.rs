//! Scroll-driven animations through the real pipeline: values follow the
//! scroll offset, not the clock (Chrome's for the same page and viewport).

mod support;

use support::Page;

const PAGE: &str = r#"<!doctype html><style>
body{margin:0;height:3000px}
@keyframes grow{from{width:0}to{width:400px}}
@keyframes fade{from{opacity:0;translate:0 50px}to{opacity:1;translate:0 0}}
@keyframes turn{to{rotate:180deg}}
#bar{position:fixed;height:10px;animation:grow linear both;animation-timeline:scroll()}
#a{position:absolute;top:1000px;width:100px;height:100px;animation:fade linear both;animation-timeline:view();animation-range:entry 0% cover 50%}
#b{width:100px;height:100px;animation:fade linear both;animation-timeline:--t}
#c{position:absolute;top:1150px;width:50px;height:300px;view-timeline:--t block}
main{timeline-scope:--t}
#s{width:100px;height:100px;overflow:auto;scroll-timeline:--s}#s i{display:block;height:400px}
#s b{display:block;animation:turn linear;animation-timeline:--s}
#n{animation:fade linear both;animation-timeline:none}
</style><div id=bar></div><main><div id=b></div><div id=a></div><div id=c></div></main>
<div id=s><i></i><b id=sb></b></div><div id=n></div>
<script>
const g = i => getComputedStyle(document.getElementById(i)), n = v => Math.round(parseFloat(v) * 100) / 100;
const read = () => [n(g('bar').width), n(g('a').opacity), n(g('a').translate.split(' ')[1] || 0), n(g('b').opacity), g('sb').rotate, g('n').opacity].join();
const at = async (y, inner = 0) => {
  scrollTo(0, y); s.scrollTop = inner;
  for (let k = 0; k < 3; k++) await new Promise(r => requestAnimationFrame(() => setTimeout(r)));
  return read();
};
</script>"#;

#[test]
fn values_follow_the_scroll_offset() {
    let page = Page::open(PAGE);
    let view = |f: &str| {
        page.eval(&format!("({f})(innerHeight)"))
            .parse::<f64>()
            .unwrap()
    };
    let at = |y: f64, inner: u32| {
        page.eval(&format!("window.R='';at({y},{inner}).then(r=>R=r);0"));
        loop {
            let r = page.eval("R");
            if !r.is_empty() {
                break r.trim_matches('"').to_owned();
            }
        }
    };
    // #a enters at 1000 - height and is centered half way through the view.
    let (enter, centered) = (view("h=>1000-h"), view("h=>1050-h/2"));
    assert_eq!(at(0.0, 0), "0,0,50,0,0deg,1");
    let half = at((enter + centered) / 2.0, 0);
    assert!(half.contains(",0.5,25,"), "{half}");
    let shown = at(centered + 10.0, 80);
    assert!(
        shown.contains(",1,0,") && shown.ends_with("deg,1"),
        "{shown}"
    );
    assert!(!shown.contains(",0deg"), "{shown}");
    let last = at(9999.0, 0);
    assert!(last.starts_with("400,1,0,1,0deg"), "{last}");
    page.close();
}
