//! What pages fetch, and when, as scripts of public sites depend on it.

mod support;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use lumen_common::fetch::Walk;
use lumen_common::msg::{EngineCommand, EngineEvent, PrintSettings};
use lumen_common::net::{Credentials, Fetcher, Mode, Request, Response};
use lumen_common::{Error, Url};

use support::Page;

const PAGE: &str = "https://a.test/";
const SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' width='40' height='30'><rect width='9' height='9'/></svg>";

/// An in-process web with Chrome's CORS rules; `cors.test` allows everyone.
#[derive(Default)]
struct Web {
    files: HashMap<&'static str, String>,
    log: Mutex<Vec<(String, Mode, Credentials)>>,
}

impl Web {
    fn new(html: &str) -> Web {
        Web::default().file(PAGE, html)
    }

    fn file(mut self, url: &'static str, body: &str) -> Web {
        self.files.insert(url, body.to_owned());
        self
    }

    fn requests(&self, part: &str) -> Vec<(String, Mode, Credentials)> {
        let log = self.log.lock().unwrap();
        log.iter().filter(|r| r.0.contains(part)).cloned().collect()
    }
}

impl Fetcher for Web {
    fn fetch(&self, request: &Request) -> lumen_common::Result<Response> {
        let url = request.url.clone();
        self.log
            .lock()
            .unwrap()
            .push((url.to_string(), request.mode, request.credentials));
        if url.path() == "/slow.js" {
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        let mut walk = Walk::new(request)?;
        let mut plain: Url = url.clone();
        plain.set_query(None);
        let body = self
            .files
            .get(plain.as_str())
            .ok_or_else(|| Error::Network(format!("not found: {url}")))?;
        let mime = match url.path().rsplit_once('.') {
            Some((_, "js")) => "text/javascript",
            Some((_, "css")) => "text/css",
            Some((_, "svg")) => "image/svg+xml",
            _ => "text/html",
        };
        let mut headers = vec![("Content-Type".to_owned(), mime.to_owned())];
        if url.host_str() == Some("cors.test") {
            headers.push(("Access-Control-Allow-Origin".to_owned(), "*".to_owned()));
        }
        walk.check_response(&headers)?;
        Ok(Response {
            url,
            status: 200,
            headers,
            body: body.as_bytes().to_vec(),
            tainting: walk.tainting,
        })
    }
}

/// The rules of another origin's sheet are readable when it was fetched
/// with CORS, and only then.
#[test]
fn rules_of_cors_sheets_are_readable() {
    let web = Web::new(
        "<link rel=stylesheet href='https://cors.test/a.css' crossorigin>\
         <link rel=stylesheet href='https://cors.test/a.css?plain'><p>x",
    )
    .file("https://cors.test/a.css", "p{color:red}b{color:blue}");
    let page = Page::visit(Arc::new(web), PAGE);
    assert_eq!(page.eval("document.styleSheets[0].cssRules.length"), "2");
    assert_eq!(
        page.eval("try { document.styleSheets[1].cssRules.length } catch (e) { e.name }"),
        "SecurityError"
    );
    page.close();
}

/// Tailwind's class names have escaped quotes; the rules after them are
/// rules all the same.
#[test]
fn escaped_quotes_in_selectors_start_no_string() {
    let page = Page::open(
        r#"<style>@layer a{.content-\[\'\'\]{color:red}.it\'s{color:red}}/* ' */.b{color:blue}
        .c::before{content:"}"}</style>"#,
    );
    assert_eq!(
        page.eval("const r = document.styleSheets[0].cssRules; [r.length, r[0].cssRules.length, r[1].selectorText].join()"),
        "3,2,.b"
    );
    page.close();
}

/// The source of a function comes from the script fetched again, in the way
/// it was fetched for the page: without CORS its text would stay secret.
#[test]
fn function_sources_are_fetched_as_the_script_was() {
    // (Functions of small scripts keep their source.)
    let large = |code: &str| format!("{code}\n//{}", "x".repeat(20 << 10));
    let web = Arc::new(
        Web::new(
            "<script src='https://cors.test/a.js' crossorigin></script>\
             <script src='b.js'></script>",
        )
        .file(
            "https://cors.test/a.js",
            &large("function sum(a, b) { return a + b; }"),
        )
        .file(
            "https://a.test/b.js",
            &large("function own(x) { return x; }"),
        ),
    );
    let page = Page::visit(web.clone(), PAGE);
    assert_eq!(
        page.eval("String(sum)"),
        "function sum(a, b) { return a + b; }"
    );
    assert_eq!(page.eval("String(own)"), "function own(x) { return x; }");
    for script in ["a.js", "b.js"] {
        let requests = web.requests(script);
        assert_eq!(requests.len(), 2, "{script}: {requests:?}");
        assert_eq!(requests[0], requests[1]);
    }
    assert_eq!(web.requests("a.js")[0].1, Mode::Cors);
    page.close();
}

/// Lazy images load once they are painted near the viewport, however that
/// comes about, and are not `complete` before.
#[test]
fn lazy_images_wait_until_they_are_near() {
    let web = Arc::new(
        Web::new(
            "<style>body{margin:0}img{display:block}div{position:absolute;top:0;width:300px}</style>\
             <section style='overflow:hidden;height:6000px'><p style='height:5000px'></p>\
             <img loading=lazy id=page src='i.svg?page'></section>\
             <div id=s style='height:300px;overflow:auto'><p style='height:3000px'></p>\
             <img loading=lazy id=scroller src='i.svg?scroller'></div>\
             <div style='left:300px;transform:translateY(-3000px)'><p style='height:3000px'></p>\
             <img loading=lazy id=moved src='i.svg?moved'></div>\
             <div style='left:4000px'><img loading=lazy id=right src='i.svg?right'></div>\
             <img loading=lazy id=hidden style='display:none' src='i.svg?hidden'>",
        )
        .file("https://a.test/i.svg", SVG),
    );
    let page = Page::visit(web.clone(), PAGE);
    let loaded = "[...document.images].filter(i => i.complete).map(i => i.id).join()";
    let until = |want: &str| {
        let mut got = String::new();
        for _ in 0..2000 {
            got = page.eval(loaded);
            if got == want {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("{got:?}, not {want:?}");
    };
    until("moved");
    assert_eq!(web.requests("i.svg").len(), 1);
    page.eval("s.scrollTop = 2500");
    until("scroller,moved");
    page.eval("scrollTo(0, 4500)");
    until("page,scroller,moved");
    assert_eq!(web.requests("i.svg").len(), 3);
    page.close();
}

/// `srcset` descriptors divide the natural size, and an image without a box
/// loads, tells its size and can be drawn, with one `load` even when it
/// shows later.
#[test]
fn responsive_and_hidden_images_have_their_size() {
    let web = Web::new(
        "<script>window.log = []; const l = i => log.push(i.id)</script>\
         <style>img{display:block}</style>\
         <img id=x srcset='i.svg?1 2x' onload='l(this)'>\
         <img id=w srcset='i.svg?2 80w' sizes='10px' src='i.svg?no' onload='l(this)'>\
         <img id=h style='display:none' src='i.svg?3' onload='l(this)'>",
    )
    .file(
        "https://a.test/i.svg",
        "<svg xmlns='http://www.w3.org/2000/svg' width='40' height='20'><path fill='#f00' d='M0 0h40v20H0z'/></svg>",
    );
    let page = Page::visit(Arc::new(web), PAGE);
    let size = "(i => [i.complete, i.naturalWidth, i.naturalHeight, i.offsetWidth, i.offsetHeight].join())";
    assert_eq!(page.eval("log.sort().join()"), "h,w,x");
    assert_eq!(page.eval(&format!("{size}(x)")), "true,20,10,20,10");
    assert_eq!(page.eval(&format!("{size}(w)")), "true,5,2,5,3");
    assert_eq!(page.eval(&format!("{size}(h)")), "true,40,20,0,0");
    assert_eq!(
        page.eval("[x, w, h].map(i => i.currentSrc.slice(-1)).join()"),
        "1,2,3"
    );
    let drawn = |img: &str| {
        page.eval(&format!(
            "(() => {{ const c = document.createElement('canvas').getContext('2d'); c.drawImage({img}, 0, 0);\
             const at = (x, y) => c.getImageData(x, y, 1, 1).data[0]; return [at(19, 9), at(21, 9), at(39, 19)].join() }})()"
        ))
    };
    assert_eq!(drawn("x"), "255,0,0");
    assert_eq!(drawn("h"), "255,255,255");
    page.eval("h.style.display = ''");
    assert_eq!(page.eval(&format!("{size}(h)")), "true,40,20,40,20");
    assert_eq!(page.eval("log.length"), "3");
    page.close();
}

/// `<link rel=preload onload="this.rel='stylesheet'">`: deferred scripts,
/// `DOMContentLoaded` and `load` see the sheet.
#[test]
fn preloads_become_sheets_before_deferred_scripts() {
    let web = Web::new(
        "<link rel=preload as=style href=a.css onload=\"this.onload = null; this.rel = 'stylesheet'\">\
         <script>window.log = []; const w = () => getComputedStyle(b).width;\
         addEventListener('DOMContentLoaded', () => log.push(w())); addEventListener('load', () => log.push(w()));\
         </script><p id=b>x</p><script src=d.js defer></script>",
    )
    .file("https://a.test/a.css", "p{width:77px}")
    .file("https://a.test/d.js", "log.push(w())");
    let page = Page::visit(Arc::new(web), PAGE);
    assert_eq!(page.eval("log.join()"), "77px,77px,77px");
    page.close();
}

/// The window's `load` comes after the sheets that scripts added before.
#[test]
fn load_waits_for_sheets_scripts_add() {
    let web = Web::new(
        "<p id=b>x</p><script>const l = document.createElement('link'); l.rel = 'stylesheet'; l.href = 'a.css';\
         document.head.append(l); addEventListener('load', () => window.log = getComputedStyle(b).width)</script>",
    )
    .file("https://a.test/a.css", "p{width:77px}");
    let page = Page::visit(Arc::new(web), PAGE);
    assert_eq!(page.eval("log"), "77px");
    page.close();
}

/// Scripts that scripts add hold the window's `load` back until they ran
/// (Google's sign-in button is set up there).
#[test]
fn load_waits_for_scripts_that_scripts_add() {
    let web = Web::new(
        "<script>onload = () => window.log = typeof added + typeof nested;\
         addEventListener('DOMContentLoaded', () => {\
         const s = document.createElement('script'); s.async = true; s.src = 'a.js'; document.head.append(s) })</script>x",
    )
    .file(
        "https://a.test/a.js",
        "var added = 1; const n = document.createElement('script'); n.src = 'n.js'; document.head.append(n)",
    )
    .file("https://a.test/n.js", "var nested = 1");
    let page = Page::visit(Arc::new(web), PAGE);
    assert_eq!(page.eval("log"), "numbernumber");
    page.close();
}

/// Paper shows the lazy images that were still waiting.
#[test]
fn prints_have_the_lazy_images() {
    let web = Web::new(
        "<script>1</script><p style='height:6000px'></p><img loading=lazy id=i src='i.svg'>",
    )
    .file("https://a.test/i.svg", SVG);
    let page = Page::visit(Arc::new(web), PAGE);
    assert_eq!(page.eval("i.complete"), "false");
    page.send(EngineCommand::Print(PrintSettings::new(PrintSettings::A4)));
    let job = page.until(|e| matches!(e, EngineEvent::PrintJob(_)));
    let EngineEvent::PrintJob(job) = job else {
        unreachable!()
    };
    assert!(format!("{:?}", job.list).contains("Image"));
    page.send(EngineCommand::PrintDone);
    page.close();
}

/// Scripts that script adds with `async = false` run in that order, whichever
/// arrives first; one that fails holds nobody up (Shaka's demo loads itself
/// like that). Those left alone do not wait.
#[test]
fn scripts_with_async_off_keep_their_order() {
    let web = Web::new(
        "<script>window.log = [];\
         const add = (src, off) => { const s = document.createElement('script'); log.push(s.async);\
         if (off) { s.async = false; log.push(s.async) } s.src = src; s.onerror = () => log.push('none'); document.head.append(s) };\
         add('slow.js', true); add('b.js', true); add('missing.js', true); add('c.js', true); add('d.js')</script>x",
    )
    .file("https://a.test/slow.js", "log.push('slow')")
    .file("https://a.test/b.js", "log.push('b')")
    .file("https://a.test/c.js", "log.push('c')")
    .file("https://a.test/d.js", "log.push('d')");
    let page = Page::visit(Arc::new(web), PAGE);
    let log = page.eval("log.join()");
    assert_eq!(
        log,
        "true,false,true,false,true,false,true,false,true,d,slow,b,none,c"
    );
    page.close();
}

/// What a page puts over `setAttribute` and the like is not called by the
/// properties (Osano's consent manager went round in circles).
#[test]
fn properties_do_not_call_the_pages_attribute_methods() {
    let web = Web::new(
        "<script>window.calls = 0; const P = Element.prototype;\
         for (const k of ['setAttribute', 'getAttribute', 'hasAttribute', 'removeAttribute', 'toggleAttribute']) {\
         const own = P[k]; P[k] = function(...a) { calls++; return own.apply(this, a) } }\
         const s = document.createElement('script'), i = new Image, b = document.createElement('button');\
         s.async = true; s.async = false; i.width = 5; i.draggable = false; b.popoverTargetElement = null;\
         window.log = [calls, s.outerHTML, i.width, i.draggable, s.toggleAttribute('defer'), calls].join()</script>x",
    );
    let page = Page::visit(Arc::new(web), PAGE);
    assert_eq!(page.eval("log"), "0,<script></script>,5,false,true,1");
    page.close();
}

/// `document.open()` and `close()` with nothing between them leave a document
/// with a body (Google's ad scripts put a script there).
#[test]
fn an_empty_written_document_has_a_body() {
    let web = Web::new(
        "x<script>const f = document.createElement('iframe'); document.body.append(f);\
         const d = f.contentDocument; d.open(); window.log = [d.body]; d.close();\
         log.push(d.documentElement.outerHTML)</script>",
    );
    let page = Page::visit(Arc::new(web), PAGE);
    assert_eq!(
        page.eval("log.join('|')"),
        "|<html><head></head><body></body></html>"
    );
    page.close();
}
