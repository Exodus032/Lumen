//! Each feature as the first thing a fresh page uses: what it needs of the
//! browser's own scripts has to come with it, not with what other pages (and
//! tests) happened to use before.

mod support;

use std::sync::Arc;

use lumen_common::fakes::MapFetcher;
use support::Page;

/// `el` is a `<div>` with a text in the page.
const FIRST: &[(&str, &str)] = &[
    (
        "attribute records",
        "new MutationObserver(r => done(r[0].attributeName + r[0].oldValue)).observe(el, { attributes: true, attributeOldValue: true }); el.setAttribute('a', '1'); el.setAttribute('a', '2');",
    ),
    (
        "attribute records of a class",
        "new MutationObserver(r => done(r.length)).observe(document, { attributes: true, subtree: true, attributeFilter: ['class'] }); el.className = 'x'; el.classList.add('y'); el.id = 'z';",
    ),
    (
        "records of namespaced attributes",
        "const s = document.createElementNS('http://www.w3.org/2000/svg', 'use'); new MutationObserver(r => done(r[0].attributeNamespace)).observe(s, { attributes: true }); s.setAttributeNS('http://www.w3.org/1999/xlink', 'xlink:href', '#a');",
    ),
    (
        "child records",
        "new MutationObserver(r => done(r[0].addedNodes.length)).observe(el, { childList: true, subtree: true }); el.append('x', document.createElement('i'));",
    ),
    (
        "text records",
        "new MutationObserver(r => done(r[0].oldValue)).observe(el, { characterData: true, subtree: true, characterDataOldValue: true }); el.firstChild.data = 'x';",
    ),
    (
        "a range",
        "const r = document.createRange(); r.selectNodeContents(el); done(r.toString());",
    ),
    (
        "a range that changes",
        "const r = new Range(); r.setStart(el.firstChild, 1); r.setEnd(el, 1); el.firstChild.deleteData(0, 1); el.prepend('x'); done(r.toString());",
    ),
    (
        "range contents",
        "const r = document.createRange(); r.selectNode(el); done(r.cloneContents().firstChild.localName + r.extractContents().childNodes.length);",
    ),
    (
        "inserting into a range",
        "const r = document.createRange(); r.setStart(el.firstChild, 2); r.insertNode(document.createElement('b')); r.surroundContents(document.createElement('i')); done(el.innerHTML);",
    ),
    (
        "a static range",
        "done(new StaticRange({ startContainer: el, startOffset: 0, endContainer: el, endOffset: 1 }).collapsed);",
    ),
    (
        "the selection",
        "getSelection().selectAllChildren(el); done(getSelection().toString());",
    ),
    (
        "a selection event",
        "document.onselectionchange = () => done('ok'); getSelection().collapse(el.firstChild, 1);",
    ),
    (
        "extending the selection",
        "const s = getSelection(); s.collapse(el.firstChild, 3); s.extend(el.firstChild, 1); done(s.direction + s.getRangeAt(0).toString());",
    ),
    (
        "deleting the selection",
        "getSelection().selectAllChildren(el); getSelection().deleteFromDocument(); done(el.innerHTML);",
    ),
    (
        "bold",
        "el.contentEditable = true; getSelection().selectAllChildren(el); done(document.execCommand('bold') + el.innerHTML);",
    ),
    (
        "typing",
        "el.contentEditable = true; getSelection().collapse(el.firstChild, 5); done(document.execCommand('insertText', false, ' x') + el.textContent);",
    ),
    (
        "joining lines",
        "el.contentEditable = true; el.innerHTML = '<p>a</p><p style=\"color:red\">b</p>'; getSelection().collapse(el.lastChild.firstChild, 0); done(document.execCommand('delete') + el.innerHTML);",
    ),
    (
        "a list",
        "el.contentEditable = true; getSelection().selectAllChildren(el); done(document.execCommand('insertUnorderedList') + el.innerHTML);",
    ),
    (
        "what a command would do",
        "el.contentEditable = true; getSelection().selectAllChildren(el); done(document.queryCommandState('bold') + document.queryCommandValue('foreColor') + document.queryCommandEnabled('undo'));",
    ),
    (
        "undo",
        "el.contentEditable = true; getSelection().selectAllChildren(el); document.execCommand('delete'); document.execCommand('undo'); done(el.textContent);",
    ),
    (
        "a tree walker",
        "const w = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT); done(w.nextNode().data);",
    ),
    (
        "a node iterator",
        "const i = document.createNodeIterator(el); i.nextNode(); el.firstChild.remove(); done(i.nextNode());",
    ),
    (
        "parsing",
        "done(new DOMParser().parseFromString('<p>a', 'text/html').body.innerHTML);",
    ),
    (
        "parsing XML",
        "done(new DOMParser().parseFromString('<a><b/></a>', 'text/xml').documentElement.firstChild.nodeName);",
    ),
    (
        "serializing",
        "done(new XMLSerializer().serializeToString(el));",
    ),
    (
        "XPath",
        "done(document.evaluate('//div', document, null, XPathResult.FIRST_ORDERED_NODE_TYPE, null).singleNodeValue === el);",
    ),
    (
        "another document",
        "const d = document.implementation.createHTMLDocument('t'); d.body.append(el); done(el.ownerDocument === d);",
    ),
    (
        "importing a node",
        "const d = document.implementation.createDocument(null, 'a'); done(document.importNode(d.documentElement, true).nodeName);",
    ),
    (
        "comparing nodes",
        "done(el.isEqualNode(el.cloneNode(true)) + String(el.compareDocumentPosition(document.body)));",
    ),
    (
        "an attribute node",
        "const a = document.createAttribute('x'); a.value = '1'; el.setAttributeNode(a); done(el.attributes[0].value + el.getAttributeNames());",
    ),
    (
        "moving a node",
        "const b = document.createElement('b'); document.body.append(b); b.moveBefore(el, null); done(b.innerHTML.length > 0);",
    ),
    (
        "a shadow tree",
        "const s = el.attachShadow({ mode: 'open' }); s.innerHTML = '<slot></slot>'; done(s.firstChild.assignedNodes().length);",
    ),
    (
        "a custom element",
        "customElements.define('x-a', class extends HTMLElement { static observedAttributes = ['q']; attributeChangedCallback(n, o, v) { done(n + v); } }); el.innerHTML = '<x-a q=1></x-a>';",
    ),
    (
        "a template",
        "const t = document.createElement('template'); t.innerHTML = '<i>a</i>'; done(t.content.cloneNode(true).firstChild.localName);",
    ),
    (
        "events",
        "el.addEventListener('q', e => done(e.detail), { once: true }); el.dispatchEvent(new CustomEvent('q', { detail: 7, bubbles: true }));",
    ),
    (
        "an old event",
        "const e = document.createEvent('Event'); e.initEvent('q', true, true); el.onclick = null; el.addEventListener('q', () => done('ok')); el.dispatchEvent(e);",
    ),
    (
        "a gamepad event",
        "done(new GamepadEvent('gamepadconnected').gamepad);",
    ),
    (
        "aborting",
        "const c = new AbortController(); c.signal.onabort = () => done(c.signal.reason.name); c.abort();",
    ),
    (
        "any signal",
        "done(AbortSignal.any([AbortSignal.abort('x')]).reason);",
    ),
    (
        "a URL",
        "const u = new URL('../b?c=1', 'https://a.test/x/y'); u.searchParams.append('d', '2'); done(u.href);",
    ),
    (
        "the hash",
        "onhashchange = () => done(location.hash); location.hash = 'q';",
    ),
    (
        "an emptied hash",
        "location.hash = ''; done(location.href.includes('#'));",
    ),
    (
        "history",
        "history.pushState({ a: 1 }, ''); done(history.state.a + String(history.length));",
    ),
    (
        "encoding text",
        "done(new TextDecoder('windows-1252').decode(new TextEncoder().encode('a')));",
    ),
    (
        "headers",
        "const h = new Headers({ 'X-A': '1' }); h.append('x-a', '2'); done(h.get('x-a'));",
    ),
    (
        "a request",
        "done(new Request('https://a.test/', { method: 'post', body: 'x' }).method);",
    ),
    (
        "a response",
        "new Response('[1]').json().then(v => done(v[0]));",
    ),
    (
        "a form's data",
        "const f = new FormData(); f.append('a', new Blob(['x'])); done(f.get('a').name);",
    ),
    (
        "form data of a response",
        "const f = new FormData(); f.append('a', '1'); new Response(f).formData().then(g => done(g.get('a')));",
    ),
    (
        "reading a blob",
        "new Blob(['ab']).slice(1).text().then(done);",
    ),
    (
        "a file reader",
        "const r = new FileReader(); r.onload = () => done(r.result); r.readAsText(new Blob(['ab']));",
    ),
    (
        "a stream",
        "new ReadableStream({ start(c) { c.enqueue(1); c.close(); } }).getReader().read().then(r => done(r.value));",
    ),
    (
        "a piped stream",
        "const t = new TransformStream({ transform(v, c) { c.enqueue(v + 1); } }); new ReadableStream({ start(c) { c.enqueue(1); c.close(); } }).pipeThrough(t).getReader().read().then(r => done(r.value));",
    ),
    (
        "a tee",
        "const [a] = new ReadableStream({ start(c) { c.enqueue(1); c.close(); } }).tee(); a.getReader().read().then(r => done(r.value));",
    ),
    (
        "cloning",
        "done(structuredClone(new Map([[1, new Date(0)]])).get(1).getTime());",
    ),
    (
        "a channel",
        "const c = new MessageChannel(); c.port1.onmessage = e => done(e.data); c.port2.postMessage('m');",
    ),
    (
        "storage",
        "localStorage.a = 1; done(localStorage.getItem('a') + sessionStorage.length);",
    ),
    (
        "computed style",
        "done(getComputedStyle(el).getPropertyValue('display') + typeof el.style.cssText);",
    ),
    (
        "inline style",
        "el.style.setProperty('--a', '1'); el.style.color = 'red'; done(el.getAttribute('style'));",
    ),
    (
        "a style sheet",
        "const s = new CSSStyleSheet(); s.insertRule('a { color: red }'); done(s.cssRules.length);",
    ),
    (
        "a media query",
        "done(matchMedia('(min-width: 1px)').media);",
    ),
    (
        "CSS.supports",
        "done(CSS.supports('display', 'grid') + CSS.escape('1'));",
    ),
    (
        "an animation",
        "done(el.animate([{ opacity: 0 }, { opacity: 1 }], 100).playState + el.getAnimations().length);",
    ),
    (
        "rectangles",
        "done(typeof el.getBoundingClientRect().width + el.getClientRects().length);",
    ),
    ("a matrix", "done(new DOMMatrix().translate(1, 2).m41);"),
    (
        "a point",
        "done(new DOMPoint(1, 2).x + DOMRect.fromRect({ width: 3 }).width);",
    ),
    (
        "a text field",
        "el.innerHTML = '<input value=abc>'; const i = el.firstChild; i.setRangeText('x', 0, 1); i.setSelectionRange(1, 2); done(i.value + i.selectionStart);",
    ),
    (
        "validity",
        "el.innerHTML = '<input required>'; done(el.firstChild.checkValidity() + String(el.firstChild.validity.valueMissing));",
    ),
    (
        "a form",
        "el.innerHTML = '<form><input name=a value=1><select name=b><option>2</select></form>'; done([...new FormData(el.firstChild)].join());",
    ),
    (
        "a select",
        "const s = document.createElement('select'); s.add(new Option('a', 'b')); done(s.value + s.options.length + s.selectedOptions[0].text);",
    ),
    (
        "a dialog",
        "el.innerHTML = '<dialog></dialog>'; el.firstChild.show(); el.firstChild.onclose = () => done('ok'); el.firstChild.close();",
    ),
    (
        "a popover",
        "el.popover = 'auto'; el.showPopover(); done(el.matches(':popover-open'));",
    ),
    (
        "data attributes",
        "el.dataset.fooBar = 1; done(el.getAttributeNames() + Object.keys(el.dataset));",
    ),
    (
        "adjacent HTML",
        "el.insertAdjacentHTML('beforeend', '<b>x</b>'); el.insertAdjacentElement('afterbegin', document.createElement('i')); done(el.childNodes.length);",
    ),
    (
        "a trusted type",
        "done(String(trustedTypes.createPolicy('p', { createHTML: s => s }).createHTML('a')));",
    ),
    (
        "a URL pattern",
        "done(new URLPattern({ pathname: '/:a' }).exec('https://x.test/b').pathname.groups.a);",
    ),
    (
        "numbers",
        "done(new Intl.NumberFormat('en').format(1234.5) + (1).toLocaleString());",
    ),
    (
        "dates",
        "done(new Intl.DateTimeFormat('en', { timeZone: 'UTC' }).format(0));",
    ),
    (
        "performance",
        "performance.mark('a'); performance.measure('b', 'a'); done(performance.getEntriesByType('measure').length);",
    ),
    (
        "a performance observer",
        "new PerformanceObserver(l => done(l.getEntries()[0].name)).observe({ entryTypes: ['mark'] }); performance.mark('q');",
    ),
    (
        "intersections",
        "done(new IntersectionObserver(() => {}).takeRecords().length);",
    ),
    (
        "sizes",
        "new ResizeObserver(() => {}).observe(el); done('ok');",
    ),
    ("a task", "scheduler.postTask(() => done('ok'));"),
    ("idle time", "requestIdleCallback(() => done('ok'));"),
    (
        "an SVG",
        "el.innerHTML = '<svg viewBox=\"0 0 1 1\"><path d=\"M0 0\"/></svg>'; done(el.firstChild.viewBox.baseVal.width + el.querySelector('path').tagName);",
    ),
    (
        "an image",
        "const i = new Image(3); done(i.width + i.src + i.complete);",
    ),
    (
        "a table",
        "const t = document.createElement('table'); t.insertRow().insertCell().textContent = 'a'; done(t.rows[0].cells.length);",
    ),
    ("cookies", "document.cookie = 'a=1'; done(document.cookie);"),
    (
        "the navigator",
        "done(navigator.languages.length + navigator.userAgent.length + typeof navigator.permissions.query);",
    ),
];

#[test]
fn each_feature_works_as_the_first_one_used() {
    let page = "<!doctype html><title>t</title><body>";
    let web = Arc::new(MapFetcher::new().with("https://first.test/", "text/html", page));
    let mut wrong = Vec::new();
    for (name, script) in FIRST {
        let page = Page::visit(web.clone(), "https://first.test/");
        // (What throws later, in an observer or event, is an answer, too.)
        let got = page.run(&format!(
            "return new Promise((done, failed) => {{ \
                 onerror = failed; onunhandledrejection = e => failed(e.reason); \
                 setTimeout(() => failed('nothing happened'), 5000); \
                 const el = document.createElement('div'); el.textContent = 'Hello'; \
                 document.body.append(el); {script} }})"
        ));
        if got.contains("threw") || got.contains("undefined") || got.contains("NaN") {
            wrong.push(format!("{name}: {got}"));
        }
        page.close();
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}
