//! P2-Script acceptance tests (PLAN.md §8.4) against test-local fakes.

mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::Url;
use lumen_common::dom::{DomChange, NodeId};
use lumen_common::fakes::MapFetcher;
use lumen_common::geom::{Point, Size};
use lumen_common::msg::{
    ConsoleLevel, DialogKind, Disposition, EngineEvent, Modifiers, MouseButton,
};
use lumen_common::net::{Credentials, Method, Response, Tainting};
use lumen_common::script::{
    DomEvent, ElementScroll, EventDetail, EventTarget, MouseDetail, ScriptHost, ScrollAlignment,
};
use lumen_script::{ScriptEngine, ScriptLimits};
use support::*;

fn click(_target: NodeId) -> DomEvent {
    DomEvent {
        event_type: "click",
        bubbles: true,
        cancelable: true,
        detail: EventDetail::Mouse(MouseDetail {
            pos: Point::new(15.0, 25.0),
            button: MouseButton::Left,
            buttons: 0,
            modifiers: Modifiers::default(),
            related: None,
            click_count: 1,
            movement: lumen_common::geom::Point::ZERO,
        }),
    }
}

fn id_of(f: &Fixture, id: &str) -> NodeId {
    f.host.borrow().doc.element_by_id(id).unwrap()
}

#[test]
fn prelude_loads_without_errors() {
    let mut f = fixture();
    assert_eq!(f.eval("typeof document.body"), "object");
    assert_eq!(f.eval("document.body.tagName"), "BODY");
    assert_eq!(f.eval("window === globalThis && self === window"), "true");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn document_all_is_an_htmldda_object() {
    let mut f = fixture();
    // Annex B [[IsHTMLDDA]]: typeof "undefined", loosely equal to null, but a
    // distinct falsy object. Library code (`v !== document.all`) relies on the
    // distinctness to keep `undefined` values.
    assert_eq!(f.eval("typeof document.all"), "undefined");
    assert_eq!(f.eval("document.all === undefined"), "false");
    assert_eq!(f.eval("document.all == null"), "true");
    assert_eq!(f.eval("!!document.all"), "false");
    assert_eq!(f.eval("document.all.length > 0"), "true");
    assert_eq!(
        f.eval("(function (v) { return !v && v !== document.all ? 'preserved' : 'replaced'; })(undefined)"),
        "preserved"
    );
}

#[test]
fn fullscreen_api_tracks_the_element_and_fires_changes() {
    let mut f = fixture();
    f.run(
        "window.said = []; const a = document.getElementById('a');
         for (const type of ['fullscreenchange', 'fullscreenerror'])
           document.addEventListener(type, e => said.push([type, e.target.id, e.isTrusted, document.fullscreenElement?.id].join(' ')));
         window.ask = () => a.requestFullscreen().then(() => said.push('resolved'), e => said.push(e.name + ': ' + e.message));
         window.told = () => said.splice(0).join();",
    );
    assert_eq!(f.eval("document.fullscreenEnabled"), "true");
    f.run("ask()");
    f.ctx.run_pending(Instant::now());
    f.ctx.run_pending(Instant::now());
    assert_eq!(
        f.eval("told()"),
        "TypeError: Permissions check failed,fullscreenerror a true "
    );
    let a = f.host.borrow().doc.element_by_id("a").expect("a");
    let press = DomEvent {
        event_type: "mousedown",
        ..click(a)
    };
    f.ctx.dispatch_event(EventTarget::Node(a), &press);
    // The page waits for the browser.
    f.host.borrow_mut().fullscreen_waits = true;
    f.run("ask()");
    assert_eq!(f.eval("told() + document.fullscreenElement"), "null");
    f.ctx.fullscreen(true, None);
    assert_eq!(f.eval("told()"), "fullscreenchange a true a,resolved");
    f.run("document.exitFullscreen().then(() => said.push('left'))");
    assert_eq!(f.eval("told()"), "");
    f.ctx.fullscreen(false, None);
    assert_eq!(f.eval("told()"), "fullscreenchange a true ,left");
    // Something in a frame has it.
    f.ctx.fullscreen(true, Some(a));
    assert_eq!(f.eval("told()"), "fullscreenchange a true a");
    f.ctx.fullscreen(false, None);
    f.run("told(); ask()");
    f.ctx.fullscreen(false, None);
    assert_eq!(f.eval("told()"), "TypeError: Permissions check failed");
}

#[test]
fn create_append_remove_is_recorded() {
    let mut f = fixture();
    f.host.borrow_mut().doc.take_changes();
    f.run(
        "const d = document.createElement('section'); d.id = 'new'; d.textContent = 'hi';
         document.body.appendChild(d);
         document.getElementById('c').remove();",
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    let mut host = f.host.borrow_mut();
    let new = host.doc.element_by_id("new").expect("inserted");
    assert_eq!(host.doc.text_content(new), "hi");
    assert!(host.doc.element_by_id("c").is_none());
    let body = host.doc.body().unwrap();
    let log = host.doc.take_changes();
    let children = log
        .changes
        .iter()
        .filter(|c| **c == DomChange::Children { parent: body })
        .count();
    assert_eq!(children, 2, "{:?}", log.changes);
}

#[test]
fn text_classlist_attributes_and_style() {
    let mut f = fixture();
    f.run(
        "const a = document.getElementById('a');
         a.classList.add('y'); a.classList.remove('x'); a.classList.toggle('z');
         a.setAttribute('data-k', 'v');
         a.style.color = 'red'; a.style.setProperty('margin-top', '4px', 'important');
         document.getElementById('b').textContent = 'bye';",
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    {
        let host = f.host.borrow();
        let a = host
            .doc
            .element(host.doc.element_by_id("a").unwrap())
            .unwrap();
        assert_eq!(a.attr("class"), Some("box y z"));
        assert_eq!(a.attr("data-k"), Some("v"));
        assert_eq!(
            a.attr("style"),
            Some("color: red; margin-top: 4px !important;")
        );
        assert_eq!(
            host.doc.text_content(host.doc.element_by_id("b").unwrap()),
            "bye"
        );
    }
    assert_eq!(f.eval("document.getElementById('a').dataset.k"), "v");
    // (TikTok asks a `dataset` for its own properties.)
    assert_eq!(
        f.eval(
            "(d => [d.hasOwnProperty('k'), d.hasOwnProperty('no'), \
             'k' in d, 'toString' in d, 'no' in d, d.no, String(d)].join())(document.getElementById('a').dataset)"
        ),
        "true,false,true,true,false,,[object DOMStringMap]"
    );
    assert_eq!(
        f.eval("document.getElementById('a').style.marginTop"),
        "4px"
    );
    assert_eq!(f.eval("document.getElementById('a').className"), "box y z");
    assert_eq!(
        f.eval("document.getElementById('a').classList.contains('y')"),
        "true"
    );
    f.run("document.getElementById('a').style.color = ''");
    assert_eq!(
        f.eval("document.getElementById('a').getAttribute('style')"),
        "margin-top: 4px !important;"
    );
}

/// `name in el.style` is true for every supported property whether set or
/// not (gsap's CSSPlugin and jQuery's prefix detection rely on it).
#[test]
fn style_reports_supported_properties_with_in() {
    let mut f = fixture();
    assert_eq!(
        f.eval(
            "(() => { const s = document.getElementById('a').style, c = getComputedStyle(document.getElementById('a'));
             return ['opacity' in s, 'backgroundColor' in s, 'background-color' in s, 'display' in c,
                     'notAProperty' in s, 'webkitNotAThing' in s, 'cssText' in s].join(); })()"
        ),
        "true,true,true,true,false,false,true"
    );
}

#[test]
fn query_selector_goes_through_the_style_engine() {
    let mut f = fixture();
    assert_eq!(f.eval("document.querySelectorAll('p, span').length"), "2");
    assert_eq!(f.eval("document.querySelector('.box').id"), "a");
    assert_eq!(
        f.eval("document.getElementById('b').closest('div').id"),
        "a"
    );
    assert_eq!(f.eval("document.getElementById('b').matches('#b')"), "true");
    assert!(f.style.selects.load(std::sync::atomic::Ordering::SeqCst) >= 2);
    f.run("try { document.querySelector('!!'); } catch (e) { console.log(e.name) }");
    assert_eq!(f.host.borrow().logs().last().unwrap(), "SyntaxError");
}

#[test]
fn wrapper_identity_and_expandos() {
    let mut f = fixture();
    f.run("document.getElementById('a').foo = 42;");
    assert_eq!(f.eval("document.getElementById('a').foo"), "42");
    assert_eq!(
        f.eval("document.getElementById('a') === document.querySelector('#a')"),
        "true"
    );
    assert_eq!(
        f.eval("document.body.firstChild === document.getElementById('a')"),
        "true"
    );
}

#[test]
fn event_capture_bubble_order_and_prevent_default() {
    let mut f = fixture();
    f.run(
        "window.order = [];
         const a = document.getElementById('a'), b = document.getElementById('b');
         document.addEventListener('click', () => order.push('doc-capture'), true);
         a.addEventListener('click', () => order.push('a-capture'), { capture: true });
         b.addEventListener('click', e => { order.push('b-target:' + e.eventPhase); e.preventDefault(); });
         a.addEventListener('click', e => order.push('a-bubble:' + (e.target === b) + ':' + e.isTrusted));
         window.addEventListener('click', () => order.push('window'));
         b.addEventListener('click', () => order.push('once'), { once: true });",
    );
    let b = id_of(&f, "b");
    assert!(
        f.ctx.dispatch_event(EventTarget::Node(b), &click(b)),
        "preventDefault → true: {:?}",
        f.errors()
    );
    assert_eq!(
        f.eval("order.join()"),
        "doc-capture,a-capture,b-target:2,once,a-bubble:true:true,window"
    );
    f.run("order = []; document.getElementById('a').addEventListener('click', e => e.stopPropagation());");
    assert!(f.ctx.dispatch_event(EventTarget::Node(b), &click(b)));
    assert_eq!(
        f.eval("order.join()"),
        "doc-capture,a-capture,b-target:2,a-bubble:true:true"
    );
    let c = id_of(&f, "c");
    assert!(
        !f.ctx.dispatch_event(EventTarget::Node(c), &click(c)),
        "nothing prevented"
    );
}

#[test]
fn inline_onclick_attribute_runs() {
    let mut doc = doc();
    let c = doc.element_by_id("c").unwrap();
    doc.node_mut(c).as_element_mut().unwrap().set_attr(
        "onclick",
        "console.log('inline ' + this.id + ' ' + event.type); return false;",
    );
    let mut f = fixture_with(&ScriptEngine::new(), doc, MapFetcher::new());
    assert!(
        f.ctx.dispatch_event(EventTarget::Node(c), &click(c)),
        "return false cancels: {:?}",
        f.errors()
    );
    assert_eq!(f.host.borrow().logs(), ["inline c click"]);
    f.run("document.getElementById('c').onclick = () => console.log('prop');");
    f.ctx.dispatch_event(EventTarget::Node(c), &click(c));
    assert_eq!(f.host.borrow().logs().last().unwrap(), "prop");
}

#[test]
fn timers_follow_the_fake_clock() {
    let mut f = fixture();
    f.run(
        "window.out = [];
         setTimeout(() => out.push('b'), 20);
         setTimeout(() => out.push('a'), 10);
         const i = setInterval(() => { out.push('i'); if (out.filter(x => x === 'i').length === 3) clearInterval(i); }, 5);
         const t = setTimeout(() => out.push('never'), 1);
         clearTimeout(t);
         setTimeout(() => { out.push('c'); setTimeout(() => out.push('d'), 0); }, 30);",
    );
    let mut steps = 0;
    while let Some(due) = f.ctx.next_wakeup() {
        f.ctx.run_pending(due);
        steps += 1;
        assert!(steps < 20, "timers never settle");
    }
    assert_eq!(f.eval("out.join('')"), "iaiibcd");
}

#[test]
fn microtasks_run_before_the_entry_returns() {
    let mut f = fixture();
    f.run("Promise.resolve(1).then(v => console.log('then ' + v)); queueMicrotask(() => console.log('micro')); (async () => { await null; console.log('async'); })(); console.log('sync');");
    assert_eq!(f.host.borrow().logs(), ["sync", "then 1", "micro", "async"]);
}

#[test]
fn fetch_resolves_after_run_pending() {
    let fetcher = MapFetcher::new().with(
        "https://example.com/data.json",
        "application/json",
        r#"{"n": 7}"#,
    );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    f.run("fetch('/data.json').then(r => { console.log(r.status + ' ' + r.ok + ' ' + r.headers.get('content-type')); return r.json(); }).then(j => console.log('n=' + j.n));");
    assert!(f.host.borrow().logs().is_empty(), "not before run_pending");
    let deadline = Instant::now() + Duration::from_secs(5);
    while f.host.borrow().logs().len() < 2 {
        assert!(Instant::now() < deadline, "fetch never completed");
        let due = f.ctx.next_wakeup().expect("polling while in flight");
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        f.ctx.run_pending(Instant::now());
    }
    assert_eq!(f.host.borrow().logs(), ["200 true application/json", "n=7"]);
    let req = &f.fetcher.requests()[0];
    assert_eq!(
        req.credentials,
        Credentials::SameOrigin,
        "same-origin requests carry cookies"
    );
    assert!(f.ctx.next_wakeup().is_none());
}

#[test]
fn cross_origin_fetch_without_acao_rejects() {
    let fetcher = MapFetcher::new()
        .with("https://other.test/x", "text/plain", "secret")
        .with_response(
            "https://other.test/ok",
            Response {
                url: Url::parse("https://other.test/ok").unwrap(),
                status: 200,
                headers: vec![("Access-Control-Allow-Origin".into(), "*".into())],
                body: b"open".to_vec(),
                tainting: lumen_common::net::Tainting::Basic,
            },
        );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    f.run(
        "fetch('https://other.test/x').then(() => console.log('leaked'), e => console.log('rejected ' + e.name));
         fetch('https://other.test/ok').then(r => r.text()).then(t => console.log('got ' + t));",
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while f.host.borrow().logs().len() < 2 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
        f.ctx.run_pending(Instant::now());
    }
    let mut logs = f.host.borrow().logs();
    logs.sort();
    assert_eq!(logs, ["got open", "rejected TypeError"]);
    for r in f.fetcher.requests() {
        let walk = lumen_common::fetch::Walk::new(&r).unwrap();
        assert!(!walk.with_credentials());
        assert_eq!(walk.origin_header().as_deref(), Some("https://example.com"));
    }
    assert!(
        f.errors()
            .iter()
            .any(|e| e.contains("Access-Control-Allow-Origin")),
        "{:?}",
        f.errors()
    );
}

#[test]
fn sync_xhr_and_post_body() {
    let fetcher = MapFetcher::new().with("https://example.com/api", "text/plain", "pong");
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    f.run("const x = new XMLHttpRequest(); x.open('POST', '/api', false); x.setRequestHeader('X-A', '1'); x.send('ping'); console.log(x.status + ' ' + x.responseText + ' ' + x.readyState);");
    assert_eq!(f.host.borrow().logs(), ["200 pong 4"]);
    let req = &f.fetcher.requests()[0];
    assert_eq!(req.method, Method::Post);
    assert_eq!(req.body.as_deref(), Some(&b"ping"[..]));
    assert!(
        req.headers.contains(&("X-A".into(), "1".into()))
            || req.headers.contains(&("x-a".into(), "1".into()))
    );
}

#[test]
fn console_and_uncaught_errors() {
    let mut f = fixture();
    f.run("console.log('a', 1, {b: [2]}); console.warn('w');");
    let url = Url::parse("https://example.com/app.js").unwrap();
    f.ctx.run_classic("let x = 1;\n\nnull.boom();", &url, None);
    let host = f.host.borrow();
    let msgs: Vec<_> = host
        .events
        .iter()
        .filter_map(|e| match e {
            EngineEvent::Console(m) => Some(m.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(msgs[0].text, "a 1 {b: [2]}");
    assert_eq!(msgs[1].level, ConsoleLevel::Warn);
    let err = &msgs[2];
    assert_eq!(err.level, ConsoleLevel::Error);
    assert!(err.text.starts_with("Uncaught TypeError"), "{}", err.text);
    assert_eq!(err.source, Some((url, 3)));
}

#[test]
fn window_onerror_and_unhandled_rejection() {
    let mut f = fixture();
    f.run("window.onerror = (msg, src, line) => { console.log('handled ' + line); return true; }; setTimeout(() => { throw new Error('x'); }, 0);");
    let due = f.ctx.next_wakeup().unwrap();
    f.ctx.run_pending(due);
    assert_eq!(f.host.borrow().logs(), ["handled 1"]);
    assert!(f.errors().is_empty());
    f.run("Promise.reject(new RangeError('nope'));");
    assert!(
        f.errors()
            .iter()
            .any(|e| e.starts_with("Uncaught (in promise) RangeError: nope")),
        "{:?}",
        f.errors()
    );
}

#[test]
fn alert_confirm_prompt_use_the_host_dialog() {
    let mut f = fixture();
    f.run("alert('hi'); console.log(confirm('sure?') + ' ' + prompt('name', 'x'));");
    let host = f.host.borrow();
    assert_eq!(host.dialogs.len(), 3);
    assert_eq!(host.dialogs[0].kind, DialogKind::Alert);
    assert_eq!(host.dialogs[0].message, "hi");
    assert_eq!(host.dialogs[2].default_text, "x");
    assert_eq!(host.logs(), ["true answer"]);
}

#[test]
fn location_and_history() {
    let mut f = fixture();
    // Before the load event is over, a script's navigation replaces.
    f.run("location.href = '/early';");
    for ready in ["readystatechange", "readystatechange"] {
        f.ctx.dispatch_event(
            EventTarget::Node(NodeId::ROOT),
            &DomEvent::simple(ready, false, false),
        );
    }
    f.run("addEventListener('load', () => { location.href = '/onload'; });");
    f.ctx
        .dispatch_event(EventTarget::Window, &DomEvent::simple("load", false, false));
    f.run("location.href = '/next?q=1';");
    f.run("history.pushState({a: 1}, '', '/pushed#x'); console.log(location.pathname + location.hash + ' ' + history.state.a + ' ' + history.length);");
    f.run("history.replaceState(null, '', '?r'); history.back(); location.replace('https://example.com/r');");
    f.run("try { history.pushState(null, '', 'https://evil.test/'); } catch (e) { console.log(e.name); }");
    let host = f.host.borrow();
    assert_eq!(host.doc.url.as_str(), "https://example.com/pushed?r");
    let ev = &host.events;
    for early in ["https://example.com/early", "https://example.com/onload"] {
        assert!(ev.contains(&EngineEvent::OpenUrl {
            url: Url::parse(early).unwrap(),
            disposition: Disposition::CurrentTabReplace,
            post: None,
            initiator: lumen_common::net::Initiator::of(&Url::parse(DOC_URL).unwrap()),
        }));
    }
    assert!(ev.contains(&EngineEvent::OpenUrl {
        url: Url::parse("https://example.com/next?q=1").unwrap(),
        disposition: Disposition::CurrentTab,
        post: None,
        initiator: lumen_common::net::Initiator::of(&Url::parse(DOC_URL).unwrap()),
    }));
    assert!(ev.contains(&EngineEvent::HistoryUpdate {
        url: Url::parse("https://example.com/pushed#x").unwrap(),
        replace: false,
        state: Some("{\"a\":1}".into()),
    }));
    assert!(ev.contains(&EngineEvent::HistoryUpdate {
        url: Url::parse("https://example.com/pushed?r").unwrap(),
        replace: true,
        state: None,
    }));
    assert!(ev.contains(&EngineEvent::HistoryTraverse(-1)));
    assert!(ev.contains(&EngineEvent::OpenUrl {
        url: Url::parse("https://example.com/r").unwrap(),
        disposition: Disposition::CurrentTabReplace,
        post: None,
        initiator: lumen_common::net::Initiator::of(&Url::parse(DOC_URL).unwrap()),
    }));
    assert_eq!(host.logs(), ["/pushed#x 1 2", "SecurityError"]);
}

#[test]
fn file_documents_rewrite_query_and_fragment_only() {
    let mut f = fixture();
    f.host.borrow_mut().doc.url = Url::parse("file:///C:/site/index.html").unwrap();
    f.run("history.pushState({}, '', '#pushed'); console.log(location.href);");
    f.run("history.replaceState(null, '', '?q=1#r'); console.log(location.href);");
    f.run("for (const u of ['other.html', 'file:///C:/site/index.html/x', 'https://example.com/']) try { history.pushState(null, '', u); console.log('allowed ' + u); } catch (e) { console.log(e.name); }");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(
        f.host.borrow().logs(),
        [
            "file:///C:/site/index.html#pushed",
            "file:///C:/site/index.html?q=1#r",
            "SecurityError",
            "SecurityError",
            "SecurityError"
        ]
    );
    assert_eq!(
        f.host.borrow().doc.url.as_str(),
        "file:///C:/site/index.html?q=1#r"
    );
}

/// The page pads inline scripts with newlines up to their file line; errors
/// and `onerror` then report file lines.
#[test]
fn padded_inline_script_reports_file_lines() {
    let mut f = fixture();
    f.run("addEventListener('error', e => console.log('onerror ' + e.lineno));");
    let url = Url::parse(DOC_URL).unwrap();
    f.ctx.run_classic(
        &format!("{}var ok = 1;\n\nnull.x;", "\n".repeat(18)),
        &url,
        None,
    );
    let host = f.host.borrow();
    let error = host
        .events
        .iter()
        .find_map(|e| match e {
            EngineEvent::Console(m) if m.level == ConsoleLevel::Error => Some(m),
            _ => None,
        })
        .expect("error reported");
    assert_eq!(error.source, Some((url, 21)), "{}", error.text);
    assert_eq!(host.logs(), ["onerror 21"]);
}

#[test]
fn popstate_supplies_history_state() {
    let mut f = fixture();
    // Two entries of one URL: the state is the entry's, not the URL's.
    f.run("history.pushState({page: 2}, '', '/two'); history.pushState({page: 3}, '', '/two'); addEventListener('popstate', e => console.log('pop ' + JSON.stringify([e.state, history.state])));");
    f.host.borrow_mut().entry.state = Some("{\"page\":2}".into());
    for traversal in [true, false] {
        f.ctx.dispatch_event(
            EventTarget::Window,
            &DomEvent {
                detail: EventDetail::PopState { traversal },
                ..DomEvent::simple("popstate", false, false)
            },
        );
    }
    assert_eq!(
        f.host.borrow().logs(),
        ["pop [{\"page\":2},{\"page\":2}]", "pop [null,{\"page\":2}]"]
    );
}

/// Values from Chromium. (x.com maps the names of its scripts and style
/// sheets and asks for them this way.)
#[test]
fn import_meta_resolves_as_imports_do() {
    let mut f = fixture_with(&ScriptEngine::new(), doc(), MapFetcher::new());
    let url = Url::parse(DOC_URL).unwrap();
    f.ctx.register_import_map(
        r#"{"imports":{"https://example.com/a.css":"https://example.com/b.css","bare":"./x.js","p/":"/q/"}}"#,
        &url,
    );
    f.ctx.run_module(
        "const { resolve } = import.meta;
         for (const s of ['https://example.com/a.css', 'bare', 'p/z', './r', { toString: () => '/o' }, 'none'])
           try { console.log(resolve(s)) } catch (e) { console.log(`${e}`) }
         try { resolve() } catch (e) { console.log(e.name) }
         console.log(resolve.name + resolve.length);",
        &url,
        None,
    );
    assert_eq!(
        f.host.borrow().logs(),
        [
            "https://example.com/b.css",
            "https://example.com/x.js",
            "https://example.com/q/z",
            "https://example.com/r",
            "https://example.com/o",
            "TypeError: Failed to resolve module specifier none: Relative references must start with either \"/\", \"./\", or \"../\".",
            "TypeError",
            "resolve1",
        ]
    );
}

/// Most functions of a large module are never called: those are kept as
/// bytecode, as those of scripts are.
#[test]
fn functions_of_modules_wait_for_their_first_call() {
    let mut library = String::from(
        "import { base } from './base.js';
         export let count = 0;
         export const bump = () => { count += base; return count; };
         export const tag = () => (s => s)`a${1}b`;
         export function where() { return new Error('x').stack.split('\\n')[1].replace(/^.*lib/, 'lib'); }
         export class K { #p = 3; static s = 4; get p() { return this.#p + K.s; } }
         export const later = await Promise.resolve(7);\n",
    );
    for i in 0..300 {
        let inner: String = (0..10)
            .map(|k| format!("function g{k}(o, p) {{ if (o.a > p) return [o.a, o.b, o.n].map(x => x + {k}); for (const q in o) p += o[q]; return p; }}\n"))
            .collect();
        library.push_str(&format!(
            "export function f{i}(a, b) {{ {inner} const o = {{ a, b, n: {i} }}; return [g3(o, b), g9(o, b)]; }}\n"
        ));
    }
    let length = library.len();
    let fetcher = MapFetcher::new()
        .with(
            "https://example.com/lib.js",
            "text/javascript",
            library.as_str(),
        )
        .with(
            "https://example.com/base.js",
            "text/javascript",
            "export const base = 5;",
        );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    let url = Url::parse(DOC_URL).unwrap();
    f.ctx.collect_garbage();
    let before = f.ctx.heap_bytes();
    f.ctx.run_module("import './lib.js';", &url, None);
    f.ctx.collect_garbage();
    let grown = f.ctx.heap_bytes() - before;
    f.ctx.run_module(
        "import * as m from './lib.js';
         m.bump();
         console.log([m.count, m.bump(), m.count, m.tag() === m.tag(), m.tag().raw[1], new m.K().p, m.later].join());
         console.log(m.where());
         console.log(m.f7(2, 1).join(), m.f299(1, 2).join(), m.f8.name, m.f8.length, m.f9 === m.f9);
         console.log(m.f8.toString().slice(0, 22));",
        &url,
        None,
    );
    assert_eq!(
        f.host.borrow().logs(),
        [
            "5,10,10,true,b,7,7",
            "lib.js:5:43)",
            "5,4,10,11,10,16 304,304 f8 2 true",
            "function f8(a, b) { fu",
        ]
    );
    assert!(grown < length * 3, "{grown} bytes for {length} of text");
}

#[test]
fn module_with_static_import() {
    let fetcher = MapFetcher::new()
        .with(
            "https://example.com/lib/math.js",
            "text/javascript",
            "export const twice = n => n * 2; export const url = import.meta.url;",
        )
        .with(
            "https://example.com/lib/main.js",
            "text/javascript",
            "import { twice, url } from './math.js'; console.log('main ' + twice(21) + ' ' + url);",
        );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    let url = Url::parse(DOC_URL).unwrap();
    f.ctx.run_module("import { twice } from './lib/math.js'; console.log('inline ' + twice(2) + ' ' + import.meta.url);", &url, None);
    f.ctx.run_module("import './lib/main.js';", &url, None);
    f.ctx.run_module("import 'bare';", &url, None);
    // Feature detection: a caught dynamic import failure reports nothing.
    let before = f.errors().len();
    f.ctx.run_module(
        "try { import('').catch(() => {}) } catch (e) {}",
        &url,
        None,
    );
    assert_eq!(f.errors().len(), before, "{:?}", f.errors());
    assert_eq!(
        f.host.borrow().logs(),
        [
            "inline 4 https://example.com/page.html",
            "main 42 https://example.com/lib/math.js"
        ]
    );
    assert!(
        f.errors().iter().any(|e| e.contains("bare")),
        "{:?}",
        f.errors()
    );
    let fetched: Vec<String> = f
        .fetcher
        .requests()
        .iter()
        .map(|r| r.url.to_string())
        .collect();
    assert_eq!(
        fetched,
        [
            "https://example.com/lib/math.js",
            "https://example.com/lib/main.js"
        ],
        "module map dedups"
    );
}

#[test]
fn dynamic_import_resolves() {
    let fetcher = MapFetcher::new().with(
        "https://example.com/m.js",
        "text/javascript",
        "export default 'dyn';",
    );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    f.run("import('./m.js').then(m => console.log(m.default)); console.log('goes on');");
    let done = |f: &Fixture| f.host.borrow().logs().len() == 2;
    assert!(f.pump_until(Duration::from_secs(20), done));
    assert_eq!(f.host.borrow().logs(), ["goes on", "dyn"]);
    // One the engine has needs no turn.
    f.run("import('./m.js').then(m => console.log('again ' + m.default));");
    assert_eq!(f.host.borrow().logs()[2..], ["again dyn"]);
}

/// Two modules that import each other are linked as one graph and evaluated
/// in DFS order: the module that closes the cycle does not block the other,
/// and live bindings see the final values.
#[test]
fn module_cycle_two_modules() {
    let fetcher = MapFetcher::new()
        .with(
            "https://example.com/a.js",
            "text/javascript",
            "import { b, readA } from './b.js'; export const a = 'A'; console.log('a sees ' + b + ' ' + typeof readA);",
        )
        .with(
            "https://example.com/b.js",
            "text/javascript",
            "import { a } from './a.js'; export const b = 'B'; export function readA() { return a; }",
        );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    let url = Url::parse(DOC_URL).unwrap();
    f.ctx.run_module(
        "import { a } from './a.js'; import { readA } from './b.js'; console.log('main ' + a + ' ' + readA());",
        &url,
        None,
    );
    assert_eq!(
        f.host.borrow().logs(),
        ["a sees B function", "main A A"],
        "{:?}",
        f.errors()
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// A three-module cycle evaluates once each, in dependency order.
#[test]
fn module_cycle_three_modules() {
    let fetcher = MapFetcher::new()
        .with(
            "https://example.com/x.js",
            "text/javascript",
            "import { y } from './y.js'; export const x = 'X' + y;",
        )
        .with(
            "https://example.com/y.js",
            "text/javascript",
            "import { z } from './z.js'; export const y = 'Y' + z;",
        )
        .with(
            "https://example.com/z.js",
            "text/javascript",
            "import { x } from './x.js'; export const z = 'Z'; export function readX() { return x; }",
        );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    let url = Url::parse(DOC_URL).unwrap();
    f.ctx.run_module(
        "import { x } from './x.js'; import { readX } from './z.js'; console.log('main ' + x + ' ' + readX());",
        &url,
        None,
    );
    assert_eq!(f.host.borrow().logs(), ["main XYZ XYZ"], "{:?}", f.errors());
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// A cycle whose module has a top-level `await`: evaluation waits for it,
/// then the importer sees the settled value.
#[test]
fn module_cycle_with_top_level_await() {
    let fetcher = MapFetcher::new()
        .with(
            "https://example.com/ta.js",
            "text/javascript",
            "import { tb } from './tb.js'; export const ta = 'A' + tb;",
        )
        .with(
            "https://example.com/tb.js",
            "text/javascript",
            "import { ta } from './ta.js'; export const tb = await Promise.resolve('B'); export function readTa() { return ta; }",
        );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    let url = Url::parse(DOC_URL).unwrap();
    f.ctx.run_module(
        "import { ta } from './ta.js'; import { tb, readTa } from './tb.js'; console.log('main ' + ta + ' ' + tb + ' ' + readTa());",
        &url,
        None,
    );
    assert_eq!(f.host.borrow().logs(), ["main AB B AB"], "{:?}", f.errors());
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Async cycle whose TLA awaits a module *outside* the cycle (the
/// windows93 `dialog.js` ↔ `workspaces.js` shape).
#[test]
fn module_async_cycle_awaits_outside_module() {
    let fetcher = MapFetcher::new()
        .with(
            "https://example.com/kw.js",
            "text/javascript",
            "export const keep = p => new Promise(r => setTimeout(() => r(p), 5));",
        )
        .with(
            "https://example.com/w.js",
            "text/javascript",
            "import { d } from './d.js'; export const w = 'w'; export function readD() { return d; }",
        )
        .with(
            "https://example.com/d.js",
            "text/javascript",
            "import { keep } from './kw.js'; import { w } from './w.js'; export const d = await keep('D');",
        );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    let url = Url::parse(DOC_URL).unwrap();
    f.ctx.run_module(
        "import { w } from './w.js'; import { readD } from './w.js'; console.log('aw ' + w + readD());",
        &url,
        None,
    );
    let done = f.pump_until(Duration::from_secs(5), |f| {
        f.host.borrow().logs().iter().any(|l| l == "aw wD")
    });
    assert!(done, "{:?} {:?}", f.errors(), f.host.borrow().logs());
}

/// A cycle whose top-level await settles from a timer (a later task, not a
/// microtask) must still evaluate.
#[test]
fn module_cycle_with_timer_await() {
    let fetcher = MapFetcher::new()
        .with(
            "https://example.com/tta.js",
            "text/javascript",
            "import { ttb } from './ttb.js'; export const tta = 'A' + ttb;",
        )
        .with(
            "https://example.com/ttb.js",
            "text/javascript",
            "import { tta } from './tta.js'; export const ttb = await new Promise(r => setTimeout(() => r('B'), 10));",
        );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    let url = Url::parse(DOC_URL).unwrap();
    f.ctx.run_module(
        "import { tta } from './tta.js'; console.log('tmain ' + tta);",
        &url,
        None,
    );
    let done = f.pump_until(Duration::from_secs(5), |f| {
        f.host.borrow().logs().iter().any(|l| l == "tmain AB")
    });
    assert!(done, "{:?} {:?}", f.errors(), f.host.borrow().logs());
}

/// `import()` of a module inside an already-evaluated cycle returns the
/// cached record with its live bindings.
#[test]
fn dynamic_import_inside_a_cycle() {
    let fetcher = MapFetcher::new()
        .with(
            "https://example.com/da.js",
            "text/javascript",
            "import { db } from './db.js'; export const da = 'A'; export async function readDb() { const m = await import('./db.js'); return m.db; }",
        )
        .with(
            "https://example.com/db.js",
            "text/javascript",
            "import { da } from './da.js'; export const db = 'B';",
        );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    let url = Url::parse(DOC_URL).unwrap();
    f.ctx.run_module(
        "import { da, readDb } from './da.js'; readDb().then(v => console.log('dyn ' + da + v));",
        &url,
        None,
    );
    f.ctx.run_pending(Instant::now());
    assert_eq!(f.host.borrow().logs(), ["dyn AB"], "{:?}", f.errors());
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// `import()` of a module whose cycle root was evaluated asynchronously
/// *before* the import created the root's promise (the root is not the
/// entry's inline module) resolves the cached record instead of hanging.
#[test]
fn dynamic_import_of_evaluated_async_cycle_root() {
    let fetcher = MapFetcher::new()
        .with(
            "https://example.com/ra.js",
            "text/javascript",
            "import { rb } from './rb.js'; export const ra = 'A';",
        )
        .with(
            "https://example.com/rb.js",
            "text/javascript",
            "import { ra } from './ra.js'; export const rb = await Promise.resolve('B');",
        );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    let url = Url::parse(DOC_URL).unwrap();
    f.ctx.run_module(
        "import './ra.js'; import('./ra.js').then(m => console.log('dyn ' + m.ra));",
        &url,
        None,
    );
    let done = f.pump_until(Duration::from_secs(5), |f| {
        f.host.borrow().logs().iter().any(|l| l == "dyn A")
    });
    assert!(done, "{:?} {:?}", f.errors(), f.host.borrow().logs());
}

/// A module worker with an import cycle evaluates it once and posts the
/// live-binding result.
#[test]
fn worker_module_cycle() {
    let fetcher = MapFetcher::new()
        .with(
            "https://example.com/cyc-worker.js",
            "text/javascript",
            "import { wa } from './wa.js'; import { readWb } from './wb.js'; postMessage(wa + readWb());",
        )
        .with(
            "https://example.com/wa.js",
            "text/javascript",
            "import { wb } from './wb.js'; export const wa = 'a' + wb;",
        )
        .with(
            "https://example.com/wb.js",
            "text/javascript",
            "import { wa } from './wa.js'; export const wb = 'b'; export function readWb() { return wa; }",
        );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    f.run(
        "const w = new Worker('/cyc-worker.js', { type: 'module' });
         w.onmessage = e => console.log('cyc ' + e.data);",
    );
    let done = f.pump_until(Duration::from_secs(5), |f| {
        f.host.borrow().logs().iter().any(|l| l == "cyc abab")
    });
    assert!(done, "{:?} {:?}", f.errors(), f.host.borrow().logs());
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn local_storage_is_shared_per_origin_with_quota() {
    let engine = ScriptEngine::new();
    let mut a = fixture_with(&engine, doc(), MapFetcher::new());
    let mut b = fixture_with(&engine, doc(), MapFetcher::new());
    a.run("localStorage.setItem('k', 'v1'); localStorage.other = 'o'; sessionStorage.s = '1';");
    assert_eq!(
        b.eval("localStorage.getItem('k') + localStorage.other + localStorage.length"),
        "v1o2"
    );
    assert_eq!(
        b.eval("sessionStorage.getItem('s')"),
        "null",
        "sessionStorage is per context"
    );
    b.run("try { localStorage.setItem('big', 'x'.repeat(5 * 1024 * 1024)); } catch (e) { console.log(e.name); }");
    assert_eq!(b.host.borrow().logs().last().unwrap(), "QuotaExceededError");
    b.run("localStorage.clear()");
    assert_eq!(a.eval("localStorage.length"), "0");
}

/// Lazy chunks install their globals without replacing what already exists:
/// a page override survives the chunk load (and keeps its identity), and a
/// constructor read through a lazy getter is never swapped by a later chunk.
#[test]
fn lazy_chunks_keep_page_overrides_and_constructor_identity() {
    let mut f = fixture();
    f.run(
        r#"const MyFetch = () => 'mine';
           Object.defineProperty(window, 'fetch', { value: MyFetch, writable: true, configurable: true });
           const H = window.Headers;            // loads `net`, which exports fetch
           const RequestClass = window.Request; // second lazy read of the same chunk
           const MyWorker = function MyWorker() { this.mine = true; };
           Object.defineProperty(window, 'Worker', { value: MyWorker, writable: true, configurable: true });
           const SW = window.SharedWorker;      // loads `worker`, which exports Worker
           const MC = window.MessageChannel;    // loads `extra`
           void navigator.serviceWorker;        // loads `sw` (and no longer `worker`)
           console.log([
             window.fetch === MyFetch, typeof H, window.Headers === H, window.Request === RequestClass,
             window.Worker.name === 'MyWorker', typeof SW, window.Worker.name,
             window.MessageChannel === MC, typeof MC,
           ].join('|'));"#,
    );
    assert_eq!(
        f.host.borrow().logs(),
        ["true|function|true|true|true|function|MyWorker|true|function"],
        "{:?}",
        f.errors()
    );
}

#[test]
fn runaway_script_is_interrupted() {
    // Classic/module evaluation uses `script_timeout` (entry_timeout bounds
    // event dispatch and timers); runaway scripts must set both.
    let engine = ScriptEngine::with_limits(ScriptLimits {
        entry_timeout: Duration::from_millis(100),
        script_timeout: Duration::from_millis(100),
        ..ScriptLimits::default()
    });
    let mut f = fixture_with(&engine, doc(), MapFetcher::new());
    let start = Instant::now();
    f.run("while (true) {}");
    assert!(start.elapsed() < Duration::from_secs(3));
    assert!(
        f.errors().iter().any(|e| e.contains("aborted")),
        "{:?}",
        f.errors()
    );
    f.run("try { for (;;) {} } catch (e) { console.log('caught'); }");
    assert!(
        f.host.borrow().logs().is_empty(),
        "the interrupt is uncatchable"
    );
    assert_eq!(f.eval("1 + 1"), "2", "context stays usable");
}

#[test]
fn script_that_fills_the_heap_ends_its_page() {
    let engine = ScriptEngine::with_limits(ScriptLimits {
        memory_limit: 8 << 20,
        ..ScriptLimits::default()
    });
    let mut f = fixture_with(&engine, doc(), MapFetcher::new());
    // What one request asks too much for is an error for script, as in Chrome.
    f.run(
        "const says = f => { try { f(); console.log('made'); } catch (e) { console.log(e.name + ': ' + e.message); } };\
         says(() => new ArrayBuffer(1e8)); says(() => new Float64Array(1e7));\
         says(() => new ArrayBuffer(8, { maxByteLength: 1e9 }).resize(1e8));\
         says(() => 'ab'.repeat(5e6));",
    );
    assert_eq!(
        f.host.borrow().logs(),
        [
            "RangeError: Array buffer allocation failed",
            "RangeError: Array buffer allocation failed",
            "RangeError: ArrayBuffer.prototype.resize: Invalid length parameter",
            "RangeError: Invalid string length",
        ]
    );
    // Garbage does not count…
    f.run("for (let i = 0; i < 2e5; i++) { const a = {}, b = { a, s: 'x'.repeat(100) + i }; a.b = b; }");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    // …and many small things end the page: no `catch` sees that.
    let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        f.run("try { const keep = []; for (let i = 0; i < 1e7; i++) keep.push('x'.repeat(1000) + i); } catch { console.log('caught'); }");
    }));
    assert_eq!(
        ended.unwrap_err().downcast_ref::<&str>(),
        Some(&lumen_memory::MESSAGE)
    );
    assert_eq!(f.host.borrow().logs().len(), 4, "nothing was caught");
    // (Its context goes as any other does.)
    drop(f);
}

#[test]
fn detached_unreferenced_subtree_is_recycled() {
    let mut f = fixture();
    f.host.borrow_mut().doc.take_changes();
    f.run("let d = document.createElement('div'); d.innerHTML = '<p>x</p><b>y</b>'; document.body.appendChild(d); d.remove(); d = null;");
    f.run("document.getElementById('a').innerHTML = '<i>gone</i>';");
    f.ctx.collect_garbage();
    let log = f.host.borrow_mut().doc.take_changes();
    let recycled = log
        .changes
        .iter()
        .filter(|c| matches!(c, DomChange::Recycled { .. }))
        .count();
    // div + p + "x" + b + "y", and the old <p id=b>hello</p> (p + text).
    assert_eq!(recycled, 7, "{:?} {:?}", log.changes, f.errors());
    f.run("const k = document.createElement('div'); k.id = 'kept'; window.kept = k;");
    f.ctx.collect_garbage();
    assert_eq!(
        f.eval("kept.id"),
        "kept",
        "referenced detached nodes survive"
    );
}

/// `new Image()` preloads (Wikipedia's suggestion thumbnails): setting the
/// source of a disconnected `<img>` is reported to the host, and the
/// otherwise unreferenced element survives garbage collection until the
/// host's `load` runs its handler; then it may go.
#[test]
fn image_preload_is_reported_and_kept_until_load() {
    let mut f = fixture();
    f.run("document.body.appendChild(document.createElement('img')).src = 'shown.png';");
    assert!(
        f.host.borrow().detached_images.is_empty(),
        "connected images use the change log"
    );
    f.run("(() => { const i = new Image(); i.onload = () => console.log('loaded ' + i.src.endsWith('/pic.png')); i.src = 'pic.png'; })();");
    let reported = f.host.borrow().detached_images.clone();
    assert_eq!(reported.len(), 1);
    let img = reported[0];
    f.host.borrow_mut().doc.take_changes();
    f.ctx.collect_garbage();
    let recycled = |f: &Fixture| {
        f.host
            .borrow_mut()
            .doc
            .take_changes()
            .changes
            .contains(&DomChange::Recycled { node: img })
    };
    assert!(!recycled(&f), "kept while loading");
    f.ctx.dispatch_event(
        EventTarget::Node(img),
        &DomEvent::simple("load", false, false),
    );
    assert_eq!(f.host.borrow().logs(), ["loaded true"]);
    f.ctx.collect_garbage();
    assert!(recycled(&f), "released after its load");
}

#[test]
fn dropping_references_frees_heap() {
    let mut f = fixture();
    let before = f.ctx.heap_bytes();
    f.run("window.big = Array.from({length: 200000}, (_, i) => ({i, s: 'v' + i}));");
    let grown = f.ctx.heap_bytes();
    assert!(grown > before + (4 << 20), "{before} → {grown}");
    f.run("window.big = null;");
    f.ctx.collect_garbage();
    let after = f.ctx.heap_bytes();
    assert!(after < before + (1 << 20), "{before} → {grown} → {after}");
}

/// Pages keep millions of small parsed values (Duolingo's animations: 2.5
/// million pairs of coordinates): an object has no room for what plain objects
/// never have, and an array none for a table with nothing but its length.
#[test]
fn small_parsed_values_are_small() {
    let mut f = fixture();
    let mut each = |value: &str| {
        f.run("globalThis.kept = null;");
        f.ctx.collect_garbage();
        let before = f.ctx.heap_bytes();
        f.run(&format!(
            "globalThis.kept = JSON.parse('[' + Array(50000).fill('{value}') + ']');"
        ));
        f.ctx.collect_garbage();
        (f.ctx.heap_bytes() - before) / 50_000
    };
    // Measured 136, 104 and 96; before, with 16 bytes of the outer array as
    // here, 160, 136 and 120.
    let sizes = ["[1.5,2.5]", "{\"x\":1,\"y\":2}", "[]"].map(&mut each);
    assert!(
        sizes[0] <= 145 && sizes[1] <= 115 && sizes[2] <= 105,
        "{sizes:?}"
    );
}

/// Pages keep hundreds of thousands of functions whose `name`, `length` and
/// `prototype` nobody reads: these have no values until somebody does.
#[test]
fn functions_nobody_asks_are_small() {
    let mut f = fixture();
    let mut bytes = |make: &str| {
        f.ctx.collect_garbage();
        let before = f.ctx.heap_bytes();
        f.run(&format!(
            "globalThis.kept = (() => {{ const out = []; for (let i = 0; i < 20000; i++) out.push({make}); return out; }})();"
        ));
        let size = (f.ctx.heap_bytes() - before) / 20_000;
        f.run("globalThis.kept = null;");
        size
    };
    // (With their places in the array: 24 at most.)
    let sizes = [
        bytes("a => a"),
        bytes("function () { return 1; }"),
        bytes("({ m() {} }).m"),
    ];
    assert!(sizes.iter().all(|s| *s <= 130), "{sizes:?}");
}

/// … which nobody can tell.
#[test]
fn functions_have_their_properties_when_asked() {
    let mut f = fixture();
    f.run(
        r#"const out = [];
           const names = g => Object.getOwnPropertyNames(g).join();
           const arrow = (a, b = 1) => a, plain = function (a, b, c) {}, o = {
             m(a) {}, 7() {}, ['x' + 1]: () => 1, [Symbol('s')]: () => 1, set: function () {} };
           out.push(names(arrow), names(plain), names(o.m));
           out.push([arrow.name, arrow.length, plain.name, plain.length, o.m.name, o.m.length, o[7].name, o.x1.name,
             o[Object.getOwnPropertySymbols(o)[0]].name, o.set.name].join('|'));
           out.push((() => {}).name === '' && (() => {}).length === 0, (x => x).hasOwnProperty('name'));
           const a = () => 1; a.z = 1; out.push(names(a));
           const b = function () {}; delete b.length; out.push(names(b), b.length, 'length' in b);
           const c = function () {}; Object.defineProperty(c, 'name', { value: 'q' }); out.push(c.name, names(c));
           const d = () => 1; Object.setPrototypeOf(d, null); out.push(d.name, d.length);
           const e = function () {}; out.push(new e() instanceof e, e.prototype.constructor === e, e.prototype === e.prototype);
           const g = () => 1; g.name = 'no'; out.push(g.name);
           const h = function () {}; h.prototype = o; out.push(Object.getPrototypeOf(new h()) === o);
           const i = Object.freeze(function () {}); out.push(Object.isFrozen(i), i.length);
           out.push(JSON.stringify(Object.getOwnPropertyDescriptors(() => 1)));
           out.push(JSON.stringify(Object.assign({}, () => 1)), JSON.stringify({ ...plain }), Object.keys(arrow).length);
           class K { static name() { return 'own'; } m() {} static s() {} get g() { return 1; } }
           class L extends K {} const M = class {};
           out.push(typeof K.name, L.name, M.name, K.prototype.m.name, K.s.name,
             Object.getOwnPropertyDescriptor(K.prototype, 'g').get.name, names(K), names(L));
           const keyed = k => ({ [k]() {}, get [k + 1]() { return 1; } });
           const [x, y] = [keyed('x'), keyed('y')], getter = (o, k) => Object.getOwnPropertyDescriptor(o, k).get.name;
           out.push(x.x.name, y.y.name, getter(x, 'x1'), getter(y, 'y1'), keyed(5)[5].name);
           const twice = n => { const q = () => n; return q; }; out.push(twice(1).name, twice(2).name);
           const same = [1, 2].map(() => () => 1); const later = same[0]; out.push(later.name, same[1].name);
           out.push(arrow.bind(1).name, arrow.bind(1, 2).length);
           console.log(out.join('\n'));"#,
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    let logs = f.host.borrow().logs();
    assert_eq!(
        logs[0].lines().collect::<Vec<_>>(),
        [
            "length,name",
            "length,name,prototype",
            "length,name",
            "arrow|1|plain|3|m|1|7|x1|[s]|set",
            "true",
            "true",
            "length,name,z",
            "name,prototype",
            "0",
            "true",
            "q",
            "length,name,prototype",
            "d",
            "0",
            "true",
            "true",
            "true",
            "g",
            "true",
            "true",
            "0",
            r#"{"length":{"value":0,"writable":false,"enumerable":false,"configurable":true},"name":{"value":"","writable":false,"enumerable":false,"configurable":true}}"#,
            "{}",
            "{}",
            "0",
            "function",
            "L",
            "M",
            "m",
            "s",
            "get g",
            "length,name,prototype,s",
            "length,name,prototype",
            "x",
            "y",
            "get x1",
            "get y1",
            "5",
            "q",
            "q",
            "",
            "",
            "bound arrow",
            "0",
        ]
    );
}

/// Empty context: measured 529,464 B of JS heap (`heap_bytes`, release and
/// debug alike) since the lazy globals resolve through one proxy instead of
/// a getter each (589,560 B before); budget lowered from 576 to 544 KiB
/// (PLAN.md §8.1), and raised by 16 for the members and handler attributes
/// that show when script inspects an object (567,720 B), and by 8 for the
/// attributes Web IDL gives members (575,680 B). 426,576 B since functions are
/// read from bytecode when they are first called.
#[test]
fn empty_context_heap() {
    let f = fixture();
    let bytes = f.ctx.heap_bytes();
    eprintln!("empty context heap: {bytes} bytes");
    assert!(bytes <= 424 * 1024, "{bytes}");
}

#[test]
fn inner_html_and_serialization() {
    let mut f = fixture();
    f.run("document.getElementById('a').innerHTML = '<em class=\"k\">1</em><br>2';");
    assert_eq!(
        f.eval("document.getElementById('a').innerHTML"),
        "<em class=\"k\">1</em><br>2"
    );
    assert_eq!(f.eval("document.getElementById('a').children.length"), "2");
    f.run("document.getElementById('a').insertAdjacentHTML('beforebegin', '<hr id=\"h\">');");
    assert_eq!(f.eval("document.body.firstElementChild.id"), "h");
    f.run("document.getElementById('c').outerHTML = '<b id=\"bb\">x</b>';");
    assert_eq!(f.eval("document.body.lastElementChild.id"), "bb");
}

/// A `<script src>` element in `doc`.
fn external_script(doc: &mut lumen_common::dom::Document) -> NodeId {
    let body = doc.body().unwrap();
    let script = doc.create_element(
        "script",
        vec![lumen_common::dom::Attribute::new("src", "lib.js")],
    );
    doc.append_child(body, script);
    script
}

/// Large external scripts are compiled without function source text in the
/// JS heap: behaviour and error lines are unchanged, `toString` of their
/// functions still returns their source (fetched again: here from the
/// fetcher's canned response), and the heap shrinks by about the source
/// size. The same holds when the script was compiled ahead on a compile
/// thread (`precompile_classic`, as the page does on fetch), external or
/// inline.
#[test]
fn large_external_scripts_drop_function_source() {
    use lumen_common::script::ScriptService;
    let lib = format!(
        "var answer = function named(a) {{ return a + 1; }};\nfunction thrower() {{\n  null.x;\n}}\n{}",
        library_source()
    );
    let url = Url::parse("https://example.com/lib.js").unwrap();
    let mut heaps = Vec::new();
    for (external, precompiled) in [(false, false), (true, false), (true, true), (false, true)] {
        let mut doc = doc();
        let script = external_script(&mut doc);
        let fetcher = MapFetcher::new().with(url.as_str(), "text/javascript", lib.clone());
        let engine = ScriptEngine::new();
        if precompiled {
            engine.precompile_classic(&lib, &url, external, true);
        }
        let mut f = fixture_with(&engine, doc, fetcher);
        let element = external.then_some(script);
        f.ctx.run_classic(&lib, &url, element);
        assert!(f.errors().is_empty(), "{:?}", f.errors());
        assert_eq!(
            f.eval("answer(1) + ' ' + total + ' ' + typeof lib.f2999"),
            "2 4507500 function"
        );
        assert_eq!(
            f.eval("answer.toString() + '|' + lib.f7"),
            "function named(a) { return a + 1; }|function (a, b) { var o = { id: 7, tags: ['a', a], n: { x: a + 7 } }; return o.n.x + o.tags.length; }"
        );
        assert_eq!(
            f.eval("Function.prototype.toString.toString()"),
            "function toString() { [native code] }"
        );
        // V8's one-line native form, also for built-ins and bound functions.
        assert_eq!(
            f.eval("[eval, Math.max, (function x() {}).bind(null)].map(String).join('|')"),
            "function eval() { [native code] }|function max() { [native code] }|function () { [native code] }"
        );
        // V8's texts and shapes where scripts can tell engines apart.
        assert_eq!(
            f.eval(
                "(m => [m(() => null.x), m(() => undefined.y), m(() => Function.prototype.toString.call({})),
                  m(() => Symbol() + ''), String(window), typeof Function.prototype.fileName,
                  (() => { try { null.x; } catch (e) { return e.stack.split('\\n')[0]; } })()].join('|'))
                 (f => { try { f(); } catch (e) { return e.message; } })"
            ),
            "Cannot read properties of null (reading 'x')|Cannot read properties of undefined (reading 'y')|\
             Function.prototype.toString requires that 'this' be a Function|\
             Cannot convert a Symbol value to a string|[object Window]|undefined|\
             TypeError: Cannot read properties of null (reading 'x')"
        );
        f.run("thrower()");
        let host = f.host.borrow();
        let error = host
            .events
            .iter()
            .find_map(|e| match e {
                EngineEvent::Console(m) if m.level == ConsoleLevel::Error => Some(m),
                _ => None,
            })
            .expect("error reported");
        assert_eq!(error.source, Some((url.clone(), 3)), "{}", error.text);
        drop(host);
        f.ctx.collect_garbage();
        heaps.push(f.ctx.heap_bytes());
    }
    eprintln!(
        "300 KB library heap: {} B with source, {} B stripped, {} B precompiled stripped, {} B precompiled with source",
        heaps[0], heaps[1], heaps[2], heaps[3]
    );
    assert!(heaps[1] + (200 << 10) < heaps[0], "{heaps:?}");
    assert!(heaps[2] + (200 << 10) < heaps[0], "{heaps:?}");
    assert!(heaps[2] + (200 << 10) < heaps[3], "{heaps:?}");
}

/// Large module scripts, imported or of a `<script type=module>`, do not keep
/// their functions' text either, and `toString` still has it.
#[test]
fn large_modules_drop_function_source() {
    let shapes = "export function plain(a) { return a + 1; }\n\
                  export default class Box { constructor(v) { this.v = v; } get() { return this.v; } }\n\
                  export const arrow = (a, b) => a * b, wait = async x => { await x; return `${x}}`; };\n\
                  globalThis.shapes = [plain, Box, arrow, wait, new Box(1).get];\n";
    let texts = "function plain(a) { return a + 1; }\n\
                 class Box { constructor(v) { this.v = v; } get() { return this.v; } }\n\
                 (a, b) => a * b\nasync x => { await x; return `${x}}`; }\nget() { return this.v; }";
    let lib = format!("{shapes}{}globalThis.lib = lib;", library_source());
    let small = "globalThis.shapes = [function kept() { return 1; }];";
    let url = Url::parse("https://example.com/m.js").unwrap();
    let page = Url::parse("https://example.com/").unwrap();
    let mut heaps = Vec::new();
    // (Inline ones keep it: nothing could be asked for it again.)
    for (source, import, inline) in [
        (&lib, false, true),
        (&lib, false, false),
        (&lib, true, false),
        (&small.to_owned(), true, false),
    ] {
        let mut doc = doc();
        let script = external_script(&mut doc);
        let fetcher = MapFetcher::new().with(url.as_str(), "text/javascript", source.clone());
        let mut f = fixture_with(&ScriptEngine::new(), doc, fetcher);
        if import {
            f.ctx.run_module("import './m.js';", &page, None);
        } else {
            let element = (!inline).then_some(script);
            f.ctx.run_module(source, &url, element);
        }
        assert!(f.errors().is_empty(), "{:?}", f.errors());
        let expected = if source.len() < 1000 {
            "function kept() { return 1; }"
        } else {
            assert_eq!(f.eval("lib.f7(1, 2)"), "10");
            texts
        };
        assert_eq!(
            f.eval("shapes.map(String).join('\\n')"),
            expected,
            "import: {import}, inline: {inline}"
        );
        f.ctx.collect_garbage();
        heaps.push(f.ctx.heap_bytes());
    }
    let limit = heaps[0] - (200 << 10);
    assert!(heaps[1] < limit && heaps[2] < limit, "{heaps:?}");
}

/// MediaWiki's module store: the first load saves `String(declarator)` of
/// functions of a large (stripped) external script to `localStorage`, the
/// next document of the same origin evaluates the saved text instead of
/// fetching the module again.
#[test]
fn stripped_function_source_survives_the_module_store_round_trip() {
    let loader = format!(
        "var ran = [];\n\
         function impl(declarator) {{ var d = declarator(); ran.push(d[0]); d[1](); }}\n\
         var stored = localStorage.getItem('store');\n\
         if (stored) {{ (0, eval)(stored); ran.push('from store'); }} else {{\n\
           var decl = function () {{ return ['mod@1', function ($, require) {{ ran.push('body ' + `${{'}}'}}`.length); }}]; }};\n\
           impl(decl);\n\
           localStorage.setItem('store', 'impl(' + String(decl) + ');');\n\
         }}\n\
         /*{}*/",
        "x".repeat(20 << 10)
    );
    let url = Url::parse("https://example.com/w/load.php?modules=startup").unwrap();
    let engine = ScriptEngine::new();
    for expected in ["mod@1,body 1", "mod@1,body 1,from store"] {
        let mut doc = doc();
        let script = external_script(&mut doc);
        let fetcher = MapFetcher::new().with(url.as_str(), "text/javascript", loader.clone());
        let mut f = fixture_with(&engine, doc, fetcher);
        f.ctx.run_classic(&loader, &url, Some(script));
        assert!(f.errors().is_empty(), "{:?}", f.errors());
        assert_eq!(f.eval("ran"), expected);
    }
}

/// The text of a stripped script is not kept: `toString` fetches it again
/// (once per entry) and only returns it when it is exactly what ran;
/// otherwise the function reports native code.
#[test]
fn stripped_function_source_is_fetched_again_and_verified() {
    let lib = format!(
        "var answer = function named(a) {{ return a + 1; }}, other = () => 7;\n/*{}*/",
        "x".repeat(20 << 10)
    );
    let url = Url::parse("https://example.com/lib.js").unwrap();
    let native = "function named() { [native code] }";
    // (served body, toString result, fetches after a second entry)
    let cases = [
        (Some(lib.clone()), "function named(a) { return a + 1; }", 2),
        // Changed text: refused, never fetched again.
        (Some(lib.replace("a + 1", "a + 2")), native, 1),
        (
            Some("\u{feff}".to_owned() + &lib),
            "function named(a) { return a + 1; }",
            2,
        ),
        // Failed fetch: retried in every entry.
        (None, native, 3),
    ];
    for (body, expected, fetches) in cases {
        let mut doc = doc();
        let script = external_script(&mut doc);
        let fetcher = match &body {
            Some(b) => MapFetcher::new().with(url.as_str(), "text/javascript", b.clone()),
            None => MapFetcher::new(),
        };
        let mut f = fixture_with(&ScriptEngine::new(), doc, fetcher);
        f.ctx.run_classic(&lib, &url, Some(script));
        assert!(f.errors().is_empty(), "{:?}", f.errors());
        assert_eq!(
            f.eval("String(answer) + '|' + answer.toString()"),
            format!("{expected}|{expected}")
        );
        let fetcher = f.fetcher.clone();
        let urls = || {
            fetcher
                .requests()
                .into_iter()
                .map(|r| r.url)
                .collect::<Vec<_>>()
        };
        assert_eq!(urls(), vec![url.clone()], "one fetch per entry: {body:?}");
        // (What was asked for before is known.)
        assert_eq!(f.eval("answer.toString()"), expected);
        f.eval("other.toString()");
        assert_eq!(urls().len(), fetches, "{body:?}");
    }
}

/// A handler accessor copied onto the window (Fox News' scripts) does not
/// send event dispatch into endless recursion; the window's own handler
/// still runs.
#[test]
fn window_handler_accessor_copies_do_not_recurse() {
    let mut f = fixture();
    f.run(
        "let p = HTMLElement.prototype, d; while (p && !(d = Object.getOwnPropertyDescriptor(p, 'onloadstart'))) p = Object.getPrototypeOf(p);
         Object.defineProperty(window, 'onloadstart', d);
         window.n = 0; window.onmessage = () => n++;
         window.dispatchEvent(new Event('loadstart'));
         window.dispatchEvent(new MessageEvent('message'));",
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(f.eval("n"), "1");
}

/// An event queued for a node whose slot was recycled (removed, wrapper
/// collected) is dropped, and the slot's next node gets a wrapper of its
/// own kind (Twitch's React got a `Comment` wrapper from `createElement`).
#[test]
fn events_for_recycled_nodes_are_dropped() {
    let mut f = fixture();
    let raw = f.node_id(
        "(() => { const c = document.createComment('x'); document.body.appendChild(c); c.remove(); return c; })()",
    );
    let id = NodeId::from_index(raw);
    f.ctx.collect_garbage();
    f.ctx.run_pending(Instant::now());
    assert!(f.host.borrow().document().is_recycled(id));
    let prevented = f.ctx.dispatch_event(
        EventTarget::Node(id),
        &DomEvent::simple("load", false, true),
    );
    assert!(!prevented);
    f.host.borrow_mut().document_mut().release_recycled();
    f.run("window.d = document.createElement('div');");
    assert_eq!(f.node_id("d"), raw);
    assert_eq!(
        f.eval("[d instanceof HTMLDivElement, d.nodeType].join()"),
        "true,1"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Worker scripts from another origin throw `SecurityError` at construction
/// (bot checks probe `chrome://juggler/content`); `data:` scripts start.
#[test]
fn cross_origin_worker_scripts_throw() {
    let mut f = fixture();
    assert_eq!(
        f.eval(
            "(() => { const r = []; for (const u of ['chrome://juggler/content', 'data:text/javascript,1']) { \
               try { new Worker(u).terminate(); r.push('ok'); } catch (e) { r.push(e.name + ': ' + e.message); } } \
               return r.join(' | '); })()"
        ),
        "SecurityError: Failed to construct 'Worker': Script at 'chrome://juggler/content' cannot be accessed from origin 'https://example.com'. | ok"
    );
}

/// The locale-sensitive built-ins format through `Intl` from the first call,
/// before any DOM access (walmart.com's React hydration compared server
/// HTML `3:04 PM` with the client's).
#[test]
fn locale_builtins_format_like_chrome_from_the_start() {
    let mut f = fixture();
    assert_eq!(
        f.eval(
            "((d) => [d.toLocaleTimeString('en-US', { timeZone: 'UTC' }), d.toLocaleDateString('en-GB', { timeZone: 'UTC' }), (1234567.891).toLocaleString(), d.toLocaleString('en-US', { timeZone: 'UTC', hour: 'numeric', minute: '2-digit' })].join('|'))(new Date(Date.UTC(2026, 11, 19, 15, 4, 5)))"
        ),
        "3:04:05 PM|19/12/2026|1,234,567.891|3:04 PM"
    );
}

/// Desktop Chrome's device and session members of `navigator`: Web Locks
/// serialize same-name requests, Media Session keeps its metadata,
/// geolocation is denied, the connection reads 4G, the memory is one of the
/// rounded amounts.
#[test]
fn navigator_device_and_session_apis() {
    let mut f = fixture();
    f.run(
        "var out = [];\n\
         navigator.locks.request('k', async l => { out.push('a1 ' + l.name + ' ' + l.mode); await null; out.push('a2'); });\n\
         navigator.locks.request('k', l => out.push('b'));\n\
         navigator.mediaSession.metadata = new MediaMetadata({ title: 't', artist: 'x' });\n\
         navigator.mediaSession.setActionHandler('play', () => {});\n\
         navigator.geolocation.getCurrentPosition(() => out.push('pos'), e => out.push('geo ' + e.code));\n\
         out.push([navigator.connection.effectiveType, [2, 4, 8, 16, 32].includes(navigator.deviceMemory), navigator.mediaSession.metadata.title, navigator.userActivation.hasBeenActive, String(navigator.locks)].join(' '));",
    );
    f.ctx
        .run_pending(Instant::now() + Duration::from_millis(10));
    f.ctx
        .run_pending(Instant::now() + Duration::from_millis(20));
    assert_eq!(
        f.eval("out.join('|')"),
        "4g true t false [object LockManager]|a1 k exclusive|a2|b|geo 1"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// `cookieStore` reads and writes the document's cookies (microsoft.com
/// reads it unguarded) and Chrome's deprecated storage quota objects
/// answer `queryUsageAndQuota` (cnn.com probes it).
#[test]
fn cookie_store_and_storage_quota() {
    let mut f = fixture();
    f.run(
        "var out = [], jar = 'b=2';\n\
         Object.defineProperty(document, 'cookie', { get() { return jar; }, set(v) { out.push('set ' + v); jar += '; ' + v.split(';')[0]; } });\n\
         cookieStore.set('a', '1').then(() => cookieStore.get('a')).then(c => out.push(c.name + '=' + c.value))\n\
           .then(() => cookieStore.getAll()).then(l => out.push(l.length))\n\
           .then(() => cookieStore.get('missing')).then(c => out.push(String(c)));\n\
         navigator.webkitTemporaryStorage.queryUsageAndQuota((u, q) => out.push(u + ' ' + (q > 0)));",
    );
    f.ctx
        .run_pending(Instant::now() + Duration::from_millis(10));
    f.ctx
        .run_pending(Instant::now() + Duration::from_millis(20));
    assert_eq!(
        f.eval("out.sort().join('|')"),
        "0 true|2|a=1|null|set a=1; path=/; samesite=strict; secure"
    );
    assert_eq!(f.eval("String(cookieStore)"), "[object CookieStore]");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// `PerformanceObserver` delivers user-timing, navigation, paint and resource
/// entries (queued into a microtask like Chrome), supports `buffered`,
/// `takeRecords` and skips unsupported entry types (a warning, as Chrome).
#[test]
fn performance_observer_delivers_entries() {
    let mut f = fixture();
    f.run(
        "var seen = []; var calls = 0;\n\
         var po = new PerformanceObserver((list) => { calls++; for (const e of list.getEntries()) seen.push(e.entryType + ':' + e.name); });\n\
         po.observe({ entryTypes: ['mark', 'resource'] });\n\
         performance.mark('x');",
    );
    let now = Instant::now();
    f.ctx
        .resource_timing(&lumen_common::script::ResourceTiming {
            url: "https://example.com/a.js".to_owned(),
            initiator: "script".to_owned(),
            start: now,
            end: now + Duration::from_millis(3),
            transfer_size: 42,
            encoded_body_size: 42,
            decoded_body_size: 42,
            tainting: Tainting::Basic,
            fetch: None,
        });
    f.ctx.run_pending(Instant::now());
    // The mark was delivered when its task ended; the resource row recorded
    // afterwards is a second callback.
    assert_eq!(
        f.eval("calls + ' ' + seen.join(',')"),
        "2 mark:x,resource:https://example.com/a.js"
    );
    assert_eq!(
        f.eval("PerformanceObserver.supportedEntryTypes.join(',')"),
        "element,event,first-input,largest-contentful-paint,layout-shift,long-animation-frame,longtask,mark,measure,navigation,paint,resource,visibility-state"
    );
    f.ctx.paint_timing(true, true);
    f.run(
        "var buffered = [];\n\
         new PerformanceObserver((l) => { for (const e of l.getEntries()) buffered.push(e.entryType); }).observe({ type: 'navigation', buffered: true });\n\
         new PerformanceObserver((l) => { for (const e of l.getEntries()) buffered.push(e.name); }).observe({ type: 'paint', buffered: true });",
    );
    f.ctx.run_pending(Instant::now());
    assert_eq!(
        f.eval("buffered.join(',')"),
        "navigation,first-paint,first-contentful-paint"
    );
    f.run(
        "var po2 = new PerformanceObserver(() => {}); po2.observe({ type: 'mark' }); performance.mark('y');\n\
         console.log(po2.takeRecords().length);\n\
         try { po2.observe({ type: 'bogus' }); console.log('skipped'); } catch (e) { console.log(e.name); }\n\
         try { po2.observe({}); } catch (e) { console.log(e.name); }",
    );
    assert_eq!(
        f.host
            .borrow()
            .logs()
            .iter()
            .rev()
            .take(3)
            .cloned()
            .collect::<Vec<_>>(),
        ["TypeError", "skipped", "1"]
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// `performance.getEntriesByType('navigation'/'resource'/'paint')`: document
/// timing milestones, subresource rows fed by the host, and paint entries.
#[test]
fn performance_navigation_and_resource_timing() {
    let mut f = fixture();
    f.ctx.paint_timing(true, true);
    let now = Instant::now();
    f.ctx
        .resource_timing(&lumen_common::script::ResourceTiming {
            url: "https://example.com/app.js".to_owned(),
            initiator: "script".to_owned(),
            start: now,
            end: now + Duration::from_millis(5),
            transfer_size: 900,
            encoded_body_size: 800,
            decoded_body_size: 1000,
            tainting: Tainting::Basic,
            fetch: None,
        });
    f.ctx.dispatch_event(
        EventTarget::Node(NodeId::ROOT),
        &DomEvent::simple("DOMContentLoaded", true, false),
    );
    f.ctx
        .dispatch_event(EventTarget::Window, &DomEvent::simple("load", false, false));
    f.run(
        r#"const n = performance.getEntriesByType('navigation')[0];
           const r = performance.getEntriesByType('resource')[0];
           const p = performance.getEntriesByType('paint');
           console.log([
             n instanceof PerformanceNavigationTiming && n instanceof PerformanceEntry,
             n.name, n.entryType, n.startTime, n.type, n.redirectCount,
             n.domContentLoadedEventStart > 0, n.loadEventEnd >= n.loadEventStart,
             n.fetchStart, n.responseEnd,
             r.name, r.initiatorType, r.entryType, r.startTime >= 0, r.duration > 0,
             r.transferSize, r.encodedBodySize, r.decodedBodySize,
             r instanceof PerformanceResourceTiming,
             p.map(e => e.name).join('+'), p.every(e => e instanceof PerformancePaintTiming),
             // Never recorded here, but pages test them (Expedia).
             [PerformanceEventTiming, LargestContentfulPaint, LayoutShift].every(C => C.prototype instanceof PerformanceEntry),
           ].join('|'));"#,
    );
    assert_eq!(
        f.host.borrow().logs().last().unwrap(),
        &format!(
            "true|{}|navigation|0|navigate|0|true|true|0|0|https://example.com/app.js|script|resource|true|true|900|800|1000|true|first-paint+first-contentful-paint|true|true",
            DOC_URL
        )
    );
    // Buffer size and clearing: a full buffer keeps its rows, then none.
    f.run("performance.setResourceTimingBufferSize(1);");
    let now = Instant::now();
    for i in 0..3 {
        f.ctx
            .resource_timing(&lumen_common::script::ResourceTiming {
                url: format!("https://example.com/{i}.png"),
                initiator: "img".to_owned(),
                start: now,
                end: now + Duration::from_millis(1),
                transfer_size: 10,
                encoded_body_size: 10,
                decoded_body_size: 10,
                tainting: Tainting::Basic,
                fetch: None,
            });
    }
    assert_eq!(
        f.eval("performance.getEntriesByType('resource').map(e => e.name).join(',')"),
        "https://example.com/app.js"
    );
    f.run("performance.clearResourceTimings();");
    assert_eq!(
        f.eval("performance.getEntriesByType('resource').length"),
        "0"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn document_write_inserts_after_the_script() {
    let mut doc = doc();
    let body = doc.body().unwrap();
    let script = doc.create_element("script", vec![]);
    let c = doc.element_by_id("c").unwrap();
    doc.insert_before(body, script, c);
    let mut f = fixture_with(&ScriptEngine::new(), doc, MapFetcher::new());
    let url = Url::parse(DOC_URL).unwrap();
    f.ctx.run_classic(
        "document.write('<i id=\"w\">written</i>'); console.log(document.currentScript.tagName);",
        &url,
        Some(script),
    );
    {
        let host = f.host.borrow();
        let w = host.doc.element_by_id("w").expect("written");
        assert_eq!(host.doc.node(script).next_sibling(), Some(w));
        assert_eq!(host.logs(), ["SCRIPT"]);
    }
    f.ctx.dispatch_event(
        EventTarget::Node(NodeId::ROOT),
        &DomEvent::simple("readystatechange", false, false),
    );
    f.ctx
        .run_classic("document.write('late')", &url, Some(script));
    assert!(
        f.host
            .borrow()
            .console()
            .iter()
            .any(|(l, t)| *l == ConsoleLevel::Warn && t.contains("ignored"))
    );
    assert_eq!(f.eval("document.readyState"), "interactive");
}

#[test]
fn computed_style_pseudo_uses_its_own_box() {
    use lumen_common::style::{ComputedStyle, Display, PseudoElement, TransformOp};
    let mut f = fixture();
    let a = id_of(&f, "a");
    {
        let mut host = f.host.borrow_mut();
        host.pseudo_styles.insert(
            (a, PseudoElement::Before),
            Arc::new(ComputedStyle {
                display: Display::Block,
                transform_matrix: Some(Arc::from([TransformOp::Linear([0.0, 1.0, -1.0, 0.0])])),
                ..ComputedStyle::default()
            }),
        );
        host.pseudo_rects.insert(
            (a, PseudoElement::Before),
            lumen_common::geom::Rect::new(0.0, 0.0, 5.0, 3.0),
        );
    }
    let cs = "getComputedStyle(document.getElementById('a'), '::before')";
    // The pseudo box's own used size, not the button's 100×20 box.
    assert_eq!(f.eval(&format!("{cs}.height")), "3px");
    assert_eq!(f.eval(&format!("{cs}.width")), "5px");
    assert_eq!(
        f.eval(&format!("{cs}.transform")),
        "matrix(0, 1, -1, 0, 0, 0)"
    );
}

/// `innerText`: rendered text with block breaks (more cases in the shell's
/// `page_text` test); an element that is not
/// being rendered (`display: none`, here `<head>`) returns its text
/// content, as in Chrome.
#[test]
fn inner_text_renders_blocks_and_falls_back_to_text_content() {
    let mut f = fixture();
    assert_eq!(
        f.eval(
            "(() => { const d = document.createElement('div'); \
             d.innerHTML = '<p>One</p><p>Two  <b>x</b></p><script>s</script>'; \
             document.body.append(d); \
             const t = document.createElement('title'); t.textContent = 'T'; document.head.append(t); \
             return JSON.stringify([d.innerText, document.head.innerText === document.head.textContent, \
               document.head.innerText.includes('T')]); })()"
        ),
        r#"["One\n\nTwo x",true,true]"#
    );
}

#[test]
fn geometry_and_viewport() {
    let mut f = fixture();
    let a = id_of(&f, "a");
    let y = 20 * a.index();
    assert_eq!(
        f.eval("JSON.stringify(document.getElementById('a').getBoundingClientRect())"),
        format!(
            "{{\"x\":10,\"y\":{y},\"width\":100,\"height\":20,\"top\":{y},\"right\":110,\"bottom\":{},\"left\":10}}",
            y + 20
        )
    );
    assert_eq!(
        f.eval("innerWidth + 'x' + innerHeight + ' ' + document.documentElement.scrollHeight"),
        "800x600 2000"
    );
    assert_eq!(
        f.eval("getComputedStyle(document.getElementById('a')).display"),
        "block"
    );
    assert_eq!(f.eval("matchMedia('(min-width: 600px)').matches + ' ' + matchMedia('(max-width: 600px)').matches"), "true false");
    assert_eq!(
        f.eval("matchMedia('(prefers-color-scheme: dark)').matches"),
        "false"
    );
    f.host.borrow_mut().viewport.preferred_color_scheme = lumen_common::style::ColorScheme::Dark;
    assert_eq!(
        f.eval("matchMedia('(prefers-color-scheme: dark)').matches + ' ' + matchMedia('(prefers-color-scheme: light)').matches"),
        "true false"
    );
    f.run("scrollTo(0, 300); console.log(scrollY);");
    assert!(
        f.host
            .borrow()
            .events
            .contains(&EngineEvent::ScrollTo(Point::new(0.0, 300.0)))
    );
    assert_eq!(f.host.borrow().logs().last().unwrap(), "300");
}

#[test]
fn animation_frames_and_visibility() {
    let mut f = fixture();
    assert!(!f.ctx.wants_animation_frame());
    f.run("requestAnimationFrame(t => console.log('frame ' + t)); document.addEventListener('visibilitychange', () => console.log(document.visibilityState));");
    assert!(f.ctx.wants_animation_frame());
    f.ctx.run_animation_frame(16.0);
    assert!(!f.ctx.wants_animation_frame());
    f.ctx.set_visible(false);
    assert_eq!(f.host.borrow().logs(), ["frame 16", "hidden"]);
    // Hidden: timers run at most once per second.
    f.run("setInterval(() => console.log('tick'), 10);");
    let t0 = Instant::now();
    f.ctx.run_pending(t0 + Duration::from_millis(20));
    let next = f.ctx.next_wakeup().unwrap();
    assert!(next >= t0 + Duration::from_millis(1020), "{:?}", next - t0);
}

#[test]
fn hidden_timers_unthrottled_when_pref_off() {
    let prefs = Arc::new(lumen_common::prefs::EnginePrefs::default());
    let mut f = fixture_prefs(prefs.clone());
    f.ctx.set_visible(false);
    f.run("setInterval(() => console.log('tick'), 10);");
    prefs.set(lumen_common::prefs::Prefs {
        throttle_background: false,
        ..Default::default()
    });
    let t0 = Instant::now();
    f.ctx.run_pending(t0 + Duration::from_millis(20));
    let next = f.ctx.next_wakeup().unwrap();
    assert!(next < t0 + Duration::from_millis(100), "{:?}", next - t0);
    // Back on: the hidden rate applies again.
    prefs.set(lumen_common::prefs::Prefs::default());
    f.ctx.run_pending(t0 + Duration::from_millis(40));
    let next = f.ctx.next_wakeup().unwrap();
    assert!(next >= t0 + Duration::from_millis(1000), "{:?}", next - t0);
}

#[test]
fn navigator_privacy_signals_follow_prefs() {
    let mut f = fixture();
    assert_eq!(
        f.eval("String(navigator.doNotTrack) + ' ' + navigator.globalPrivacyControl"),
        "null false"
    );
    let prefs = Arc::new(lumen_common::prefs::EnginePrefs::new(
        lumen_common::prefs::Prefs {
            do_not_track: true,
            global_privacy_control: true,
            ..Default::default()
        },
    ));
    let mut f = fixture_prefs(prefs);
    assert_eq!(
        f.eval("navigator.doNotTrack + ' ' + navigator.globalPrivacyControl"),
        "1 true"
    );
}

/// Who hears of a change: by target, `subtree`, kind and filter, also after
/// options changed, observers went and nodes left (which stay observed until
/// the callbacks ran).
#[test]
fn mutation_observers_hear_what_they_asked_for() {
    let mut f = fixture();
    f.run(
        r#"
        document.body.innerHTML = '<div id=p><p id=q><b id=r></b></p></div>';
        const $ = id => document.getElementById(id), p = $('p'), q = $('q'), r = $('r');
        window.heard = [];
        const watch = (name, target, opts) => {
          const mo = new MutationObserver(l => heard.push(name + ' ' + l.map(x => x.type.slice(0, 5) + (x.attributeName || '') + '@' + (x.target.id || x.target.nodeName) + (x.oldValue ?? '')).join()));
          mo.observe(target, opts);
          return mo;
        };
        window.a = watch('all', p, { childList: true, attributes: true, characterData: true, subtree: true, attributeOldValue: true });
        window.b = watch('own', p, { attributes: true });
        window.c = watch('filter', p, { attributes: true, attributeFilter: ['title', 'lang'], subtree: true });
        window.d = watch('deep', q, { childList: true, subtree: true });
        window.step = f => { heard.length = 0; f(); return Promise.resolve().then(() => heard.join(' | ')).then(t => console.log(t)); };
        "#,
    );
    let mut last = |js: &str| {
        f.run(&format!("step(() => {{ {js} }})"));
        f.host.borrow().logs().last().cloned().unwrap_or_default()
    };
    let r = "const r = document.getElementById('r') || window.kept, q = document.getElementById('q'), p = document.getElementById('p');";
    let mut step = |js: &str| last(&format!("{r} {js}"));
    assert_eq!(
        step("r.title = 'x'"),
        "all attrititle@r | filter attrititle@r"
    );
    assert_eq!(
        step("p.className = 'x'"),
        "all attriclass@p | own attriclass@p"
    );
    assert_eq!(step("r.className = 'x'"), "all attriclass@r");
    assert_eq!(
        step("r.append('t'); r.firstChild.data = 'u'"),
        "all child@r,chara@#text | deep child@r"
    );
    // Once in the tree and once away from it.
    assert_eq!(
        step("window.kept = r; r.remove(); r.lang = 'de'; r.id = 's'; r.append('v')"),
        "all child@q,attrilang@s,attriid@sr,child@s | filter attrilang@s | deep child@q,child@s"
    );
    assert_eq!(step("r.lang = 'en'"), "");
    // Other options replace the old ones; what disconnects hears no more.
    assert_eq!(
        step(
            "c.observe(p, { attributes: true, attributeFilter: ['class'] }); a.disconnect(); p.title = 'y'; p.className = 'z'; q.className = 'z'"
        ),
        "own attrititle@p,attriclass@p | filter attriclass@p"
    );
}

#[test]
fn mutation_observer_sees_script_mutations() {
    let mut f = fixture();
    f.run(
        "new MutationObserver(recs => console.log(recs.map(r => r.type + ':' + (r.attributeName || r.addedNodes.length)).join())).observe(document.body, {childList: true, attributes: true, subtree: true});
         document.body.appendChild(document.createElement('div'));
         document.getElementById('a').title = 't';",
    );
    assert_eq!(f.host.borrow().logs(), ["childList:1,attributes:title"]);
}

#[test]
fn urls_encoding_and_misc_globals() {
    let mut f = fixture();
    assert_eq!(
        f.eval("new URL('../x?a=1&b=2#h', 'https://e.test/p/q').href"),
        "https://e.test/x?a=1&b=2#h"
    );
    assert_eq!(f.eval("new URLSearchParams('a=1&b=x%20y').get('b')"), "x y");
    assert_eq!(f.eval("(() => { const u = new URL('https://e.test/'); u.searchParams.set('k', 'v w'); return u.href; })()"), "https://e.test/?k=v+w");
    assert_eq!(f.eval("btoa('hi') + atob('aGk=')"), "aGk=hi");
    assert_eq!(
        f.eval("new TextDecoder().decode(new TextEncoder().encode('héllo'))"),
        "héllo"
    );
    assert_eq!(f.eval("crypto.randomUUID().length"), "36");
    assert_eq!(f.eval("navigator.userAgent.includes('Lumen')"), "true");
    assert_eq!(f.eval("typeof document.cookie"), "string");
    assert_eq!(f.eval("new CustomEvent('x', {detail: 3}).detail"), "3");
    assert_eq!(
        f.eval("document.createElement('input') instanceof HTMLInputElement"),
        "true"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn popups_need_user_activation() {
    let mut f = fixture();
    f.run("window.w0 = open('/popup')");
    assert_eq!(f.eval("w0"), "null");
    assert!(f.host.borrow().window_calls.is_empty());
    f.run("document.getElementById('c').addEventListener('click', () => { window.w1 = open('/popup'); window.w2 = open('/x', '', 'noopener'); });");
    let c = id_of(&f, "c");
    let press = DomEvent {
        event_type: "mousedown",
        ..click(c)
    };
    f.ctx.dispatch_event(EventTarget::Node(c), &press);
    f.ctx.dispatch_event(EventTarget::Node(c), &click(c));
    // One gesture opens one window, also a moment later.
    assert_eq!(
        f.eval("[!!w1, w2, navigator.userActivation.isActive]"),
        "true,,false"
    );
    f.ctx.dispatch_event(EventTarget::Node(c), &press);
    assert_eq!(f.eval("navigator.userActivation.isActive"), "true");
    f.eval("open('/x', '', 'noopener')");
    let host = f.host.borrow();
    let events = &host.events;
    assert_eq!(host.window_calls, ["open https://example.com/popup \"\""]);
    assert!(events.iter().any(|e| matches!(
        e,
        EngineEvent::OpenUrl {
            disposition: Disposition::NewForegroundTab,
            ..
        }
    )));
}

#[test]
fn console_is_rate_limited() {
    let mut f = fixture();
    f.run("for (let i = 0; i < 500; i++) console.log(i); console.log('x'.repeat(10000));");
    let logs = f.host.borrow().logs();
    assert_eq!(logs.len(), 100);
}

#[test]
fn javascript_url_runs() {
    let mut f = fixture();
    f.ctx
        .run_javascript_url(&Url::parse("javascript:console.log(%27js%20url%27)").unwrap());
    assert_eq!(f.host.borrow().logs(), ["js url"]);
}

/// The `win` chunk's event classes are reachable as globals before anything
/// else loads that chunk (YouTube's Polymer reads `AnimationEvent` first).
#[test]
fn lazy_win_event_classes() {
    let mut f = fixture();
    assert_eq!(
        f.eval("typeof AnimationEvent + ' ' + typeof TransitionEvent + ' ' + ('AnimationEvent' in window)"),
        "function function true"
    );
    f.run(
        "const e = new AnimationEvent('animationend', { animationName: 'a', elapsedTime: 2 });
         const t = new TransitionEvent('transitionend', { propertyName: 'opacity' });
         console.log(e.animationName + ' ' + e.elapsedTime + ' ' + t.propertyName + ' ' + (e instanceof Event));",
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(f.host.borrow().logs().last().unwrap(), "a 2 opacity true");
}

#[test]
fn lazy_chunks_load_cleanly() {
    let mut f = fixture();
    // `dom` chunk, reached through the prototype layers.
    assert_eq!(f.eval("document.createElement('input').type"), "text");
    assert_eq!(f.eval("(() => { const i = document.createElement('input'); i.type = 'checkbox'; i.click(); return i.checked; })()"), "true");
    assert_eq!(
        f.eval("document.body.hidden + ' ' + document.body.tabIndex"),
        "false -1"
    );
    assert_eq!(
        f.eval("document.createTreeWalker(document.body, NodeFilter.SHOW_ELEMENT).nextNode().id"),
        "a"
    );
    assert_eq!(
        f.eval("document.createTextNode('ab').splitText(1).data"),
        "b"
    );
    assert_eq!(
        f.eval(
            "document.compatMode + ' ' + (document.implementation.createHTMLDocument('t').title)"
        ),
        "CSS1Compat t"
    );
    assert_eq!(
        f.eval(
            "new DOMParser().parseFromString('<p>x</p>', 'text/html').documentElement.textContent"
        ),
        "x"
    );
    assert_eq!(f.eval("document.getElementById('a') instanceof HTMLDivElement && document.body instanceof HTMLElement"), "true");
    // `win` chunk.
    assert_eq!(
        f.eval("typeof localStorage.getItem + typeof matchMedia + typeof structuredClone({a: 1}) + location.protocol + history.length"),
        "functionfunctionobjecthttps:1"
    );
    assert_eq!(f.eval("new MessageEvent('message', {data: 2}).data"), "2");
    f.run("console.log({x: [1, 'a']}, document.body)");
    assert_eq!(
        f.host.borrow().logs().last().unwrap(),
        "{x: [1, \"a\"]} <body>"
    );
    // `net`, `url`, `extra` chunks.
    assert_eq!(f.eval("[fetch, URL, MutationObserver, AbortController, Blob, XMLHttpRequest].map(x => typeof x).join()"), "function,function,function,function,function,function");
    assert_eq!(
        f.eval("'onclick' in document.body && 'onload' in window && !('ontouchstart' in window)"),
        "true"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Logging never runs page code: getters, `toString`/`valueOf` and proxy
/// traps of logged values stay untouched (anti-debugging checks, e.g.
/// Cloudflare Turnstile's, treat a call as "devtools open").
#[test]
fn console_formatting_runs_no_page_code() {
    let mut f = fixture();
    f.run(
        "window.hits = [];
         const hit = k => { hits.push(k); return 'x'; };
         const el = document.createElement('a');
         el.setAttribute('id', 'real');
         Object.defineProperty(el, 'id', { get: () => hit('id') });
         const err = new Error('boom');
         Object.defineProperty(err, 'stack', { get: () => hit('stack') });
         const obj = { a: 1, get b() { return hit('b'); }, toString: () => hit('toString') };
         const num = { valueOf: () => (hit('valueOf'), 3) };
         const fn = function named() {};
         Object.defineProperty(fn, 'name', { get: () => hit('name') });
         const px = new Proxy({}, { get: () => hit('get'), ownKeys: () => (hit('ownKeys'), []), getPrototypeOf: () => (hit('proto'), null) });
         console.log(el, err, obj, fn, px);
         console.log('%d|%s|%o', num, obj, err);",
    );
    let logs = f.host.borrow().logs();
    assert_eq!(f.eval("hits.join()"), "", "{logs:?}");
    assert_eq!(
        logs[logs.len() - 2],
        "<a id=\"real\"> Error: boom {a: 1, b: [Getter], toString: ƒ toString()} ƒ anonymous() Proxy {}"
    );
    assert_eq!(
        logs[logs.len() - 1],
        "NaN|{a: 1, b: [Getter], toString: ƒ toString()}|Error: boom"
    );
}

/// Handler IDL attributes are accessor properties of a prototype, as in
/// Chrome: code walks the chain for the own `onerror` and calls its getter.
#[test]
fn handler_attributes_are_prototype_accessors() {
    let mut f = fixture();
    assert_eq!(
        f.eval(
            "(() => { const el = document.createElement('script');
             const fn = () => {};
             el.onerror = fn;
             let p = el;
             while (p && !p.hasOwnProperty('onerror')) p = Object.getPrototypeOf(p);
             const d = Object.getOwnPropertyDescriptor(p, 'onerror');
             d.set.call(el, null);
             const cleared = el.onerror === null;
             d.set.call(el, fn);
             return [p !== el, typeof d.get, d.get.name, d.get.call(el) === fn, cleared, el.hasOwnProperty('onerror'), 'onfoo' in el].join(); })()"
        ),
        "true,function,get onerror,true,true,false,false"
    );
    // A property defined on that prototype replaces the attribute there.
    assert_eq!(
        f.eval(
            "(() => { const el = document.createElement('img');
             let p = el;
             while (!p.hasOwnProperty('onload')) p = Object.getPrototypeOf(p);
             Object.defineProperty(p, 'onload', { value: 5 });
             return [el.onload, p.hasOwnProperty('onload'), Object.getOwnPropertyDescriptor(p, 'onload').value].join(); })()"
        ),
        "5,true,5"
    );
}

/// `iframe.sandbox` reflects the attribute as a token list (brandmetrics
/// refuses to start without it) and knows Chrome's sandbox keywords.
#[test]
fn iframe_sandbox_is_a_token_list() {
    let mut f = fixture();
    assert_eq!(
        f.eval(
            "(() => { const i = document.createElement('iframe');
             const had = 'sandbox' in i;
             i.sandbox.add('allow-scripts', 'allow-same-origin');
             return [had, i.getAttribute('sandbox'), i.sandbox.length, i.sandbox.supports('allow-popups'), i.sandbox.supports('allow-everything')].join(); })()"
        ),
        "true,allow-scripts allow-same-origin,2,true,false"
    );
}

/// `postMessage` needs its message argument (Chrome throws, and
/// Cloudflare Turnstile's widget relies on it: a delivered empty message
/// crashed its handler) and has `length` 1.
#[test]
fn post_message_requires_an_argument() {
    let mut f = fixture();
    assert_eq!(
        f.eval(
            "(() => { const out = [];
             const tryIt = (label, fn) => { try { fn(); out.push(label + ':ok'); } catch (e) { out.push(label + ':' + e.constructor.name + ':' + e.message); } };
             tryIt('window', () => window.postMessage());
             const { port1 } = new MessageChannel();
             tryIt('port', () => port1.postMessage());
             const bc = new BroadcastChannel('x');
             tryIt('bc', () => bc.postMessage());
             bc.close();
             out.push([window.postMessage.length, port1.postMessage.length, bc.postMessage.length].join(''));
             return out.join('|'); })()"
        ),
        "window:TypeError:Failed to execute 'postMessage' on 'Window': 1 argument required, but only 0 present.|\
         port:TypeError:Failed to execute 'postMessage' on 'MessagePort': 1 argument required, but only 0 present.|\
         bc:TypeError:Failed to execute 'postMessage' on 'BroadcastChannel': 1 argument required, but only 0 present.|111"
    );
}

/// `Math` gives V8's (fdlibm) results, not the C runtime's: mingw's x87
/// `sin` reduced large arguments wrongly; `hypot` uses V8's algorithm.
#[test]
fn math_matches_v8() {
    let mut f = fixture();
    assert_eq!(
        f.eval(
            "[Math.sin(1e10), Math.sin(-1e300), Math.cos(1e22), Math.tan(-1e300), Math.exp(1) === Math.E,
              Math.hypot(1, 2, 3), Math.hypot(NaN, Infinity), Math.hypot(1e200, 1e200), Math.hypot(), Math.hypot(-5),
              Math.asinh(1), Math.expm1(1e-10), Math.cbrt(27.5)].join()"
        ),
        "-0.4875060250875107,0.8178819121159085,0.523214785395139,-1.4214488238747245,true,\
         3.741657386773941,Infinity,1.414213562373095e+200,0,5,\
         0.881373587019543,1.00000000005e-10,3.018405368398843"
    );
}

/// `Array.prototype.sort` is adaptive like V8's TimSort (a sorted or
/// reversed array costs n - 1 comparator calls, as in Chrome; CNN sorts
/// thousands of presorted arrays with `localeCompare`) and stays stable;
/// a throwing comparator loses no element.
#[test]
fn array_sort_is_adaptive_and_stable() {
    let mut f = fixture();
    assert_eq!(
        f.eval(
            "(() => { let n = 0; const cnt = (a, b) => (n++, a - b);
             const asc = Array.from({ length: 1000 }, (_, i) => i); asc.sort(cnt); const nAsc = n; n = 0;
             const desc = asc.slice().reverse(); desc.sort(cnt); const nDesc = n;
             const runs = [...Array(500).keys(), ...Array(500).keys()]; runs.sort((a, b) => a - b);
             let seed = 7; const rnd = () => (seed = seed * 16807 % 2147483647);
             const random = Array.from({ length: 2000 }, rnd); const want = random.slice().sort((a, b) => a - b);
             const okRandom = want.every((v, i) => i === 0 || want[i - 1] <= v) && random.sort((a, b) => b - a).every((v, i) => v === want[1999 - i]);
             const recs = Array.from({ length: 300 }, (_, i) => ({ k: i % 7, i }));
             recs.sort((a, b) => a.k - b.k);
             const stable = recs.every((r, i) => i === 0 || recs[i - 1].k < r.k || recs[i - 1].i < r.i);
             const strs = ['b', undefined, 'a', , 'c'].sort();
             const boom = [5, 3, 9, 1, 7, 2]; let calls = 0;
             try { boom.sort((a, b) => { if (++calls === 4) throw 1; return a - b; }); } catch (_) {}
             return [nAsc, nDesc, runs.every((v, i) => i === 0 || runs[i - 1] <= v), okRandom, stable,
                     JSON.stringify(strs), strs.length, 3 in strs, boom.slice().sort((a, b) => a - b).join('')].join(); })()"
        ),
        "999,999,true,true,true,[\"a\",\"b\",\"c\",null,null],5,true,123579"
    );
}

/// Engine error texts and `Function.prototype.toString` of proxies match
/// V8 (fingerprinting scripts compare them); printing a proxy runs none of
/// its traps.
#[test]
fn engine_messages_match_v8() {
    let mut f = fixture();
    assert_eq!(
        f.eval(
            "(() => { const out = [];
             const msg = fn => { try { fn(); return 'ok'; } catch (e) { return e.constructor.name + ':' + e.message; } };
             out.push(msg(() => 'a'.repeat(-1)), msg(() => 'a'.repeat(Infinity)), msg(() => BigInt(1.5)), msg(() => (1).toFixed(101)), msg(() => (1).toPrecision(0)));
             let hits = 0;
             const px = new Proxy(function named() {}, { get(t, k) { hits++; return t[k]; } });
             out.push(Function.prototype.toString.call(px), hits);
             return out.join('|'); })()"
        ),
        "RangeError:Invalid count value: -1|RangeError:Invalid count value: Infinity|\
         RangeError:The number 1.5 cannot be converted to a BigInt because it is not an integer|\
         RangeError:toFixed() digits argument must be between 0 and 100|\
         RangeError:toPrecision() argument must be between 1 and 100|\
         function () { [native code] }|0"
    );
}

/// `Date` strings carry the zone's long name and agree with
/// `getTimezoneOffset()` (both from ICU, like Chrome).
#[test]
fn date_strings_name_the_time_zone() {
    let mut f = fixture();
    assert_eq!(
        f.eval(
            "[new Date(2020, 0, 15), new Date(2020, 6, 15), new Date(1970, 0, 1)].map(d => {
               const m = /GMT([+-])(\\d\\d)(\\d\\d) \\(([^)]+)\\)$/.exec(d.toString());
               if (!m) return 'bad:' + d.toString();
               const off = (m[1] === '-' ? 1 : -1) * (m[2] * 60 + +m[3]);
               return off === d.getTimezoneOffset() ? 'ok' : 'mismatch:' + d.toString() + ':' + d.getTimezoneOffset();
             }).join()"
        ),
        "ok,ok,ok"
    );
}

/// Window and navigator shapes as in Chrome: `frames` is the window with
/// the child frames as indexed properties, `window`/`document` are
/// unforgeable, navigator's members live on `Navigator.prototype`, `Intl`'s
/// are not enumerable, platform functions report Chrome's `length`.
#[test]
fn window_and_navigator_shapes_match_chrome() {
    let mut f = fixture();
    assert_eq!(
        f.eval(
            "(() => { const out = [];
             const fr = document.createElement('iframe');
             fr.name = 'child';
             document.body.appendChild(fr);
             out.push(frames === window, frames.child === fr.contentWindow);
             fr.remove();
             out.push(Object.getOwnPropertyDescriptor(window, 'window').configurable, Object.getOwnPropertyDescriptor(window, 'document').configurable);
             out.push(Object.getOwnPropertyNames(navigator).length, 'userAgent' in Navigator.prototype);
             try { Navigator.prototype.userAgent; out.push('no throw'); } catch (e) { out.push(e.message); }
             out.push(Object.prototype.toString.call(navigator.plugins), navigator.plugins.length, navigator.mimeTypes instanceof MimeTypeArray);
             const pdf = navigator.plugins['PDF Viewer'];
             out.push(pdf === navigator.plugins[0] && navigator.plugins.namedItem('PDF Viewer') === pdf && navigator.plugins.item(9) === null, [pdf.name, pdf.filename, pdf.length, pdf[1].type, navigator.mimeTypes['application/pdf'].enabledPlugin === pdf, Object.keys(navigator.mimeTypes), navigator.pdfViewerEnabled].join());
             out.push([0, 1, 2].map(() => performance.now() * 10).every(t => Math.abs(t - Math.round(t)) < 1e-6), performance.timeOrigin === performance.timeOrigin);
             out.push(Object.keys(Intl).length, typeof Intl.DateTimeFormat);
             out.push([setTimeout, setInterval, clearTimeout, addEventListener, Event, MouseEvent, fetch, document.createElement('div').cloneNode].map(fn => fn.length).join(''));
             out.push(Object.getOwnPropertyNames(performance).length, typeof Performance.prototype.getEntries, typeof performance.memory.jsHeapSizeLimit);
             out.push([screen, crypto, history].map(o => Object.getOwnPropertyNames(o).length).join(''), typeof screen.width, typeof history.pushState);
             out.push([document.implementation, navigator.clipboard, navigator.storage, document.fonts, screen.orientation, performance.navigation, speechSynthesis, external, locationbar].map(o => Object.prototype.toString.call(o).slice(8, -1) + Object.getOwnPropertyNames(o).length).join(' '), typeof DOMImplementation.prototype.createHTMLDocument, speechSynthesis.getVoices().length, toolbar.visible);
             return out.join('|'); })()"
        ),
        "true|true|false|false|0|true|Illegal invocation|[object PluginArray]|5|true|true|PDF Viewer,internal-pdf-viewer,2,text/pdf,true,0,1,true|true|true|0|function|11021110|0|function|number|000|number|function|DOMImplementation0 Clipboard0 StorageManager0 FontFaceSet0 ScreenOrientation0 PerformanceNavigation0 SpeechSynthesis0 External0 BarProp0|function|0|true"
    );
}

/// A message whose data is `undefined` arrives as `undefined` (not the
/// `MessageEvent` default `null`), through the window, a port and a worker.
#[test]
fn undefined_message_data_stays_undefined() {
    let mut f = fixture();
    let child = worker_data_url("onmessage = e => postMessage(typeof e.data);");
    f.run(&format!(
        "console.log('ctor ' + new MessageEvent('message', {{ data: undefined }}).data);
         addEventListener('message', e => console.log('got win:' + typeof e.data));
         postMessage(undefined, '*');
         const {{ port1, port2 }} = new MessageChannel();
         port2.onmessage = e => console.log('got port:' + typeof e.data);
         port1.postMessage(undefined);
         const w = new Worker('{child}');
         w.onmessage = e => console.log('got worker:' + e.data);
         w.postMessage(undefined);"
    ));
    let got = |f: &Fixture| {
        let mut v: Vec<String> = f
            .host
            .borrow()
            .logs()
            .into_iter()
            .filter(|l| l.starts_with("got ") || l.starts_with("ctor "))
            .collect();
        v.sort();
        v
    };
    let done = f.pump_until(Duration::from_secs(5), |f| got(f).len() == 4);
    assert!(done, "{:?} {:?}", f.errors(), got(&f));
    assert_eq!(
        got(&f),
        [
            "ctor null",
            "got port:undefined",
            "got win:undefined",
            "got worker:undefined"
        ]
    );
}

/// Platform functions called with too few arguments throw Chrome's
/// TypeError instead of acting on `undefined` (Turnstile probes
/// `sendBeacon()`/`xhr.open()` and Lumen posted to ".../undefined"), and
/// report Chrome's `length` (the util chunk's table).
#[test]
fn too_few_arguments_throw_like_chrome() {
    let mut f = fixture();
    f.run(
        "window.out = [];
         const msg = fn => { try { fn(); return 'ok'; } catch (e) { return e.constructor.name + ': ' + e.message; } };
         const x = new XMLHttpRequest();
         out.push(msg(() => navigator.sendBeacon()), msg(() => x.open('GET')), msg(() => { x.open('GET', '/'); x.setRequestHeader('a'); }),
           msg(() => history.pushState({})), msg(() => matchMedia()), msg(() => new WebSocket()));
         fetch().then(() => out.push('fetch ok'), e => out.push('fetch ' + e.message));
         out.push([Image.length, Option.length, DOMTokenList.prototype.toggle.length, URLSearchParams.prototype.has.length, WebSocket.length].join(''));",
    );
    f.pump_until(Duration::from_secs(2), |_| false);
    assert_eq!(
        f.eval("out.join('|')"),
        "TypeError: Failed to execute 'sendBeacon' on 'Navigator': 1 argument required, but only 0 present.|\
         TypeError: Failed to execute 'open' on 'XMLHttpRequest': 2 arguments required, but only 1 present.|\
         TypeError: Failed to execute 'setRequestHeader' on 'XMLHttpRequest': 2 arguments required, but only 1 present.|\
         TypeError: Failed to execute 'pushState' on 'History': 2 arguments required, but only 1 present.|\
         TypeError: Failed to execute 'matchMedia' on 'Window': 1 argument required, but only 0 present.|\
         TypeError: Failed to construct 'WebSocket': 1 argument required, but only 0 present.|\
         00111|\
         fetch Failed to execute 'fetch' on 'Window': 1 argument required, but only 0 present."
    );
}

/// `Error.stack` has V8's frames: the browser's own JavaScript and the
/// built-ins it calls are hidden (they are C++ in Chrome), `call`/`apply`
/// too; methods print as `Type.name`, built-ins as `Type.name (<anonymous>)`,
/// constructors as `new Name`; no trailing newline.
#[test]
fn error_stacks_have_v8_frames() {
    let mut f = fixture();
    assert_eq!(
        f.eval(
            r"(() => { const out = [];
             const st = () => new Error('x').stack.split('\n').slice(1, 4).map(l => l.trim().replace(/ \((?!<anonymous>\))[^)]*\)$/, '').replace(/^at [^ ]*:\d+:\d+$/, 'at LOC')).join(',');
             function f() { return st(); }
             out.push(f.call(null), [1].map(function g() { return st(); })[0]);
             let ev; const t = new EventTarget(); t.addEventListener('x', function h() { ev = st(); }); t.dispatchEvent(new Event('x')); out.push(ev);
             let js; JSON.parse('[1]', function rv(k, v) { js = js || st(); return v; }); out.push(js);
             class A { constructor() { out.push(st()); } } new A();
             const s = new Error('y').stack; out.push(/lumen:/.test(s), s.endsWith('\n'));
             return out.join('|'); })()"
        ),
        "at st,at f,at LOC|at st,at g,at Array.map (<anonymous>)|at st,at EventTarget.h,at LOC|\
         at st,at Array.rv,at JSON.parse (<anonymous>)|at st,at new A,at LOC|false|false"
    );
}

#[test]
fn undeclared_globals_throw_reference_errors() {
    let mut f = fixture();
    f.run("try { undeclaredThing; console.log('no'); } catch (e) { console.log(e.name); }");
    assert_eq!(f.host.borrow().logs(), ["ReferenceError"]);
}

#[test]
fn window_handler_properties_and_ready_state() {
    let mut f = fixture();
    f.run("window.onload = () => console.log('loaded:' + document.readyState); document.onreadystatechange = () => console.log(document.readyState);");
    f.ctx.dispatch_event(
        EventTarget::Node(NodeId::ROOT),
        &DomEvent::simple("readystatechange", false, false),
    );
    f.ctx.dispatch_event(
        EventTarget::Node(NodeId::ROOT),
        &DomEvent::simple("readystatechange", false, false),
    );
    f.ctx
        .dispatch_event(EventTarget::Window, &DomEvent::simple("load", false, false));
    assert_eq!(
        f.host.borrow().logs(),
        ["interactive", "complete", "loaded:complete"]
    );
}

/// `performance.timing`: epoch milliseconds from `navigationStart`, load
/// milestones 0 until their events are dispatched (LinkedIn's page-load
/// metric throws on `NaN` and aborts its icon loader).
#[test]
fn performance_timing_records_load_milestones() {
    let mut f = fixture();
    let probe = "{ const t = performance.timing; console.log(String(t.navigationStart > 1e12 && t.navigationStart === Math.floor(performance.timeOrigin)), t.loadEventEnd, Object.prototype.toString.call(t)); }";
    f.run(probe);
    f.ctx.dispatch_event(
        EventTarget::Node(NodeId::ROOT),
        &DomEvent::simple("DOMContentLoaded", true, false),
    );
    f.ctx
        .dispatch_event(EventTarget::Window, &DomEvent::simple("load", false, false));
    f.run("{ const t = performance.timing; const d = t.loadEventEnd - t.navigationStart; console.log(String(d >= 0 && d < 60000), String(t.loadEventStart <= t.loadEventEnd && t.domContentLoadedEventStart <= t.loadEventStart)); }");
    assert_eq!(
        f.host.borrow().logs(),
        ["true 0 [object PerformanceTiming]", "true true"]
    );
}

/// ~300 KB of bundle-style code: 3,000 functions with object literals, then
/// a call of each (the §2.1 probe workload).
fn library_source() -> String {
    let mut src = String::from("var lib = {};\n");
    for i in 0..3000 {
        src.push_str(&format!(
            "lib.f{i} = function (a, b) {{ var o = {{ id: {i}, tags: ['a', a], n: {{ x: a + {i} }} }}; return o.n.x + o.tags.length; }};\n"
        ));
    }
    src.push_str("var total = 0; for (var k in lib) total += lib[k](1, 2);\n");
    src
}

/// Library-like script: measured ≈2.3 MB of JS heap after GC (release;
/// ≈4.2 MB process private bytes, see `process_ram_measurement`).
#[test]
fn library_script_heap() {
    let mut f = fixture();
    let src = library_source();
    assert!((280_000..380_000).contains(&src.len()), "{}", src.len());
    let url = Url::parse("https://example.com/lib.js").unwrap();
    f.ctx.run_classic(&src, &url, None);
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    f.ctx.collect_garbage();
    let bytes = f.ctx.heap_bytes();
    eprintln!("300 KB library heap: {bytes} bytes");
    assert!(bytes < 12 << 20, "{bytes}");
}

/// Private bytes of this process (Windows; via PowerShell).
fn private_bytes() -> u64 {
    let out = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            &format!(
                "(Get-Process -Id {}).PrivateMemorySize64",
                std::process::id()
            ),
        ])
        .output()
        .expect("powershell");
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .expect("private bytes")
}

/// Process-level RAM (run with `--release -- --ignored --nocapture`).
#[test]
#[ignore]
fn process_ram_measurement() {
    let engine = ScriptEngine::new();
    drop(fixture_with(&engine, doc(), MapFetcher::new()));
    let base = private_bytes();
    let mut f = fixture_with(&engine, doc(), MapFetcher::new());
    let empty = private_bytes();
    eprintln!(
        "empty context: +{} KB (heap {} KB)",
        (empty - base) / 1024,
        f.ctx.heap_bytes() / 1024
    );
    let url = Url::parse("https://example.com/lib.js").unwrap();
    f.ctx.run_classic(&library_source(), &url, None);
    f.ctx.collect_garbage();
    let lib = private_bytes();
    eprintln!(
        "+ 300 KB library, after GC: +{} KB (heap {} KB)",
        (lib - base) / 1024,
        f.ctx.heap_bytes() / 1024
    );
    let others: Vec<Fixture> = (0..10)
        .map(|_| {
            let mut o = fixture_with(&engine, doc(), MapFetcher::new());
            o.run("const a = []; for (let i = 0; i < 2000; i++) a.push({i, s: 'x' + i}); JSON.parse(JSON.stringify(a)); document.getElementById('a').style.color = 'red';");
            o.ctx.collect_garbage();
            o
        })
        .collect();
    let ten = private_bytes();
    eprintln!(
        "10 more contexts with a small script: +{} KB per context",
        (ten - lib) / 1024 / 10
    );
    let mut g = fixture_with(&engine, doc(), MapFetcher::new());
    let h0 = g.ctx.heap_bytes();
    g.run("document.body.style.color = 'red'");
    let h1 = g.ctx.heap_bytes();
    g.run("new URL('https://x/'); fetch; new MutationObserver(() => {}); localStorage.length");
    g.ctx.collect_garbage();
    let h2 = g.ctx.heap_bytes();
    g.run("document.createElement('input').value");
    g.ctx.collect_garbage();
    eprintln!(
        "dom chunk: +{} KB heap; net+url+extra+win: +{} KB heap; forms: +{} KB heap",
        (h1 - h0) / 1024,
        (h2 - h1) / 1024,
        (g.ctx.heap_bytes() - h2) / 1024
    );
    drop(others);
    drop(f);
    drop(g);
    let after = private_bytes();
    eprintln!("all dropped: +{} KB", after.saturating_sub(base) / 1024);
}

/// A top-level `var` naming an existing global keeps it, also when the
/// global is defined on first use; a name that is only inherited is new.
#[test]
fn var_keeps_lazy_globals() {
    let mut f = fixture();
    f.run(
        "var IntersectionObserver = typeof IntersectionObserver === 'function' ? IntersectionObserver : 'fake';
         if (0) { var FormData; }
         var toString;
         console.log(typeof IntersectionObserver, typeof FormData, typeof toString);",
    );
    f.run("(0, eval)('var Path2D = Path2D || 5'); console.log(typeof Path2D);");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(
        f.host.borrow().logs(),
        ["function function undefined", "function"]
    );
}

/// Template children are parented to the template's content fragment: a
/// top-level content node has `parentNode === template.content` and a null
/// `parentElement` (Polymer's template binding relies on this).
#[test]
fn template_content_parents() {
    let mut f = fixture();
    f.run(
        "const t = document.createElement('template');
         t.innerHTML = '<div><i id=\"ti\"></i></div>';
         const c = t.content;
         console.log((c.firstChild.parentNode === c) + ' ' + (c.firstChild.parentElement === null) + ' ' + (c.firstChild.firstChild.parentElement === c.firstChild));
         const imp = document.importNode(t.content, true);
         console.log((imp.firstChild.parentElement === null) + ' ' + (imp.firstChild.firstChild.parentElement === imp.firstChild) + ' ' + (imp.firstChild.parentNode === imp));",
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(f.host.borrow().logs(), ["true true true", "true true true"]);
}

/// Every previously eager DOM/script global resolves before its chunk loads
/// (the shared accessor scheme keeps the empty-context heap within budget).
#[test]
fn eager_globals_are_lazy_but_reachable() {
    let mut f = fixture();
    assert_eq!(
        f.eval("['ProcessingInstruction','CDATASection','StaticRange','AbstractRange','Selection','CustomElementRegistry','ElementInternals','Animation','BroadcastChannel','MessagePort','Attr','NamedNodeMap','DOMStringMap','Storage','SubmitEvent','StorageEvent','ClipboardEvent','PageTransitionEvent','AnimationEvent','TransitionEvent','MediaError','DOMMatrix','DOMMatrixReadOnly'].map(n => typeof window[n]).join()"),
        "function,function,function,function,function,function,function,function,function,function,function,function,function,function,function,function,function,function,function,function,function,function,function"
    );
    // Undeclared identifiers still throw rather than resolving to undefined.
    f.run("try { undeclaredThing; } catch (e) { console.log(e.name); }");
    assert_eq!(f.host.borrow().logs().last().unwrap(), "ReferenceError");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// `DOMMatrix` parsing/fields/inverse used by animation libraries (Apple's
/// gallery constructs one from a computed transform in `_refreshMetrics`).
#[test]
fn dom_matrix_parsing_and_inverse() {
    let mut f = fixture();
    f.run(
        r#"
        const m = new DOMMatrix('matrix(2, 0, 0, 2, 10, 20)');
        console.log([m.a, m.b, m.c, m.d, m.e, m.f, m.m11, m.m22, m.m41, m.is2D].join(','));
        const id = new DOMMatrix();
        console.log(id.isIdentity + ' ' + id.toString());
        const inv = m.inverse();
        const p = inv.transformPoint({ x: 14, y: 24 });
        console.log([p.x, p.y].join(','));
        const t = new DOMMatrix().translate(5, 6).scale(2);
        console.log([t.e, t.f, t.a].join(','));
        console.log(DOMMatrix.fromMatrix(m).a + ' ' + new DOMMatrixReadOnly(m).d);
        console.log(new DOMMatrix('matrix3d(1,0,0,0,0,1,0,0,0,0,1,0,3,4,5,1)').m42);
        "#,
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(
        f.host.borrow().logs(),
        [
            "2,0,0,2,10,20,2,2,10,true",
            "true matrix(1, 0, 0, 1, 0, 0)",
            "2,2",
            "5,6,2",
            "2 2",
            "4"
        ]
    );
}

/// Media globals the Reddit/Apple bundles touch at startup.
#[test]
fn media_element_and_error_globals() {
    let mut f = fixture();
    f.run(
        "const v = document.createElement('video');
         console.log((v instanceof HTMLMediaElement) + ' ' + (v instanceof HTMLVideoElement) + ' ' + (new Audio() instanceof HTMLMediaElement));
         console.log([MediaError.MEDIA_ERR_ABORTED, MediaError.MEDIA_ERR_NETWORK, MediaError.MEDIA_ERR_DECODE, MediaError.MEDIA_ERR_SRC_NOT_SUPPORTED].join(','));
         console.log(v.error === null) ;",
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(
        f.host.borrow().logs(),
        ["true true true", "1,2,3,4", "true"]
    );
}

/// Text tracks: a `<track>` child's `TextTrack` (svelte.dev reads its cues
/// and sets `textTracks[0].mode`), `addTextTrack` and `VTTCue`.
#[test]
fn video_text_tracks_and_cues() {
    let mut f = fixture();
    f.run(
        "const v = document.createElement('video');
         const t = document.createElement('track');
         t.kind = 'captions'; t.srclang = 'en'; t.label = 'English'; t.default = true;
         v.append(t);
         document.body.append(v);
         const list = v.textTracks;
         console.log([list.length, list[0] === t.track, t.track.kind, t.track.language, t.track.mode, t.track.cues, HTMLTrackElement.LOADED].join(' '));
         list[0].mode = 'hidden';
         const meta = v.addTextTrack('metadata', 'm');
         meta.addCue(new VTTCue(2, 3, 'b'));
         meta.addCue(new VTTCue(0, 1, 'a'));
         console.log([v.textTracks.length, meta.cues.length, meta.cues[0].text, meta.cues[1].startTime, meta.cues[0].track === meta, t.track.mode].join(' '));
         meta.mode = 'disabled';
         t.remove();
         console.log([meta.cues, v.textTracks.length, v.textTracks[1], new VTTCue(0, 1, 'x') instanceof TextTrackCue].join(' '));",
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(
        f.host.borrow().logs(),
        [
            // (`default` has its turn in a task.)
            "1 true captions en disabled  2",
            "2 2 a 2 true hidden",
            " 1  true"
        ]
    );
}

/// `offsetParent` is null for html/body (an `offsetTop` chain walk must end).
#[test]
fn offset_parent_chain_terminates() {
    let mut f = fixture();
    assert_eq!(
        f.eval("String(document.body.offsetParent) + ' ' + String(document.documentElement.offsetParent)"),
        "null null"
    );
    assert_eq!(
        f.eval(
            "(() => { let n = document.getElementById('b'), c = 0;
               while (n) { n = n.offsetParent; if (++c > 20) return 'loop'; }
               return 'ok'; })()"
        ),
        "ok"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// A page that asks for its fonts all the time has the rules listed only when
/// something about them changed.
#[test]
fn font_rules_are_listed_when_they_change() {
    use lumen_common::style::{FontFace, FontStatus, FontStyle};
    let mut f = fixture();
    let face = |family: &str| FontFace {
        family: family.into(),
        sources: [].into(),
        weight: None,
        style: FontStyle::Normal,
        unicode_range: [].into(),
        display: Default::default(),
        overrides: Default::default(),
        settings: None,
        order: 0,
    };
    f.host.borrow_mut().fonts = vec![
        (face("A"), FontStatus::Loading),
        (face("B"), FontStatus::Unloaded),
    ];
    let ask = "{ const s = new Set();
        for (let i = 0; i < 50; i++) s.add(document.fonts.status + [...document.fonts].map(f => f.family + f.status) + document.fonts.size);
        console.log([...s].join('|')); }";
    f.run(ask);
    assert_eq!(f.host.borrow().fonts_listed, 1);
    {
        let mut host = f.host.borrow_mut();
        host.fonts[0].1 = FontStatus::Loaded;
        host.fonts_version += 1;
    }
    f.run(ask);
    assert_eq!(f.host.borrow().fonts_listed, 2);
    assert_eq!(
        f.host.borrow().logs(),
        ["loadingAloading,Bunloaded2", "loadedAloaded,Bunloaded2"]
    );
}

/// `FontFace` construction and status, a failed load, and the set's
/// bookkeeping.
#[test]
fn font_face_set_and_font_face() {
    let mut f = fixture();
    f.run(
        r#"
        console.log(document.fonts.status + ' ' + (typeof FontFace));
        const face = new FontFace('Test Font', 'url(test.woff2)');
        console.log(face.family + ' ' + face.status + ' ' + (face instanceof FontFace));
        face.load().then(f => console.log('loaded ' + f.status), e => console.log('failed ' + e.name + ' ' + face.status));
        document.fonts.add(face);
        console.log('set ' + document.fonts.size + ' ' + document.fonts.has(face) + ' ' + document.fonts.delete(face) + ' ' + document.fonts.size);
        document.fonts.ready.then(s => console.log('ready ' + s.status));
        "#,
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(
        f.host.borrow().logs(),
        [
            "loaded function",
            "Test Font unloaded true",
            "set 1 true true 0",
            // The fixture's style engine parses no `src`.
            "failed SyntaxError error",
            "ready loaded"
        ]
    );
}

// ---------------------------------------------------------------------------
// Dedicated workers (`crates/script/src/worker.rs`).
// ---------------------------------------------------------------------------

/// A `data:text/javascript,` URL with the source percent-encoded (the URL
/// parser accepts it; `Worker` resolves it against the document base URL).
fn worker_data_url(source: &str) -> String {
    let mut url = String::from("data:text/javascript,");
    for &b in source.as_bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'(' | b')')
        {
            url.push(b as char);
        } else {
            url.push_str(&format!("%{b:02X}"));
        }
    }
    url
}

#[test]
fn worker_echo_roundtrip() {
    let mut f = fixture();
    let url = worker_data_url("console.log('worker up'); onmessage = e => postMessage(e.data);");
    f.run(&format!(
        "const w = new Worker('{url}'); w.onmessage = e => console.log('echo ' + JSON.stringify(e.data)); w.postMessage({{ a: 1, b: [2, 3] }});"
    ));
    let done = f.pump_until(Duration::from_secs(5), |f| {
        f.host
            .borrow()
            .logs()
            .iter()
            .any(|l| l == "echo {\"a\":1,\"b\":[2,3]}")
    });
    assert!(done, "{:?} {:?}", f.errors(), f.host.borrow().logs());
    assert!(
        f.host.borrow().logs().iter().any(|l| l == "worker up"),
        "worker console is forwarded: {:?}",
        f.host.borrow().logs()
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Workers have `Intl` (the system ICU, as in the document).
#[test]
fn worker_intl() {
    let mut f = fixture();
    f.run(
        "const url = URL.createObjectURL(new Blob([\"postMessage(new Intl.NumberFormat('de-DE').format(1234.5) + ' ' + typeof Intl.DateTimeFormat)\"], { type: 'text/javascript' }));
         new Worker(url).onmessage = e => console.log('intl ' + e.data);",
    );
    let done = f.pump_until(Duration::from_secs(5), |f| {
        f.host
            .borrow()
            .logs()
            .iter()
            .any(|l| l.starts_with("intl "))
    });
    assert!(done, "{:?}", f.errors());
    assert!(
        f.host
            .borrow()
            .logs()
            .iter()
            .any(|l| l == "intl 1.234,5 function"),
        "{:?}",
        f.host.borrow().logs()
    );
}

#[test]
fn worker_from_blob_url() {
    let mut f = fixture();
    // Messages the browser delivers are trusted (Turnstile ignores
    // untrusted ones); a worker's global reports its own class. The script
    // is read at construction, so revoking the URL right away is fine
    // (Adobe, Dropbox).
    f.run(
        "const url = URL.createObjectURL(new Blob(['onmessage = e => postMessage([e.data + 1, e.isTrusted, JSON.stringify(e.origin), e.source, String(self)].join())'], { type: 'text/javascript' }));
         const w = new Worker(url);
         URL.revokeObjectURL(url);
         w.onmessage = e => console.log('blob ' + e.data + ' ' + e.isTrusted + ' ' + JSON.stringify(e.origin) + ' ' + e.source);
         w.postMessage(41);
         addEventListener('message', e => console.log('window ' + e.isTrusted));
         postMessage(1, '*');
         dispatchEvent(new MessageEvent('message'));",
    );
    let done =
        f.pump_until(Duration::from_secs(5), |f| {
            f.host.borrow().logs().iter().any(|l| {
                l == r#"blob 42,true,"",,[object DedicatedWorkerGlobalScope] true "" null"#
            })
        });
    assert!(done, "{:?} {:?}", f.host.borrow().logs(), f.errors());
    let logs = f.host.borrow().logs();
    assert!(logs.iter().any(|l| l == "window true"), "{logs:?}");
    assert!(logs.iter().any(|l| l == "window false"), "{logs:?}");
}

#[test]
fn worker_import_scripts() {
    let fetcher = MapFetcher::new()
        .with(
            "https://example.com/worker.js",
            "text/javascript",
            "importScripts('/lib.js'); onmessage = e => postMessage(lib + 1);",
        )
        .with(
            "https://example.com/lib.js",
            "text/javascript",
            "var lib = 7;",
        );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    f.run(
        "const w = new Worker('/worker.js');
         w.onmessage = e => console.log('lib ' + e.data);
         w.postMessage(0);",
    );
    let done = f.pump_until(Duration::from_secs(5), |f| {
        f.host.borrow().logs().iter().any(|l| l == "lib 8")
    });
    assert!(done, "{:?}", f.errors());
}

#[test]
fn worker_transfer_detaches_array_buffer() {
    let mut f = fixture();
    let url = worker_data_url(
        "onmessage = e => postMessage('got ' + e.data.byteLength + ':' + new Uint8Array(e.data)[0]);",
    );
    f.run(&format!(
        "const w = new Worker('{url}');
         w.onmessage = e => console.log(e.data);
         const buf = new ArrayBuffer(4);
         new Uint8Array(buf)[0] = 9;
         w.postMessage(buf, [buf]);
         console.log('detached ' + buf.byteLength);"
    ));
    assert_eq!(
        f.host.borrow().logs().last().unwrap(),
        "detached 0",
        "transfer detaches the sender's buffer"
    );
    let done = f.pump_until(Duration::from_secs(5), |f| {
        f.host.borrow().logs().iter().any(|l| l == "got 4:9")
    });
    assert!(done, "{:?}", f.errors());
}

#[test]
fn worker_terminate_stops_messages() {
    let mut f = fixture();
    let url = worker_data_url("onmessage = e => postMessage('pong ' + e.data);");
    f.run(&format!(
        "const w = new Worker('{url}');
         w.onmessage = e => console.log(e.data);
         w.postMessage(7);
         w.terminate();"
    ));
    // No event may arrive after terminate: the worker is already removed
    // from the document's table, so a queued reply is discarded too.
    f.pump_until(Duration::from_millis(300), |_| false);
    assert!(
        f.host.borrow().logs().is_empty(),
        "{:?}",
        f.host.borrow().logs()
    );
}

#[test]
fn worker_uncaught_error_fires_error_event() {
    let mut f = fixture();
    let url = worker_data_url("throw new Error('boom');");
    f.run(&format!(
        "const w = new Worker('{url}');
         w.onerror = e => console.log('err ' + e.message + ' ' + e.error);"
    ));
    let done = f.pump_until(Duration::from_secs(5), |f| {
        f.host
            .borrow()
            .logs()
            .iter()
            .any(|l| l == "err Uncaught Error: boom null")
    });
    assert!(done, "{:?}", f.errors());
}

#[test]
fn worker_module_imports() {
    let fetcher = MapFetcher::new()
        .with(
            "https://example.com/mod-worker.js",
            "text/javascript",
            "import { value } from './dep.js'; postMessage(value);",
        )
        .with(
            "https://example.com/dep.js",
            "text/javascript",
            "export const value = 5;",
        );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    f.run(
        "const w = new Worker('/mod-worker.js', { type: 'module' });
         w.onmessage = e => console.log('mod ' + e.data);",
    );
    let done = f.pump_until(Duration::from_secs(5), |f| {
        f.host.borrow().logs().iter().any(|l| l == "mod 5")
    });
    assert!(done, "{:?} {:?}", f.errors(), f.host.borrow().logs());
}

#[test]
fn worker_fetch_and_timers() {
    let fetcher = MapFetcher::new()
        .with(
            "https://example.com/wfetch.js",
            "text/javascript",
            "onmessage = () => setTimeout(() => fetch('/data.txt').then(r => r.text()).then(t => postMessage(t)), 5);",
        )
        .with(
            "https://example.com/data.txt",
            "text/plain",
            "hello-from-worker",
        );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    f.run(
        "const w = new Worker('/wfetch.js');
         w.onmessage = e => console.log('fetch ' + e.data);
         w.postMessage(0);",
    );
    let done = f.pump_until(Duration::from_secs(5), |f| {
        f.host
            .borrow()
            .logs()
            .iter()
            .any(|l| l == "fetch hello-from-worker")
    });
    assert!(done, "{:?} {:?}", f.errors(), f.host.borrow().logs());
}

#[test]
fn worker_structured_clone_values() {
    let mut f = fixture();
    let url = worker_data_url(
        "onmessage = e => { const d = e.data; postMessage([d.map.get('a'), [...d.set].join(','), d.date.getTime(), d.re.source + '/' + d.re.flags, Array.from(d.u8).join('-')]); };",
    );
    f.run(&format!(
        "const w = new Worker('{url}');
         w.onerror = e => console.log('onerror ' + e.message);
         w.onmessageerror = e => console.log('messageerror');
         w.onmessage = e => console.log('clone ' + JSON.stringify(e.data));
         w.postMessage({{ map: new Map([['a', 1]]), set: new Set([1, 2]), date: new Date(1700000000000), re: /x/gi, u8: new Uint8Array([1, 2, 3]) }});"
    ));
    let done = f.pump_until(Duration::from_secs(5), |f| {
        f.host
            .borrow()
            .logs()
            .iter()
            .any(|l| l.starts_with("clone "))
    });
    assert!(done, "{:?} {:?}", f.errors(), f.host.borrow().logs());
    assert_eq!(
        f.host.borrow().logs().last().unwrap(),
        "clone [1,\"1,2\",1700000000000,\"x/gi\",\"1-2-3\"]"
    );
}

#[test]
fn worker_nested() {
    let mut f = fixture();
    let child = worker_data_url("onmessage = e => postMessage(e.data * 3);");
    let parent = worker_data_url(&format!(
        "const c = new Worker('{child}'); c.onmessage = e => postMessage('child ' + e.data); c.postMessage(7);"
    ));
    f.run(&format!(
        "const w = new Worker('{parent}');
         w.onerror = e => console.log('onerror ' + e.message);
         w.onmessage = e => console.log(e.data);
         w.postMessage(0);"
    ));
    let done = f.pump_until(Duration::from_secs(5), |f| {
        f.host.borrow().logs().iter().any(|l| l == "child 21")
    });
    assert!(done, "{:?} {:?}", f.errors(), f.host.borrow().logs());
}

#[test]
fn post_message_transfer_overloads() {
    let mut f = fixture();
    let url = worker_data_url(
        "onmessage = e => postMessage(typeof e.data === 'object' ? e.data.byteLength : 'x');",
    );
    f.run(&format!(
        "const w = new Worker('{url}');
         w.onmessage = e => console.log('got ' + e.data);
         const a = new ArrayBuffer(4);
         w.postMessage(a, {{ transfer: [a] }});
         console.log('detached ' + a.byteLength);"
    ));
    assert_eq!(f.host.borrow().logs().last().unwrap(), "detached 0");
    let done = f.pump_until(Duration::from_secs(5), |f| {
        f.host.borrow().logs().iter().any(|l| l == "got 4")
    });
    assert!(done, "{:?} {:?}", f.errors(), f.host.borrow().logs());
}

#[test]
fn window_post_message_overloads_and_transfer() {
    let mut f = fixture();
    f.run(
        "window.onmessage = e => console.log('win ' + e.data);
         const a = new ArrayBuffer(4); new Uint8Array(a)[0] = 7;
         window.postMessage('x', '*', [a]);
         console.log('detached ' + a.byteLength);
         const b = new ArrayBuffer(2);
         window.postMessage('y', { targetOrigin: '*', transfer: [b] });
         console.log('detached2 ' + b.byteLength);",
    );
    assert_eq!(
        f.host.borrow().logs(),
        ["detached 0", "detached2 0"],
        "transfer detaches synchronously"
    );
    let done = f.pump_until(Duration::from_secs(2), |f| {
        let logs = f.host.borrow().logs();
        logs.iter().any(|l| l == "win x") && logs.iter().any(|l| l == "win y")
    });
    assert!(done, "{:?} {:?}", f.errors(), f.host.borrow().logs());
}

#[test]
fn message_port_page_to_worker() {
    let fetcher = MapFetcher::new().with(
        "https://example.com/port-worker.js",
        "text/javascript",
        "onmessage = e => { const p = e.data; p.onmessage = ev => postMessage('worker got ' + ev.data); p.postMessage(5); };",
    );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    f.run(
        "const ch = new MessageChannel();
         const w = new Worker('/port-worker.js');
         w.onmessage = e => console.log(e.data);
         ch.port2.onmessage = e => { console.log('page got ' + e.data); ch.port2.postMessage(9); };
         w.postMessage(ch.port1, [ch.port1]);",
    );
    let done = f.pump_until(Duration::from_secs(5), |f| {
        let logs = f.host.borrow().logs();
        logs.iter().any(|l| l == "page got 5") && logs.iter().any(|l| l == "worker got 9")
    });
    // The worker gets 9 only if we post it; do that from the port2 handler.
    assert!(done, "{:?} {:?}", f.errors(), f.host.borrow().logs());
}

#[test]
fn message_port_worker_to_worker() {
    let mut f = fixture();
    let child = worker_data_url(
        "onmessage = e => { const p = e.data; p.onmessage = ev => postMessage('child got ' + ev.data); p.postMessage(7); };",
    );
    let parent = worker_data_url(&format!(
        "const c = new Worker('{child}');
         const ch = new MessageChannel();
         c.onmessage = e => postMessage(e.data);
         ch.port2.onmessage = e => {{ postMessage('parent got ' + e.data); ch.port2.postMessage(3); }};
         c.postMessage(ch.port1, [ch.port1]);"
    ));
    f.run(&format!(
        "const w = new Worker('{parent}');
         w.onerror = e => console.log('onerror ' + e.message);
         w.onmessage = e => console.log(e.data);
         w.postMessage(0);"
    ));
    let done = f.pump_until(Duration::from_secs(5), |f| {
        let logs = f.host.borrow().logs();
        logs.iter().any(|l| l == "parent got 7") && logs.iter().any(|l| l == "child got 3")
    });
    assert!(done, "{:?} {:?}", f.errors(), f.host.borrow().logs());
}

#[test]
fn broadcast_channel_page_and_worker() {
    let fetcher = MapFetcher::new().with(
        "https://example.com/bc-worker.js",
        "text/javascript",
        "const bc = new BroadcastChannel('bus'); bc.onmessage = e => postMessage('worker bc ' + e.data); postMessage('ready'); bc.postMessage('hello');",
    );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    f.run(
        "const bc = new BroadcastChannel('bus');
         bc.onmessage = e => console.log('page bc ' + e.data);
         const w = new Worker('/bc-worker.js');
         w.onmessage = e => { if (e.data === 'ready') bc.postMessage('pong'); else console.log(e.data); };",
    );
    let done = f.pump_until(Duration::from_secs(5), |f| {
        let logs = f.host.borrow().logs();
        logs.iter().any(|l| l == "page bc hello") && logs.iter().any(|l| l == "worker bc pong")
    });
    assert!(done, "{:?} {:?}", f.errors(), f.host.borrow().logs());
}

#[test]
fn broadcast_channel_across_tabs() {
    let engine = ScriptEngine::new();
    let mut a = fixture_with(&engine, doc(), MapFetcher::new());
    let mut b = fixture_with(&engine, doc(), MapFetcher::new());
    a.run("window.bc = new BroadcastChannel('tab'); window.bc.onmessage = e => console.log('a ' + e.data);");
    b.run(
        "const bc = new BroadcastChannel('tab'); bc.onmessage = e => console.log('b ' + e.data);",
    );
    a.run("window.bc.postMessage('from a');");
    let done = b.pump_until(Duration::from_secs(3), |f| {
        f.host.borrow().logs().iter().any(|l| l == "b from a")
    });
    assert!(done, "{:?} {:?}", b.errors(), b.host.borrow().logs());
}

#[test]
fn message_event_ports_array() {
    let fetcher = MapFetcher::new().with(
        "https://example.com/ports-worker.js",
        "text/javascript",
        "onmessage = e => { const p = e.ports[0]; if (!p) { postMessage('no port'); return; } p.postMessage('from worker'); };",
    );
    let mut f = fixture_with(&ScriptEngine::new(), doc(), fetcher);
    f.run(
        "const ch = new MessageChannel();
         const w = new Worker('/ports-worker.js');
         w.onmessage = e => console.log(e.data);
         ch.port2.onmessage = e => console.log('via port ' + e.data);
         w.postMessage('x', [ch.port1]);",
    );
    let done = f.pump_until(Duration::from_secs(5), |f| {
        f.host
            .borrow()
            .logs()
            .iter()
            .any(|l| l == "via port from worker")
    });
    assert!(done, "{:?} {:?}", f.errors(), f.host.borrow().logs());
}

#[test]
fn shared_worker_across_tabs() {
    let fetcher = MapFetcher::new().with(
        "https://example.com/shared.js",
        "text/javascript",
        "let count = 0; onconnect = e => { const p = e.ports[0]; p.onmessage = ev => { count++; p.postMessage('echo ' + ev.data + ' #' + count); }; };",
    );
    let engine = ScriptEngine::new();
    let mut a = fixture_with(&engine, doc(), fetcher);
    let mut b = fixture_with(&engine, doc(), MapFetcher::new());
    a.run(
        "window.sw = new SharedWorker('/shared.js');
         window.sw.port.onmessage = e => console.log(e.data);
         window.sw.port.postMessage('a');",
    );
    let ok_a = a.pump_until(Duration::from_secs(5), |f| {
        f.host.borrow().logs().iter().any(|l| l == "echo a #1")
    });
    assert!(ok_a, "{:?} {:?}", a.errors(), a.host.borrow().logs());
    b.run(
        "window.sw = new SharedWorker('/shared.js');
         window.sw.port.onmessage = e => console.log(e.data);
         window.sw.port.postMessage('b');",
    );
    let ok_b = b.pump_until(Duration::from_secs(5), |f| {
        f.host.borrow().logs().iter().any(|l| l == "echo b #2")
    });
    assert!(ok_b, "{:?} {:?}", b.errors(), b.host.borrow().logs());
}

#[test]
fn element_scroll_geometry_and_setters() {
    let mut f = fixture();
    let a = id_of(&f, "a");
    f.host.borrow_mut().scrollers.insert(
        a,
        ElementScroll {
            offset: Point::ZERO,
            scroll: Size::new(300.0, 900.0),
            client: Size::new(200.0, 100.0),
        },
    );
    assert_eq!(f.eval("document.getElementById('a').scrollHeight"), "900");
    assert_eq!(f.eval("document.getElementById('a').scrollWidth"), "300");
    assert_eq!(f.eval("document.getElementById('a').clientHeight"), "100");
    assert_eq!(f.eval("document.getElementById('a').clientWidth"), "200");
    f.run("document.getElementById('a').scrollTop = 120;");
    assert_eq!(f.eval("document.getElementById('a').scrollTop"), "120");
    // Clamped to the scroll range.
    f.run("document.getElementById('a').scrollTop = 1e6;");
    assert_eq!(f.eval("document.getElementById('a').scrollTop"), "800");
    f.run("document.getElementById('a').scrollTop = -5;");
    assert_eq!(f.eval("document.getElementById('a').scrollTop"), "0");
    f.run("document.getElementById('a').scrollTo({top: 100, left: 50});");
    assert_eq!(
        f.eval("[document.getElementById('a').scrollTop, document.getElementById('a').scrollLeft].join()"),
        "100,50"
    );
    f.run("document.getElementById('a').scrollBy(10, 20);");
    assert_eq!(
        f.eval("[document.getElementById('a').scrollTop, document.getElementById('a').scrollLeft].join()"),
        "120,60"
    );
    // Non-scroll-container elements ignore writes.
    assert_eq!(
        f.eval("(() => { const b = document.getElementById('b'); b.scrollTop = 5; return b.scrollTop; })()"),
        "0"
    );
    assert_eq!(
        f.host.borrow().scrollers[&a].offset,
        Point::new(60.0, 120.0)
    );
}

#[test]
fn scroll_into_view_scrolls_containers_then_the_document() {
    let mut f = fixture();
    let b = id_of(&f, "b");
    f.run("document.getElementById('b').scrollIntoView({block: 'center', inline: 'end'})");
    assert_eq!(
        f.host.borrow().scrolled_into_view,
        vec![(b, ScrollAlignment::Center, ScrollAlignment::End)]
    );
    assert!(
        f.host
            .borrow()
            .events
            .iter()
            .any(|e| matches!(e, EngineEvent::ScrollTo(p) if *p == Point::new(0.0, 40.0)))
    );
    // Boolean argument: `false` aligns the end, default aligns the start.
    f.run("document.getElementById('b').scrollIntoView(false)");
    assert_eq!(
        f.host.borrow().scrolled_into_view.last().copied(),
        Some((b, ScrollAlignment::End, ScrollAlignment::Nearest))
    );
    f.run("document.getElementById('b').scrollIntoView()");
    assert_eq!(
        f.host.borrow().scrolled_into_view.last().copied(),
        Some((b, ScrollAlignment::Start, ScrollAlignment::Nearest))
    );
}

#[test]
fn element_scroll_and_scrollend_events_reach_listeners() {
    let mut f = fixture();
    let a = id_of(&f, "a");
    f.run(
        "window.__log = []; \
         var el = document.getElementById('a'); \
         el.addEventListener('scroll', e => window.__log.push('scroll:' + e.target.id)); \
         el.addEventListener('scrollend', e => window.__log.push('scrollend:' + e.target.id));",
    );
    f.ctx.dispatch_event(
        EventTarget::Node(a),
        &DomEvent::simple("scroll", false, false),
    );
    assert_eq!(f.eval("window.__log.join(',')"), "scroll:a");
    f.ctx.dispatch_event(
        EventTarget::Node(a),
        &DomEvent::simple("scrollend", false, false),
    );
    assert_eq!(f.eval("window.__log.join(',')"), "scroll:a,scrollend:a");
}

fn mouse(event_type: &'static str, buttons: u16) -> DomEvent {
    DomEvent {
        event_type,
        bubbles: true,
        cancelable: true,
        detail: EventDetail::Mouse(MouseDetail {
            pos: Point::new(15.0, 25.0),
            button: MouseButton::Left,
            buttons,
            modifiers: Modifiers::default(),
            related: None,
            click_count: 1,
            movement: lumen_common::geom::Point::ZERO,
        }),
    }
}

/// `setPointerCapture` in `pointerdown` routes the following pointer and
/// mouse events to the capturing element (slider/scrubber drags), and
/// pointerup releases it with `lostpointercapture`.
#[test]
fn pointer_capture_retargets_until_pointerup() {
    let mut f = fixture();
    f.run(
        "window.seen = [];
         const b = document.getElementById('b');
         b.addEventListener('pointerdown', e => { b.setPointerCapture(e.pointerId); seen.push('has:' + b.hasPointerCapture(1)); });
         for (const t of ['pointermove', 'mousemove', 'pointerup', 'mouseup', 'gotpointercapture', 'lostpointercapture'])
           document.addEventListener(t, e => seen.push(t + '@' + e.target.id));",
    );
    let (b, c) = (id_of(&f, "b"), id_of(&f, "c"));
    f.ctx
        .dispatch_event(EventTarget::Node(b), &mouse("mousedown", 1));
    f.ctx
        .dispatch_event(EventTarget::Node(c), &mouse("mousemove", 1));
    f.ctx
        .dispatch_event(EventTarget::Node(c), &mouse("mouseup", 0));
    f.ctx
        .dispatch_event(EventTarget::Node(c), &mouse("mousemove", 0));
    assert_eq!(
        f.eval("seen.join()"),
        "has:true,gotpointercapture@b,pointermove@b,mousemove@b,pointerup@b,mouseup@b,\
         lostpointercapture@b,pointermove@c,mousemove@c",
        "{:?}",
        f.errors()
    );
    assert_eq!(
        f.eval("document.getElementById('b').hasPointerCapture(1)"),
        "false"
    );
}

fn wheel(dy: f32) -> DomEvent {
    DomEvent {
        event_type: "wheel",
        bubbles: true,
        cancelable: true,
        detail: EventDetail::Wheel {
            mouse: MouseDetail {
                pos: Point::new(15.0, 25.0),
                button: MouseButton::Left,
                buttons: 0,
                modifiers: Modifiers::default(),
                related: None,
                click_count: 0,
                movement: lumen_common::geom::Point::ZERO,
            },
            dx: 0.0,
            dy,
        },
    }
}

/// Trusted `wheel` events are `WheelEvent`s with the delta; an element
/// listener can cancel the scroll, document-level ones are passive unless
/// they opt out (Chrome's scroll intervention).
#[test]
fn wheel_events_cancel_only_from_non_passive_listeners() {
    let mut f = fixture();
    f.run(
        "window.seen = [];
         document.addEventListener('wheel', e => { e.preventDefault(); seen.push(e.constructor.name + ':' + e.deltaY + ':' + e.clientY); });",
    );
    let b = id_of(&f, "b");
    assert!(
        !f.ctx.dispatch_event(EventTarget::Node(b), &wheel(120.0)),
        "document listener is passive"
    );
    assert_eq!(
        f.eval("seen.join()"),
        "WheelEvent:120:25",
        "{:?}",
        f.errors()
    );
    f.run("document.getElementById('a').addEventListener('wheel', e => e.preventDefault());");
    assert!(f.ctx.dispatch_event(EventTarget::Node(b), &wheel(-40.0)));
    f.run("document.addEventListener('wheel', e => e.preventDefault(), { passive: false });");
    let c = id_of(&f, "c");
    assert!(f.ctx.dispatch_event(EventTarget::Node(c), &wheel(10.0)));
}

/// CSSOM writes parse like Chrome: an unclosed `calc(` closes at the end
/// of the value (instead of swallowing the declarations after it), and a
/// non-CSS name is a plain expando.
#[test]
fn style_writes_close_unbalanced_values() {
    let mut f = fixture();
    f.run(
        "const s = document.getElementById('a').style;
         s.width = 'calc(100% - 1px'; s.height = 'auto'; s.fontFamily = '\"Open Sans';
         s.foo = 'bar';",
    );
    assert_eq!(
        f.eval("document.getElementById('a').getAttribute('style')"),
        "width: calc(100% - 1px); height: auto; font-family: \"Open Sans\";"
    );
    assert_eq!(f.eval("document.getElementById('a').style.foo"), "bar");
}

/// `template.content` outlives its template's wrapper: the detached
/// template's node must not be recycled while the fragment is reachable
/// (its contents live there), and stale ids never corrupt the tree.
#[test]
fn template_content_survives_template_collection() {
    let mut f = fixture();
    f.run(
        "window.frag = (() => { const t = document.createElement('template'); t.innerHTML = '<p id=tp>made</p><b>x</b>'; return t.content; })();",
    );
    for _ in 0..3 {
        f.ctx.collect_garbage();
        f.ctx.run_pending(std::time::Instant::now());
    }
    f.run(
        "for (let i = 0; i < 50; i++) document.body.append(document.createElement('i'));
         frag.appendChild(document.createElement('u'));
         document.body.appendChild(frag);",
    );
    assert_eq!(
        f.eval("[document.getElementById('tp') && document.getElementById('tp').textContent, document.body.querySelectorAll('i').length, [...document.body.children].some(e => e.localName === 'u')].join()"),
        "made,50,true",
        "{:?}",
        f.errors()
    );
}

/// Errors thrown by a muted classic script (its response was opaque) reach
/// `window.onerror` as "Script error.", without location or error object;
/// another script's error keeps its details.
#[test]
fn muted_script_errors_tell_nothing() {
    let engine = ScriptEngine::new();
    for (url, expected) in [
        ("https://cdn.other.com/lib.js", "Script error.||0|null"),
        (
            "https://example.com/lib.js",
            "Uncaught TypeError: boom|https://example.com/lib.js|1|TypeError",
        ),
    ] {
        let mut doc = doc();
        let script = external_script(&mut doc);
        let mut f = fixture_with(&engine, doc, MapFetcher::new());
        f.run(
            "window.seen = ''; window.onerror = (m, file, line, col, e) => { seen = [m, file, line, e ? e.name : 'null'].join('|'); return true; };",
        );
        let url = Url::parse(url).unwrap();
        if expected.starts_with("Script error.") {
            f.ctx.mute_script(&url);
        }
        f.ctx
            .run_classic("throw new TypeError('boom');", &url, Some(script));
        assert_eq!(f.eval("seen"), expected, "{url}");
    }
}

/// Nor does making the error's stack run code of the page with the error.
#[test]
fn muted_script_errors_run_no_page_code() {
    let mut doc = doc();
    let script = external_script(&mut doc);
    let mut f = fixture_with(&ScriptEngine::new(), doc, MapFetcher::new());
    f.run(
        "window.leaked = []; window.onerror = () => true;
         const leak = e => leaked.push(Object.getOwnPropertyDescriptor(e, 'message').value);
         Error.prototype.toString = function () { leak(this); return 'x'; };
         Object.defineProperty(ReferenceError.prototype, 'name', { get() { leak(this); return 'x'; } });
         Object.defineProperty(TypeError.prototype, 'name', { value: { toString() { leaked.push('converted'); return 'x'; } } });
         Object.defineProperty(Error.prototype, 'stack', { get() { leak(this); return ''; } });
         for (const [o, k] of [[String.prototype, 'split'], [Array.prototype, 'filter'], [Array.prototype, 'join'], [RegExp.prototype, 'exec']]) {
           const old = o[k];
           o[k] = function (...a) { if (`${this instanceof String ? this.valueOf() : this[0]} ${a[0]}`.includes('ecret')) leaked.push(k); return old.apply(this, a); };
         }
         window.onunhandledrejection = e => leaked.push('rejection');",
    );
    let url = Url::parse("https://cdn.other.com/data").unwrap();
    f.ctx.mute_script(&url);
    // (Handled or not, the console path must not leak either.)
    for handled in ["true", "undefined"] {
        f.run(&format!("window.onerror = () => {handled};"));
        for source in [
            "secretToken",
            "null.secret",
            "throw new Error('secret')",
            "throw 'secret'",
            "Promise.reject(new Error('secret'))",
        ] {
            f.ctx.run_classic(source, &url, Some(script));
            f.ctx.run_pending(Instant::now());
        }
    }
    assert_eq!(f.eval("JSON.stringify(leaked)"), "[]");
    // The console of the user has it all.
    let errors = f.errors();
    for shown in [
        "Uncaught Error: secret\n    at https://cdn.other.com/data:1:",
        "Uncaught secret",
        "Uncaught (in promise) Error: secret",
    ] {
        assert!(
            errors.iter().any(|l| l.contains(shown)),
            "{shown}: {errors:?}"
        );
    }
}

/// The muted script itself still sees an ordinary stack.
#[test]
fn muted_scripts_read_their_own_stacks() {
    let mut doc = doc();
    let script = external_script(&mut doc);
    let mut f = fixture_with(&ScriptEngine::new(), doc, MapFetcher::new());
    let url = Url::parse("https://cdn.other.com/data").unwrap();
    f.ctx.mute_script(&url);
    f.ctx.run_classic(
        "try { throw new RangeError('own'); } catch (e) { window.head = e.stack.split('\\n')[0]; }",
        &url,
        Some(script),
    );
    assert_eq!(f.eval("head"), "RangeError: own");
}

/// Another origin's resource shows its protocol, sizes and steps only with
/// `Timing-Allow-Origin`.
#[test]
fn resource_details_of_other_origins_need_permission() {
    let mut f = fixture();
    let now = Instant::now();
    let mut add = |url: &str, tainting: Tainting, allowed: bool| {
        f.ctx
            .resource_timing(&lumen_common::script::ResourceTiming {
                url: url.to_owned(),
                initiator: "script".to_owned(),
                start: now,
                end: now + Duration::from_millis(5),
                transfer_size: 10,
                encoded_body_size: 10,
                decoded_body_size: 30,
                tainting,
                fetch: Some(lumen_common::net::FetchTiming {
                    protocol: "h2",
                    request: now + Duration::from_millis(1),
                    response: now + Duration::from_millis(3),
                    redirects: 0,
                    status: 200,
                    content_type: Some("text/javascript; charset=utf-8".into()),
                    server_timing: Some("a;dur=2;desc=\"x, y\", b".into()),
                    allowed,
                    encoded: Some(12),
                }),
            });
    };
    add("https://example.com/own.js", Tainting::Basic, true);
    add("https://cdn.example/closed.js", Tainting::Opaque, false);
    add("https://cdn.example/open.js", Tainting::Cors, true);
    // The status and type of what it may read; of the rest the steps only.
    add("https://cdn.example/readable.js", Tainting::Cors, false);
    add("https://cdn.example/no-cors.js", Tainting::Opaque, true);
    let row = "performance.getEntriesByType('resource').map(e => [e.nextHopProtocol, e.responseStatus, e.contentType, e.transferSize, \
               e.encodedBodySize, e.decodedBodySize, e.requestStart > 0, e.responseStart > e.requestStart, e.responseEnd > 0, \
               e.serverTiming.map(t => t.name + t.duration + t.description).join('+')].join(' ')).join('|')";
    let open = "h2 200 text/javascript 312 12 30 true true true a2x, y+b0";
    assert_eq!(
        f.eval(row),
        format!(
            "{open}| 0  0 0 0 false false true |{open}| 200 text/javascript 0 0 0 false false true |\
             h2 0  312 12 30 true true true a2x, y+b0"
        )
    );
}

/// The nodes of a tree outside the document stay together: what script put on
/// a child is there as long as script holds any node of the tree.
#[test]
fn children_of_detached_trees_keep_what_script_gave_them() {
    let mut f = fixture();
    f.run(
        "window.log = [];
         const made = name => { const d = document.createElement('div'); d.innerHTML = '<b><i></i></b>'; return d; };
         const mark = (n, name) => { n.addEventListener('click', () => log.push(name)); n.mark = name; };
         window.p = made(); mark(p.firstChild, 'made');
         window.q = made(); document.body.append(q); mark(q.firstChild, 'removed'); q.remove();
         window.r = made(); r.append(made()); mark(r.lastChild.firstChild, 'moved in');
         const t = document.createElement('template'); t.innerHTML = '<p><b></b></p>';
         window.c = t.content.cloneNode(true); mark(c.firstChild.firstChild, 'fragment');
         window.leaf = (() => { const d = made(); d.mark = 'root'; return d.firstChild.firstChild; })();
         const h = document.createElement('div'); h.attachShadow({ mode: 'open' }).innerHTML = '<b></b>';
         mark(h.shadowRoot.firstChild, 'shadow'); window.h = h;",
    );
    f.ctx.collect_garbage();
    assert_eq!(f.eval("leaf.parentNode.parentNode.mark"), "root");
    f.run(
        "p.firstChild.click(); const cp = c.firstChild; document.body.append(p, q, r, c, h); const cb = cp.firstChild;
         for (const n of [p.firstChild, q.firstChild, r.lastChild.firstChild, cb, h.shadowRoot.firstChild]) { n.click(); log.push(n.mark); }",
    );
    f.ctx.collect_garbage();
    assert!(f.errors().is_empty(), "{:?}", f.errors());
    assert_eq!(
        f.eval("log.join()"),
        "made,made,made,removed,removed,moved in,moved in,fragment,fragment,shadow,shadow"
    );
    assert_eq!(f.eval("p.firstChild.mark"), "made");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// …and what script took out of such a tree does not hold the rest of it.
#[test]
fn parts_of_a_detached_tree_go_on_their_own() {
    let mut f = fixture();
    f.run(
        "window.keep = document.createElement('div'); keep.innerHTML = '<b><i></i></b><u><s></s></u>';
         for (const n of keep.querySelectorAll('*')) n.mark = 1;
         document.createElement('div').append(keep.firstChild);",
    );
    f.host.borrow_mut().doc.take_changes();
    f.ctx.collect_garbage();
    let log = f.host.borrow_mut().doc.take_changes();
    let recycled = (log.changes.iter())
        .filter(|c| matches!(c, DomChange::Recycled { .. }))
        .count();
    // The new div and <b><i>.
    assert_eq!(recycled, 3, "{:?} {:?}", log.changes, f.errors());
    assert_eq!(f.eval("keep.firstChild.firstChild.mark"), "1");
}

/// An endless or filling animation goes with its element; one whose element
/// is held, or is part of a held tree, stays.
#[test]
fn animations_of_dropped_elements_go() {
    let mut f = fixture();
    f.run(
        "const go = (n, o) => n.animate([{ opacity: 0 }, { opacity: 1 }], o);
         const add = () => document.body.appendChild(document.createElement('div'));
         for (const o of [{ duration: 1000, iterations: Infinity }, { duration: 0, fill: 'forwards' }]) { const d = add(); go(d, o); d.remove(); }
         window.held = add(); held.innerHTML = '<b></b>'; go(held.firstChild, { duration: 1000, iterations: Infinity }); held.remove();",
    );
    f.ctx.run_pending(std::time::Instant::now());
    f.host.borrow_mut().doc.take_changes();
    f.ctx.collect_garbage();
    let log = f.host.borrow_mut().doc.take_changes();
    let recycled = (log.changes.iter())
        .filter(|c| matches!(c, DomChange::Recycled { .. }))
        .count();
    assert_eq!(recycled, 2, "{:?} {:?}", log.changes, f.errors());
    f.run("document.body.append(held)");
    assert_eq!(f.eval("document.getAnimations().length"), "1");
    assert_eq!(f.eval("held.firstChild.getAnimations().length"), "1");
}

/// Exceptions the browser throws say where script was, those that script
/// makes do not (as in Chrome).
#[test]
fn browser_exceptions_have_a_stack() {
    let mut f = fixture();
    assert_eq!(
        f.eval(
            r"(() => { const out = [];
             const at = s => s === undefined ? 'none' : s.replace(/ \([^)]*\)/g, '').split('\n').slice(0, 2).join().replace(/ {4}/, '');
             function g() { document.createElement('1'); }
             try { g(); } catch (e) { out.push(at(e.stack), Object.keys(e).length, e.name); }
             out.push(at(new DOMException('a', 'SecurityError').stack));
             return out.join('|'); })()"
        ),
        "InvalidCharacterError: Failed to execute 'createElement' on 'Document': \
         The tag name provided is not a valid name.,at g|0|InvalidCharacterError|none"
    );
}

/// A handler that a listener before sets on the way is found.
#[test]
fn events_find_handlers_set_on_the_way() {
    let mut f = fixture();
    f.run(
        "document.body.innerHTML = '<div id=o onfoo=\"\"><p id=m><b id=t></b></p></div>'; const seen = [];
         const $ = i => document.getElementById(i), t = $('t'), m = $('m'), o = $('o');
         addEventListener('click', () => m.setAttribute('onclick', 'seen.push(\"attribute\")'), true);
         o.onclick = () => seen.push('property'); m.addEventListener('click', e => seen.push(e.composedPath().length));
         t.click(); o.removeAttribute('onclick'); m.removeAttribute('onclick'); m.onclick = null;
         t.dispatchEvent(new Event('click')); t.dispatchEvent(new Event('other', { bubbles: true }));",
    );
    assert_eq!(f.eval("seen.join()"), "7,attribute,property");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Listeners that a listener adds further along the way are called, those it
/// adds or takes where the event is wait for the next one (as in Chrome).
#[test]
fn events_reach_listeners_added_on_the_way() {
    let mut f = fixture();
    f.run(
        "document.body.innerHTML = '<div id=o><p id=m><b id=t></b></p></div>'; const seen = [];
         const $ = i => document.getElementById(i), t = $('t'), m = $('m'), o = $('o'), say = n => () => seen.push(n);
         const gone = say('gone'), go = () => t.dispatchEvent(new Event('go', { bubbles: true }));
         t.addEventListener('go', () => { seen.push('t'); t.removeEventListener('go', gone); t.addEventListener('go', say('t2'));
           o.addEventListener('go', say('o')); }, { once: true });
         t.addEventListener('go', gone);
         go(); seen.push('|'); go();",
    );
    assert_eq!(f.eval("seen.join()"), "t,o,|,t2,o");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Text without markup is set without the parser, and is what the parser makes.
#[test]
fn plain_inner_html_is_what_the_parser_makes() {
    let mut f = fixture();
    f.run("const on = (tag, html) => { const e = document.createElement(tag); e.innerHTML = '<i>x</i>'; e.innerHTML = html; return tag + ':' + e.childNodes.length + ':' + e.textContent + ':' + e.innerHTML; };");
    for (js, want) in [
        ("on('div', 'a - b')", "div:1:a - b:a - b"),
        ("on('p', '')", "p:0::"),
        ("on('span', ' \\n ')", "span:1: \n : \n "),
        ("on('div', 'a<b>c')", "div:2:ac:a<b>c</b>"),
    ] {
        assert_eq!(f.eval(js), want, "{js}");
    }
}
