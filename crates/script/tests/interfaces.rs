//! URLPattern and the small interfaces of `interfaces.js`. The expected
//! values are Chromium's (`tests/interfaces/{urlpattern,interfaces}.js`
//! compare more).

mod support;

use std::time::Duration;

use support::*;

const ATTEMPT: &str = "const attempt = f => { try { return String(f()); } catch (e) { return `${e.name}: ${e.message}`; } };";

fn check(f: &mut Fixture, cases: &[(&str, &str)]) {
    for (js, want) in cases {
        assert_eq!(f.eval(&format!("attempt(() => {js})")), *want, "{js}");
    }
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn url_patterns_parse_and_print() {
    let mut f = fixture();
    f.run(ATTEMPT);
    f.run("const parts = (...a) => { const p = new URLPattern(...a); return ['protocol', 'hostname', 'port', 'pathname', 'search', 'hash'].map(k => p[k]).join(' '); };");
    check(
        &mut f,
        &[
            ("parts('https://e.com/:id')", "https e.com  /:id * *"),
            (
                "parts('https://e.com:8080/x?q=:v#h')",
                "https e.com 8080 /x q=:v h",
            ),
            ("parts('https://e.com:443/')", "https e.com  / * *"),
            (
                "parts('?a=b', 'https://e.com/p?z#h')",
                "https e.com  /p a=b *",
            ),
            (
                "parts('foo', 'https://e.com/a/b')",
                "https e.com  /a/foo * *",
            ),
            ("parts('https://e.com/a{/:x}?')", "https e.com  /a/:x? * *"),
            ("parts('https://e.com/:a{b}c')", "https e.com  {/:a}bc * *"),
            ("parts('data\\\\:foo*')", "data   foo* * *"),
            (
                "parts({ pathname: '/a/../b', hostname: 'EXAMPLE.com' })",
                "* example.com * /b * *",
            ),
            (
                "parts({ pathname: '/caf\u{e9} x' })",
                "* * * /caf%C3%A9%20x * *",
            ),
            ("parts({ hostname: '{*.}?e.com' })", "* {*.}?e.com * * * *"),
            (
                "parts('https://xn--fiqs8s.cn/')",
                "https xn--fiqs8s.cn  / * *",
            ),
            (
                "parts('/foo')",
                "TypeError: Failed to construct 'URLPattern': Relative constructor string '/foo' must have a base URL passed as the second argument.",
            ),
            (
                "parts('https://e.com/:a/:a')",
                "TypeError: Failed to construct 'URLPattern': Invalid pathname pattern '/:a/:a'. Duplicate group name 'a' at index 6.",
            ),
            (
                "parts('https://e.com/{a')",
                "TypeError: Failed to construct 'URLPattern': Invalid pathname pattern '/{a'. Unexpected end of pattern '' at index 3, expected '}'.",
            ),
            (
                "parts('https://e.com/([)')",
                "TypeError: Failed to construct 'URLPattern': Invalid pathname pattern '/([)'. Custom regular expression group '[' is invalid.",
            ),
            (
                "parts({ port: '99999' })",
                "TypeError: Failed to construct 'URLPattern': Invalid port pattern '99999'. Invalid port '99999'.",
            ),
        ],
    );
}

#[test]
fn url_patterns_match() {
    let mut f = fixture();
    f.run(ATTEMPT);
    f.run("const path = (p, u, o) => { const r = new URLPattern({ pathname: p }, o).exec(u); return r && JSON.stringify(r.pathname.groups); };");
    check(
        &mut f,
        &[
            ("path('/:id', 'https://e.com/5')", r#"{"id":"5"}"#),
            ("path('/:id', 'https://e.com/5/6')", "null"),
            ("path('/:x+', 'https://e.com/a/b/c')", r#"{"x":"a/b/c"}"#),
            ("path('/a{/:x}?', 'https://e.com/a')", "{}"),
            (
                "path('/(\\\\d+)/*', 'https://e.com/12/q')",
                r#"{"0":"12","1":"q"}"#,
            ),
            (
                "path('/:a(\\\\w+)-:b', 'https://e.com/x-y-z')",
                r#"{"a":"x","b":"y-z"}"#,
            ),
            (
                "path('/a--b/:t(\\\\d\\\\d:\\\\d\\\\d)', 'https://e.com/a--b/12:30')",
                r#"{"t":"12:30"}"#,
            ),
            ("path('/A', 'https://e.com/a')", "null"),
            ("path('/A', 'https://e.com/a', { ignoreCase: true })", "{}"),
            (
                "new URLPattern('https://*.e.com/').test('https://a.b.e.com/')",
                "true",
            ),
            (
                "new URLPattern('https://*.e.com/').test('https://e.com/')",
                "false",
            ),
            ("new URLPattern().test('not a url')", "false"),
            (
                "new URLPattern({ pathname: '/:id' }).exec('5', 'https://q.com/a').inputs",
                "5,https://q.com/a",
            ),
            (
                "new URLPattern({ pathname: '/a' }).test({ pathname: 'a', baseURL: 'https://e.com/x' })",
                "true",
            ),
            (
                "new URLPattern().exec({}, 'https://q.com')",
                "TypeError: Failed to execute 'exec' on 'URLPattern': Invalid second argument baseURL 'https://q.com' provided with a URLPatternInit input. Use the URLPatternInit.baseURL property instead.",
            ),
            (
                "[new URLPattern({ pathname: '/(a)' }), new URLPattern({ pathname: '/:a' })].map(p => p.hasRegExpGroups)",
                "true,false",
            ),
        ],
    );
}

/// Interfaces a page may name before anything loaded their chunk: React and
/// error reporters construct these events at startup.
#[test]
fn event_interfaces_exist_from_the_start() {
    for name in [
        "ErrorEvent",
        "PopStateEvent",
        "HashChangeEvent",
        "FocusEvent",
        "InputEvent",
        "PromiseRejectionEvent",
    ] {
        let mut f = fixture();
        assert_eq!(
            f.eval(&format!("(e => [e.type, e instanceof Event, '{name}' in window])(new {name}('x', {{ promise: null }}))")),
            "x,true,true",
            "{name}"
        );
    }
}

#[test]
fn touch_events_hold_touch_lists() {
    let mut f = fixture();
    f.run(ATTEMPT);
    f.run(
        "const touch = (identifier, o) => new Touch({ identifier, target: document.body, ...o });",
    );
    check(
        &mut f,
        &[
            (
                "{ const e = new TouchEvent('touchstart', { touches: [touch(1, { clientX: 5.5 }), touch(2)], changedTouches: [touch(2)], shiftKey: true }); return [e.touches.length, e.touches[0].clientX, e.touches.item(1).identifier, e.touches.item(2), e.targetTouches.length, e.shiftKey, Array.isArray(e.touches), e.touches instanceof TouchList]; }",
                "2,5.5,2,,0,true,false,true",
            ),
            (
                "new Touch({ identifier: 1 })",
                "TypeError: Failed to construct 'Touch': Failed to read the 'target' property from 'TouchInit': Required member is undefined.",
            ),
            (
                "new TouchEvent('x', { touches: [{}] })",
                "TypeError: Failed to construct 'TouchEvent': Failed to read the 'touches' property from 'TouchEventInit': Failed to convert value to 'Touch'.",
            ),
        ],
    );
}

#[test]
fn data_transfer_items_are_live() {
    let mut f = fixture();
    f.run(ATTEMPT);
    check(
        &mut f,
        &[
            (
                "{ const d = new DataTransfer(), l = d.items; l.add('hi', 'text/plain'); l.add(new File(['x'], 'f.txt', { type: 'text/css' })); return [l.length, l[0].kind, l[1].kind, l[1].getAsFile().name, d.types, d.files.length, d.getData('text')]; }",
                "2,string,file,f.txt,text/plain,Files,1,hi",
            ),
            (
                "{ const d = new DataTransfer(); d.setData('text/a', '1'); d.items.add('2', 'text/b'); d.items.remove(0); return [d.types, d.items.length, d.items[0].type]; }",
                "text/b,1,text/b",
            ),
            (
                "{ const d = new DataTransfer(); d.items.add('1', 'text/a'); d.items.add('2', 'text/a'); }",
                "NotSupportedError: Failed to execute 'add' on 'DataTransferItemList': An item already exists for type 'text/a'.",
            ),
        ],
    );
}

#[test]
fn quota_errors_have_their_class() {
    let mut f = fixture();
    f.run(ATTEMPT);
    check(
        &mut f,
        &[
            (
                "{ try { localStorage.setItem('k', 'x'.repeat(6e6)); } catch (e) { return [e instanceof QuotaExceededError, e instanceof DOMException, e.name, e.code]; } }",
                "true,true,QuotaExceededError,22",
            ),
            (
                "{ try { localStorage.k = 'x'.repeat(6e6); } catch (e) { return e instanceof QuotaExceededError; } }",
                "true",
            ),
            (
                "{ const e = new QuotaExceededError('m', { quota: 5 }); return [e.message, e.quota, e.requested]; }",
                "m,5,",
            ),
        ],
    );
}

#[test]
fn task_signals_report_priority_changes() {
    let mut f = fixture();
    f.run(ATTEMPT);
    check(
        &mut f,
        &[(
            "{ const c = new TaskController({ priority: 'background' }), log = []; c.signal.onprioritychange = e => log.push(e.constructor.name, e.previousPriority, c.signal.priority); c.setPriority('user-blocking'); c.setPriority('user-blocking'); return log; }",
            "TaskPriorityChangeEvent,background,user-blocking",
        )],
    );
}

#[test]
fn close_watchers_ask_before_closing() {
    let mut f = fixture();
    f.run(ATTEMPT);
    f.run("const watch = (prevent, o) => { const w = new CloseWatcher(o), log = []; w.oncancel = e => { log.push('cancel'); if (prevent) e.preventDefault(); }; w.onclose = () => log.push('close'); return [w, log]; };");
    check(
        &mut f,
        &[
            (
                "{ const [w, log] = watch(false); w.requestClose(); w.close(); return log; }",
                "cancel,close",
            ),
            (
                "{ const [w, log] = watch(true); w.requestClose(); w.destroy(); w.requestClose(); return log; }",
                "cancel",
            ),
            (
                "{ const [w, log] = watch(false, { signal: AbortSignal.abort() }); w.close(); return log; }",
                "",
            ),
            // Escape asks the innermost open one.
            (
                "{ const [a, one] = watch(false), [b, two] = watch(false); const esc = () => document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' })); esc(); const first = [one.length, two.length]; esc(); return [first, one, two]; }",
                "0,2,cancel,close,cancel,close",
            ),
        ],
    );
}

#[test]
fn buttons_run_commands() {
    let mut f = fixture();
    f.run(ATTEMPT);
    f.run(
        "const button = (command, target) => { const b = document.createElement('button'); b.setAttribute('command', command); b.commandForElement = target; document.body.append(b); return b; };
         const dialog = document.createElement('dialog'); document.body.append(dialog);
         const seen = [];
         dialog.addEventListener('command', e => seen.push(e.command, e.source.localName));",
    );
    check(
        &mut f,
        &[
            (
                "{ button('show-modal', dialog).click(); return [dialog.open, seen.splice(0)]; }",
                "true,show-modal,button",
            ),
            (
                "{ const b = button('CLOSE', dialog); b.value = 'v'; b.click(); return [dialog.open, dialog.returnValue, b.command, seen.splice(0)]; }",
                "false,v,close,close,button",
            ),
            (
                "{ dialog.addEventListener('command', e => e.preventDefault(), { once: true }); button('show-modal', dialog).click(); return dialog.open; }",
                "false",
            ),
            (
                "{ seen.length = 0; button('--mine', dialog).click(); button('bogus', dialog).click(); return seen; }",
                "--mine,button",
            ),
        ],
    );
}

#[test]
fn view_transitions_settle_in_order() {
    let mut f = fixture();
    f.run(
        "(async () => {
           const log = [];
           const a = document.startViewTransition({ update: async () => { log.push('update'); await 0; log.push('updated'); }, types: ['x'] });
           log.push(a.types.has('x'), log.length);
           await a.updateCallbackDone; log.push('done');
           await a.ready; await a.finished; log.push('finished');
           const b = document.startViewTransition(() => log.push('skipped update'));
           b.skipTransition();
           await b.ready.catch(e => log.push(e.name)); await b.finished; log.push('end');
           const c = document.startViewTransition(() => { throw new RangeError('no'); });
           await c.updateCallbackDone.catch(e => log.push(e.name));
           console.log(log.join());
         })();",
    );
    for _ in 0..200 {
        f.ctx.run_animation_frame(0.0);
        if f.pump_until(Duration::from_millis(10), |f| {
            !f.host.borrow().logs().is_empty()
        }) {
            break;
        }
    }
    assert_eq!(
        f.host.borrow().logs(),
        ["true,0,update,updated,done,finished,AbortError,skipped update,end,RangeError"],
        "{:?}",
        f.errors()
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn svg_lists_write_their_attribute() {
    let mut f = fixture();
    f.run(ATTEMPT);
    f.run(
        "const make = (n, a) => { const e = document.createElementNS('http://www.w3.org/2000/svg', n); for (const k in a) e.setAttribute(k, a[k]); return e; };
         const svg = make('svg'), pg = make('polygon', { points: '0,0 10,0 5,8' });",
    );
    check(
        &mut f,
        &[
            (
                "{ const l = pg.points; const p = svg.createSVGPoint(); p.x = 1; l[0].x = 3; l.appendItem(p); p.y = 2; return [l.length, l.getItem(2).y, pg.getAttribute('points')]; }",
                "4,8,3 0 10 0 5 8 1 2",
            ),
            (
                "{ pg.setAttribute('points', '7,7'); return [pg.points.length, pg.points[0].x]; }",
                "1,7",
            ),
            (
                "pg.points.getItem(9)",
                "IndexSizeError: Failed to execute 'getItem' on 'SVGPointList': The index provided (9) is greater than the maximum bound (1).",
            ),
            (
                "{ const g = make('linearGradient', { spreadMethod: 'reflect' }); g.gradientUnits.baseVal = SVGUnitTypes.SVG_UNIT_TYPE_USERSPACEONUSE; return [g.spreadMethod.baseVal, g.getAttribute('gradientUnits')]; }",
                "2,userSpaceOnUse",
            ),
            (
                "{ const b = make('feGaussianBlur', { stdDeviation: '2 3' }); b.stdDeviationX.baseVal = 5; return [b.constructor.name, b.stdDeviationY.baseVal, b.getAttribute('stdDeviation')]; }",
                "SVGFEGaussianBlurElement,3,5 3",
            ),
            (
                "{ const a = svg.createSVGAngle(); a.valueAsString = '100grad'; a.convertToSpecifiedUnits(SVGAngle.SVG_ANGLETYPE_DEG); return a.valueAsString; }",
                "90deg",
            ),
        ],
    );
}

/// Every interface chunk stays unloaded until one of its names is used.
#[test]
fn interface_chunks_load_on_first_use() {
    let heap = |js: &str| {
        let mut f = fixture();
        f.run(js);
        f.ctx.collect_garbage();
        assert!(f.errors().is_empty(), "{js}: {:?}", f.errors());
        f.ctx.heap_bytes()
    };
    let base = heap("1;");
    let asked = heap(
        "'URLPattern' in window; 'Touch' in window; 'XMLDocument' in window; 'Navigation' in window; 'CSSUnitValue' in window; 'Observable' in window;",
    );
    assert!(
        asked < base + 2048,
        "asking for names loads nothing: {asked} {base}"
    );
    for name in [
        "URLPattern",
        "XPathEvaluator",
        "trustedTypes",
        "Touch",
        "SVGPointList",
        "Navigation",
        "LayoutShift",
        "Highlight",
        "CSSUnitValue",
        "Observable",
        "ElementInternals",
        "SVGLengthList",
    ] {
        let used = heap(&format!("{name}.x;")) - base;
        eprintln!("{name}: {used} bytes on first use");
        assert!(used > 16 * 1024, "{name}: {used}");
    }
    // What the chunk itself adds on a page that already uses the DOM.
    let page = "getComputedStyle(document.body).color; performance.now(); new Range();";
    let base = heap(page);
    for name in [
        "Navigation",
        "LayoutShift",
        "Highlight",
        "CSSUnitValue",
        "Observable",
        "ElementInternals",
    ] {
        let used = heap(&format!("{page} {name}.x;")) - base;
        eprintln!("{name}: {used} bytes more on a page in use");
    }
}

/// Interfaces of objects the page already gets have their names.
#[test]
fn audio_interfaces_are_named() {
    let mut f = fixture();
    f.run(ATTEMPT);
    check(
        &mut f,
        &[
            (
                "new OfflineAudioContext(1, 128, 8000).audioWorklet instanceof AudioWorklet && AudioWorklet.prototype instanceof Worklet",
                "true",
            ),
            (
                "['AudioProcessingEvent', 'OfflineAudioCompletionEvent', 'AudioParamMap'].map(k => typeof window[k]).join()",
                "function,function,function",
            ),
            (
                "['key' in KeyboardEvent.prototype, KeyboardEvent.DOM_KEY_LOCATION_NUMPAD, Object.keys(new KeyboardEvent('a', { key: 'b' })).length, new KeyboardEvent('a', { key: 'b' }).key].join()",
                // (Its own `isTrusted`.)
                "true,3,1,b",
            ),
        ],
    );
}

/// Touching a performance entry class first loads its chunk before the one of
/// `PerformanceObserver`, whose loader must not take its place again (x.com
/// and linkedin.com stopped at "Maximum call stack size exceeded").
#[test]
fn performance_observers_work_after_their_entry_classes() {
    for first in [
        "LayoutShift",
        "LargestContentfulPaint",
        "PerformanceEventTiming",
        "PerformanceObserver",
    ] {
        let mut f = fixture();
        f.run(ATTEMPT);
        check(
            &mut f,
            &[
                (&format!("typeof {first}"), "function"),
                (
                    "new PerformanceObserver(() => {}).observe({ entryTypes: ['longtask', 'resource'] })",
                    "undefined",
                ),
                (
                    "new PerformanceObserver(() => {}).observe({ type: 'layout-shift', buffered: true })",
                    "undefined",
                ),
            ],
        );
    }
}

/// Scripts keep the accessors of `SVGElement.prototype` for later
/// (notion.com's consent manager).
#[test]
fn svg_elements_have_their_own_dataset_accessors() {
    let mut f = fixture();
    f.run(ATTEMPT);
    f.run(
        "const svg = document.createElementNS('http://www.w3.org/2000/svg', 'path');\
         svg.getBBox; svg.setAttribute('data-a-b', '1'); svg.setAttribute('nonce', 'n');\
         const own = k => Object.getOwnPropertyDescriptor(SVGElement.prototype, k);",
    );
    check(
        &mut f,
        &[
            ("own('dataset').get.call(svg).aB", "1"),
            ("svg.dataset === svg.dataset", "true"),
            ("(svg.dataset.c = 'x', svg.getAttribute('data-c'))", "x"),
            ("own('nonce').get.call(svg)", "n"),
            (
                "(svg.autofocus = true, svg.hasAttribute('autofocus'))",
                "true",
            ),
            ("own('dataset').set", "undefined"),
        ],
    );
}

/// Members that are defined on first use are there for script that inspects
/// an object without having used one, however it got hold of the object.
#[test]
fn members_show_when_an_object_is_inspected() {
    let cases = [
        "Object.getOwnPropertyDescriptor(Object.getPrototypeOf(document.createElement('script')), 'src')",
        "Object.getOwnPropertyDescriptors(document.createElement('input').constructor.prototype).value",
        "Reflect.getOwnPropertyDescriptor(document.createElement('a').__proto__, 'href')",
        "document.createElement('div').__proto__.__proto__.hasOwnProperty('style')",
        "Object.hasOwn(document.createElement('b').__proto__.__proto__, 'classList')",
        "Object.getOwnPropertyNames(document.createTextNode('').__proto__.__proto__).includes('appendData')",
        "Object.keys(document.createElement('select').__proto__).includes('value')",
        "Reflect.ownKeys(document.body.__proto__.__proto__).includes('click')",
        "document.createElement('img').__lookupGetter__('alt')",
        "Object.getOwnPropertyDescriptor(window, 'fetch').writable",
        "window.hasOwnProperty('localStorage')",
        "Object.getPrototypeOf(document.createElement('p').__proto__) === HTMLElement.prototype",
        "document.createElement('input').__proto__.__proto__.__proto__ === Element.prototype",
        "Object.getPrototypeOf(Object.getPrototypeOf(Object.getPrototypeOf(document.body))) === Element.prototype",
        "typeof Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'onerror').set === 'function'",
        "Object.getOwnPropertyNames(SVGElement.prototype).includes('onclick')",
        "document.__proto__.__proto__.hasOwnProperty('onreadystatechange') || Document.prototype.hasOwnProperty('onreadystatechange')",
        "Object.getOwnPropertyDescriptor(XMLHttpRequest.prototype, 'onreadystatechange').get",
        "Object.getOwnPropertyDescriptor(XMLHttpRequestEventTarget.prototype, 'onload').get",
        "!HTMLElement.prototype.hasOwnProperty('onhashchange') && !Element.prototype.hasOwnProperty('onclick')",
        // A wrapped handler attribute, as ad and monitoring scripts do it.
        "(() => { const d = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'onclick'); let set = 0, hit = 0;\
           Object.defineProperty(HTMLElement.prototype, 'onclick', { ...d, set(f) { set++; d.set.call(this, f); } });\
           const b = document.createElement('button'); b.onclick = () => hit++; b.click();\
           return set === 1 && hit === 1 && typeof b.onclick === 'function'; })()",
        "Object.getPrototypeOf(window) === Window.prototype && window.__proto__ === Window.prototype",
        "Object.getOwnPropertyNames(window).includes('document') && Object.keys(window).length > 10 && Reflect.ownKeys(window).length > 10",
        "Object.getOwnPropertyDescriptors(window).document && Object.entries(window) && Object.assign({}, window)",
        "Object.defineProperty(window, 'zz', { value: 1 }) && Object.defineProperties(window, { yy: { value: 1 } }).yy === 1",
        "window.propertyIsEnumerable('zz') === false && !Object.hasOwn(window, Symbol.iterator) && window.__lookupGetter__('zz') === undefined",
        "[HTMLElement, Element, Node, Document, SVGElement].every(C => Object.getOwnPropertyNames(C.prototype).length > 10 && Object.getPrototypeOf(C.prototype))",
        // What script defines first stays.
        "(Object.defineProperty(document.body.__proto__.__proto__, 'click', { value: 7 }), document.body.style.color, document.body.click === 7)",
        // Without the member, nothing appears.
        "!document.body.__proto__.__proto__.hasOwnProperty('nonsense') && !window.hasOwnProperty('nonsense')",
    ];
    for js in cases {
        let mut f = fixture();
        assert_eq!(f.eval(&format!("String(!!({js}))")), "true", "{js}");
        assert!(f.errors().is_empty(), "{js}: {:?}", f.errors());
    }
}

/// Script that walks, compares or changes prototypes meets the interfaces of
/// Web IDL only, not the proxies Lumen has between them (expected values:
/// Chromium's).
#[test]
fn prototype_chains_are_those_of_web_idl() {
    let mut f = fixture();
    f.run(ATTEMPT);
    f.run(
        "const gp = Object.getPrototypeOf, sp = Object.setPrototypeOf, el = n => document.createElement(n);\
         const chain = o => { const s = []; while ((o = gp(o))) s.push(Object.hasOwn(o, Symbol.toStringTag) ? o[Symbol.toStringTag] : '-'); return s.join(' '); };\
         const div = el('div'), WP = gp(Window.prototype);\
         document.body.innerHTML = '<form name=named></form><p id=para></p>'; document.body.appendChild(div);",
    );
    check(
        &mut f,
        &[
            ("chain(window)", "Window WindowProperties EventTarget -"),
            (
                "chain(document)",
                "HTMLDocument Document Node EventTarget -",
            ),
            (
                "chain(el('input'))",
                "HTMLInputElement HTMLElement Element Node EventTarget -",
            ),
            (
                "chain(document.createElementNS('http://www.w3.org/2000/svg', 'svg'))",
                "SVGSVGElement SVGGraphicsElement SVGElement Element Node EventTarget -",
            ),
            (
                "[new XMLHttpRequest(), matchMedia('all'), new AbortController().signal].map(chain).join('; ')",
                "XMLHttpRequest XMLHttpRequestEventTarget EventTarget -; MediaQueryList EventTarget -; AbortSignal EventTarget -",
            ),
            (
                "[Node.prototype.__proto__ === EventTarget.prototype, Reflect.getPrototypeOf(document) === HTMLDocument.prototype, gp(Window) === EventTarget,\
                  EventTarget.prototype.isPrototypeOf(div), div instanceof EventTarget, window instanceof EventTarget].join()",
                "true,true,true,true,true,true",
            ),
            (
                "[Reflect.ownKeys(WP).map(String), WP.constructor === EventTarget, 'para' in WP, WP.para.localName, Reflect.deleteProperty(WP, 'x'),\
                  attempt(() => Object.preventExtensions(WP)).split(':')[0]].join()",
                "Symbol(Symbol.toStringTag),true,true,p,false,TypeError",
            ),
            // Setting what is there changes nothing, the global's chain is fixed.
            (
                "[window, Window.prototype, WP, EventTarget.prototype, location, document, Node.prototype].map(o => sp(o, gp(o)) === o && Reflect.setPrototypeOf(o, gp(o))).join()",
                "true,true,true,true,true,true,true",
            ),
            (
                "[window, Window.prototype, WP, EventTarget.prototype, location, Object.prototype].map(o => Reflect.setPrototypeOf(o, {})).join()",
                "false,false,false,false,false,false",
            ),
            (
                "sp(window, {})",
                "TypeError: Immutable prototype object '#<Window>' cannot have their prototype set",
            ),
            (
                "sp(Object.prototype, {})",
                "TypeError: Immutable prototype object 'Object.prototype' cannot have their prototype set",
            ),
            (
                "attempt(() => sp(HTMLElement.prototype, div)).split(':')[0]",
                "TypeError",
            ),
            // What script puts on or into the chain works as in Chrome.
            (
                "(() => { gp(Node.prototype).foo = 5; const r = [div.foo, window.foo, document.foo, 'foo' in div]; delete EventTarget.prototype.foo; return [...r, div.foo].join(); })()",
                "5,5,5,true,",
            ),
            (
                "(() => { sp(Node.prototype, Object.create(EventTarget.prototype, { mid: { value: 7 } })); const p = el('p'); let n = 0; p.onclick = () => n++; p.click();\
                  const r = [div.mid, document.mid, n, chain(p)]; sp(Node.prototype, EventTarget.prototype); p.click(); return [...r, div.mid, n].join(); })()",
                "7,7,1,HTMLParagraphElement HTMLElement Element Node - EventTarget -,,2",
            ),
            (
                "(() => { sp(document, Object.create(HTMLDocument.prototype, { mid: { value: 8 } })); const r = [document.mid, document.named === document.forms[0], document.body.localName];\
                  sp(document, HTMLDocument.prototype); return [...r, document.mid, document.named === document.forms[0]].join(); })()",
                "8,true,body,,true",
            ),
            (
                "(() => { sp(HTMLSelectElement.prototype, Object.create(HTMLElement.prototype, { mid: { value: 9 } })); const s = el('select');\
                  s.innerHTML = '<option>a</option><option selected>b</option>'; return [s.mid, s.selectedIndex, s.value, s.title === ''].join(); })()",
                "9,1,b,true",
            ),
            (
                "(() => { const seen = new Set(); let twice = 0; for (const k in div) { if (seen.has(k)) twice++; seen.add(k); }\
                  return [twice, ...['addEventListener', 'onclick', 'style', 'nodeName'].map(k => seen.has(k))].join(); })()",
                "0,true,true,true,true",
            ),
            // Not even with the builtins replaced (members in use already).
            (
                "(() => { el('i').title; el('textarea').value; const keep = [Reflect.get, Reflect.has, Object.hasOwn, Object.getPrototypeOf, Object.setPrototypeOf];\
                  Reflect.get = Reflect.has = Object.hasOwn = Object.getPrototypeOf = Object.setPrototypeOf = () => { throw Error('page'); };\
                  try { const i = el('i'), t = el('textarea'); i.onclick = null; t.value = 'v'; return [i.title, t.value, document.body.nodeName, document.named.nodeName, 'nothing' in window].join(); }\
                  finally { [Reflect.get, Reflect.has, Object.hasOwn, Object.getPrototypeOf, Object.setPrototypeOf] = keep; } })()",
                ",v,BODY,FORM,false",
            ),
        ],
    );
}

/// Platform objects have as own properties what Web IDL says, not the state
/// Lumen keeps on them, which freezing them does not touch either (expected
/// values: Chromium's).
#[test]
fn platform_objects_have_no_foreign_properties() {
    let mut f = fixture();
    f.run(ATTEMPT);
    f.run("const own = o => Reflect.ownKeys(o).map(String).join(), el = document.createElement('a');");
    check(
        &mut f,
        &[
            (
                "(() => { el.addEventListener('q', () => {}); el.onclick = () => {}; el.classList; el.style.color = 'red'; el.exp = 1; return own(el); })()",
                "exp",
            ),
            (
                "[document, new Event('x'), new XMLHttpRequest(), history, screen, crypto, performance, new Headers(), new URL('http://a/')].map(own).join(';')",
                "location;isTrusted;;;;;;;",
            ),
            (
                "[Object.getOwnPropertySymbols(window).length, typeof InternalError, Symbol.for('lumen.id') in el, Symbol.keyFor(Symbol.for('app.id'))].join()",
                "0,undefined,false,app.id",
            ),
            (
                "own(Object.assign({}, new Event('x'), el)) + ' ' + own({ ...document })",
                "isTrusted,exp location",
            ),
            (
                "(() => { const b = Object.freeze(document.createElement('b')); let n = 0; b.addEventListener('x', () => n++); b.onclick = () => n++; b.dispatchEvent(new Event('x')); b.click(); return n; })()",
                "2",
            ),
            (
                "(() => { const d = Object.getOwnPropertyDescriptor(document, 'location'); return [d.configurable, d.enumerable, typeof d.set, 'all' in Document.prototype,\
                  document.implementation.createHTMLDocument('').location].join(); })()",
                "false,true,function,true,",
            ),
            // The heap's real size.
            (
                "(() => { const m = performance.memory, used = m.usedJSHeapSize; globalThis.big = Array.from({ length: 1e5 }, (_, i) => ({ i })); const now = performance.memory;\
                  return [Object.keys(Object.getPrototypeOf(m)).join(), String(m), own(m), used > 0, m.usedJSHeapSize - used < 1e6, now.usedJSHeapSize - used >= 5e6, now.usedJSHeapSize <= now.totalJSHeapSize && now.totalJSHeapSize <= now.jsHeapSizeLimit].join('|'); })()",
                "totalJSHeapSize,usedJSHeapSize,jsHeapSizeLimit|[object MemoryInfo]||true|true|true|true",
            ),
            // The defaults of constructed events, and `click()`.
            (
                "(() => { const e = new PointerEvent('x'), m = new MouseEvent('x', { button: 2 }); return [e.pointerId, e.pointerType, e.isPrimary, e.width, e.which, m.which].join(); })()",
                "0,,false,1,1,3",
            ),
            (
                "(() => { let r; el.onclick = e => { r = [e.isTrusted, e.pointerId, e.pointerType, e.detail, e.isPrimary, e.constructor === PointerEvent].join(); }; el.click(); return r; })()",
                "false,-1,,0,false,true",
            ),
        ],
    );
}

/// The attributes Web IDL gives the members of interfaces, as script that
/// copies, patches or lists them sees them (expected values: Chromium's).
#[test]
fn members_are_listed_like_in_chrome() {
    let mut f = fixture();
    f.run(ATTEMPT);
    f.run("const flags = (o, k) => { const d = Object.getOwnPropertyDescriptor(o, k); return (d.get ? 'g' : '') + (d.set ? 's' : '') + (d.enumerable ? 'E' : '') + (d.configurable ? 'C' : '') + (d.writable ? 'W' : ''); };");
    f.run("const all = Object.getOwnPropertyNames(window);");
    check(
        &mut f,
        &[
            ("['XMLHttpRequest', 'Worker', 'HTMLDivElement', 'Image', 'fetch', 'performance'].every(k => all.includes(k))", "true"),
            ("flags(window, 'HTMLDivElement') + ' ' + flags(window, 'XMLHttpRequest')", "CW CW"),
            ("[flags(window, 'fetch'), flags(window, 'matchMedia'), flags(window, 'navigator'), flags(window, 'performance')].join()", "ECW,ECW,gEC,gsEC"),
            ("[flags(Node.prototype, 'appendChild'), flags(Element.prototype, 'setAttribute'), flags(XMLHttpRequest.prototype, 'open'), flags(Event.prototype, 'type')].join()", "ECW,ECW,ECW,gEC"),
            ("[flags(Node.prototype, 'constructor'), flags(Node, 'ELEMENT_NODE'), flags(XMLHttpRequest.prototype, 'DONE'), flags(NodeList.prototype, Symbol.iterator)].join()", "CW,E,E,CW"),
            ("[flags(Date.prototype, 'toLocaleString'), flags(String.prototype, 'localeCompare')].join()", "CW,CW"),
            ("(() => { window.performance = 1; const r = performance; delete window.performance; return r; })()", "1"),
            ("[screen instanceof EventTarget, Object.getPrototypeOf(Attr) === Node, Object.getPrototypeOf(TouchEvent.prototype) === UIEvent.prototype, Object.getPrototypeOf(RTCTrackEvent) === Event].join()", "true,true,true,true"),
        ],
    );
    // An attribute node answers what Node's members ask.
    f.run("const el = document.createElement('p'); el.setAttribute('a', '1'); const at = el.getAttributeNode('a');");
    check(
        &mut f,
        &[
            ("[at instanceof Node, at.parentNode, at.childNodes.length, at.nodeType, at.isConnected, at.cloneNode().value, at.isEqualNode(at.cloneNode())].join()", "true,,0,2,false,1,true"),
            ("(() => { const c = new VTTCue(0, 1, 'x'); c.line = 3; return ['text' in VTTCue.prototype, Object.keys(c).length, c.text, c.line].join(); })()", "true,0,x,3"),
            ("(() => { const t = new TouchEvent('touchstart', { ctrlKey: true }); return ['touches' in TouchEvent.prototype, t.touches.length, t.ctrlKey].join(); })()", "true,0,true"),
        ],
    );
}
