//! Site-compat (2026-12-09) script APIs: custom elements, Shadow DOM,
//! CSSOM, import maps, Intl, observers and animations.

mod support;

use std::cell::RefCell;
use std::rc::Rc;

use lumen_common::fakes::MapFetcher;
use support::*;

fn logs(f: &Fixture) -> Vec<String> {
    f.host.borrow().logs()
}

#[test]
fn custom_element_lifecycle_and_upgrades() {
    let mut f = fixture();
    f.run(
        r#"
        const log = m => console.log(m);
        document.getElementById('a').innerHTML = '<x-late id=late v=1></x-late>';
        class XBox extends HTMLElement {
          static get observedAttributes() { return ['v']; }
          constructor() { super(); log('ctor ' + (this instanceof XBox)); }
          connectedCallback() { log('connected ' + this.id); }
          disconnectedCallback() { log('disconnected ' + this.id); }
          attributeChangedCallback(n, o, v) { log(`attr ${n} ${o} ${v}`); }
        }
        customElements.whenDefined('x-late').then(C => log('defined ' + (C === customElements.get('x-late'))));
        customElements.define('x-late', XBox);
        log('upgraded ' + (document.getElementById('late') instanceof XBox));
        class XNew extends HTMLElement { connectedCallback() { log('new connected'); } }
        customElements.define('x-new', XNew);
        const n = document.createElement('x-new');
        log('created ' + (n instanceof XNew) + ' ' + n.localName);
        document.body.appendChild(n);
        const m = new XNew();
        log('ctor-made ' + m.tagName);
        document.getElementById('late').setAttribute('v', '2');
        document.getElementById('late').setAttribute('w', '3');
        document.getElementById('late').remove();
        try { customElements.define('x-new', class extends HTMLElement {}); } catch (e) { log(e.name); }
        try { customElements.define('nohyphen', class extends HTMLElement {}); } catch (e) { log(e.name); }
        try { new HTMLElement(); } catch (e) { log(e.name); }
        log(customElements.getName(XNew));
        "#,
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(
        logs(&f),
        [
            "ctor true",
            "attr v null 1",
            "connected late",
            "upgraded true",
            "created true x-new",
            "new connected",
            "ctor-made X-NEW",
            "attr v 1 2",
            "disconnected late",
            "NotSupportedError",
            "SyntaxError",
            "TypeError",
            "x-new",
            "defined true",
        ]
    );
    let host = f.host.borrow();
    let n = host.doc.elements_by_tag("x-new").next().unwrap();
    let state = host.doc.element(n).unwrap().state;
    assert!(state.contains(lumen_common::dom::ElementState::DEFINED));
}

#[test]
fn shadow_roots_slots_and_event_retargeting() {
    let mut f = fixture();
    f.run(
        r#"
        const log = m => console.log(m);
        const host = document.getElementById('a');
        const root = host.attachShadow({ mode: 'open' });
        log(root === host.shadowRoot && root.mode === 'open' && root.host === host);
        root.innerHTML = '<span id=in>inner</span><slot id=s></slot>';
        log(root.querySelector('#in').textContent + ' ' + (document.querySelector('#in') === null));
        log(root.getElementById('in').getRootNode() === root);
        log(root.getElementById('in').getRootNode({ composed: true }) === document);
        const slot = root.getElementById('s');
        log(slot.assignedNodes().map(n => n.id).join(','));
        log(document.getElementById('b').assignedSlot === slot);
        slot.addEventListener('slotchange', () => log('slotchange'));
        host.appendChild(document.createElement('i'));
        const inner = root.getElementById('in');
        inner.addEventListener('click', e => log('inner target ' + e.target.id));
        host.addEventListener('click', e => log('host target ' + e.target.id));
        document.body.addEventListener('click', e => log('body target ' + e.target.id));
        inner.dispatchEvent(new MouseEvent('click', { bubbles: true, composed: true }));
        inner.dispatchEvent(new Event('click', { bubbles: true }));
        try { host.attachShadow({ mode: 'open' }); } catch (e) { log(e.name); }
        const closed = document.getElementById('c').attachShadow({ mode: 'closed' });
        log(document.getElementById('c').shadowRoot === null && closed.mode === 'closed');
        "#,
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(
        logs(&f),
        [
            "true",
            "inner true",
            "true",
            "true",
            "b",
            "true",
            "inner target in",
            "host target a",
            "body target a",
            "inner target in",
            "NotSupportedError",
            "true",
            "slotchange",
        ]
    );
}

#[test]
fn cssom_rules_and_constructed_sheets() {
    let mut f = fixture();
    f.run(
        r#"
        const log = m => console.log(m);
        const st = document.createElement('style');
        st.textContent = '/* c */ a { color: red; } @media (min-width: 10px) { b { margin: 0 } } @keyframes k { from { opacity: 0 } to { opacity: 1 } }';
        log(st.sheet === null);
        document.head.appendChild(st);
        const sh = st.sheet;
        log(sh.cssRules.length + ' ' + sh.cssRules[0].selectorText + ' ' + sh.cssRules[0].style.color);
        log(sh.cssRules[1].media.mediaText + ' ' + sh.cssRules[1].cssRules[0].cssText);
        log(sh.cssRules[2].name + ' ' + sh.cssRules[2].cssRules.length);
        sh.insertRule('.x { top: 1px }', 1);
        sh.deleteRule(0);
        log([...sh.cssRules].map(r => r.type).join(','));
        try { sh.insertRule('}{', 0); } catch (e) { log(e.name); }
        log(document.styleSheets.length + ' ' + (document.styleSheets[0] === sh));
        const c = new CSSStyleSheet();
        c.replaceSync('p { color: blue }');
        document.adoptedStyleSheets = [c];
        document.adoptedStyleSheets.push(new CSSStyleSheet());
        log(document.adoptedStyleSheets.length + ' ' + c.cssRules[0].cssText);
        try { sh.replaceSync(''); } catch (e) { log(e.name); }
        try { document.adoptedStyleSheets = [sh]; } catch (e) { log(e.name); }
        const el = document.getElementById('b');
        el.style = 'color: green; margin-top: 2px';
        log(el.style.color + ' ' + el.getAttribute('style'));
        "#,
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(
        logs(&f),
        [
            "true",
            "3 a red",
            "(min-width: 10px) b { margin: 0px; }",
            "k 2",
            "1,4,7",
            "SyntaxError",
            "1 true",
            "2 p { color: blue; }",
            "NotAllowedError",
            "NotAllowedError",
            "green color: green; margin-top: 2px;",
        ]
    );
    let host = f.host.borrow();
    assert!(
        host.sheet_overrides
            .iter()
            .any(|(_, css)| css.contains(".x { top: 1px; }") && !css.contains("a {")),
        "{:?}",
        host.sheet_overrides
    );
    assert!(
        host.constructed_sheets
            .iter()
            .any(|(_, css)| css == "p { color: blue; }")
    );
    assert_eq!(
        host.adopted_sheets.last().map(|(s, ids)| (*s, ids.len())),
        Some((lumen_common::dom::NodeId::ROOT, 2))
    );
}

/// `CSS.registerProperty` validates like Chrome and hands the page every
/// registration as `@property` rules in the reserved constructed sheet 0.
#[test]
fn register_property_feeds_the_registration_sheet() {
    let mut f = fixture();
    f.run(
        r#"
        const log = m => console.log(m);
        const t = d => { try { CSS.registerProperty(d); return 'ok'; } catch (e) { return e.name; } };
        log([
          t({ name: '--unit', syntax: '<length>', inherits: true, initialValue: '0px' }),
          t({ name: '--unit', syntax: '<length>', inherits: true, initialValue: '0px' }),
          t({ name: 'nope', inherits: false }),
          t({ name: '--x', syntax: '<length>', inherits: false }),
          t({ name: '--x', syntax: '<length>', inherits: false, initialValue: '1em' }),
          t({ name: '--x', syntax: 'length', inherits: false, initialValue: 'length' }),
          t({ name: '--y', syntax: '<foo>', inherits: false, initialValue: '1' }),
          t({ name: '--z', inherits: false }),
          t({ name: '--w', syntax: '<color> | auto', inherits: false, initialValue: 'red' }),
          t({ name: '--v' }),
        ].join(' '));
        "#,
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(
        logs(&f),
        [
            "ok InvalidModificationError SyntaxError SyntaxError SyntaxError ok SyntaxError ok ok TypeError"
        ]
    );
    let host = f.host.borrow();
    let (id, css) = host.constructed_sheets.last().unwrap();
    assert_eq!(*id, 0);
    assert_eq!(
        css,
        "@property --unit { syntax: \"<length>\"; inherits: true; initial-value: 0px; }\n\
         @property --x { syntax: \"length\"; inherits: false; initial-value: length; }\n\
         @property --z { syntax: \"*\"; inherits: false; }\n\
         @property --w { syntax: \"<color> | auto\"; inherits: false; initial-value: red; }"
    );
}

/// A removed frame takes its WebAssembly memories along: the parent's views
/// of them are detached, not left on freed bytes.
#[test]
fn wasm_memory_of_a_removed_frame_is_detached() {
    use lumen_common::Url;
    use lumen_common::script::FrameInfo;
    let url = "https://example.com/child.html";
    let parent_doc = lumen_common::fakes::DocBuilder::new(DOC_URL)
        .open("html", &[])
        .open("body", &[])
        .open("iframe", &[("id", "f"), ("src", "child.html")])
        .close()
        .close()
        .finish();
    let child_doc = lumen_common::fakes::DocBuilder::new(url)
        .open("html", &[])
        .close()
        .finish();
    let engine = lumen_script::ScriptEngine::new();
    let mut f = fixture_with(&engine, parent_doc, MapFetcher::new());
    let iframe = f.host.borrow().doc.element_by_id("f").unwrap();
    f.host.borrow_mut().frames.push(FrameInfo {
        element: iframe,
        name: String::new(),
        url: Url::parse(url).unwrap(),
        origin: "https://example.com".to_owned(),
        same_origin: true,
        loaded: true,
    });
    let host = Rc::new(RefCell::new(TestHost::new(child_doc)));
    let realms = f.ctx.child_realms().expect("realms");
    let child = realms
        .create(iframe, "https://example.com", "", host, &f.services)
        .expect("same-runtime child realm");
    assert_eq!(
        f.eval(
            "(() => { const W = document.getElementById('f').contentWindow.WebAssembly; \
             globalThis.view = new Uint8Array(new W.Memory({ initial: 1 }).buffer); \
             view[9] = 7; return view.length + ' ' + view[9]; })()"
        ),
        "65536 7"
    );
    drop(child);
    assert_eq!(f.eval("view.length + ' ' + view[9]"), "0 undefined");
}

#[test]
fn same_origin_frame_realms_share_objects_and_adopt_nodes() {
    use lumen_common::Url;
    use lumen_common::script::FrameInfo;
    let parent_doc = lumen_common::fakes::DocBuilder::new(DOC_URL)
        .open("html", &[])
        .open("body", &[])
        .open("iframe", &[("id", "f"), ("src", "child.html")])
        .close()
        .close()
        .finish();
    let child_doc = lumen_common::fakes::DocBuilder::new("https://example.com/child.html")
        .open("html", &[])
        .open("body", &[])
        .text("child")
        .close()
        .close()
        .finish();
    let mut f = fixture_with(
        &lumen_script::ScriptEngine::new(),
        parent_doc,
        MapFetcher::new(),
    );
    let iframe = f.host.borrow().doc.element_by_id("f").unwrap();
    f.host.borrow_mut().frames.push(FrameInfo {
        element: iframe,
        name: String::new(),
        url: Url::parse("https://example.com/child.html").unwrap(),
        origin: "https://example.com".to_owned(),
        same_origin: true,
        loaded: true,
    });
    let child_host = Rc::new(RefCell::new(TestHost::new(child_doc)));
    let mut child = f
        .ctx
        .child_realms()
        .and_then(|r| {
            r.create(
                iframe,
                "https://example.com",
                "",
                child_host.clone(),
                &f.services,
            )
        })
        .expect("same-runtime child realm");
    child.run_classic(
        "var __childMark = 1; function __childFn() {}",
        &Url::parse("https://example.com/child.html").unwrap(),
        None,
    );

    assert_eq!(
        f.eval("document.getElementById('f').contentDocument.body.textContent"),
        "child"
    );
    assert_eq!(
        f.eval(
            "document.getElementById('f').contentDocument === \
             document.getElementById('f').contentWindow.document"
        ),
        "true"
    );
    assert_eq!(
        f.eval(
            "(() => { const d = document.getElementById('f').contentWindow.document; \
             const el = document.createElement('span'); el.textContent = 'X'; \
             d.body.appendChild(el); \
             return (d.body.lastChild === el) + ':' + el.textContent + ':' + document.body.children.length; })()"
        ),
        "true:X:1"
    );
    assert_eq!(
        f.eval(
            "(() => { const w = document.getElementById('f').contentWindow; \
             try { w.document; return 'open'; } catch (e) { return e.name; } })()"
        ),
        "open"
    );
    // `contentWindow` is the child's global itself (a fresh frame's globals
    // are how bot-detection scripts fingerprint a realm), one object on both
    // sides.
    assert_eq!(
        f.eval(
            "(() => { const w = document.getElementById('f').contentWindow; \
             const names = Object.getOwnPropertyNames(w); \
             return [names.includes('__childMark'), names.includes('__childFn'), names.includes('document'), \
               names.includes('window'), ('document' in w), \
               typeof Object.getOwnPropertyDescriptor(w, 'document').get, \
               w.eval('window') === w, w.parent === window, frames[0] === w].join(' '); })()"
        ),
        "true true true true true function true true true"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn cross_origin_frame_window_is_limited() {
    use lumen_common::Url;
    use lumen_common::script::FrameInfo;
    let parent_doc = lumen_common::fakes::DocBuilder::new(DOC_URL)
        .open("html", &[])
        .open("body", &[])
        .open("iframe", &[("id", "f"), ("src", "https://other.example/x")])
        .close()
        .close()
        .finish();
    let mut f = fixture_with(
        &lumen_script::ScriptEngine::new(),
        parent_doc,
        MapFetcher::new(),
    );
    let iframe = f.host.borrow().doc.element_by_id("f").unwrap();
    f.host.borrow_mut().frames.push(FrameInfo {
        element: iframe,
        name: "other".to_owned(),
        url: Url::parse("https://other.example/x").unwrap(),
        origin: "https://other.example".to_owned(),
        same_origin: false,
        loaded: true,
    });
    assert_eq!(
        f.eval(
            "(() => { const w = document.getElementById('f').contentWindow; \
             try { w.document; return 'open'; } catch (e) { return e.name; } })()"
        ),
        "SecurityError"
    );
    assert_eq!(
        f.eval("document.getElementById('f').contentDocument"),
        "null"
    );
    assert_eq!(f.eval("window.frames.length + ':' + window.length"), "1:1");
    assert_eq!(
        f.eval("window.frames['other'] === window.frames[0]"),
        "true"
    );
    // Cross-origin WindowProxy: `Object.getOwnPropertyNames` works and lists
    // exactly the cross-origin accessible members; anything else throws.
    assert_eq!(
        f.eval("Object.getOwnPropertyNames(document.getElementById('f').contentWindow).join(',')"),
        "window,self,location,closed,frames,length,top,opener,parent,blur,close,focus,postMessage,then"
    );
    assert_eq!(
        f.eval("Reflect.ownKeys(document.getElementById('f').contentWindow).length"),
        "17"
    );
    assert_eq!(
        f.eval(
            "(() => { const w = document.getElementById('f').contentWindow; \
             return ['window' in w, Object.prototype.hasOwnProperty.call(w, 'window'), \
               (() => { try { Object.prototype.hasOwnProperty.call(w, 'document'); return 'open'; } catch (e) { return e.name; } })()].join(' '); })()"
        ),
        "true true SecurityError"
    );
    // Members outside the cross-origin set and the Location's readable
    // parts throw (Google's IMA SDK probes `location.href` and `w.foo` in a
    // `try` to find same-origin ancestors); `href` can still be set.
    assert_eq!(
        f.eval(
            "(() => { const w = document.getElementById('f').contentWindow; \
             const t = g => { try { g(); return 'open'; } catch (e) { return e.name; } }; \
             return [t(() => w.foo), t(() => w.location.href), t(() => w.location.host), \
               t(() => { w.location.href = 'https://other.example/y'; }), typeof w.then].join(' '); })()"
        ),
        "SecurityError SecurityError SecurityError open undefined"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn intl_resize_observer_animate_and_frames() {
    let mut f = fixture();
    f.run(
        r#"
        const log = m => console.log(m);
        void document.body.style; // the `dom` chunk installs the locale built-ins
        log(new Intl.NumberFormat('en-US').format(1234567.891));
        log(new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD' }).format(-12.5));
        log(new Intl.NumberFormat('en', { style: 'percent' }).format(0.256));
        log(new Intl.NumberFormat('en', { notation: 'compact' }).format(1530));
        log(new Intl.DateTimeFormat('en-US', { timeZone: 'UTC' }).format(new Date(Date.UTC(2024, 0, 5))));
        log(new Intl.DateTimeFormat('en-US', { timeZone: 'UTC', dateStyle: 'long' }).format(new Date(Date.UTC(2024, 0, 5))));
        log(new Intl.PluralRules('en-US').select(1) + ' ' + new Intl.PluralRules('en-US', { type: 'ordinal' }).select(22));
        log(new Intl.RelativeTimeFormat('en', { numeric: 'auto' }).format(-1, 'day') + ' / ' + new Intl.RelativeTimeFormat('en').format(3, 'hours'));
        log(new Intl.ListFormat('en', { type: 'conjunction' }).format(['a', 'b', 'c']));
        log(['b', 'a', 'C'].sort(new Intl.Collator('en').compare).join(''));
        log(Intl.DateTimeFormat().resolvedOptions().locale + ' ' + Intl.NumberFormat.supportedLocalesOf(['en-GB', 'de']).join());
        log(new Intl.Locale('en-Latn-US').language + ' ' + [...new Intl.Segmenter('en', { granularity: 'word' }).segment('hi there')].filter(s => s.isWordLike).length);
        log((1234.5).toLocaleString() + ' ' + (1234.5).toLocaleString('en-US', { maximumFractionDigits: 0 }));
        log(typeof ResizeObserver + ' ' + typeof IntersectionObserver);
        const a = document.getElementById('b').animate([{ opacity: 0 }, { opacity: 1 }], { duration: 0, fill: 'forwards' });
        a.finished.then(() => log('finished ' + a.playState + ' ' + document.getElementById('b').style.opacity));
        const fr = document.createElement('iframe');
        document.body.appendChild(fr);
        log(fr.contentWindow.eval('1 + 1') + ' ' + (fr.contentWindow.parent === window) + ' ' + typeof fr.contentDocument.body);
        log(HTMLScriptElement.supports('importmap'));
        "#,
    );
    f.ctx
        .run_pending(std::time::Instant::now() + std::time::Duration::from_millis(50));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(
        logs(&f),
        [
            "1,234,567.891",
            "-$12.50",
            "26%",
            "1.5K",
            "1/5/2024",
            "January 5, 2024",
            "one two",
            "yesterday / in 3 hours",
            "a, b, and c",
            "abC",
            "en-US en-GB,de",
            "en 2",
            "1,234.5 1,235",
            "function function",
            "2 true object",
            "true",
            "finished finished 1",
        ]
    );
}

/// A finished `fill: forwards` animation keeps its end value over later
/// inline-style writes (Framer Motion re-renders `opacity: 0` after its
/// fade-in finished); cancelling it brings the page's value back.
#[test]
fn filled_animation_outlives_inline_writes() {
    let mut f = fixture();
    f.run(
        r#"
        const b = document.getElementById('b');
        b.style.opacity = '0';
        const a = b.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 0, fill: 'both' });
        a.finished.then(() => {
          b.style.opacity = '0';
          b.style.transform = 'none';
          console.log(b.style.opacity + ' ' + b.style.transform);
          a.cancel();
          console.log(b.style.opacity + ' ' + b.style.transform);
        });
        const c = document.createElement('div');
        document.body.append(c);
        const a2 = c.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 0, fill: 'forwards' });
        a2.finished.then(() => {
          c.style.opacity = '1';
          a2.cancel();
          console.log('committed ' + c.style.opacity);
        });
        "#,
    );
    f.ctx
        .run_pending(std::time::Instant::now() + std::time::Duration::from_millis(50));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(logs(&f), ["1 none", "0 none", "committed 1"]);
}

#[test]
fn navigator_user_agent_follows_the_site_intervention() {
    let mut f = fixture();
    assert!(f.eval("navigator.userAgent").contains("Lumen/"));
    let google = lumen_common::fakes::DocBuilder::new("https://www.google.com/")
        .open("html", &[])
        .close()
        .finish();
    let mut g = fixture_with(
        &lumen_script::ScriptEngine::new(),
        google,
        lumen_common::fakes::MapFetcher::new(),
    );
    let ua = g.eval("navigator.userAgent");
    assert_eq!(
        ua,
        lumen_common::net::user_agent_for(
            &lumen_common::Url::parse("https://www.google.com/").unwrap()
        )
    );
    assert!(ua.contains("Chrome/"));
    assert_eq!(g.eval("navigator.appVersion"), &ua[8..]);
}

/// Popover API: state behind `:popover-open`, toggle events, the auto stack
/// and `checkVisibility` (GitHub's tooltips and menus call these).
#[test]
fn popovers_toggle_state_and_events() {
    let mut f = fixture();
    f.run(
        r#"
        const log = m => console.log(String(m));
        const a = document.getElementById('a');
        a.innerHTML = '<div id=p1 popover>one</div><div id=p2 popover>two</div><div id=m popover=manual>m</div><span id=plain></span><button id=inv popovertarget=p2>i</button>';
        const [p1, p2, m] = ['p1', 'p2', 'm'].map(id => document.getElementById(id));
        p1.addEventListener('beforetoggle', e => log(`before ${e.oldState}>${e.newState}`));
        p1.addEventListener('toggle', e => log(`toggle ${e.newState} ${e instanceof ToggleEvent}`));
        p1.showPopover();
        p2.showPopover();
        m.showPopover();
        log(p2.togglePopover() + ' ' + p2.togglePopover({ force: true }));
        m.hidePopover();
        try { document.getElementById('plain').showPopover(); } catch (e) { log(e.name); }
        log(typeof a.checkVisibility + ' ' + a.checkVisibility());
        const inv = document.getElementById('inv');
        log((inv.popoverTargetElement === p2) + ' ' + inv.popoverTargetAction);
        log(typeof CDATASection + ' ' + typeof ProcessingInstruction + ' ' + (CDATASection.prototype instanceof Text));
        "#,
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    while let Some(due) = f.ctx.next_wakeup() {
        f.ctx.run_pending(due);
    }
    let open = |id: &str| {
        let host = f.host.borrow();
        let el = host.doc.element_by_id(id).unwrap();
        host.doc
            .element_state(el)
            .contains(lumen_common::dom::ElementState::POPOVER_OPEN)
    };
    // Showing the auto `p2` closed the auto `p1`; the manual one was hidden.
    assert_eq!([open("p1"), open("p2"), open("m")], [false, true, false]);
    assert_eq!(
        logs(&f),
        [
            "before closed>open",
            "before open>closed",
            "false true",
            "NotSupportedError",
            "function true",
            "true toggle",
            "function function true",
            // Opened and closed in one task: one event.
            "toggle closed true",
        ]
    );
}

/// Appending a `<template>`'s `content` moves the content (Polymer moves
/// nested template content into its own fragment before stamping), and
/// importing it clones comments too.
#[test]
fn template_content_moves_and_clones_like_a_fragment() {
    let mut f = fixture();
    f.run(
        r#"
        const t = document.createElement('template');
        t.content.appendChild(document.createComment('y'));
        t.content.appendChild(document.createElement('i'));
        const copy = document.importNode(t.content, true);
        console.log([...copy.childNodes].map(n => n.nodeType).join());
        const outer = document.createDocumentFragment();
        outer.appendChild(t.content);
        console.log(outer.childNodes.length + ' ' + t.content.childNodes.length + ' ' + (outer.firstChild.nodeType));
        "#,
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(logs(&f), ["8,1", "2 0 8"]);
}

/// A `<style>` in a `createHTMLDocument()` document has a sheet (Google's
/// CSS sanitizer inserts and reads back rules through one); a detached
/// `<style>` has none.
#[test]
fn style_sheets_in_created_documents() {
    let mut f = fixture();
    f.run(
        r#"
        const d = document.implementation.createHTMLDocument('');
        const s = d.createElement('style');
        d.head.appendChild(s);
        const sheet = s.sheet;
        sheet.insertRule('.x { color: red }', 0);
        console.log(sheet.cssRules.length + ' ' + (sheet.cssRules[0] instanceof CSSStyleRule) + ' ' + (document.createElement('style').sheet));
        "#,
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(logs(&f), ["1 true null"]);
}

/// `composedPath()` is the full propagation path (every node, whether or not
/// it has a listener), and a closed shadow tree's nodes are visible only to
/// listeners inside it. Chromium reference: span in a closed root under a
/// div, listener on the root, host and window.
#[test]
fn composed_path_full_and_closed_shadow() {
    let mut f = fixture();
    f.run(
        r#"
        const log = m => console.log(m);
        const nm = e => e.composedPath().map(n => n === window ? 'window' : n.nodeName).join(',');
        // No listener on p or div: the path must still contain them.
        document.body.addEventListener('x', e => log('light ' + nm(e)));
        document.getElementById('b').dispatchEvent(new Event('x', { bubbles: true }));
        const host = document.getElementById('c');
        const root = host.attachShadow({ mode: 'closed' });
        const inner = document.createElement('b');
        root.appendChild(inner);
        root.addEventListener('x', e => log('in ' + nm(e)));
        host.addEventListener('x', e => log('host ' + nm(e)));
        window.addEventListener('x', e => log('win ' + nm(e)));
        inner.dispatchEvent(new Event('x', { bubbles: true, composed: true }));
        "#,
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(
        logs(&f),
        [
            "light P,DIV,BODY,HTML,#document,window",
            "in B,#document-fragment,SPAN,BODY,HTML,#document,window",
            "host SPAN,BODY,HTML,#document,window",
            "light SPAN,BODY,HTML,#document,window",
            "win SPAN,BODY,HTML,#document,window",
        ]
    );
}

/// Moving a connected custom element fires disconnected → connected (both
/// see `isConnected` true, as in Chromium); reconnecting a detached one
/// fires only connected.
#[test]
fn custom_element_move_fires_disconnected_connected() {
    let mut f = fixture();
    f.run(
        r#"
        const seen = [];
        class XMove extends HTMLElement {
          connectedCallback() { seen.push('c' + this.isConnected); }
          disconnectedCallback() { seen.push('d' + this.isConnected); }
        }
        customElements.define('x-move', XMove);
        const el = document.createElement('x-move');
        document.body.appendChild(el);
        const o = document.getElementById('a');
        o.appendChild(el);
        el.remove();
        const detached = document.createElement('div');
        detached.appendChild(el);
        document.body.appendChild(detached);
        el.remove();
        console.log(seen.join(','));
        "#,
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(logs(&f), ["ctrue,dtrue,ctrue,dfalse,ctrue,dfalse"]);
}

/// DOM cloning/parsing run custom element constructors immediately
/// (detached): `importNode(template.content)`, `cloneNode`, and `innerHTML`
/// with the definition already registered. The template's own contents stay
/// inert until cloned, and connectedCallback waits for insertion.
#[test]
fn cloned_and_parsed_custom_elements_upgrade_immediately() {
    let mut f = fixture();
    f.run(
        r#"
        const out = [];
        customElements.define('x-cl', class extends HTMLElement {
          constructor() { super(); out.push('ctor:' + (this.id || '-')); }
          connectedCallback() { out.push('conn:' + (this.id || '-')); }
        });
        const t = document.createElement('template');
        t.innerHTML = '<div><x-cl id="c"></x-cl></div>';
        out.push('inner');
        const imp = document.importNode(t.content, true);
        const el = imp.firstChild.firstChild;
        out.push('import:' + (el instanceof customElements.get('x-cl')) + ':' + el.isConnected);
        const d = document.createElement('div');
        d.innerHTML = '<x-cl id="e"></x-cl>';
        out.push('ih:' + (d.firstChild instanceof customElements.get('x-cl')));
        document.body.appendChild(imp);
        out.push('app:' + el.isConnected);
        console.log(out.join(','));
        "#,
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(
        logs(&f),
        ["inner,ctor:c,import:true:false,ctor:e,ih:true,conn:c,app:true"]
    );
}

/// A frame realm's `window.name` starts as its `<iframe name>` (set by the
/// page before any script runs) and stays writable.
#[test]
fn frame_window_name_comes_from_host() {
    let mut f = fixture();
    f.ctx.set_frame_info("https://parent.test", false);
    f.ctx.set_window_name("c-abc");
    assert_eq!(f.eval("window.name"), "c-abc");
    f.run("window.name = 'renamed'");
    assert_eq!(f.eval("self.name"), "renamed");
}

/// `getAnimations()` on a shadow root lists its subtree's animations
/// (Cloudflare's number widgets); the document's skips shadow trees.
#[test]
fn shadow_root_get_animations() {
    let mut f = fixture();
    f.run(
        "const h = document.createElement('div'); document.body.appendChild(h);
         const r = h.attachShadow({ mode: 'open' });
         const s = document.createElement('span'); r.appendChild(s);
         s.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 10000 });
         console.log([r.getAnimations().length, document.getAnimations().length].join());",
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(logs(&f), ["1,0"]);
}
