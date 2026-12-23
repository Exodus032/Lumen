//! The tables of `tests/interfaces` in the real pipeline, against the rows
//! Chromium answered the same way (`diff.py --record`).

mod support;

use std::time::Duration;

use support::Page;

const BODY: &str = r#"<div id="main" class="box wide"><p class="lead">Hello <b>big</b> world</p><p>second</p><!--note-->
<ul id="list"><li>one</li><li class="on">two</li><li>three</li><li>4</li></ul>
<svg id="pic" width="10" height="10"><circle r="3"></circle></svg>
<a href="/x" title="go">link</a><input id="field" value="7"><table><tr><td>10</td><td>20</td><td>-5.5</td></tr></table></div>
<div id="work"></div>"#;

/// Run the table `script` and compare its rows with `expected`.
fn table(script: &str, expected: &str) {
    let page = Page::open(&format!(
        "<!doctype html><html><head><title>case</title></head><body>{BODY}\
         <script>{}</script><script>{script}</script><script>{}</script></body></html>",
        include_str!("../../../tests/interfaces/harness.js"),
        include_str!("../../../tests/interfaces/start.js"),
    ));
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
            page.close();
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

tables! {
    element_members: "elements",
    internals_and_form_associated_elements: "internals",
    nested_and_at_rules: "rules",
    typed_om: "typed",
    matrices: "matrix",
    observables: "observable",
}
