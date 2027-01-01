//! `about:blank` iframes through the real pipeline: content script puts into
//! one (before its realm starts, or from its `load` handler) renders in the
//! frame and its scripts run in the frame's own realm (w3schools' FastCMP
//! builds its consent dialog this way).
use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::msg::{EngineCommand, EngineEvent, LoadKind, TabId};
use lumen_common::{EngineServices, Size, Url};

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

const PAGE: &str = r#"<body><script>
const b = document.createElement('iframe');
document.body.appendChild(b);
// Before the frame's realm exists its window already has its own
// built-ins and `eval` (Cloudflare compares them with the page's).
const cw = b.contentWindow;
window.own = [cw.Function !== Function, String(cw.eval), cw.eval('1 + 1'), Object.prototype.toString.call(cw)].join('|');
const d = b.contentDocument;
d.open();
d.write('<p id=w>written</p><script>parent.wrote = (window !== parent) + ":" + document.getElementById("w").textContent<\/script>');
d.close();
const f = document.createElement('iframe');
f.addEventListener('load', () => {
  const doc = f.contentDocument;
  const p = doc.createElement('p');
  p.id = 'x';
  p.textContent = 'dom';
  doc.body.appendChild(p);
  const s = doc.createElement('script');
  s.textContent = 'window.FLAG = document.getElementById("x").textContent; parent.ran = FLAG + ":" + (window !== parent)';
  doc.head.appendChild(s);
  // Built in this document, then moved into the frame's (FastCMP's
  // dialog): its listeners move with it.
  const btn = document.createElement('button');
  btn.addEventListener('click', () => { window.clicked = btn.ownerDocument === doc; });
  doc.body.appendChild(btn);
  doc.body.lastChild.click();
  // An event of this realm dispatches at a node of the frame's.
  const ev = new Event('ping', { cancelable: true });
  p.addEventListener('ping', e => e.preventDefault());
  p.dispatchEvent(ev);
  window.clicked = window.clicked && ev.defaultPrevented;
  window.loaded = (doc !== d) + ':' + !doc.querySelector('base') + ':' + window.clicked;
});
document.body.appendChild(f);
const t = setInterval(() => {
  if (window.wrote && window.ran && window.loaded && f.contentWindow.FLAG && window.own) {
    clearInterval(t);
    document.title = ['done', wrote, ran, loaded, f.contentWindow.FLAG, own].join(' ');
  }
}, 20);
</script>"#;

/// Ad-Shield's adblock check (allrecipes.com): an inline script appended to
/// the document has run when `appendChild` returns (its error reported,
/// not thrown, and not run again later); a script appended to a written
/// frame's `<head>` after `close()` runs in the frame and its `load` fires
/// at the element the page holds.
const INSERTED: &str = r#"<body><script>
window.errors = [];
window.runs = 0;
addEventListener('error', e => errors.push(e.message));
const s = document.createElement('script');
s.id = 'dyn';
s.textContent = 'runs++; window.cur = document.currentScript.id; throw new Error("boom")';
document.head.appendChild(s);
window.sync = [runs, window.cur, errors.join()].join(':');
const f = document.createElement('iframe');
document.head.appendChild(f);
const c = f.contentWindow;
c.document.open();
c.document.write('<html><head></head><body></body></html>');
c.document.close();
const x = c.document.createElement('script');
x.src = 'data:text/javascript,window.fromFrame%3D7';
x.addEventListener('load', () => { window.frameLoad = c.fromFrame + ':' + (c !== window) + ':' + (window.fromFrame === undefined); });
c.document.head.appendChild(x);
const t = setInterval(() => {
  if (window.frameLoad) {
    clearInterval(t);
    document.title = ['done', sync, runs, frameLoad].join(' ');
  }
}, 20);
</script>"#;

/// Chrome's `frames === window`: child frames are the window's indexed
/// properties, by name too, and leave with their element.
const INDEXED: &str = r#"<body><script>
const f = document.createElement('iframe');
f.name = 'kid';
document.body.appendChild(f);
const before = [frames === window, length, window[0] === f.contentWindow, frames.kid === f.contentWindow].join(':');
f.remove();
document.title = ['done', before, length, 0 in window].join(' ');
</script>"#;

/// What is written decides the mode of the document, not that the frame began
/// as `about:blank`, which is in quirks mode (advertising frames).
const WRITTEN_MODE: &str = r#"<!doctype html><body><script>
const f = document.createElement('iframe');
document.body.appendChild(f);
const d = f.contentDocument, modes = [d.compatMode];
for (const markup of ['<!doctype html><p>', '<p>']) {
  d.open(); d.write(markup); d.close();
  const p = d.querySelector('p');
  p.style.width = '5';
  modes.push(d.compatMode, p.style.width);
}
document.title = ['done', ...modes].join('|');
</script>"#;

/// A blank frame's realm has every built-in of the page's: `DOMException`
/// too (IMDb's ad-frame player threw without it).
const REALM: &str = r#"<body><script>
const f = document.createElement('iframe');
document.body.appendChild(f);
const d = f.contentDocument;
d.open();
d.write('<script>parent.dex = typeof DOMException + ":" + typeof new DOMException("m", "AbortError").code<\/script>');
d.close();
const t = setInterval(() => {
  if (window.dex) {
    clearInterval(t);
    document.title = ['done', dex, f.contentWindow.eval('typeof DOMException')].join(' ');
  }
}, 20);
</script>"#;

/// A `javascript:` src leaves the frame on its initial same-origin
/// `about:blank` document (Boomerang's loader on samsung.com writes into it
/// and threw a SecurityError when Lumen loaded the URL as a page); expandos
/// set on the document before its realm starts are the frame document's.
const JAVASCRIPT_SRC: &str = r#"<body><script>
const f = document.createElement('iframe');
f.src = 'javascript:void(0)';
document.body.appendChild(f);
let sync;
try { sync = !!f.contentWindow.document; } catch (e) { sync = e.name; }
const d = f.contentWindow.document;
d.open()._l = function () { parent.ran = this.location.href === parent.location.href; };
d.write('<body onload="document._l();">');
d.close();
const t = setInterval(() => {
  if (window.ran) {
    clearInterval(t);
    let later;
    try { later = !!f.contentWindow.document.body; } catch (e) { later = e.name; }
    document.title = ['done', sync, ran, later].join(' ');
  }
}, 20);
</script>"#;

/// IMDb's ad loader: a script written into a new `about:blank` frame runs
/// inside `document.write` (the writer reads its globals on the next line),
/// sees `frameElement` as the parent realm's iframe, and nested and split
/// writes parse in input order; `close()` fires the frame's `load`
/// synchronously (the first `load` fired during `appendChild`).
const WRITE_SYNC: &str = r#"<body><script>
window.log = [];
const f = window.f = document.createElement('iframe');
f.id = 'adf';
f.onload = () => log.push('load:' + f.contentDocument.readyState);
document.body.appendChild(f);
log.push('inserted:' + f.contentDocument.readyState + ':' + !!f.contentDocument.body);
const d = f.contentWindow.document;
d.open();
d.write('<script id=s1>window.fired = 1; parent.log.push("inner:" + document.currentScript.id + ":" + (window !== parent) + ":" + document.readyState + ":" + frameElement.id + ":" + (frameElement === parent.f) + ":" + (frameElement.ownerDocument === parent.document) + ":" + (frameElement instanceof parent.HTMLIFrameElement) + ":" + (frameElement.contentWindow === window)); frameElement.onload.call(frameElement)<\/script>');
log.push('after:' + f.contentWindow.fired);
d.write('<p id=x>hi</p><script>document.write("<b id=n>n</b><script>parent.log.push(\'nn:\' + !!document.getElementById(\'n\'))<\\/script>"); parent.log.push("nested:" + !!document.getElementById("n"))<\/script>');
d.write('<scr'); d.write('ipt>parent.log.push("split")</scr'); log.push('mid'); d.write('ipt>');
d.close();
log.push('closed:' + d.readyState + ':' + d.body.children.length);
document.title = 'done ' + log.join(' ');
</script>"#;

/// A written external script blocks the frame's parser: later writes wait
/// until it ran, its own `document.write` lands after it, and the frame's
/// `load` follows the end of the parse.
const WRITE_EXTERNAL: &str = r#"<body><script>
window.log = [];
const f = document.createElement('iframe');
let loads = 0;
f.onload = () => { if (++loads === 2) document.title = 'done ' + log.join(' ') + ' load2'; else log.push('load' + loads); };
document.body.appendChild(f);
const d = f.contentDocument;
d.open();
d.write('<script id=s2 src="data:text/javascript,window.ext%3D1%3Bparent.log.push(%22ext:%22%2Bdocument.currentScript.id)%3Bdocument.write(%22%3Ci%20id%3Dw%3E%3C%2Fi%3E%22)"><\/script>');
log.push('after-ext:' + f.contentWindow.ext);
d.write('<script>parent.log.push("next:" + window.ext + ":" + !!document.getElementById("w"))<\/script>');
log.push('queued');
d.close();
log.push('closed:' + d.readyState);
</script>"#;

/// Frame code driving the parent's DOM (Tarnhelm-style ad frames): nodes
/// move between the documents with their identity, `frameElement` works
/// with the parent's methods and the frame's `getComputedStyle`, and a
/// nested frame reaches its ancestors.
const FRAME_ELEMENT: &str = r#"<body><script>
window.log = [];
const f = document.createElement('iframe');
f.id = 'outer';
document.body.appendChild(f);
const d = f.contentDocument;
d.open();
d.write('<div id=fd>frame div</div><script>' +
  'const t = document.getElementById("fd"); parent.document.body.appendChild(t);' +
  'parent.log.push("adopt:" + (t.ownerDocument === parent.document) + ":" + (parent.document.getElementById("fd") === t) + ":" + parent.document.body.contains(t) + ":" + t.textContent);' +
  'const s = parent.document.createElement("span"); s.id = "ps"; document.body.appendChild(s);' +
  'parent.log.push("adopt2:" + (s.ownerDocument === document) + ":" + (document.getElementById("ps") === s) + ":" + (parent.document.getElementById("ps") === null));' +
  'frameElement.style.width = "123px";' +
  'parent.log.push("style:" + getComputedStyle(frameElement).width + ":" + frameElement.getAttribute("style"));' +
  'parent.log.push("pos:" + document.body.contains(frameElement) + ":" + frameElement.parentNode.contains(frameElement) + ":" + frameElement.compareDocumentPosition(document.body));' +
  'const g = document.createElement("iframe"); g.id = "inner"; document.body.appendChild(g);' +
  'g.contentDocument.write("<script>parent.parent.log.push(\\"deep:\\" + (frameElement.ownerDocument === parent.document) + \\":\\" + parent.frameElement.id + \\":\\" + frameElement.id + \\":\\" + (top === parent.parent))<\\/script>");' +
  'g.contentDocument.close();' +
  '<\/script>');
d.close();
document.title = 'done ' + log.join(' ');
</script>"#;

/// A same-origin frame's window is one object on both sides
/// (`contentWindow`, `frames[0]`, the frame's `window`, `parent`, `top`),
/// and `postMessage` across them names the calling window as `source`.
const WINDOW_IDENTITY: &str = r#"<body><script>
const f = document.createElement('iframe');
document.body.appendChild(f);
const w = f.contentWindow;
w.eval("addEventListener('message', e => { parent.got = (e.source === parent) + ':' + e.data; e.source.postMessage('back', '*'); })");
addEventListener('message', e => { if (e.data === 'back') document.title = 'done ' + got + ':' + (e.source === f.contentWindow) + ':' + (w === f.contentWindow) + ':' + (w.frameElement === f) + ':' + (frames[0] === w) + ':' + (w.parent === window) + ':' + (w.top === top); });
w.postMessage('hi', '*');
</script>"#;

/// A written external script that fails to load still releases the frame
/// parser (its `error` fires, the rest parses); `nomodule` and `defer`
/// scripts never hold it (IMDb's video-wall ad frame stayed `loading` on a
/// written `nomodule` bundle), so `close()` completes the load.
const WRITE_FAILING: &str = r#"<body><script>
window.log = [];
const f = document.createElement('iframe');
let loads = 0;
f.onload = () => { if (++loads === 2) document.title = 'done ' + log.join(' ') + ' ' + f.contentDocument.readyState + ':' + f.contentDocument.getElementById('end').textContent; };
document.body.appendChild(f);
const d = f.contentDocument;
d.open();
d.write('<script src="http://127.0.0.1:1/missing.js" onerror="parent.log.push(\'err\')"><\/script><script nomodule src="data:text/javascript,parent.log.push(%22nomodule%22)"><\/script><script defer src="data:text/javascript,window.deferred%3D1"><\/script><script>parent.log.push("after")<\/script><p id=end>end</p>');
d.close();
log.push('closed:' + d.readyState);
</script>"#;

/// A written inline script waits for a style sheet still loading (here one
/// that fails), as Chrome's script-blocking sheets: the writer's next
/// statements run first (IMDb's ad frames read a table entry their parent
/// adds after writing).
const WRITE_AFTER_SHEET: &str = r#"<body><script>
window.log = [];
const f = document.createElement('iframe');
let loads = 0;
f.onload = () => { if (++loads === 2) document.title = 'done ' + log.join(' '); };
document.body.appendChild(f);
const d = f.contentDocument;
d.open();
d.write('<link rel=stylesheet href="http://127.0.0.1:1/x.css"><script>parent.log.push("inline:" + parent.ready)<\/script><p>x</p>');
log.push('written');
window.ready = 1;
d.close();
log.push('closed:' + d.readyState);
</script>"#;

/// A script in the written `<head>` runs before there is a body, and the
/// written `<body>` is the only one (Wired's player, adverts: the page's
/// own margins and classes were lost on a second one).
const WRITE_ONE_BODY: &str = r#"<body><script>
window.log = [];
const f = document.createElement('iframe');
document.body.appendChild(f);
const d = f.contentDocument;
d.open();
d.write('<html class=h>\n<head><script>parent.log.push("head:" + document.body)<\/script></head>\n<body class=b>\n<p>x</p></body></html>');
d.close();
log.push(d.documentElement.outerHTML.replace(/\s+/g, '').replace(/<script.*?<.script>/, ''), d.body.className);
d.open();
d.write('<title>t</title>');
log.push(String(d.body));
d.close();
log.push(d.body.outerHTML);
document.title = 'done ' + log.join(' ');
</script>"#;

/// A subtree from `Range.createContextualFragment` runs its scripts when
/// inserted (unlike `innerHTML`'s), and the insertion's scripts and
/// `about:blank` frames take their turns in tree order: a script before an
/// iframe runs before the iframe's `load` (IMDb's ad slots register
/// themselves before their frame loads; out of order, the ad expanded).
const FRAGMENT_ORDER: &str = r#"<body><script>
window.log = [];
const host = document.createElement('div');
document.body.appendChild(host);
const frag = document.createRange().createContextualFragment('<div><script>log.push("script:" + !!document.getElementById("cf"))<\/script><iframe id=cf onload="log.push(\'load:\' + !!window.registered)"></iframe><script>window.registered = 1; log.push("after")<\/script></div>');
log.push('built');
host.appendChild(frag);
log.push('appended');
const inert = document.createElement('div');
inert.innerHTML = '<script>log.push("inert")<\/script>';
document.body.appendChild(inert);
document.title = 'done ' + log.join(' ');
</script>"#;

#[test]
fn written_frame_scripts_run_inside_write() {
    assert_eq!(
        run_page(WRITE_SYNC).as_deref(),
        Some(
            "done load:complete inserted:complete:true \
             inner:s1:true:loading:adf:true:true:true:true load:loading after:1 \
             nn:true nested:true mid split load:complete closed:complete:5"
        )
    );
}

#[test]
fn written_external_scripts_block_the_frame_parser() {
    assert_eq!(
        run_page(WRITE_EXTERNAL).as_deref(),
        Some("done load1 after-ext:undefined queued closed:loading ext:s2 next:1:true load2")
    );
}

#[test]
fn frame_element_is_the_parent_iframe() {
    assert_eq!(
        run_page(FRAME_ELEMENT).as_deref(),
        Some(
            "done adopt:true:true:true:frame div adopt2:true:true:true \
             style:123px:width: 123px; pos:false:true:37 deep:true:outer:inner:true"
        )
    );
}

#[test]
fn frame_windows_keep_their_identity_across_realms() {
    assert_eq!(
        run_page(WINDOW_IDENTITY).as_deref(),
        Some("done true:hi:true:true:true:true:true:true")
    );
}

#[test]
fn failing_and_nomodule_written_scripts_do_not_block_the_frame_parser() {
    assert_eq!(
        run_page(WRITE_FAILING).as_deref(),
        Some("done closed:loading err after complete:end")
    );
}

#[test]
fn written_scripts_wait_for_loading_style_sheets() {
    assert_eq!(
        run_page(WRITE_AFTER_SHEET).as_deref(),
        Some("done written closed:loading inline:1")
    );
}

#[test]
fn a_written_document_has_one_body() {
    assert_eq!(
        run_page(WRITE_ONE_BODY).as_deref(),
        Some(
            "done head:null <htmlclass=\"h\"><head></head><bodyclass=\"b\"><p>x</p></body></html> b \
             null <body></body>"
        )
    );
}

#[test]
fn inserted_scripts_and_frames_run_in_tree_order() {
    assert_eq!(
        run_page(FRAGMENT_ORDER).as_deref(),
        Some("done built script:true load:false after appended")
    );
}

#[test]
fn javascript_src_frames_stay_same_origin_blank() {
    assert_eq!(
        run_page(JAVASCRIPT_SRC).as_deref(),
        Some("done true true true")
    );
}

#[test]
fn blank_frames_have_dom_exception() {
    assert_eq!(
        run_page(REALM).as_deref(),
        Some("done function:number function")
    );
}

#[test]
fn child_frames_are_indexed_window_properties() {
    assert_eq!(
        run_page(INDEXED).as_deref(),
        Some("done true:1:true:true 0 false")
    );
}

#[test]
fn written_documents_have_the_mode_of_what_is_written() {
    assert_eq!(
        run_page(WRITTEN_MODE).as_deref(),
        Some("done|BackCompat|CSS1Compat||BackCompat|5px")
    );
}

#[test]
fn blank_frames_run_the_scripts_put_into_them() {
    assert_eq!(
        run_page(PAGE).as_deref(),
        Some(
            "done true:written dom:true true:true:true dom \
             true|function eval() { [native code] }|2|[object Window]"
        )
    );
}

#[test]
fn inserted_inline_scripts_run_during_insertion() {
    assert_eq!(
        run_page(INSERTED).as_deref(),
        Some("done 1:dyn:Uncaught Error: boom 1 7:true:true")
    );
}

/// A sandboxed frame that allows same-origin access but no scripts has a
/// window of its own at once, which the parent's scripts use: only its
/// scripts, handler attributes and timers do not run (YouTube's page makes
/// one). Without a box its viewport is empty.
const SANDBOXED: &str = r#"<body><script>
const f = document.createElement('iframe');
f.setAttribute('sandbox', 'allow-same-origin');
f.src = 'about:blank';
f.style.display = 'none';
let loads = 0;
f.onload = () => loads++;
document.body.appendChild(f);
const w = f.contentWindow, d = f.contentDocument, log = [loads, d.URL, d.compatMode];
log.push(w.eval('window === self && Array === [].constructor'), w.Array !== Array, new w.Function('return this')() === w);
log.push(String(w.document.createElement), typeof w.performance.now(), w.innerWidth + d.documentElement.clientWidth, w.outerWidth === outerWidth && outerWidth > 0);
const s = d.createElement('script');
s.textContent = 'window.ran = 1';
d.body.appendChild(s);
d.body.setAttribute('onclick', 'window.clicked = 1');
let heard = 0, timer = 0;
d.body.addEventListener('click', () => heard++);
d.body.click();
w.setTimeout(() => timer++, 0);
setTimeout(() => {
  log.push(w.ran, w.clicked, heard, timer);
  document.title = ['done', ...log].join('|');
}, 100);
</script>"#;

/// The window of a removed frame is closed and has no relatives.
const REMOVED: &str = r#"<body><script>
const f = document.createElement('iframe');
document.body.appendChild(f);
const w = f.contentWindow, d = f.contentDocument;
const state = () => [w.closed, w.parent === window, w.top === top, w.frameElement === f, d.defaultView === w].join();
const before = state();
f.remove();
document.title = ['done', before, state(), w.parent, w.top, w.frameElement, d.defaultView, f.contentWindow].join('|');
</script>"#;

/// An iframe that is inserted again gets a new window and loads again, in
/// the same task or later, itself or with what holds it; its old window is
/// closed.
const MOVED: &str = r#"<body><div id=a></div><div id=b></div><script>
const f = document.createElement('iframe'), g = document.createElement('iframe'), log = [];
let loads = 0, own = 0;
f.onload = () => loads++;
g.onload = () => { own++; g.contentWindow.ran = (g.contentWindow.ran || 0) + 1; };
g.srcdoc = '<p>text</p>';
b.append(g);
a.append(f);
const first = f.contentWindow;
first.mark = 1;
f.contentDocument.body.append('old');
document.body.append(f);
const second = f.contentWindow;
log.push(loads, second !== first, first.closed, second.closed, second.mark, f.contentDocument.body.textContent === '');
let fired = 0;
second.setTimeout(() => fired++, 200);
setTimeout(() => {
  second.mark = 2;
  a.append(f);
  document.body.append(b);
  const third = f.contentWindow;
  third.mark = 3;
  log.push(loads, third !== second, second.closed, own);
  setTimeout(() => {
    log.push(f.contentWindow === third, f.contentWindow.mark, own, g.contentWindow.ran, g.contentDocument.body.textContent, fired, frames.length);
    document.title = ['done', ...log].join('|');
  }, 500);
}, 150);
</script>"#;

/// `load` and `pageshow` are the window's, with the document as target.
const LOAD_EVENTS: &str = r#"<body><script>
const log = [];
for (const type of ['load', 'pageshow']) addEventListener(type, e => {
  log.push([type, e.target === document, e.currentTarget === window, e.eventPhase, e.composedPath().length, e.bubbles, e.persisted].join());
  if (log.length === 2) document.title = ['done', ...log].join('|');
});
</script>"#;

/// An empty `src` fails with one `error` per setting, in the document, hidden
/// or detached; an image without `src` waits.
const EMPTY_SOURCES: &str = r#"<body><script>
const log = {};
const image = (name, set, where) => {
  const e = document.createElement(name.startsWith('video') ? 'video' : 'img');
  log[name] = [];
  for (const t of ['load', 'error']) e.addEventListener(t, () => log[name].push(t + (e.error ? e.error.code + e.error.message : e.complete)));
  set(e);
  if (where) where.appendChild(e);
  return e;
};
const hidden = document.createElement('div');
hidden.style.display = 'none';
document.body.appendChild(hidden);
const empty = e => e.setAttribute('src', '');
const shown = image('shown', empty, document.body);
image('hidden', empty, hidden);
image('detached', empty);
image('none', () => {}, document.body);
image('noneDetached', () => {});
image('video', empty, document.body);
setTimeout(() => {
  shown.src = '';
  shown.style.width = '10px';
  setTimeout(() => { document.title = 'done ' + JSON.stringify(log); }, 150);
}, 150);
</script>"#;

/// Custom elements exist only in the window's document: the one of template
/// contents makes plain elements (Polymer parses its templates there), and
/// an element moved there is told.
const INERT_ELEMENTS: &str = r#"<body><script>
const log = [];
customElements.define('x-a', class extends HTMLElement {
  static observedAttributes = ['data'];
  constructor() { super(); log.push('new'); }
  attributeChangedCallback(n, o, v) { log.push(o + '>' + v); }
  connectedCallback() { log.push('in'); }
  disconnectedCallback() { log.push('out'); }
  adoptedCallback(from, to) { log.push('adopted ' + (from === document) + (to === document)); }
});
const t = document.createElement('template');
t.innerHTML = '<p></p>';
const inert = t.content.ownerDocument.createElement('x-a');
inert.setAttribute('data', '1');
t.content.appendChild(inert);
log.push(inert.constructor === HTMLElement);
const live = document.createElement('x-a');
document.body.appendChild(live);
t.content.appendChild(live);
document.body.appendChild(live);
document.title = ['done', ...log].join('|');
</script>"#;

#[test]
fn sandboxed_frames_have_a_window_for_their_parent() {
    assert_eq!(
        run_page(SANDBOXED).as_deref(),
        Some(
            "done|1|about:blank|BackCompat|true|true|true|\
             function createElement() { [native code] }|number|0|true|||1|0"
        )
    );
}

#[test]
fn removed_frames_are_closed() {
    assert_eq!(
        run_page(REMOVED).as_deref(),
        Some("done|false,true,true,true,true|true,false,false,false,false|||||")
    );
}

#[test]
fn frames_inserted_again_load_again() {
    assert_eq!(
        run_page(MOVED).as_deref(),
        Some("done|2|true|true|false||true|3|true|true|1|true|3|2|1|text|0|2")
    );
}

#[test]
fn load_events_have_the_document_as_target() {
    assert_eq!(
        run_page(LOAD_EVENTS).as_deref(),
        Some("done|load,true,true,2,1,false,|pageshow,true,true,2,1,true,false")
    );
}

#[test]
fn empty_sources_fail() {
    assert_eq!(
        run_page(EMPTY_SOURCES).as_deref(),
        Some(
            r#"done {"shown":["errortrue","errortrue"],"hidden":["errortrue"],"detached":["errortrue"],"none":[],"noneDetached":[],"video":["error4MEDIA_ELEMENT_ERROR: Empty src attribute"]}"#
        )
    );
}

#[test]
fn custom_elements_belong_to_the_window_document() {
    assert_eq!(
        run_page(INERT_ELEMENTS).as_deref(),
        Some("done|true|new|in|out|adopted truefalse|adopted falsetrue|in")
    );
}

/// Load `page` (as a `data:` URL) and return its title once it starts with
/// `done`.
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
        visited: Arc::new(Never),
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
    while Instant::now() < deadline {
        if let Ok((_, EngineEvent::TitleChanged(t))) = rx.recv_timeout(Duration::from_millis(200))
            && t.starts_with("done")
        {
            title = Some(t);
            break;
        }
    }
    let _ = tx.send(EngineCommand::Shutdown);
    title
}
