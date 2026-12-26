//! Popup semantics: modal `<dialog>` (focus, close events, `method=dialog`,
//! Escape), popover focus restoration, `<details>` toggle events, focus
//! events inside shadow trees, and script-opened windows.

mod support;

use lumen_common::dom::{ElementState, NodeId};
use lumen_common::geom::Point;
use lumen_common::msg::{Key, KeyEvent, Modifiers, MouseButton, NamedKey};
use lumen_common::script::{DomEvent, EventDetail, EventTarget, MouseDetail, ScriptService as _};
use support::*;

fn by_id(f: &Fixture, id: &str) -> NodeId {
    f.host.borrow().doc.element_by_id(id).unwrap()
}

/// Run queued tasks (setTimeout 0).
fn settle(f: &mut Fixture) {
    for _ in 0..4 {
        f.ctx
            .run_pending(std::time::Instant::now() + std::time::Duration::from_millis(5));
    }
}

const DIALOG: &str = "
  const opener = document.createElement('button'); opener.id = 'opener'; document.body.append(opener);
  const dlg = document.createElement('dialog'); dlg.id = 'dlg';
  dlg.innerHTML = '<form method=dialog><p>Sure?</p><button id=ok value=yes>OK</button></form>';
  document.body.append(dlg);
  window.seen = [];
  for (const t of ['close', 'cancel', 'toggle']) dlg.addEventListener(t, e => seen.push(t + (e.newState ? ':' + e.newState : '')));
  opener.focus();
";

#[test]
fn show_modal_focuses_inside_and_close_restores_focus() {
    let mut f = fixture();
    f.run(DIALOG);
    f.run("dlg.showModal(); seen.push('active=' + document.activeElement.id);");
    settle(&mut f);
    let dlg = by_id(&f, "dlg");
    assert!(
        f.host
            .borrow()
            .doc
            .element_state(dlg)
            .contains(ElementState::MODAL),
        "the page sees the dialog as modal (top layer + backdrop)"
    );
    f.run("dlg.close('done'); seen.push('after=' + document.activeElement.id + ' rv=' + dlg.returnValue + ' open=' + dlg.open);");
    assert!(
        !f.host
            .borrow()
            .doc
            .element_state(dlg)
            .contains(ElementState::MODAL)
    );
    settle(&mut f);
    assert_eq!(
        f.eval("seen.join()"),
        "active=ok,toggle:open,after=opener rv=done open=false,close,toggle:closed",
        "{:?}",
        f.errors()
    );
}

#[test]
fn escape_cancels_a_modal_dialog_unless_prevented() {
    let mut f = fixture();
    f.run(DIALOG);
    f.run("dlg.showModal();");
    let ok = by_id(&f, "ok");
    let esc = DomEvent {
        event_type: "keydown",
        bubbles: true,
        cancelable: true,
        detail: EventDetail::Key(KeyEvent {
            key: Key::Named(NamedKey::Escape),
            modifiers: Modifiers::default(),
            repeat: false,
        }),
    };
    f.run("dlg.addEventListener('cancel', e => { if (!window.allow) e.preventDefault(); }, { once: true });");
    f.ctx.dispatch_event(EventTarget::Node(ok), &esc);
    assert_eq!(
        f.eval("dlg.open"),
        "true",
        "a canceled `cancel` keeps it open"
    );
    f.ctx.dispatch_event(EventTarget::Node(ok), &esc);
    assert_eq!(f.eval("dlg.open"), "false");
    settle(&mut f);
    assert_eq!(
        f.eval("seen.filter(s => s !== 'toggle:open').join()"),
        "cancel,cancel,close,toggle:closed"
    );
}

#[test]
fn method_dialog_submission_closes_with_the_submitter_value() {
    let mut f = fixture();
    f.run(DIALOG);
    f.run("dlg.showModal();");
    let form = f
        .host
        .borrow()
        .doc
        .descendants(by_id(&f, "dlg"))
        .find(|&n| f.host.borrow().doc.element(n).is_some_and(|e| e.is("form")));
    let ok = by_id(&f, "ok");
    let submit = DomEvent {
        event_type: "submit",
        bubbles: true,
        cancelable: true,
        detail: EventDetail::Submit {
            submitter: Some(ok),
        },
    };
    f.ctx
        .dispatch_event(EventTarget::Node(form.unwrap()), &submit);
    assert_eq!(f.eval("dlg.open + ' ' + dlg.returnValue"), "false yes");
}

#[test]
fn hiding_a_popover_returns_focus_to_its_invoker() {
    let mut f = fixture();
    f.run(
        "const t = document.createElement('button'); t.id = 't'; document.body.append(t);
         const p = document.createElement('div'); p.id = 'p'; p.popover = 'auto';
         p.innerHTML = '<button id=item>Item</button>'; document.body.append(p);
         t.focus(); p.showPopover(); document.getElementById('item').focus(); p.hidePopover();",
    );
    assert_eq!(f.eval("document.activeElement.id"), "t", "{:?}", f.errors());
}

#[test]
fn details_toggle_is_a_toggle_event_with_states() {
    let mut f = fixture();
    f.run(
        "const d = document.createElement('details'); d.id = 'd'; document.body.append(d);
         window.seen = []; d.addEventListener('toggle', e => seen.push(e.constructor.name + ':' + e.oldState + '>' + e.newState));",
    );
    let d = by_id(&f, "d");
    f.host.borrow_mut().doc.set_attribute(d, "open", "");
    // The page queues `toggle` for the attribute change.
    f.ctx.dispatch_event(
        EventTarget::Node(d),
        &DomEvent::simple("toggle", false, false),
    );
    assert_eq!(
        f.eval("seen.join()"),
        "ToggleEvent:closed>open",
        "{:?}",
        f.errors()
    );
}

#[test]
fn focus_moving_inside_a_shadow_tree_is_invisible_outside() {
    let mut f = fixture();
    f.run(
        "const host = document.createElement('div'); host.id = 'host'; document.body.append(host);
         const root = host.attachShadow({ mode: 'open' });
         root.innerHTML = '<button id=x>x</button><button id=y>y</button>';
         window.seen = [];
         window.addEventListener('focusin', e => seen.push('win:' + e.target.id));
         root.addEventListener('focusin', e => seen.push('root:' + e.target.id));
         root.getElementById('x').focus();
         root.getElementById('y').focus();
         seen.push('active=' + document.activeElement.id + ' inner=' + root.activeElement.id);",
    );
    assert_eq!(
        f.eval("seen.join()"),
        "root:x,win:host,root:y,active=host inner=y",
        "{:?}",
        f.errors()
    );
}

#[test]
fn window_open_returns_a_window_routed_through_the_shell() {
    let mut f = fixture();
    f.host.borrow_mut().context = 7;
    f.ctx = lumen_script::ScriptEngine::new().create_context(f.host.clone(), &f.services);
    // `window.open` needs a user gesture: run it from a trusted click.
    f.run(
        "window.w = null;
         document.body.addEventListener('mousedown', () => { w = window.open('https://auth.example/login', 'auth', 'popup,width=400'); });",
    );
    let body = f.host.borrow().doc.body().unwrap();
    f.ctx.dispatch_event(
        EventTarget::Node(body),
        &DomEvent {
            event_type: "mousedown",
            bubbles: true,
            cancelable: true,
            detail: EventDetail::Mouse(MouseDetail {
                pos: Point::ZERO,
                button: MouseButton::Left,
                buttons: 1,
                modifiers: Modifiers::default(),
                related: None,
                click_count: 1,
                movement: Point::ZERO,
            }),
        },
    );
    assert_eq!(
        f.eval("[w !== null, w.closed, w.opener === window, w.top === w]"),
        "true,false,true,true",
        "{:?}",
        f.errors()
    );
    f.run("w.postMessage({ hi: 1 }, 'https://auth.example'); w.focus();");
    f.run("w.location = '/next'; w.location.replace('https://b.example/');");
    let calls = std::mem::take(&mut f.host.borrow_mut().window_calls);
    assert_eq!(calls[0], "open https://auth.example/login \"auth\"");
    let shape = f.host.borrow().shapes[0].expect("a small window");
    assert_eq!((shape.width, shape.height), (Some(400), None));
    assert!(calls[1].starts_with("post 1000 ") && calls[1].ends_with(" https://auth.example"));
    assert_eq!(
        calls[2..],
        [
            "focus 1000",
            "go 1000 https://example.com/next false",
            "go 1000 https://b.example/ true"
        ]
    );
    // The window answers; `source` is that window.
    f.run("window.got = ''; addEventListener('message', e => { got = e.data + ':' + (e.source === w) + ':' + e.origin; });");
    f.ctx
        .deliver_message("\"ok\"".into(), "https://auth.example", 1000);
    settle(&mut f);
    assert_eq!(f.eval("got"), "ok:true:https://auth.example");
    f.run("w.close()");
    assert_eq!(f.eval("w.closed"), "true");
    assert_eq!(f.host.borrow().window_calls, ["close 1000 false"]);
}

#[test]
fn a_script_opened_window_sees_its_opener() {
    let mut f = fixture();
    assert_eq!(f.eval("window.opener"), "null");
    {
        let mut host = f.host.borrow_mut();
        // (Known from here on; the realm asks each time.)
        let own = lumen_common::script::ContextInfo {
            top: 7,
            opener: Some(8),
            ..Default::default()
        };
        host.context = 7;
        host.contexts.insert(7, own);
    }
    f.ctx = lumen_script::ScriptEngine::new().create_context(f.host.clone(), &f.services);
    f.run("window.o = opener; opener.postMessage('token', 'https://app.example');");
    assert_eq!(f.eval("[o === opener, o.closed]"), "true,false");
    f.run("opener = null;");
    assert_eq!(f.eval("opener"), "null");
    f.run("opener = 5; close();");
    assert_eq!(f.eval("[opener, closed]"), "5,true");
    let calls = &f.host.borrow().window_calls;
    assert!(calls[0].starts_with("post 8 "), "{calls:?}");
    assert_eq!(calls[1..], ["close 7 true"]);
}

#[test]
fn removing_a_focused_popup_fires_focusout_before_it_leaves() {
    let mut f = fixture();
    f.run(
        "const pop = document.createElement('div'); document.body.append(pop);
         const root = pop.attachShadow({ mode: 'open' });
         root.innerHTML = '<button id=close>x</button>';
         window.seen = [];
         document.addEventListener('focusout', e => seen.push('out:' + e.target.localName + ':' + e.composedPath().length));
         root.getElementById('close').focus();
         pop.remove();
         seen.push('active=' + document.activeElement.localName);
         const box = document.createElement('div'); box.innerHTML = '<input id=i>'; document.body.append(box);
         box.querySelector('input').focus();
         box.innerHTML = '';
         seen.push('active=' + document.activeElement.localName);",
    );
    assert_eq!(
        f.eval("seen.join()"),
        "out:div:7,active=body,out:input:6,active=body",
        "{:?}",
        f.errors()
    );
}

/// `documentPictureInPicture`: one window on top of the others, for a page
/// the user has touched (errors and order as measured in Chromium).
#[test]
fn a_page_gets_one_window_on_top() {
    let mut f = fixture();
    f.run(
        "window.said = [];
         documentPictureInPicture.onenter = e => said.push(['enter', e.window === documentPictureInPicture.window, e.bubbles, e.constructor.name].join(' '));
         window.ask = o => documentPictureInPicture.requestWindow(o).then(w => said.push('window ' + (w === documentPictureInPicture.window)), e => said.push(e.name + ': ' + e.message.split(': ')[1]));
         window.told = () => said.splice(0).join();",
    );
    f.run("ask()");
    assert_eq!(
        f.eval("told()"),
        "NotAllowedError: Document PiP requires user activation"
    );
    let body = f.host.borrow().doc.body().unwrap();
    let press = |f: &mut Fixture| {
        let event = DomEvent {
            event_type: "mousedown",
            bubbles: true,
            cancelable: true,
            detail: EventDetail::Mouse(MouseDetail {
                pos: Point::ZERO,
                button: MouseButton::Left,
                buttons: 1,
                modifiers: Modifiers::default(),
                related: None,
                click_count: 1,
                movement: Point::ZERO,
            }),
        };
        f.ctx.dispatch_event(EventTarget::Node(body), &event);
    };
    press(&mut f);
    f.run("ask({ width: 300 })");
    assert_eq!(
        f.eval("told()"),
        "RangeError: Height must be specified if width is specified"
    );
    f.run("ask({ width: 300, height: 200 })");
    settle(&mut f);
    assert_eq!(
        f.eval("told()"),
        "window true,enter true true DocumentPictureInPictureEvent"
    );
    let shape = f.host.borrow().shapes.last().copied().flatten().unwrap();
    assert_eq!(
        (shape.width, shape.height, shape.x, shape.on_top),
        (Some(300), Some(200), None, true)
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}
