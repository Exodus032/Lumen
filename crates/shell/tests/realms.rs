//! Objects that move between a page and its same-origin frame, which have
//! their own globals and prototypes; every expected value is Chrome's.

mod support;

use support::Page;

fn check(page: &Page, cases: &[(&str, &str)]) {
    for (code, want) in cases {
        assert_eq!(&page.eval(code), want, "{code}");
    }
}

/// A page with an empty frame: its window `W`, document `D`; `host` is the
/// page's.
fn framed() -> Page {
    let page = Page::open("<!doctype html><body><div id=host></div>");
    page.eval(
        "f = document.createElement('iframe'); document.body.append(f); W = f.contentWindow; \
         D = f.contentDocument; host = document.getElementById('host'); 0",
    );
    page
}

/// A node keeps the prototypes of the realm that made it, and works through
/// either realm's functions wherever it is.
#[test]
fn adopted_nodes_keep_their_prototypes() {
    let page = framed();
    page.eval(
        "W.Node.prototype.extra = 'frame'; Node.prototype.extra = 'page'; \
         n = D.createElement('div'); n.id = 'n'; n.append(D.createElement('p'), 'text'); \
         clicks = 0; n.addEventListener('click', () => { clicks++; }); \
         D.body.append(n); host.append(n); 0",
    );
    check(
        &page,
        &[
            (
                "[n instanceof W.HTMLDivElement, n instanceof HTMLDivElement, \
                  n.constructor === W.HTMLDivElement, n.extra, host.extra].join()",
                "true,false,true,frame,page",
            ),
            (
                "[n.ownerDocument === document, n.parentNode === host, n.isConnected, \
                  D.getElementById('n') === null, document.getElementById('n') === n].join()",
                "true,true,true,true,true",
            ),
            ("n.firstChild instanceof W.HTMLParagraphElement", "true"),
            (
                "n.title = 'T'; n.classList.add('c'); [n.getAttribute('title'), n.matches('.c'), \
                  n.closest('#host') === host].join()",
                "T,true,true",
            ),
            (
                "n.style.width = '50px'; [getComputedStyle(n).width, W.getComputedStyle(n).width, \
                  n.offsetWidth].join()",
                "50px,50px,50",
            ),
            ("n.click(); n.firstChild.click(); clicks", "2"),
            (
                "s = document.createElement('span'); n.append(s); \
                  [s.parentNode === n, n.lastChild === s, s instanceof HTMLSpanElement].join()",
                "true,true,true",
            ),
            (
                "[Element.prototype.getAttribute.call(n, 'title'), \
                  W.Element.prototype.getAttribute.call(n, 'title')].join()",
                "T,T",
            ),
            // Back again, and after its realm's frame is gone.
            (
                "D.body.append(n); [n.ownerDocument === D, D.getElementById('n') === n].join()",
                "true,true",
            ),
            (
                "host.append(n); f.remove(); n.setAttribute('late', 'l'); \
                  [n.getAttribute('late'), n instanceof W.HTMLDivElement, n.offsetWidth].join()",
                "l,true,50",
            ),
        ],
    );
    page.close();
}

/// What was typed into a form goes with it; a fragment stays in its document
/// when its children leave.
#[test]
fn adoption_moves_control_values_and_fragment_children() {
    let page = framed();
    check(
        &page,
        &[
            (
                "form = D.createElement('form'); \
                  form.innerHTML = '<input name=q value=v><textarea name=t>a</textarea>'; \
                  D.body.append(form); q = form.elements.q; q.value = 'typed'; host.append(form); \
                  [form.q === q, q.value, q.form === form, form.elements.length, \
                  new FormData(form).get('q')].join()",
                "true,typed,true,2,typed",
            ),
            (
                "frag = D.createDocumentFragment(); frag.append(D.createElement('q'), 'zz'); \
                  k = frag.firstChild; host.append(frag); [k.parentNode === host, \
                  k instanceof W.HTMLQuoteElement, frag.childNodes.length, \
                  frag.ownerDocument === D].join()",
                "true,true,0,true",
            ),
        ],
    );
    page.close();
}

/// Bitmaps, canvases and streams of another realm can be cloned and
/// transferred; the copy belongs to the receiving realm.
#[test]
fn platform_objects_of_other_realms_can_be_posted() {
    let page = framed();
    page.eval(
        "red = w => { const c = new w.OffscreenCanvas(4, 3), x = c.getContext('2d'); \
           x.fillStyle = 'red'; x.fillRect(0, 0, 4, 3); return c; }; \
         bitmap = w => red(w).transferToImageBitmap(); \
         pixel = b => { const x = new OffscreenCanvas(4, 3).getContext('2d'); x.drawImage(b, 0, 0); \
           return [...x.getImageData(1, 1, 1, 1).data].join('.'); }; \
         error = f => { try { f(); return 'none'; } catch (e) { return e.name; } }; \
         move = s => structuredClone(s, { transfer: [s] }); 0",
    );
    check(
        &page,
        &[
            (
                "b = bitmap(W); c = move(b); [c instanceof ImageBitmap, c.width, b.width, pixel(c)].join()",
                "true,4,0,255.0.0.255",
            ),
            (
                "b = bitmap(W); c = structuredClone({ b }).b; \
                  [c instanceof ImageBitmap, c.width, b.width, pixel(c)].join()",
                "true,4,4,255.0.0.255",
            ),
            (
                "b = bitmap(window); c = W.structuredClone(b, { transfer: [b] }); \
                  [c instanceof W.ImageBitmap, c.width, b.width].join()",
                "true,4,0",
            ),
            (
                "c = move(new W.OffscreenCanvas(5, 6)); [c instanceof OffscreenCanvas, c.width].join()",
                "true,5",
            ),
            ("error(() => structuredClone(red(W)))", "DataCloneError"),
            (
                "b = bitmap(W); error(() => structuredClone(b, { transfer: [b, b] }))",
                "DataCloneError",
            ),
            (
                "s = new W.ReadableStream(); s.getReader(); error(() => move(s))",
                "DataCloneError",
            ),
            (
                "[move(new W.ReadableStream()) instanceof ReadableStream, \
                  move(new W.WritableStream()) instanceof WritableStream, \
                  move(new W.TransformStream()) instanceof TransformStream].join()",
                "true,true,true",
            ),
        ],
    );
    page.eval(
        "got = []; (async () => { const r = move(new W.ReadableStream({ start(c) { \
           c.enqueue('a'); c.enqueue('b'); c.close(); } })).getReader(); \
           for (;;) { const x = await r.read(); if (x.done) break; got.push(x.value); } \
           const t = move(new W.TransformStream({ transform(c, k) { k.enqueue(c + c); } })); \
           t.writable.getWriter().write('q'); got.push((await t.readable.getReader().read()).value); })(); 0",
    );
    let mut got = String::new();
    for _ in 0..500 {
        got = page.eval("got.join()");
        if got == "a,b,qq" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(got, "a,b,qq");
    page.close();
}

/// Instances of interfaces that load on first use name themselves.
#[test]
fn lazy_interfaces_name_their_instances() {
    let page = Page::open("<!doctype html>");
    check(
        &page,
        &[(
            "[new ReadableStream(), new OffscreenCanvas(1, 1), new TransformStream()].map(String).join()",
            "[object ReadableStream],[object OffscreenCanvas],[object TransformStream]",
        )],
    );
    page.close();
}

/// The functions of another realm's prototypes work on this one's objects,
/// for this document: a page whose own are wrapped takes a frame's to get at
/// the originals (YouTube calls a blank frame's `replaceState` on its own
/// `history`). They still do when the frame is gone.
#[test]
fn borrowed_members_work_for_the_document_of_their_object() {
    let page = framed();
    page.eval(
        "wrapped = []; \
         for (const [P, k] of [[Element.prototype, 'matches'], [Storage.prototype, 'getItem'], [Document.prototype, 'querySelector']]) { \
           const own = P[k]; P[k] = function (...a) { wrapped.push(k); return own.apply(this, a); }; } \
         const title = Object.getOwnPropertyDescriptor(Node.prototype, 'textContent'); \
         Object.defineProperty(Node.prototype, 'textContent', { ...title, get() { wrapped.push('text'); return title.get.call(this); } }); \
         host.className = 'c'; host.append('t'); get = (C, k) => Object.getOwnPropertyDescriptor(W[C].prototype, k).get; 0",
    );
    let borrowed = [
        ("W.Element.prototype.matches.call(host, '.c')", "true"),
        (
            "W.Document.prototype.querySelector.call(document, '#host') === host",
            "true",
        ),
        (
            "const p = W.Document.prototype.createElement.call(document, 'p'); [p.ownerDocument === document, p instanceof HTMLParagraphElement].join()",
            "true,true",
        ),
        ("get('Node', 'textContent').call(host)", "t"),
        (
            "get('History', 'length').call(history) === history.length",
            "true",
        ),
        (
            "W.DOMTokenList.prototype.contains.call(host.classList, 'c')",
            "true",
        ),
        (
            "W.CSSStyleDeclaration.prototype.setProperty.call(host.style, 'color', 'red'); host.style.color",
            "red",
        ),
        (
            "W.Headers.prototype.get.call(new Headers({ a: 'b' }), 'a')",
            "b",
        ),
        (
            "try { W.History.prototype.go.call({}, 0); } catch (e) { e.name }",
            "TypeError",
        ),
        ("wrapped.join()", ""),
    ];
    check(&page, &borrowed);
    page.eval("f.remove(); 0");
    check(&page, &borrowed);
}
