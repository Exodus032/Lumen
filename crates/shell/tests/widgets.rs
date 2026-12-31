//! Keyboard and pointer behaviour of controls, popups and drags through the
//! real pipeline. The expected values are Chrome's; `tests/popups` compares
//! the whole event logs of such pages against a Chromium.

mod support;

use lumen_common::Point;
use lumen_common::msg::{
    EngineCommand, EngineEvent, FileDragPhase, InputEvent, Key, KeyEvent, Modifiers, MouseButton,
    NamedKey,
};
use support::Page;

/// Every test page logs with `L` and names elements by id.
const HEAD: &str = "<!doctype html><script>\
const LOG = []; const L = s => LOG.push(s);\
const at = () => document.activeElement.id || document.activeElement.localName;\
const listen = (target, ...types) => { for (const t of types) target.addEventListener(t, e => L(t + '@' + (e.target.id || 'window'))) };\
</script><style>body { margin: 0; font: 16px Arial } button { font: inherit }</style>";

fn open(body: &str) -> Page {
    Page::open(&format!("{HEAD}{body}"))
}

fn event(key: Key, shift: bool) -> KeyEvent {
    KeyEvent {
        key,
        modifiers: Modifiers {
            shift,
            ..Modifiers::default()
        },
        repeat: false,
    }
}

fn press(page: &Page, key: Key, shift: bool) {
    page.send(EngineCommand::Input(InputEvent::KeyDown(event(key, shift))));
    let text = match key {
        Key::Character(c) => Some(c),
        Key::Named(NamedKey::Enter) => Some('\r'),
        _ => None,
    };
    if let Some(c) = text {
        page.send(EngineCommand::Input(InputEvent::Text(c)));
    }
}

fn release(page: &Page, key: Key) {
    page.send(EngineCommand::Input(InputEvent::KeyUp(event(key, false))));
}

fn key(page: &Page, name: NamedKey) {
    press(page, Key::Named(name), false);
    release(page, Key::Named(name));
}

fn pointer(page: &Page, x: f32, y: f32, down: Option<bool>) {
    let (pos, button) = (Point::new(x, y), MouseButton::Left);
    let modifiers = Modifiers::default();
    page.send(EngineCommand::Input(match down {
        None => InputEvent::MouseMove { pos },
        Some(true) => InputEvent::MouseDown {
            pos,
            button,
            modifiers,
        },
        Some(false) => InputEvent::MouseUp {
            pos,
            button,
            modifiers,
        },
    }));
}

fn click(page: &Page, x: f32, y: f32) {
    pointer(page, x, y, None);
    pointer(page, x, y, Some(true));
    pointer(page, x, y, Some(false));
}

/// A drag from the first point over the others; the button stays down.
fn drag(page: &Page, from: (f32, f32), over: &[(f32, f32)]) {
    pointer(page, from.0, from.1, None);
    pointer(page, from.0, from.1, Some(true));
    pointer(page, from.0 + 12.0, from.1, None);
    for &(x, y) in over {
        pointer(page, x, y, None);
    }
}

/// Wait until `source` gives `want` (timers and other engines take turns).
fn until(page: &Page, source: &str, want: &str) {
    let mut got = String::new();
    for _ in 0..2000 {
        got = page.eval(source);
        if got == want {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("{source}: {got:?}, not {want:?}");
}

fn tabs(page: &Page, count: usize, shift: bool) -> String {
    let mut stops = Vec::new();
    for _ in 0..count {
        press(page, Key::Named(NamedKey::Tab), shift);
        stops.push(page.eval("at()"));
    }
    stops.join(" ")
}

#[test]
fn tab_stops_at_scrollers_and_radio_groups() {
    let page = open(
        "<button id=first>x</button>\
         <div id=plain style='height:40px;overflow:auto'><div style=height:200px></div></div>\
         <div id=withbtn style='height:40px;overflow:auto'><button id=inner>x</button><div style=height:200px></div></div>\
         <div id=hidden style='height:40px;overflow:hidden'><div style=height:200px></div></div>\
         <div id=fits style='height:40px;overflow:auto'></div>\
         <div id=neg tabindex=-1 style='height:40px;overflow:auto'><div style=height:200px></div></div>\
         <input type=radio name=r id=r1><input type=radio name=r id=r2>\
         <input type=radio name=q id=q1><input type=radio name=q id=q2 checked>\
         <button id=last>x</button>",
    );
    page.eval("first.focus()");
    assert_eq!(tabs(&page, 5, false), "plain inner r1 q2 last");
    assert_eq!(tabs(&page, 5, true), "q2 r2 inner plain first");
    let script = "[plain, withbtn, hidden, fits].map(e => { first.focus(); e.focus(); return at() }).join(' ')";
    assert_eq!(page.eval(script), "plain withbtn first first");
    page.close();
}

#[test]
fn a_modal_dialog_holds_the_focus_and_gives_it_back() {
    let page = open(
        "<button id=start>x</button><dialog id=d><button id=a>x</button><button id=b>x</button></dialog>\
         <dialog id=empty></dialog>",
    );
    page.eval("start.focus(); d.showModal()");
    assert_eq!(page.eval("at()"), "a");
    // Past the end the focus is on no element, never behind the dialog.
    assert_eq!(tabs(&page, 3, false), "b body a");
    assert_eq!(page.eval("start.focus(); at()"), "a", "inert");
    key(&page, NamedKey::Escape);
    assert_eq!(page.eval("d.open + ' ' + at()"), "false start");
    // Also when the focus has left the dialog's elements.
    page.eval("empty.showModal()");
    tabs(&page, 1, false);
    assert_eq!(page.eval("at()"), "body");
    key(&page, NamedKey::Escape);
    assert_eq!(page.eval("at()"), "start");
    page.close();
}

#[test]
fn autofocus_skips_what_is_not_shown() {
    let page = open(
        "<dialog><button id=closed autofocus>x</button></dialog>\
         <script>listen(document, 'focusin', 'focusout')</script>\
         <button id=shown autofocus>x</button>",
    );
    assert_eq!(page.eval("at() + ' ' + LOG.join()"), "shown focusin@shown");
    page.close();
}

#[test]
fn a_popover_follows_its_invoker_in_the_tab_order() {
    let page = open(
        "<div id=pop popover><button id=p1>x</button></div>\
         <button id=menu popovertarget=pop>x</button><button id=after>x</button>",
    );
    page.eval("menu.focus(); menu.click()");
    assert_eq!(tabs(&page, 2, false), "p1 after");
    assert_eq!(tabs(&page, 2, true), "p1 menu");
    page.close();
}

#[test]
fn tab_goes_through_frames_and_moves_the_window_focus() {
    let page = open(
        "<button id=before>x</button>\
         <iframe id=fr srcdoc='<button id=in1>x</button><button id=in2>x</button>'></iframe>\
         <button id=after>x</button>\
         <script>fr.onload = () => { for (const t of ['focus', 'blur']) { fr.contentWindow.addEventListener(t, () => L('inner ' + t)); addEventListener(t, () => L('outer ' + t)) } listen(fr, 'focus', 'blur'); L('loaded') }</script>",
    );
    until(&page, "LOG.join()", "loaded");
    page.send(EngineCommand::SetFocus(true));
    page.eval("before.focus(); LOG.length = 0");
    let inner = "at() + ' ' + (fr.contentDocument.activeElement.id || '')";
    press(&page, Key::Named(NamedKey::Tab), false);
    until(&page, inner, "fr in1");
    press(&page, Key::Named(NamedKey::Tab), false);
    until(&page, inner, "fr in2");
    press(&page, Key::Named(NamedKey::Tab), false);
    until(&page, "at()", "after");
    until(
        &page,
        "LOG.join()",
        "outer blur,inner focus,inner blur,outer focus",
    );
    press(&page, Key::Named(NamedKey::Tab), true);
    until(&page, inner, "fr in2");
    page.close();
}

#[test]
fn space_activates_on_release_and_enter_on_press() {
    let page = open(
        "<button id=b>x</button><input type=checkbox id=c><details id=d><summary id=s>x</summary></details>\
         <script>listen(document, 'keydown', 'keyup', 'click'); b.addEventListener('click', e => L([e.detail, e.pointerType, e.pointerId].join('/')))</script>",
    );
    page.eval("b.focus()");
    press(&page, Key::Character(' '), false);
    assert_eq!(page.eval("LOG.join()"), "keydown@b");
    release(&page, Key::Character(' '));
    assert_eq!(
        page.eval("LOG.splice(0).join()"),
        "keydown@b,keyup@b,0//-1,click@b"
    );
    press(&page, Key::Named(NamedKey::Enter), false);
    assert_eq!(page.eval("LOG.splice(0).join()"), "keydown@b,0//-1,click@b");
    release(&page, Key::Named(NamedKey::Enter));
    // Moving on while the key is down activates nothing.
    page.eval("c.focus()");
    press(&page, Key::Character(' '), false);
    page.eval("b.focus()");
    release(&page, Key::Character(' '));
    assert_eq!(page.eval("c.checked + ''"), "false");
    page.eval("s.focus()");
    press(&page, Key::Character(' '), false);
    assert_eq!(page.eval("d.open + ''"), "false");
    release(&page, Key::Character(' '));
    assert_eq!(page.eval("d.open + ''"), "true");
    page.close();
}

const SELECT: &str = "<select id=s><option>Alpha</option><option disabled>Beta</option><option>Gamma</option><option>Giraffe</option><option>Zeta</option></select>\
     <script>s.addEventListener('input', () => L('input ' + s.value)); listen(s, 'change', 'click')</script>";

#[test]
fn a_closed_select_moves_with_keys_and_typing() {
    let page = open(SELECT);
    page.eval("s.focus()");
    key(&page, NamedKey::ArrowDown);
    assert_eq!(page.eval("LOG.splice(0).join()"), "input Gamma,change@s");
    key(&page, NamedKey::End);
    key(&page, NamedKey::ArrowDown);
    assert_eq!(page.eval("LOG.splice(0).join()"), "input Zeta,change@s");
    press(&page, Key::Character('a'), false);
    assert_eq!(page.eval("s.value"), "Alpha");
    page.close();
}

#[test]
fn picks_from_the_select_list_reach_the_page() {
    let page = open(SELECT);
    page.eval("s.focus()");
    let popup = |page: &Page| {
        press(page, Key::Character(' '), false);
        release(page, Key::Character(' '));
        page.until(|e| matches!(e, EngineEvent::SelectPopup(Some(_))));
    };
    let reply = |index, click| page.send(EngineCommand::SelectPopupReply { index, click });
    popup(&page);
    reply(Some(3), true);
    assert_eq!(
        page.eval("LOG.splice(0).join()"),
        "input Giraffe,change@s,click@s"
    );
    // The same option again: no change, still a click.
    popup(&page);
    reply(Some(3), true);
    assert_eq!(page.eval("LOG.splice(0).join()"), "click@s");
    // Closed after moving with the keyboard: the choice stays.
    popup(&page);
    reply(Some(4), false);
    assert_eq!(page.eval("LOG.splice(0).join()"), "input Zeta,change@s");
    page.close();
}

#[test]
fn script_opens_the_select_list_during_a_click() {
    let page = open(
        "<button id=b style='display:block;height:40px'>go</button><select id=s><option>A<option>B</select><select id=l size=3><option>A</select>\
         <script>b.onclick = () => s.showPicker()</script>",
    );
    assert_eq!(
        page.eval(
            "(() => { try { s.showPicker(); } catch (e) { return e.name + ': ' + e.message; } })()"
        ),
        "NotAllowedError: Failed to execute 'showPicker' on 'HTMLSelectElement': showPicker() requires user activation."
    );
    click(&page, 10.0, 10.0);
    let EngineEvent::SelectPopup(Some(popup)) =
        page.until(|e| matches!(e, EngineEvent::SelectPopup(Some(_))))
    else {
        unreachable!()
    };
    let labels: Vec<&str> = popup.items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(labels, ["A", "B"]);
}

#[test]
fn zoom_and_commands_follow_the_styles() {
    let page = open(
        "<div id=z style='zoom:2'><p id=c style='zoom:1.5'>x</p></div><div contenteditable id=e>one <b id=t>two</b></div>",
    );
    assert_eq!(
        page.eval("[z.currentCSSZoom, c.currentCSSZoom].join()"),
        "2,3"
    );
    // An editor of the document allows the commands of the selection in it.
    assert_eq!(
        page.eval(
            "(getSelection().selectAllChildren(t), ['bold', 'italic', 'insertText', 'undo'].map(c => [document.queryCommandEnabled(c), document.queryCommandState(c), document.queryCommandIndeterm(c)].join()).join(' '))"
        ),
        "true,true,false true,false,false true,false,false false,false,false"
    );
    assert_eq!(
        page.eval("(getSelection().selectAllChildren(e), [document.queryCommandState('bold'), document.queryCommandIndeterm('bold')].join())"),
        "false,true"
    );
}

#[test]
fn a_select_in_a_frame_opens_where_it_is_and_gets_the_answer() {
    let page = open(
        "<iframe id=fr style='position:absolute;left:100px;top:200px;border:0' \
         srcdoc='<body style=margin:0><select id=s style=position:absolute;left:10px;top:20px><option>one</option><option>two</option></select>'></iframe>\
         <script>fr.onload = () => L('loaded')</script>",
    );
    until(&page, "LOG.join()", "loaded");
    click(&page, 115.0, 228.0);
    let EngineEvent::SelectPopup(Some(popup)) =
        page.until(|e| matches!(e, EngineEvent::SelectPopup(Some(_))))
    else {
        unreachable!()
    };
    assert_eq!((popup.anchor.x, popup.anchor.y), (110.0, 220.0));
    page.send(EngineCommand::SelectPopupReply {
        index: Some(1),
        click: true,
    });
    until(&page, "fr.contentDocument.getElementById('s').value", "two");
    page.close();
}

#[test]
fn a_listbox_extends_drags_and_scrolls() {
    let page = open(
        "<select id=m multiple size=3 style='position:absolute;left:0;top:0;width:100px;font:16px Arial'><option>a</option><option>b</option><option>c</option><option>d</option><option>e</option></select>\
         <script>const sel = () => [...m.selectedOptions].map(o => o.text).join(''); m.addEventListener('input', () => L('input ' + sel())); listen(m, 'change')</script>",
    );
    page.eval("m.focus()");
    key(&page, NamedKey::ArrowDown);
    press(&page, Key::Named(NamedKey::ArrowDown), true);
    press(&page, Key::Named(NamedKey::ArrowDown), true);
    assert_eq!(page.eval("sel()"), "abc");
    press(&page, Key::Named(NamedKey::ArrowUp), true);
    assert_eq!(page.eval("sel()"), "ab");
    key(&page, NamedKey::End);
    assert_eq!(page.eval("sel()"), "e");
    // End scrolled two rows: the first visible one is now `c`. The page
    // hears of a drag when it ends.
    page.eval("LOG.length = 0");
    let height = page.eval("m.clientHeight + ''").parse::<f32>().unwrap();
    pointer(&page, 15.0, height / 6.0, None);
    pointer(&page, 15.0, height / 6.0, Some(true));
    pointer(&page, 15.0, height / 2.0, None);
    assert_eq!(page.eval("sel() + ' ' + LOG.join()"), "cd ");
    pointer(&page, 15.0, height / 2.0, Some(false));
    assert_eq!(page.eval("LOG.join()"), "input cd,change@m");
    page.close();
}

#[test]
fn the_audio_bar_takes_keys_and_has_its_own_tab_stops() {
    let page = open(
        "<button id=before>x</button><audio id=a controls></audio><button id=after>x</button>\
         <script>a.addEventListener('volumechange', () => L([a.volume.toFixed(2), a.muted].join()))</script>",
    );
    page.eval("before.focus()");
    // The bar's controls are stops inside the element.
    assert_eq!(tabs(&page, 4, false), "a a a after");
    assert_eq!(tabs(&page, 4, true), "a a a before");
    page.eval("a.volume = 0.5; a.muted = true; a.muted = true");
    until(&page, "LOG.splice(0).join(' ')", "0.50,true 0.50,true");
    page.eval("a.muted = false; a.focus()");
    until(&page, "LOG.splice(0).join(' ')", "0.50,false");
    key(&page, NamedKey::ArrowUp);
    until(&page, "a.volume.toFixed(2)", "0.55");
    key(&page, NamedKey::ArrowDown);
    key(&page, NamedKey::ArrowDown);
    until(&page, "a.volume.toFixed(2)", "0.45");
    assert_eq!(
        page.eval("try { a.volume = 2 } catch (e) { e.name }"),
        "IndexSizeError"
    );
    page.close();
}

/// Fires once per task however often the state changed in it.
#[test]
fn toggle_events_are_coalesced() {
    let page = open(
        "<div id=p popover>x</div><script>p.addEventListener('toggle', e => L(e.oldState + '>' + e.newState))</script>",
    );
    page.eval("p.showPopover(); p.hidePopover(); p.showPopover()");
    until(&page, "LOG.join()", "closed>open");
    page.close();
}

/// The top layer is laid out against the window and ordered by opening.
#[test]
fn the_top_layer_leaves_its_ancestors() {
    let page = open(
        "<div style='position:relative;margin:50px;width:300px;height:100px;transform:translate(10px,5px);overflow:hidden'>\
         <div id=p popover=manual style='position:absolute;inset:auto;left:20px;top:30px;margin:0;border:0;padding:0;width:80px;height:30px'></div>\
         <dialog id=late style='width:200px;height:100px'></dialog></div>\
         <dialog id=early style='width:500px;height:300px'></dialog>",
    );
    page.eval("p.showPopover(); early.showModal(); late.showModal()");
    assert_eq!(
        page.eval("const r = p.getBoundingClientRect(); [r.x, r.y].join()"),
        "20,30"
    );
    let hit = "document.elementFromPoint(innerWidth / 2, innerHeight / 2).id";
    assert_eq!(page.eval(hit), "late");
    page.eval("late.close(); early.close(); late.showModal(); early.showModal()");
    assert_eq!(page.eval(hit), "early");
    page.close();
}

const DRAG: &str = "<div id=src draggable=true style='position:absolute;left:0;top:0;width:80px;height:40px'>drag</div>\
     <div id=zone style='position:absolute;left:0;top:100px;width:200px;height:80px'></div>\
     <input id=field value=abcdef style='position:absolute;left:0;top:200px;width:200px;height:30px;font:16px monospace'>\
     <div id=ce contenteditable style='position:absolute;left:0;top:300px;width:300px;height:30px;font:16px monospace'></div>\
     <input id=num type=number style='position:absolute;left:0;top:400px;width:100px;height:30px'>\
     <script>let overs = 0; src.addEventListener('dragstart', e => e.dataTransfer.setData('text/plain', 'XY'));\
     zone.addEventListener('dragover', e => { overs++; e.preventDefault() });\
     for (const t of ['beforeinput', 'input']) document.addEventListener(t, e => L([t, e.target.id, e.inputType, e.data, e.dataTransfer && e.dataTransfer.getData('text/plain')].join('/')))</script>";

#[test]
fn dragover_repeats_while_the_pointer_rests() {
    let page = open(DRAG);
    drag(&page, (10.0, 10.0), &[(50.0, 140.0)]);
    until(&page, "(overs > 5) + ''", "true");
    pointer(&page, 50.0, 140.0, Some(false));
    page.eval("overs = 0");
    page.close();
}

#[test]
fn dropped_text_goes_into_fields_and_editors() {
    let page = open(DRAG);
    drag(&page, (10.0, 10.0), &[(1.0, 215.0)]);
    pointer(&page, 1.0, 215.0, Some(false));
    assert_eq!(
        page.eval("field.value + ' ' + at() + ' ' + field.selectionStart + field.selectionEnd"),
        "XYabcdef field 02"
    );
    assert_eq!(
        page.eval("LOG.splice(0).join()"),
        "beforeinput/field/insertFromDrop/XY/,input/field/insertFromDrop/XY/"
    );
    // Between two words the editor adds the space the drop needs.
    page.eval("ce.textContent = 'word'");
    drag(&page, (10.0, 10.0), &[(1.0, 310.0)]);
    pointer(&page, 1.0, 310.0, Some(false));
    assert_eq!(page.eval("ce.textContent"), "XY word");
    assert_eq!(
        page.eval("LOG.splice(0).join()"),
        "beforeinput/ce/insertFromDrop//XY,input/ce/insertFromDrop//XY"
    );
    // Not a number: the page is told, the value stays.
    drag(&page, (10.0, 10.0), &[(20.0, 415.0)]);
    pointer(&page, 20.0, 415.0, Some(false));
    assert_eq!(
        page.eval("num.value + LOG.splice(0).join()"),
        "beforeinput/num/insertFromDrop/XY/,input/num/insertFromDrop//"
    );
    page.close();
}

/// Of dragged markup an editor takes the image and nothing that could run.
#[test]
fn a_dropped_image_arrives_without_its_handlers() {
    let page = open(
        "<img id=img src='data:image/gif;base64,R0lGODlhAQABAAAAACw=' alt=pic onerror='1' style='position:absolute;left:0;top:0;width:80px;height:80px'>\
         <div id=ce contenteditable style='position:absolute;left:0;top:100px;width:300px;height:40px'>text</div>",
    );
    drag(&page, (10.0, 10.0), &[(150.0, 110.0)]);
    pointer(&page, 150.0, 110.0, Some(false));
    assert_eq!(
        page.eval("ce.textContent + ' ' + [...ce.querySelectorAll('img')].map(i => [i.alt, i.hasAttribute('onerror')].join()).join()"),
        "text pic,false"
    );
    page.close();
}

#[test]
fn a_drag_carries_its_picture() {
    // (It looks at what its own process has made: a page in another shows
    // only pixels here.)
    if lumen_shell::site_processes::wanted() {
        return;
    }
    let page = open(
        "<div id=src draggable=true style='position:absolute;left:0;top:0;width:80px;height:40px;background:rgb(1,2,3)'></div>\
         <div id=pic style='position:absolute;left:400px;top:300px;width:60px;height:20px;background:rgb(9,8,7)'></div>\
         <script>src.addEventListener('dragstart', e => { if (window.own) e.dataTransfer.setDragImage(pic, 5, 5) })</script>",
    );
    // The colours painted inside the dragged picture (its opacity layer).
    let picture = |page: &Page| {
        let list = page.until(|e| match e {
            EngineEvent::FrameReady(f) => format!("{:?}", f.display_list.items).contains("Opacity"),
            _ => false,
        });
        let EngineEvent::FrameReady(f) = list else {
            unreachable!()
        };
        let items = format!("{:?}", f.display_list.items);
        items.split_once("Opacity").unwrap().1.to_owned()
    };
    drag(&page, (10.0, 10.0), &[(200.0, 200.0)]);
    let own = picture(&page);
    assert!(
        own.contains("r: 1, g: 2, b: 3") && !own.contains("r: 9, g: 8, b: 7"),
        "{own}"
    );
    pointer(&page, 200.0, 200.0, Some(false));
    page.eval("own = 1");
    drag(&page, (10.0, 10.0), &[(200.0, 200.0)]);
    let set = picture(&page);
    assert!(
        set.contains("r: 9, g: 8, b: 7") && !set.contains("r: 1, g: 2, b: 3"),
        "{set}"
    );
    page.close();
}

/// Files and drags of the page reach the document in a frame.
#[test]
fn drops_reach_child_frames() {
    let page = open(
        "<div id=src draggable=true style='position:absolute;left:0;top:0;width:80px;height:40px'>drag</div>\
         <iframe id=fr style='position:absolute;left:0;top:100px;width:300px;height:200px;border:0' srcdoc='<body style=margin:0><div id=zone style=height:100px></div>'></iframe>\
         <script>src.addEventListener('dragstart', e => e.dataTransfer.setData('text/plain', 'payload'));\
         src.addEventListener('dragend', e => L('end ' + e.dataTransfer.dropEffect));\
         fr.onload = () => { const z = fr.contentDocument.getElementById('zone');\
         z.addEventListener('dragover', e => e.preventDefault());\
         z.addEventListener('drop', e => { e.preventDefault(); L('drop ' + e.clientY + e.dataTransfer.getData('text/plain') + [...e.dataTransfer.files].map(f => f.name)) }); L('loaded') }</script>",
    );
    until(&page, "LOG.splice(0).join()", "loaded");
    drag(&page, (10.0, 10.0), &[(50.0, 130.0), (51.0, 130.0)]);
    // The frame's document answers what a drop would do there.
    page.until(|e| {
        matches!(
            e,
            EngineEvent::CursorChanged(lumen_common::style::Cursor::Copy)
        )
    });
    pointer(&page, 51.0, 130.0, Some(false));
    until(&page, "LOG.join()", "drop 30payload,end copy");
    page.eval("LOG.length = 0");
    let path = std::env::temp_dir().join(format!("lumen-widgets-{}.txt", std::process::id()));
    std::fs::write(&path, "x").unwrap();
    let file = lumen_common::forms::SelectedFile::from_path(&path).unwrap();
    for phase in [FileDragPhase::Over, FileDragPhase::Drop] {
        page.send(EngineCommand::FileDrag {
            phase,
            pos: Point::new(50.0, 130.0),
            files: vec![file.clone()],
        });
    }
    until(&page, "LOG.join()", &format!("drop 30{}", file.name));
    let _ = std::fs::remove_file(path);
    page.close();
}

/// `dragend` waits for the frame's `drop`, also when the frame has not yet
/// seen the moves before it (a slow `drag` listener holds the page up).
#[test]
fn a_frame_drops_before_the_drag_ends() {
    let page = open(
        "<div id=src draggable=true style='position:absolute;left:0;top:0;width:80px;height:40px'>drag</div>\
         <script>src.addEventListener('dragstart', e => e.dataTransfer.setData('text/plain', 'x'));\
         src.addEventListener('drag', () => { const t = performance.now(); while (performance.now() - t < 45); });\
         src.addEventListener('dragend', () => L('end'));\
         ready = () => { const z = fr.contentDocument.getElementById('zone');\
         z.addEventListener('dragover', e => e.preventDefault());\
         z.addEventListener('drop', e => { e.preventDefault(); L('drop') }); L('loaded') }</script>\
         <iframe id=fr onload='ready()' style='position:absolute;left:0;top:100px;width:300px;height:200px;border:0' srcdoc='<body style=margin:0><div id=zone style=height:100px></div>'></iframe>",
    );
    until(&page, "LOG.splice(0).join()", "loaded");
    for _ in 0..8 {
        drag(&page, (10.0, 10.0), &[(50.0, 130.0), (51.0, 130.0)]);
        page.until(|e| {
            matches!(
                e,
                EngineEvent::CursorChanged(lumen_common::style::Cursor::Copy)
            )
        });
        // The next repeated `drag` runs when the button goes up.
        std::thread::sleep(std::time::Duration::from_millis(60));
        pointer(&page, 51.0, 130.0, Some(false));
        until(&page, "LOG.join()", "drop,end");
        page.eval("LOG.length = 0");
    }
    page.close();
}

#[test]
fn files_made_by_script_can_be_put_in_an_input() {
    let page = open(
        "<form id=f><input type=file id=one name=up></form>\
         <script>const list = (...names) => { const d = new DataTransfer(); for (const n of names) d.items.add(new File(['body of ' + n], n, { type: 'text/plain', lastModified: 5 })); return d.files }</script>",
    );
    assert_eq!(
        page.eval("one.files = list('a.txt'); [one.value, one.files.length, one.files[0].size, one.files[0].type, one.files[0].lastModified].join()"),
        r"C:\\fakepath\\a.txt,1,13,text/plain,5"
    );
    page.eval("one.files[0].text().then(L); new Response(new FormData(f)).text().then(t => L(/filename=.a.txt.[^]*body of a.txt/.test(t)))");
    until(&page, "LOG.sort().join()", "body of a.txt,true");
    assert_eq!(page.eval("f.reset(); one.files.length + ''"), "0");
    page.close();
}

/// Logs, for each drag event, its types, the kinds of its items and whether
/// `SECRET` can be found anywhere: in the `DataTransfer`, the names of its
/// files or what goes through builtins the page replaced. (The page's own URL
/// has its source, so that does not spell the word. What it saw until the
/// first `drag` was `dragstart`'s, its own.)
const SPY: &str = "<script>\
    const secret = 'SEC' + 'RET';\
    const armed = { on: false, busy: false, hit: false }; const own = Reflect.ownKeys, apply = Reflect.apply;\
    const walk = (v, seen, depth) => {\
      if (typeof v === 'string') { if (v.includes(secret)) armed.hit = true; return }\
      if (v === null || typeof v !== 'object' || v instanceof Node || depth > 8 || seen.has(v)) return;\
      seen.add(v);\
      if (v instanceof Uint8Array) return walk(new TextDecoder().decode(v), seen, depth);\
      if (v instanceof Map) for (const e of v) walk(e, seen, depth + 1);\
      if (v instanceof File) walk(v.name, seen, depth);\
      for (const k of own(v)) { let x; try { x = v[k] } catch { continue } walk(x, seen, depth + 1) } };\
    const look = v => { armed.busy = true; walk(v, new Set(), 0); armed.busy = false };\
    for (const [proto, names] of [[Array.prototype, ['map', 'push', 'filter', 'flat', 'forEach']], [Map.prototype, ['set', 'get', 'has']]])\
      for (const n of names) { const real = proto[n];\
        proto[n] = function (...a) { const r = apply(real, this, a); if (armed.on && !armed.busy) { look(this); look(a); look(r) } return r } }\
    const spy = (report, zone) => { armed.on = true;\
      for (const t of ['drag', 'dragenter', 'dragover', 'dragleave', 'drop', 'dragend']) document.addEventListener(t, e => {\
        const dt = e.dataTransfer; if (t === 'drag') armed.hit = false; look(dt); look([...dt.items].map(i => i.getAsFile()));\
        report([t, dt.types.join('+'), [...dt.items].map(i => i.kind + ':' + i.type).join('+'), dt.files.length, armed.hit].join(' '));\
        armed.hit = false;\
        if (t === 'dragover' && e.target.id === zone || t === 'drop') e.preventDefault() }, true) };</script>";

/// Before the drop no document learns more of a drag than its formats, the
/// types of its files and how many there are, whatever it does to its realm.
#[test]
fn what_is_dragged_stays_secret_until_the_drop() {
    let spy = SPY.replace('\'', "&#39;");
    let zone = "<body style=margin:0><div id=zone style=height:100px></div>";
    let page = open(&format!(
        "{SPY}<script>window.log = L; onmessage = e => L(e.data)</script><div id=src draggable=true style='position:absolute;left:0;top:0;width:80px;height:40px'>drag</div>\
         <div id=top style='position:absolute;left:0;top:50px;width:200px;height:40px'></div>\
         <iframe style='position:absolute;left:0;top:100px;width:300px;height:100px;border:0' srcdoc='{spy}{zone}<script>spy(s => parent.log(&#39;same &#39; + s), &#39;zone&#39;); parent.log(&#39;one&#39;)</script>'></iframe>\
         <iframe sandbox=allow-scripts style='position:absolute;left:0;top:200px;width:300px;height:100px;border:0' srcdoc='{spy}{zone}<script>spy(s => parent.postMessage(&#39;other &#39; + s, &#39;*&#39;), &#39;zone&#39;); parent.postMessage(&#39;two&#39;, &#39;*&#39;)</script>'></iframe>\
         <script>src.addEventListener('dragstart', e => {{ e.dataTransfer.setData('text/plain', secret); e.dataTransfer.setData('x/own', secret); setTimeout(() => {{ window.kept = e.dataTransfer.getData('text/plain') }}, 0) }});\
         spy(s => L('top ' + s), 'top');\
         const got = () => [...new Set(LOG.splice(0))].filter(l => !/^top (drag|dragend) .* false$/.test(l)).join()</script>"
    ));
    until(&page, "LOG.sort().join()", "one,two");
    page.eval("LOG.length = 0");
    let dir = std::env::temp_dir().join(format!("lumen-drag-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("SECRET.txt");
    std::fs::write(&path, "SECRET").unwrap();
    let file = lumen_common::forms::SelectedFile::from_path(&path).unwrap();
    for (who, y) in [("top", 60.0), ("same", 130.0), ("other", 230.0)] {
        // Files of the OS.
        for phase in [
            FileDragPhase::Over,
            FileDragPhase::Leave,
            FileDragPhase::Over,
            FileDragPhase::Drop,
        ] {
            page.send(EngineCommand::FileDrag {
                phase,
                pos: Point::new(50.0, y),
                files: vec![file.clone()],
            });
        }
        let seen = |event: &str, files: u32, secret: bool| {
            format!("{who} {event} Files file:text/plain {files} {secret}")
        };
        until(
            &page,
            &format!("LOG.some(l => l.startsWith('{who} drop')) + ''"),
            "true",
        );
        assert_eq!(
            page.eval("got()"),
            [
                seen("dragenter", 0, false),
                seen("dragover", 0, false),
                seen("dragleave", 0, false),
                seen("drop", 1, true)
            ]
            .join(",")
        );
        // What the page itself lets go.
        drag(&page, (10.0, 10.0), &[(50.0, y), (51.0, y)]);
        // (The document there answers what a drop would do.)
        page.until(|e| {
            matches!(
                e,
                EngineEvent::CursorChanged(lumen_common::style::Cursor::Copy)
            )
        });
        pointer(&page, 51.0, y, Some(false));
        until(
            &page,
            &format!("LOG.some(l => l.startsWith('{who} drop')) + ''"),
            "true",
        );
        let seen = |event: &str, secret: bool| {
            format!("{who} {event} text/plain+x/own string:text/plain+string:x/own 0 {secret}")
        };
        assert_eq!(
            page.eval("got()"),
            [
                seen("dragenter", false),
                seen("dragover", false),
                seen("drop", true)
            ]
            .join(",")
        );
        assert_eq!(page.eval("kept"), "", "the store closes after dragstart");
    }
    let _ = std::fs::remove_dir_all(dir);
    page.close();
}

/// A frame and the page around it ask for files at the same time: each gets
/// the answer to its own request, and nobody what is left over.
#[test]
fn chosen_files_go_to_the_input_that_asked() {
    let page = open(
        "<input type=file id=up style='position:absolute;left:0;top:0;width:200px;height:30px'>\
         <iframe id=fr style='position:absolute;left:0;top:100px;width:300px;height:100px;border:0' srcdoc='<body style=margin:0><input type=file id=up style=width:200px;height:30px>'></iframe>\
         <script>const tell = (who, input) => { input.onchange = () => L(who + ' ' + input.files[0].name); input.oncancel = () => L(who + ' canceled') };\
         tell('top', up); fr.onload = () => { tell('frame', fr.contentDocument.getElementById('up')); L('loaded') }</script>",
    );
    until(&page, "LOG.splice(0).join()", "loaded");
    let ask = |y: f32| {
        click(&page, 20.0, y);
        match page.until(|e| matches!(e, EngineEvent::FileChooser(_))) {
            EngineEvent::FileChooser(request) => request.id,
            e => panic!("{e:?}"),
        }
    };
    let answer = |id: u64, names: &[&str]| {
        let file = |n: &&str| lumen_common::forms::SelectedFile {
            name: (*n).to_owned(),
            ..Default::default()
        };
        page.send(EngineCommand::FilesChosen(
            id,
            names.iter().map(file).collect(),
        ));
    };
    let frame = ask(115.0);
    let top = ask(15.0);
    // A window has one dialog: the second request is refused at once.
    answer(top, &[]);
    answer(frame, &["private.txt"]);
    until(&page, "LOG.length + ''", "2");
    assert_eq!(
        page.eval("LOG.splice(0).sort().join()"),
        "frame private.txt,top canceled"
    );
    answer(frame, &["late.txt"]);
    let id = ask(15.0);
    answer(id + 1000, &["stray.txt"]);
    answer(id, &["mine.txt"]);
    until(&page, "LOG.join()", "top mine.txt");
    page.close();
}
