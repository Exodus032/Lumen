//! F3-Script acceptance tests (PLAN.md §9.5): the form API over a
//! test-local `ScriptHost` form model (`support::FormModel`).

mod support;

use lumen_common::dom::{Document, NodeId};
use lumen_common::fakes::{DocBuilder, MapFetcher};
use lumen_common::geom::Point;
use lumen_common::msg::{EngineEvent, Modifiers, MouseButton};
use lumen_common::script::{
    DomEvent, EventDetail, EventTarget, InputKind, MouseDetail, ScriptHost,
};
use lumen_script::ScriptEngine;
use support::*;

/// ```html
/// <form id=f action=/s>
///   <input id=q name=q value=hi> <input id=cb type=checkbox name=cb>
///   <input id=r1 type=radio name=r value=a checked> <input id=r2 type=radio name=r value=b>
///   <button id=sb name=go value=1>Go</button>
/// </form>
/// <form id=g><input id=need name=need required><button id=gb>Go</button></form>
/// <input id=emoji value="😀a"> <input id=num type=number value=5 step=2>
/// <select id=s><option id=o1>A</option><option id=o2 value=bee selected>B</option></select>
/// <details id=d><summary id=sum>more</summary></details>
/// ```
fn form_doc() -> Document {
    let mut d = DocBuilder::new(DOC_URL)
        .open("html", &[])
        .open("head", &[])
        .close()
        .open("body", &[])
        .open("form", &[("id", "f"), ("action", "/s")])
        .open("input", &[("id", "q"), ("name", "q"), ("value", "hi")])
        .close()
        .open(
            "input",
            &[("id", "cb"), ("type", "checkbox"), ("name", "cb")],
        )
        .close()
        .open(
            "input",
            &[
                ("id", "r1"),
                ("type", "radio"),
                ("name", "r"),
                ("value", "a"),
                ("checked", ""),
            ],
        )
        .close()
        .open(
            "input",
            &[
                ("id", "r2"),
                ("type", "radio"),
                ("name", "r"),
                ("value", "b"),
            ],
        )
        .close()
        .open("button", &[("id", "sb"), ("name", "go"), ("value", "1")])
        .text("Go")
        .close()
        .close()
        .open("form", &[("id", "g")])
        .open(
            "input",
            &[("id", "need"), ("name", "need"), ("required", "")],
        )
        .close()
        .open("button", &[("id", "gb")])
        .text("Go")
        .close()
        .close()
        .open("input", &[("id", "emoji"), ("value", "😀a")])
        .close()
        .open(
            "input",
            &[
                ("id", "num"),
                ("type", "number"),
                ("value", "5"),
                ("step", "2"),
            ],
        )
        .close()
        .open("select", &[("id", "s")])
        .open("option", &[("id", "o1")])
        .text("A")
        .close()
        .open(
            "option",
            &[("id", "o2"), ("value", "bee"), ("selected", "")],
        )
        .text("B")
        .close()
        .close()
        .open("details", &[("id", "d")])
        .open("summary", &[("id", "sum")])
        .text("more")
        .close()
        .close()
        .close()
        .close()
        .finish();
    d.set_change_tracking(true);
    d
}

fn fixture() -> Fixture {
    let f = fixture_with(&ScriptEngine::new(), form_doc(), MapFetcher::new());
    // The page brings the form flags up to date after the parse.
    f.host.borrow_mut().form_sync();
    f
}

fn id(f: &Fixture, id: &str) -> NodeId {
    f.host.borrow().doc.element_by_id(id).unwrap()
}

fn calls(f: &Fixture) -> Vec<String> {
    f.host.borrow().forms.calls.clone()
}

fn clear_calls(f: &Fixture) {
    f.host.borrow_mut().forms.calls.clear();
}

/// What gives script its user activation, before the click.
fn trusted_press() -> DomEvent {
    DomEvent {
        event_type: "mousedown",
        ..trusted_click()
    }
}

fn trusted_click() -> DomEvent {
    DomEvent {
        event_type: "click",
        bubbles: true,
        cancelable: true,
        detail: EventDetail::Mouse(MouseDetail {
            pos: Point::new(1.0, 1.0),
            button: MouseButton::Left,
            buttons: 0,
            modifiers: Modifiers::default(),
            related: None,
            click_count: 1,
            movement: lumen_common::geom::Point::ZERO,
        }),
    }
}

#[test]
fn value_writes_go_to_the_host() {
    let mut f = fixture();
    let q = id(&f, "q");
    assert_eq!(f.eval("document.getElementById('q').value"), "hi");
    f.run("document.getElementById('q').value = 'x'");
    assert!(
        calls(&f).contains(&format!("set_control_value({}, x)", q.index())),
        "{:?}",
        calls(&f)
    );
    assert_eq!(
        f.eval("document.getElementById('q').value + document.getElementById('q').defaultValue"),
        "xhi"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn checked_reads_the_flag_after_form_sync() {
    let mut f = fixture();
    let cb = id(&f, "cb");
    assert_eq!(f.eval("document.getElementById('cb').checked"), "false");
    // A DOM change made outside the form methods: only `form_sync` (which
    // the getter runs first) brings the flag up to date.
    f.host
        .borrow_mut()
        .doc
        .set_attribute(cb, "checked", String::new());
    let syncs = f.host.borrow().forms.syncs;
    assert_eq!(f.eval("document.getElementById('cb').checked"), "true");
    assert!(f.host.borrow().forms.syncs > syncs);
    f.run("document.getElementById('r2').checked = true");
    assert!(calls(&f).contains(&format!("set_checked({}, true)", id(&f, "r2").index())));
    assert_eq!(
        f.eval("document.getElementById('r1').checked + ' ' + document.forms[0].r.value"),
        "false b"
    );
    f.run("document.getElementById('cb').indeterminate = true");
    assert_eq!(
        f.eval("document.getElementById('cb').indeterminate"),
        "true"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn selection_offsets_convert_between_utf16_and_bytes() {
    let mut f = fixture();
    let e = id(&f, "emoji");
    // Caret at the end: byte 5 of "😀a" is UTF-16 offset 3.
    assert_eq!(
        f.eval("document.getElementById('emoji').selectionStart"),
        "3"
    );
    f.run("document.getElementById('emoji').setSelectionRange(2, 3, 'backward')");
    assert!(
        calls(&f).contains(&format!("set_selection({}, 4, 5, true)", e.index())),
        "{:?}",
        calls(&f)
    );
    assert_eq!(
        f.eval("(e => [e.selectionStart, e.selectionEnd, e.selectionDirection].join())(document.getElementById('emoji'))"),
        "2,3,backward"
    );
    // `select()` selects everything and queues a `select` event.
    f.run("const e = document.getElementById('emoji'); e.onselect = () => console.log('select'); e.select();");
    assert_eq!(
        f.eval("[document.getElementById('emoji').selectionStart, document.getElementById('emoji').selectionEnd].join()"),
        "0,3"
    );
    f.ctx
        .run_pending(std::time::Instant::now() + std::time::Duration::from_millis(5));
    assert!(f.host.borrow().logs().contains(&"select".to_owned()));
    // Checkboxes have no selection.
    assert_eq!(
        f.eval("document.getElementById('cb').selectionStart"),
        "null"
    );
    assert_eq!(
        f.eval("(() => { try { document.getElementById('cb').setSelectionRange(0, 0); } catch (e) { return e.name; } })()"),
        "InvalidStateError"
    );
    f.run("const q = document.getElementById('q'); q.setSelectionRange(0, 2); q.setRangeText('yo!', 0, 2, 'end');");
    assert_eq!(
        f.eval("(q => q.value + q.selectionStart)(document.getElementById('q'))"),
        "yo!3"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn click_on_a_checkbox_toggles_through_the_host_and_reverts_when_canceled() {
    let mut f = fixture();
    let cb = id(&f, "cb");
    f.run(
        "const cb = document.getElementById('cb');
         cb.addEventListener('click', () => console.log('click:' + cb.checked));
         cb.addEventListener('input', e => console.log('input:' + e.isTrusted));
         cb.addEventListener('change', () => console.log('change'));
         cb.click();",
    );
    assert_eq!(
        f.host.borrow().logs(),
        ["click:true", "input:true", "change"]
    );
    assert!(calls(&f).contains(&format!("set_checked({}, true)", cb.index())));
    assert_eq!(f.eval("document.getElementById('cb').checked"), "true");
    clear_calls(&f);
    f.run(
        "document.getElementById('cb').addEventListener('click', e => e.preventDefault());
         document.getElementById('cb').click();",
    );
    assert_eq!(
        calls(&f),
        [
            format!("set_checked({}, false)", cb.index()),
            format!("set_checked({}, true)", cb.index())
        ]
    );
    assert_eq!(f.eval("document.getElementById('cb').checked"), "true");
    // Canceled radio click: the previously checked button is restored.
    f.run(
        "const r2 = document.getElementById('r2');
         r2.addEventListener('click', e => e.preventDefault()); r2.click();",
    );
    assert_eq!(
        f.eval(
            "document.getElementById('r1').checked + ' ' + document.getElementById('r2').checked"
        ),
        "true false"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn label_forwarding_and_disabled_controls() {
    let mut f = fixture();
    let g = id(&f, "g");
    f.run(
        "const l = document.createElement('label'); l.htmlFor = 'cb'; l.textContent = 'tick';
         document.body.appendChild(l); l.click();",
    );
    assert_eq!(
        f.eval("document.getElementById('cb').checked + ' ' + document.getElementById('cb').labels.length + ' ' + (document.querySelector('label').control.id)"),
        "true 1 cb"
    );
    // Disabled controls get no click and no activation.
    f.run(
        "const gb = document.getElementById('gb'); gb.disabled = true;
         document.getElementById('need').value = 'ok';
         gb.onclick = () => console.log('clicked'); gb.click();",
    );
    assert!(!f.host.borrow().logs().contains(&"clicked".to_owned()));
    assert!(!calls(&f).contains(&format!(
        "submit_form({}, Some({}))",
        g.index(),
        id(&f, "gb").index()
    )));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn trusted_clicks_run_no_form_activation() {
    let mut f = fixture();
    let cb = id(&f, "cb");
    let sb = id(&f, "sb");
    f.ctx
        .dispatch_event(EventTarget::Node(cb), &trusted_click());
    f.ctx
        .dispatch_event(EventTarget::Node(sb), &trusted_click());
    assert!(calls(&f).is_empty(), "{:?}", calls(&f));
    assert_eq!(f.eval("document.getElementById('cb').checked"), "false");
    // <summary> toggling is the page's default action too; `click()` keeps it.
    let sum = id(&f, "sum");
    f.ctx
        .dispatch_event(EventTarget::Node(sum), &trusted_click());
    assert_eq!(f.eval("document.getElementById('d').open"), "false");
    f.run("document.getElementById('sum').click()");
    assert_eq!(f.eval("document.getElementById('d').open"), "true");
}

#[test]
fn request_submit_validates_then_fires_submit_then_submits() {
    let mut f = fixture();
    let (g, need, gb) = (id(&f, "g"), id(&f, "need"), id(&f, "gb"));
    f.run(
        "const g = document.getElementById('g');
         document.getElementById('need').addEventListener('invalid', e => console.log('invalid:' + e.bubbles));
         g.addEventListener('submit', e => console.log('submit:' + (e.submitter && e.submitter.id) + ':' + (e instanceof SubmitEvent)));
         g.requestSubmit();",
    );
    assert_eq!(f.host.borrow().logs(), ["invalid:false"]);
    assert!(calls(&f).contains(&format!("show_validation_message({})", need.index())));
    assert!(!calls(&f).iter().any(|c| c.starts_with("submit_form")));
    f.run("document.getElementById('need').value = 'ok'; document.getElementById('g').requestSubmit(document.getElementById('gb'));");
    assert_eq!(f.host.borrow().logs().last().unwrap(), "submit:gb:true");
    assert_eq!(
        calls(&f).last().unwrap(),
        &format!("submit_form({}, Some({}))", g.index(), gb.index())
    );
    // A canceled submit event stops the submission.
    clear_calls(&f);
    f.run("document.getElementById('g').onsubmit = () => false; document.getElementById('g').requestSubmit();");
    assert!(!calls(&f).iter().any(|c| c.starts_with("submit_form")));
    // el.click() on a submit button runs the same algorithm.
    f.run("document.getElementById('g').onsubmit = null; document.getElementById('gb').click();");
    assert_eq!(
        calls(&f).last().unwrap(),
        &format!("submit_form({}, Some({}))", g.index(), gb.index())
    );
    // Not a submit button of this form.
    assert_eq!(
        f.eval("(() => { try { document.getElementById('g').requestSubmit(document.getElementById('sb')); } catch (e) { return e.name; } })()"),
        "NotFoundError"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn submit_reset_and_validity_methods() {
    let mut f = fixture();
    let (form, g, need) = (id(&f, "f"), id(&f, "g"), id(&f, "need"));
    // form.submit(): no events, no validation.
    f.run("const g = document.getElementById('g'); g.onsubmit = () => console.log('submit'); g.submit();");
    assert!(f.host.borrow().logs().is_empty());
    assert_eq!(calls(&f), [format!("submit_form({}, None)", g.index())]);
    clear_calls(&f);
    // reset(): canceled → no reset_form; else reset_form.
    f.run("const f0 = document.forms[0]; f0.onreset = () => false; f0.reset();");
    assert!(calls(&f).is_empty(), "{:?}", calls(&f));
    f.run("document.forms[0].onreset = null; document.forms[0].reset();");
    assert_eq!(calls(&f), [format!("reset_form({})", form.index())]);
    // Validity API.
    assert_eq!(
        f.eval("(n => [n.willValidate, n.validity.valid, n.validity.valueMissing, n.validationMessage].join())(document.getElementById('need'))"),
        "true,false,true,Please fill out this field."
    );
    assert_eq!(
        f.eval("document.getElementById('need').checkValidity()"),
        "false"
    );
    assert!(!calls(&f).iter().any(|c| c.starts_with("show_validation")));
    assert_eq!(
        f.eval("document.getElementById('need').reportValidity()"),
        "false"
    );
    assert!(calls(&f).contains(&format!("show_validation_message({})", need.index())));
    assert_eq!(
        f.eval("document.getElementById('g').checkValidity()"),
        "false"
    );
    f.run("document.getElementById('q').setCustomValidity('nope')");
    assert_eq!(
        f.eval("(q => q.validity.customError + q.validationMessage)(document.getElementById('q'))"),
        "truenope"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn form_data_forms_collection_and_named_access() {
    let mut f = fixture();
    assert_eq!(
        f.eval("[...new FormData(document.forms[0])].map(e => e.join('=')).join('&')"),
        "q=hi&r=a"
    );
    assert_eq!(
        f.eval("new FormData(document.forms[0], document.getElementById('sb')).get('go')"),
        "1"
    );
    assert_eq!(f.eval("document.forms[0].q.value"), "hi");
    assert_eq!(
        f.eval("document.forms.length + ' ' + document.forms.g.id"),
        "2 g"
    );
    assert_eq!(
        f.eval("(fm => [fm.length, fm.elements.length, fm[0].id, fm.elements.q.id, fm.r instanceof RadioNodeList, fm.r.length, fm.r.value, 'q' in fm].join())(document.forms[0])"),
        "5,5,q,q,true,2,a,true"
    );
    // Named controls override form members (LegacyOverrideBuiltIns).
    f.run("const i = document.createElement('input'); i.name = 'action'; document.forms[0].appendChild(i);");
    assert_eq!(f.eval("document.forms[0].action.localName"), "input");
    assert_eq!(f.eval("document.getElementById('q').form.id"), "f");
    // Inline handlers see the form's controls in scope.
    f.run("document.getElementById('cb').setAttribute('onclick', 'console.log(q.value)'); document.getElementById('cb').click();");
    assert_eq!(f.host.borrow().logs().last().unwrap(), "hi");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn select_options_and_numbers() {
    let mut f = fixture();
    let o1 = id(&f, "o1");
    assert_eq!(
        f.eval("(s => [s.value, s.selectedIndex, s.options.length, s.selectedOptions[0].id, s.type].join())(document.getElementById('s'))"),
        "bee,1,2,o2,select-one"
    );
    f.run("document.getElementById('s').selectedIndex = 0");
    assert!(calls(&f).contains(&format!("set_checked({}, true)", o1.index())));
    assert_eq!(f.eval("document.getElementById('s').value"), "A");
    f.run("document.getElementById('s').value = 'bee'");
    assert_eq!(
        f.eval("document.getElementById('o2').selected + ' ' + document.getElementById('o1').index + ' ' + document.getElementById('o2').index"),
        "true 0 1"
    );
    f.run("document.getElementById('num').stepUp()");
    assert_eq!(
        f.eval("(n => n.value + ' ' + n.valueAsNumber)(document.getElementById('num'))"),
        "7 7"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn selectors_sync_form_state_first() {
    let mut f = fixture();
    let before = f.host.borrow().forms.syncs;
    f.eval("document.querySelectorAll('input').length");
    let mid = f.host.borrow().forms.syncs;
    assert!(mid > before);
    f.eval("document.getElementById('q').matches('input')");
    assert!(f.host.borrow().forms.syncs > mid);
}

#[test]
fn input_submit_and_clipboard_event_payloads() {
    let mut f = fixture();
    let (q, g, gb) = (id(&f, "q"), id(&f, "g"), id(&f, "gb"));
    f.run(
        "const q = document.getElementById('q');
         q.addEventListener('beforeinput', e => console.log(e.constructor.name + ':' + e.inputType + ':' + e.data));
         q.addEventListener('paste', e => console.log('paste:' + e.clipboardData.getData('text/plain') + ':' + (e instanceof ClipboardEvent)));
         document.getElementById('g').addEventListener('submit', e => console.log('submitter:' + e.submitter.id));",
    );
    let input = |kind, data| DomEvent {
        event_type: "beforeinput",
        bubbles: true,
        cancelable: true,
        detail: EventDetail::Input { kind, data },
    };
    f.ctx
        .dispatch_event(EventTarget::Node(q), &input(InputKind::DeleteByCut, None));
    f.ctx.dispatch_event(
        EventTarget::Node(q),
        &input(InputKind::InsertText, Some('z')),
    );
    f.host.borrow_mut().forms.clipboard = Some("pasted".into());
    f.ctx.dispatch_event(
        EventTarget::Node(q),
        &DomEvent {
            event_type: "paste",
            bubbles: true,
            cancelable: true,
            detail: EventDetail::Clipboard,
        },
    );
    f.ctx.dispatch_event(
        EventTarget::Node(q),
        &input(InputKind::InsertFromPaste, None),
    );
    f.host.borrow_mut().forms.clipboard = None;
    f.ctx.dispatch_event(
        EventTarget::Node(g),
        &DomEvent {
            event_type: "submit",
            bubbles: true,
            cancelable: true,
            detail: EventDetail::Submit {
                submitter: Some(gb),
            },
        },
    );
    assert_eq!(
        f.host.borrow().logs(),
        [
            "InputEvent:deleteByCut:null",
            "InputEvent:insertText:z",
            "paste:pasted:true",
            "InputEvent:insertFromPaste:pasted",
            "submitter:gb",
        ]
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

fn clipboard_writes(f: &Fixture) -> Vec<String> {
    f.host
        .borrow()
        .events
        .iter()
        .filter_map(|e| match e {
            EngineEvent::SetClipboard(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn clipboard_writes_need_user_activation() {
    let mut f = fixture();
    let q = id(&f, "q");
    f.run("navigator.clipboard.writeText('early').catch(e => console.log(e.name));");
    assert_eq!(f.host.borrow().logs(), ["NotAllowedError"]);
    assert!(clipboard_writes(&f).is_empty());
    f.run("document.getElementById('q').addEventListener('click', () => navigator.clipboard.writeText('copied'));");
    f.ctx.dispatch_event(EventTarget::Node(q), &trusted_press());
    f.ctx.dispatch_event(EventTarget::Node(q), &trusted_click());
    // A canceled copy writes the data its listener set.
    f.run("document.getElementById('q').addEventListener('copy', e => { e.clipboardData.setData('text', 'custom'); e.preventDefault(); });");
    f.ctx.dispatch_event(
        EventTarget::Node(q),
        &DomEvent {
            event_type: "copy",
            bubbles: true,
            cancelable: true,
            detail: EventDetail::Clipboard,
        },
    );
    assert_eq!(clipboard_writes(&f), ["copied", "custom"]);
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn pattern_matching_uses_quickjs_regexps() {
    let mut f = fixture();
    assert_eq!(f.ctx.pattern_matches("[a-z]+", "abc"), Some(true));
    assert_eq!(f.ctx.pattern_matches("[a-z]+", "abc1"), Some(false));
    assert_eq!(f.ctx.pattern_matches("a|b", "ab"), Some(false));
    assert_eq!(f.ctx.pattern_matches("(", "x"), None);
    // `v` flag: set difference.
    assert_eq!(f.ctx.pattern_matches("[\\p{L}--[a-z]]+", "ÄB"), Some(true));
    assert_eq!(f.ctx.pattern_matches("[\\p{L}--[a-z]]+", "a"), Some(false));
    // Page script cannot change what validation runs.
    f.run("RegExp.prototype.exec = () => null; window.RegExp = function () {};");
    assert_eq!(f.ctx.pattern_matches("\\d{3}", "123"), Some(true));
    // More patterns than the cache holds still work.
    for i in 0..40 {
        assert_eq!(
            f.ctx.pattern_matches(&format!("x{{{i}}}"), &"x".repeat(i)),
            Some(true)
        );
    }
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// `input.files` over the host's selection: `File`s with the chosen file's
/// metadata whose bytes are its contents, one `FileList` per selection,
/// `FormData(form)` carrying them; `click()` opens the chooser only
/// during user activation, and assigning a `FileList` selects its files.
#[test]
fn chosen_files_are_files_with_contents() {
    let dir = std::env::temp_dir().join(format!("lumen-script-files-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("notes.txt");
    std::fs::write(&path, "hello world").unwrap();
    let file = lumen_common::forms::SelectedFile::from_path(&path).unwrap();
    let doc = DocBuilder::new(DOC_URL)
        .open("html", &[])
        .open("body", &[])
        .open("form", &[("id", "uf")])
        .open("input", &[("id", "up"), ("type", "file"), ("name", "up")])
        .close()
        .open("input", &[("name", "t"), ("value", "v")])
        .close()
        .close()
        .close()
        .close()
        .finish();
    let mut f = fixture_with(&ScriptEngine::new(), doc, MapFetcher::new());
    let up = id(&f, "up");
    f.run("globalThis.up = document.getElementById('up')");
    assert_eq!(
        f.eval("up.files.length + ' ' + JSON.stringify(up.value)"),
        "0 \"\""
    );
    assert_eq!(
        f.eval("new FormData(document.forms[0]).get('up').size + ' ' + new FormData(document.forms[0]).get('up').type"),
        "0 application/octet-stream"
    );
    f.host.borrow_mut().forms.files.insert(up, vec![file]);
    f.run("globalThis.first = up.files; first[0].text().then(t => { globalThis.text = t; })");
    assert_eq!(
        f.eval("[up.files.length, up.files[0].name, up.files[0].type, up.files[0].size, up.files[0].webkitRelativePath === '', up.files === first, up.files[0] instanceof File, text].join()"),
        "1,notes.txt,text/plain,11,true,true,true,hello world"
    );
    assert_eq!(
        f.eval("(fd => [fd.get('up').name, fd.get('up').size, fd.get('t')].join())(new FormData(document.forms[0]))"),
        "notes.txt,11,v"
    );
    clear_calls(&f);
    f.run("up.click()");
    assert!(!calls(&f).iter().any(|c| c.starts_with("open_file_chooser")));
    assert!(
        f.eval("(() => { try { up.showPicker(); return 'ok'; } catch (e) { return e.name; } })()")
            == "NotAllowedError"
    );
    f.run("document.body.addEventListener('click', () => up.click())");
    let body = f.host.borrow().doc.body().unwrap();
    f.ctx
        .dispatch_event(EventTarget::Node(body), &trusted_press());
    f.ctx
        .dispatch_event(EventTarget::Node(body), &trusted_click());
    assert!(calls(&f).contains(&format!("open_file_chooser({})", up.index())));
    f.run("up.files = first");
    assert!(calls(&f).contains(&format!("set_selected_files({}, 1)", up.index())));
    assert_eq!(f.eval("up.files === first"), "true");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `valueAsNumber`/`valueAsDate`/`stepUp`/`stepDown` of the date/time
/// types (expected values recorded in headless Chromium).
#[test]
fn temporal_value_as_number_date_and_steps() {
    let mut f = fixture();
    let cases = [
        ("mk('date', '2026-12-20').valueAsNumber", "1797724800000"),
        ("mk('month', '2026-12').valueAsNumber", "683"),
        ("mk('week', '2026-W51').valueAsNumber", "1797206400000"),
        ("mk('time', '13:45:30.250').valueAsNumber", "49530250"),
        (
            "mk('datetime-local', '2026-12-20T13:45').valueAsNumber",
            "1797774300000",
        ),
        (
            "mk('week', '2026-W53').valueAsDate.toISOString()",
            "2026-12-28T00:00:00.000Z",
        ),
        (
            "mk('month', '2026-12').valueAsDate.toISOString()",
            "2026-12-01T00:00:00.000Z",
        ),
        (
            "String(mk('datetime-local', '2026-12-20T13:45').valueAsDate)",
            "null",
        ),
        ("set('date', e => e.stepUp())", "1970-01-02"),
        ("set('month', e => e.stepUp())", "1970-02"),
        ("set('week', e => e.stepUp())", "1970-W02"),
        ("set('time', e => e.stepUp())", "00:01"),
        (
            "set('date', e => { e.value = '2026-12-30'; e.stepUp(3); })",
            "2027-01-02",
        ),
        (
            "set('date', e => { e.setAttribute('step', '1.5'); e.value = '2026-01-10'; e.stepUp(); })",
            "2026-01-11",
        ),
        (
            "set('date', e => { e.setAttribute('min', '2026-01-01'); e.setAttribute('step', '7'); e.value = '2026-01-10'; e.stepDown(); })",
            "2026-01-08",
        ),
        (
            "set('week', e => { e.value = '2026-W53'; e.stepUp(); })",
            "2027-W01",
        ),
        (
            "set('time', e => { e.setAttribute('step', '0.001'); e.value = '10:00'; e.stepUp(); })",
            "10:00:00.001",
        ),
        // Off the grid: the first step snaps to it, the others follow.
        (
            "set('month', e => { e.setAttribute('step', '2'); e.value = '2026-12'; e.stepUp(5); })",
            "2027-09",
        ),
        (
            "set('date', e => { e.setAttribute('value', '2026-02-29'); e.setAttribute('step', '2'); e.value = ''; e.stepUp(); })",
            "1970-01-03",
        ),
        // An empty value steps from 0 into the range.
        (
            "set('time', e => { e.setAttribute('min', '09:00'); e.setAttribute('step', '2'); e.stepDown(); })",
            "09:00:00",
        ),
        (
            "set('date', e => { e.setAttribute('min', '2026-01-01'); e.value = '1969-12-31'; e.stepDown(); })",
            "1969-12-31",
        ),
        (
            "set('date', e => { e.valueAsNumber = 86399999.9; })",
            "1970-01-02",
        ),
        (
            "set('datetime-local', e => { e.value = '2026-12-31T23:59'; e.stepUp(); })",
            "2027-01-01T00:00",
        ),
        (
            "set('date', e => { e.valueAsNumber = 86400000 * 3.5; })",
            "1970-01-04",
        ),
        ("set('month', e => { e.valueAsNumber = 12.7; })", "1971-02"),
        ("set('week', e => { e.valueAsNumber = 0; })", "1970-W01"),
        ("set('time', e => { e.valueAsNumber = -1000; })", "23:59:59"),
        (
            "set('time', e => { e.valueAsNumber = 3723100; })",
            "01:02:03.100",
        ),
        (
            "set('datetime-local', e => { e.valueAsNumber = 1797774330100; })",
            "2026-12-20T13:45:30.1",
        ),
        (
            "set('week', e => { e.valueAsDate = new Date(Date.UTC(2026, 11, 20)); })",
            "2026-W51",
        ),
        (
            "set('time', e => { e.valueAsDate = new Date(Date.UTC(2026, 11, 20, 23, 5, 7)); })",
            "23:05:07",
        ),
        (
            "err(() => mk('time', '10:00', 'any').stepUp())",
            "InvalidStateError",
        ),
        ("err(() => mk('color', '').stepUp())", "InvalidStateError"),
        (
            "err(() => { mk('datetime-local', '').valueAsDate = new Date(0); })",
            "InvalidStateError",
        ),
        (
            "err(() => { mk('date', '').valueAsDate = 5; })",
            "TypeError",
        ),
    ];
    f.run(
        "var mk = (t, v, step) => { const e = document.createElement('input'); e.type = t; if (step) e.setAttribute('step', step); e.value = v; return e; };
         var set = (t, fn) => { const e = document.createElement('input'); e.type = t; fn(e); return e.value; };
         var err = fn => { try { fn(); return 'ok'; } catch (e) { return e.name; } };",
    );
    for (js, want) in cases {
        assert_eq!(f.eval(js), want, "{js}");
    }
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// `select[i] = option` and `select[i]` (DataTables fills its page lengths so).
#[test]
fn select_options_by_index() {
    let mut f = fixture();
    f.run("var s = document.createElement('select'); s[0] = new Option('a', '1'); s[1] = new Option('b', '2'); s[1] = new Option('c', '3');");
    assert_eq!(
        f.eval("[s.length, s[0].text, s[1].value, s[2]].join()"),
        "2,a,3,"
    );
    f.run("s[0] = null");
    assert_eq!(f.eval("s.length + s[0].text"), "1c");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}
