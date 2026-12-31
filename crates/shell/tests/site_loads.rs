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
        if url.path().starts_with("/slow") {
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
    // (Pixels from another process do not say what they show.)
    let elsewhere = job.list.remote.is_some();
    assert!(elsewhere || format!("{:?}", job.list).contains("Image"));
    page.send(EngineCommand::PrintDone);
    assert_eq!(page.eval("i.complete"), "true");
    page.close();
}

/// A script that blocks the parser finds nothing of what comes after it:
/// not by name (Speedtest asks for `window.zdconsent` before the script with
/// that id), not in the tree, and what it adds at the end comes before that.
/// Observers hear of what the parser adds, custom elements start then.
/// (Values from Chromium.)
#[test]
fn scripts_see_what_the_parser_got_to() {
    let web = Web::new(
        "<!doctype html><script>
         window.log = []; window.saw = []; window.made = [];
         const now = () => log.push([typeof window.later, !!document.getElementById('later'), document.querySelectorAll('p').length,
           document.getElementsByTagName('p').length, !!document.body, document.forms.length, document.scripts.length, frames.length,
           !!document.currentScript.nextSibling, document.currentScript.childNodes.length].join());
         now();
         customElements.define('x-a', class extends HTMLElement { connectedCallback() { made.push(this.id, typeof window.between); } });
         new MutationObserver(l => l.forEach(r => r.addedNodes.forEach(n => n.id && saw.push(n.id)))).observe(document, { childList: true, subtree: true });
         </script><div id=box><p id=one>1</p><script>now();
         box.append(Object.assign(document.createElement('b'), { id: 'added' })); box.insertAdjacentHTML('beforeend', '<i id=html></i>');
         window.between = 1;</script><p id=later>2</p><x-a id=x></x-a></div><form id=f></form>
         <iframe id=w onload='window.loads = (window.loads || 0) + 1'></iframe>\
         <script>now(); log.push([...box.childNodes].map(n => n.id || n.nodeName).join())</script><p id=end>
         <script defer src=1.js></script><script defer src=1.js></script>",
    )
    .file("https://a.test/1.js", "window.ran = (window.ran || 0) + 1;");
    let page = Page::visit(Arc::new(web), PAGE);
    assert_eq!(
        page.eval("log.join(' ')"),
        "undefined,false,0,0,false,0,1,0,false,1 undefined,false,1,1,true,0,2,0,false,1 \
         object,true,2,2,true,1,3,1,false,1 one,SCRIPT,added,html,later,x"
    );
    assert_eq!(
        page.eval("saw.join()"),
        "box,one,added,html,later,x,f,w,end"
    );
    // (Each once, however many scripts run after the parser.)
    assert_eq!(page.eval("[ran, loads].join()"), "2,1");
    assert_eq!(page.eval("made.join()"), "x,number");
    assert_eq!(page.eval("document.querySelectorAll('p').length"), "3");
    page.close();
}

/// What a page put on the prototypes of elements is not run by the browser's
/// own members (Osano's `toggleAttribute` sets `async` itself).
#[test]
fn members_do_not_go_through_replaced_ones() {
    let web = Web::new(
        "<script>const calls = [], P = Element.prototype;
         for (const k of ['toggleAttribute', 'setAttribute', 'removeAttribute', 'hasAttribute', 'getAttribute']) {
           const own = P[k]; P[k] = function (...a) { calls.push(k); return own.apply(this, a); };
         }
         document.createElement = () => { calls.push('createElement'); return null; };
         const s = new Image().ownerDocument.createElementNS('http://www.w3.org/1999/xhtml', 'script');
         s.async = false; s.async = true; s.toggleAttribute('defer');
         const d = document.createElementNS('http://www.w3.org/1999/xhtml', 'dialog'); document.head.append(d); d.show(); d.close();
         new Audio(); d.innerText = 'a\\nb';
         window.out = [s.outerHTML.slice(0, -1), d.innerHTML, calls].join();</script>",
    );
    let page = Page::visit(Arc::new(web), PAGE);
    assert_eq!(
        page.eval("out.replaceAll('\"', '')"),
        "<script async= defer=></script,a<br>b,toggleAttribute"
    );
    page.close();
}

/// The first document of a frame takes over what script put on the window it
/// had before, symbols included: it still gets its own scripts.
#[test]
fn frames_keep_symbols_of_their_window() {
    let web = Web::new(
        "<body><script>const k = Symbol('k'), f = document.createElement('iframe'); f.src = 'f.html'; document.body.append(f);\
         f.contentWindow[k] = 1; f.contentWindow.plain = 2;\
         f.onload = () => window.log = [f.contentWindow[k], f.contentWindow.plain, f.contentWindow.own].join();</script>",
    )
    .file("https://a.test/f.html", "<script>var own = 3</script>");
    let page = Page::visit(Arc::new(web), PAGE);
    assert_eq!(page.eval("log"), "1,2,3");
    page.close();
}

/// Scripts whose `async` script turned off run in the order they were
/// inserted in, however long each takes; the others when they are there.
/// (Values from Chromium.)
#[test]
fn inserted_scripts_run_in_order_without_async() {
    let web = Web::new(
        "<script>window.log = []; window.is = [];
         const add = (n, f) => { const s = document.createElement('script'); f(s); s.src = n + '.js'; is.push(s.async); document.head.append(s); };
         add('slow', s => { s.async = false; }); add('b', s => { s.async = false; }); add('c', s => {});
         add('d', s => { s.defer = true; }); add('gone', s => { s.async = false; }); add('e', s => { s.setAttribute('async', ''); s.removeAttribute('async'); });
         const x = document.createElement('div'); x.innerHTML = '<script async><\\/script><script><\\/script>';
         const c = document.createElement('script'); c.async = false;
         is.push(x.firstChild.async, x.lastChild.async, c.async, c.cloneNode().async);</script>",
    )
    .file("https://a.test/slow.js", "log.push('slow')")
    .file("https://a.test/b.js", "log.push('b')")
    .file("https://a.test/c.js", "log.push('c')")
    .file("https://a.test/d.js", "log.push('d')")
    .file("https://a.test/e.js", "log.push('e')");
    let page = Page::visit(Arc::new(web), PAGE);
    assert_eq!(
        page.eval("is.join()"),
        "false,false,true,true,false,false,true,false,false,true"
    );
    assert_eq!(
        page.eval("log.filter(n => !/[cd]/.test(n)).join()"),
        "slow,b,e"
    );
    // (Each before the one inserted last, as Google's loader does.)
    let order = page.run(
        "log.length = 0; for (const n of ['slow', 'b', 'e']) { const s = document.createElement('script'); s.src = n + '.js'; s.async = false; document.head.prepend(s); }
         while (log.length < 3) await new Promise(r => setTimeout(r, 10)); return log.join();",
    );
    assert_eq!(order, "slow,b,e");
    page.close();
}

/// What a script in the head writes starts the body (Google's frames for
/// advertisements write all of it from there).
#[test]
fn written_elements_open_the_body() {
    let web = Web::new(
        "<!doctype html><html><head><script>window.log = []; const now = () => log.push(!!document.body, document.body?.children.length);
         document.write('<meta name=a><script>now()<\\/script>'); now();
         document.write('<div id=ad><script>now()<\\/script></div><p id=q>'); now();</script></head><body><b>x</b><script>now()</script>",
    );
    let page = Page::visit(Arc::new(web), PAGE);
    // (Written scripts wait for the end of the one that writes them.)
    assert_eq!(
        page.eval("log.map(String).join()"),
        "false,undefined,false,undefined,true,2,true,2,true,4"
    );
    page.close();
}

/// A document in a frame knows the origins around it, the nearest first.
#[test]
fn frames_know_the_origins_above_them() {
    let web = Web::new(
        "<iframe src='https://b.test/'></iframe><script>window.log = [location.ancestorOrigins.length];\
         onmessage = e => log.push(e.data)</script>",
    )
    .file(
        "https://b.test/",
        "<iframe srcdoc='<script>top.postMessage([...location.ancestorOrigins].join(), `*`)</script>'></iframe>",
    );
    let page = Page::visit(Arc::new(web), PAGE);
    let told = page.run(
        "while (log.length < 2) await new Promise(r => setTimeout(r, 20)); return log.join();",
    );
    assert_eq!(told, "0,https://b.test,https://a.test");
    page.close();
}

/// Markup put beside the body is no document of its own (Thingiverse's
/// advertisements left it with two bodies, `document.body` being theirs).
#[test]
fn markup_beside_the_body_is_parsed_as_in_a_body() {
    let web = Web::new(
        "<body class=own><p>x</p><script>document.body.insertAdjacentHTML('beforebegin', '<div id=a></div>t');
         document.body.insertAdjacentHTML('afterend', '<i></i>');</script>",
    );
    let page = Page::visit(Arc::new(web), PAGE);
    assert_eq!(
        page.eval("[...document.documentElement.childNodes].map(n => n.nodeName).join() + document.body.className"),
        "HEAD,DIV,#text,BODY,Iown"
    );
    page.close();
}

/// A blank frame of the source has loaded when the parser goes on: what
/// listens to it later hears only of the next document.
#[test]
fn blank_frames_load_while_the_parser_makes_them() {
    let web = Web::new(
        "<script>window.log = []</script><iframe id=f onload=\"log.push('attribute')\"></iframe><script>log.push('script');\
         f.onload = () => log.push(f.contentWindow.location.pathname); f.src = 'f.html'</script>",
    )
    .file("https://a.test/f.html", "<p>x");
    let page = Page::visit(Arc::new(web), PAGE);
    let told = page.run(
        "while (log.length < 3) await new Promise(r => setTimeout(r, 20)); return log.join();",
    );
    assert_eq!(told, "attribute,script,/f.html");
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

/// A frame's document written by script waits for a script that a script it
/// waited for wrote (Google's advertisements: `osdlfm` before its file).
#[test]
fn written_scripts_wait_for_those_their_scripts_write() {
    let web = Web::new(
        "<body><script>window.log = []; const f = document.createElement('iframe'); document.body.append(f); const d = f.contentDocument;
         d.open(); d.write('<script src=\"https://a.test/outer.js\"><\\/script><p><script>parent.log.push(\"end \" + typeof own, [...document.scripts].map(s => s.async).join())<\\/script>'); d.close();</script>",
    )
    .file(
        "https://a.test/outer.js",
        "document.write('<script src=\"https://a.test/inner.js\"><\\/script><script>parent.log.push(typeof own)<\\/script>'); parent.log.push('outer')",
    )
    .file("https://a.test/inner.js", "var own = () => {}");
    let page = Page::visit(Arc::new(web), PAGE);
    let log = page.run(
        "while (log.length < 4) await new Promise(r => setTimeout(r, 10)); return log.join();",
    );
    assert_eq!(log, "outer,function,end function,false,false,false,false");
    page.close();
}

/// The page goes on while the modules of an `import()` load, and they run
/// once all are there; one that fails is asked for again by the next.
#[test]
fn imports_do_not_hold_the_page_up() {
    let web = Web::new(
        r#"<script type=importmap>{"imports":{"bare":"./slow-bare.js"}}</script>
        <script>window.log = []; let ticks = 0; const t = setInterval(() => ticks++, 5);
        const get = (n, o) => import(n, o).then(m => log.push(n + ':' + (m.default?.x ?? m.default)), e => log.push(n + ':' + e.name));
        Promise.all([get('./slow-a.js'), get('./slow-a.js'), get('./slow.json', { with: { type: 'json' } }), get('./none.js')])
          .then(() => { log.push(ticks > 5 ? 'went on' : 'held up ' + ticks); return get('./none.js'); }).then(() => get('./slow-a.js')).then(() => window.done = 1);</script>"#,
    )
    .file("https://a.test/slow-a.js", "import b from './slow-b.js'; import c from 'bare'; log.push('a runs'); export default b + c;")
    .file("https://a.test/slow-b.js", "log.push('b runs'); export default 'b'")
    .file("https://a.test/slow-bare.js", "export default 'c'")
    .file("https://a.test/slow.json", "{\"x\": 7}");
    let page = Page::visit(Arc::new(web), PAGE);
    let log = page
        .run("while (!window.done) await new Promise(r => setTimeout(r, 10)); return log.join();");
    let mut all: Vec<&str> = log.split(',').collect();
    let at = |what: &str| all.iter().position(|l| *l == what);
    assert!(
        at("b runs") < at("a runs") && at("a runs") < at("./slow-a.js:bc"),
        "{log}"
    );
    assert_eq!(
        all.split_off(all.len() - 3),
        ["went on", "./none.js:TypeError", "./slow-a.js:bc"]
    );
    all.sort_unstable();
    assert_eq!(
        all,
        [
            "./none.js:TypeError",
            "./slow-a.js:bc",
            "./slow-a.js:bc",
            "./slow.json:7",
            "a runs",
            "b runs"
        ]
    );
    page.close();
}
