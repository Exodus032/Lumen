//! Phase-3 form behaviour (PLAN.md §9.5 F3-Page): editing, events,
//! activation, validation, submission and POST loads, select popups,
//! clipboard, autofocus — with the fake services of `common` (the
//! recording `ScriptService` only where a test needs listeners).

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::script::*;
use common::*;
use lumen_common::dom::{Document, DomChange, ElementState, NodeId};
use lumen_common::fakes::{DocBuilder, MapFetcher};
use lumen_common::forms::SelectedFile;
use lumen_common::layout::{FragmentKind, Widget};
use lumen_common::msg::{
    Disposition, EngineCommand, EngineEvent, FileChooserRequest, FileDragPhase, InputEvent, Key,
    KeyEvent, LoadKind, Modifiers, NamedKey, PostData,
};
use lumen_common::net::{CacheMode, Method};

fn fetcher() -> MapFetcher {
    MapFetcher::new().with(HOME, "text/html", "<html>").with(
        "https://example.com/post",
        "text/html",
        "posted",
    )
}

fn id(doc: &Document, value: &str) -> NodeId {
    doc.element_by_id(value).expect("element")
}

/// A loaded JS-off harness.
fn plain(doc: Document) -> Harness {
    let h = Harness::new(Arc::new(fetcher()), vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    h
}

/// A loaded JS-on harness (the page needs a `<script>` for a context).
fn with_js(doc: Document) -> (Harness, Arc<Shared>) {
    let (h, shared) = scripted(Arc::new(fetcher()), vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    (h, shared)
}

fn press(h: &Harness, key: Key, modifiers: Modifiers) {
    h.input(InputEvent::KeyDown(KeyEvent {
        key,
        modifiers,
        repeat: false,
    }));
}

fn named(h: &Harness, k: NamedKey) {
    press(h, Key::Named(k), Modifiers::default());
}

fn shift() -> Modifiers {
    Modifiers {
        shift: true,
        ..Modifiers::default()
    }
}

fn ctrl() -> Modifiers {
    Modifiers {
        ctrl: true,
        ..Modifiers::default()
    }
}

/// Key presses with their committed characters (no key-ups).
fn type_text(h: &Harness, text: &str) {
    for c in text.chars() {
        press(h, Key::Character(c), Modifiers::default());
        h.input(InputEvent::Text(c));
    }
}

/// Wait until the engine is quiet and return the last layout.
fn settle(h: &Harness) -> LayoutCall {
    drain(h, Duration::from_millis(150));
    h.layout.last()
}

/// The `log-state` console line written by a `keyup` listener.
fn probe(h: &Harness) -> String {
    h.input(InputEvent::KeyUp(key(Key::Named(NamedKey::F(9)))));
    let events = h.until(|e| matches!(e, EngineEvent::Console(m) if m.text.starts_with("state ")));
    consoles(&events).pop().unwrap()
}

fn value_of(call: &LayoutCall, node: NodeId) -> Option<String> {
    call.controls.get(&node).and_then(|c| c.value.clone())
}

fn events_for(shared: &Shared, desc: &str, types: &[&str]) -> Vec<String> {
    shared
        .log()
        .into_iter()
        .filter(|e| {
            let mut parts = e.split(' ');
            parts.next() == Some("event")
                && parts.next().is_some_and(|t| types.contains(&t))
                && parts.next() == Some(desc)
        })
        .collect()
}

fn open_urls(events: &[EngineEvent]) -> Vec<EngineEvent> {
    events
        .iter()
        .filter(|e| matches!(e, EngineEvent::OpenUrl { .. }))
        .cloned()
        .collect()
}

// --- editing --------------------------------------------------------------------------

#[test]
fn typing_backspace_selection_and_undo() {
    let doc = page(|b| {
        b.open("script", &[])
            .text("listen keyup log-state #t")
            .close()
            .open("input", &[("id", "t")])
            .close()
    });
    let t = id(&doc, "t");
    let (h, _) = with_js(doc);
    click(&h, point_of(&h, t));
    type_text(&h, "héllo");
    named(&h, NamedKey::Backspace);
    named(&h, NamedKey::ArrowLeft);
    press(&h, Key::Named(NamedKey::ArrowLeft), shift());
    assert_eq!(probe(&h), "state héll|3..4b");
    press(&h, Key::Character('z'), ctrl());
    assert_eq!(probe(&h), "state héllo|6..6f");
    h.shutdown();
}

#[test]
fn canceled_keydown_suppresses_insertion() {
    let doc = page(|b| {
        b.open("script", &[])
            .text("listen keydown prevent; listen keyup log-state #t")
            .close()
            .open("input", &[("id", "t")])
            .close()
    });
    let t = id(&doc, "t");
    let (h, _) = with_js(doc);
    click(&h, point_of(&h, t));
    type_text(&h, "x");
    assert_eq!(probe(&h), "state |0..0f");
    h.shutdown();
}

#[test]
fn canceled_beforeinput_suppresses_insertion() {
    let doc = page(|b| {
        b.open("script", &[])
            .text("listen beforeinput prevent; listen keyup log-state #t")
            .close()
            .open("input", &[("id", "t")])
            .close()
    });
    let t = id(&doc, "t");
    let (h, shared) = with_js(doc);
    click(&h, point_of(&h, t));
    type_text(&h, "x");
    assert_eq!(probe(&h), "state |0..0f");
    h.shutdown();
    assert!(shared.has("event beforeinput #t insertText"));
    assert!(events_for(&shared, "#t", &["input"]).is_empty());
}

#[test]
fn input_and_change_order_and_counts() {
    let doc = page(|b| {
        b.open("script", &[])
            .text("log ready")
            .close()
            .open("input", &[("id", "t")])
            .close()
    });
    let t = id(&doc, "t");
    let (h, shared) = with_js(doc);
    click(&h, point_of(&h, t));
    type_text(&h, "ab");
    named(&h, NamedKey::Tab);
    h.shutdown();
    assert_eq!(
        events_for(&shared, "#t", &["input", "change", "blur"]),
        [
            "event input #t insertText",
            "event input #t insertText",
            "event change #t",
            "event blur #t"
        ]
    );
}

/// IME composition in a text field, in Chrome's order (recorded with CDP
/// `Input.imeSetComposition`/`Input.insertText`): `compositionstart`, per
/// update the composition selected during `compositionupdate`, then
/// `beforeinput`/`input` (`insertCompositionText`) around the replacement
/// with the caret at the IME cursor; a commit's last update before
/// `compositionend`; a cancel removes the text (`input` data `null`);
/// `change` only on blur. Keys the IME takes (`Process`) report
/// `isComposing` once a composition runs and edit nothing.
#[test]
fn ime_composition_follows_chromes_event_order() {
    let types = [
        "keydown",
        "compositionstart",
        "compositionupdate",
        "compositionend",
        "beforeinput",
        "input",
        "change",
    ];
    let listen: Vec<String> = types[1..6]
        .iter()
        .map(|t| format!("listen {t} log-state #t"))
        .collect();
    let doc = page(|b| {
        b.open("script", &[])
            .text(&listen.join("; "))
            .close()
            .open("input", &[("id", "t"), ("value", "ab")])
            .close()
            .open("input", &[("id", "u")])
            .close()
    });
    let (t, u) = (id(&doc, "t"), id(&doc, "u"));
    let (h, shared) = with_js(doc);
    click(&h, point_of(&h, t));
    named(&h, NamedKey::End);
    named(&h, NamedKey::Process);
    let compose = |text: &str| {
        h.input(InputEvent::Composition {
            text: text.to_owned(),
            cursor: None,
        })
    };
    compose("x");
    named(&h, NamedKey::Process);
    compose("xy");
    h.input(InputEvent::CompositionEnd {
        committed: "XY".to_owned(),
    });
    compose("z");
    compose("");
    // Nothing composes after the cancel: plain keys edit again.
    type_text(&h, "!");
    click(&h, point_of(&h, u));
    let events = h.shutdown();
    let states: Vec<String> = consoles(&events)
        .into_iter()
        .filter(|c| c.starts_with("state "))
        .collect();
    let ct = "insertCompositionText";
    assert_eq!(
        events_for(&shared, "#t", &types),
        [
            // End, then the key the IME takes.
            "event keydown #t".to_owned(),
            "event keydown #t".to_owned(),
            "event compositionstart #t data=".to_owned(),
            "event compositionupdate #t data=x".to_owned(),
            format!("event beforeinput #t {ct} data=x"),
            format!("event input #t {ct} data=x"),
            "event keydown #t composing".to_owned(),
            "event compositionupdate #t data=xy".to_owned(),
            format!("event beforeinput #t {ct} data=xy"),
            format!("event input #t {ct} data=xy"),
            "event compositionupdate #t data=XY".to_owned(),
            format!("event beforeinput #t {ct} data=XY"),
            format!("event input #t {ct} data=XY"),
            "event compositionend #t data=XY".to_owned(),
            "event compositionstart #t data=".to_owned(),
            "event compositionupdate #t data=z".to_owned(),
            format!("event beforeinput #t {ct} data=z"),
            format!("event input #t {ct} data=z"),
            "event compositionupdate #t data=".to_owned(),
            format!("event beforeinput #t {ct} data="),
            format!("event input #t {ct} data=null"),
            "event compositionend #t data=".to_owned(),
            "event keydown #t".to_owned(),
            "event beforeinput #t insertText".to_owned(),
            "event input #t insertText".to_owned(),
            "event change #t".to_owned(),
        ]
    );
    assert_eq!(
        states,
        [
            "state ab|2..2f",
            "state ab|2..2f",
            "state ab|2..2f",
            "state abx|3..3f",
            "state abx|2..3f",
            "state abx|2..3f",
            "state abxy|4..4f",
            "state abxy|2..4f",
            "state abxy|2..4f",
            "state abXY|4..4f",
            "state abXY|4..4f",
            "state abXY|4..4f",
            "state abXY|4..4f",
            "state abXY|4..4f",
            "state abXYz|5..5f",
            "state abXYz|4..5f",
            "state abXYz|4..5f",
            "state abXY|4..4f",
            "state abXY|4..4f",
            "state abXY|4..4f",
            "state abXY!|5..5f",
        ]
    );
}

/// A composition replacing a selection starts with the selected text and
/// undoes as one step back to that selection; focus loss ends a
/// composition keeping its text (`compositionend` before `change`).
#[test]
fn ime_composition_replaces_the_selection_and_ends_on_blur() {
    let doc = page(|b| {
        b.open("script", &[])
            .text("log ready")
            .close()
            .open("input", &[("id", "t"), ("value", "abQ")])
            .close()
            .open("input", &[("id", "u")])
            .close()
    });
    let (t, u) = (id(&doc, "t"), id(&doc, "u"));
    let (h, shared) = with_js(doc);
    click(&h, point_of(&h, t));
    named(&h, NamedKey::Home);
    press(&h, Key::Named(NamedKey::ArrowRight), shift());
    press(&h, Key::Named(NamedKey::ArrowRight), shift());
    for text in ["x", "xyz"] {
        h.input(InputEvent::Composition {
            text: text.to_owned(),
            cursor: Some(1),
        });
    }
    h.input(InputEvent::CompositionEnd {
        committed: "xyz".to_owned(),
    });
    assert_eq!(value_of(&settle(&h), t).as_deref(), Some("xyzQ"));
    press(&h, Key::Character('z'), ctrl());
    assert_eq!(value_of(&settle(&h), t).as_deref(), Some("abQ"));
    h.input(InputEvent::Composition {
        text: "k".to_owned(),
        cursor: None,
    });
    click(&h, point_of(&h, u));
    assert_eq!(value_of(&settle(&h), t).as_deref(), Some("kQ"));
    h.shutdown();
    assert_eq!(
        events_for(
            &shared,
            "#t",
            &["compositionstart", "compositionend", "change", "blur"]
        ),
        [
            "event compositionstart #t data=ab",
            "event compositionend #t data=xyz",
            "event compositionstart #t data=ab",
            "event compositionend #t data=k",
            "event change #t",
            "event blur #t",
        ]
    );
}

#[test]
fn maxlength_truncates_a_paste() {
    let doc = page(|b| b.open("input", &[("id", "t"), ("maxlength", "3")]).close());
    let t = id(&doc, "t");
    let h = plain(doc);
    click(&h, point_of(&h, t));
    press(&h, Key::Character('v'), ctrl());
    h.until(|e| *e == EngineEvent::RequestPaste);
    h.send(EngineCommand::Paste("abcdef".into()));
    assert_eq!(value_of(&settle(&h), t).as_deref(), Some("abc"));
    h.shutdown();
}

#[test]
fn number_field_rejects_letters() {
    let doc = page(|b| b.open("input", &[("id", "n"), ("type", "number")]).close());
    let n = id(&doc, "n");
    let h = plain(doc);
    click(&h, point_of(&h, n));
    type_text(&h, "1a2");
    assert_eq!(value_of(&settle(&h), n).as_deref(), Some("12"));
    h.shutdown();
}

#[test]
fn password_fields_refuse_copy() {
    let doc = page(|b| {
        b.open(
            "input",
            &[("id", "p"), ("type", "password"), ("value", "secret")],
        )
        .close()
        .open("input", &[("id", "t"), ("value", "plain")])
        .close()
    });
    let (p, t) = (id(&doc, "p"), id(&doc, "t"));
    let h = plain(doc);
    for field in [p, t] {
        click(&h, point_of(&h, field));
        press(&h, Key::Character('a'), ctrl());
        press(&h, Key::Character('c'), ctrl());
    }
    let events = h.shutdown();
    let copied: Vec<&EngineEvent> = events
        .iter()
        .filter(|e| matches!(e, EngineEvent::SetClipboard(_)))
        .collect();
    assert_eq!(copied, [&EngineEvent::SetClipboard("plain".into())]);
}

#[test]
fn paste_round_trip() {
    let doc = page(|b| {
        b.open("script", &[])
            .text("listen paste log-clipboard")
            .close()
            .open("input", &[("id", "t")])
            .close()
    });
    let t = id(&doc, "t");
    let (h, shared) = with_js(doc);
    click(&h, point_of(&h, t));
    press(&h, Key::Character('v'), ctrl());
    h.until(|e| *e == EngineEvent::RequestPaste);
    h.send(EngineCommand::Paste("x\r\ny".into()));
    h.until(|e| matches!(e, EngineEvent::Console(m) if m.text == "clipboard x\r\ny"));
    assert_eq!(value_of(&settle(&h), t).as_deref(), Some("x y"));
    h.shutdown();
    assert_eq!(
        events_for(&shared, "#t", &["paste", "beforeinput", "input"]),
        [
            "event paste #t",
            "event beforeinput #t insertFromPaste",
            "event input #t insertFromPaste"
        ]
    );
}

#[test]
fn autofocus_focuses_and_emits_text_input() {
    let doc = page(|b| {
        b.open("input", &[("id", "t"), ("autofocus", ""), ("value", "abc")])
            .close()
    });
    let h = Harness::new(Arc::new(fetcher()), vec![doc]);
    h.navigate(HOME);
    let events = h.until(|e| matches!(e, EngineEvent::TextInput(Some(_))));
    let Some(EngineEvent::TextInput(Some(state))) = events.last() else {
        unreachable!()
    };
    assert_eq!(state.caret.x, 30.0, "caret at the end of the value");
    assert!(state.show_caret && !state.password);
    h.shutdown();
}

fn layouts(h: &Harness) -> usize {
    h.layout.calls.lock().unwrap().len()
}

fn partials(h: &Harness) -> Vec<Vec<NodeId>> {
    h.layout.partial.lock().unwrap().clone()
}

#[test]
fn typing_relayouts_only_the_edited_field() {
    let doc = page(|b| {
        b.open("p", &[])
            .text("before")
            .close()
            .open("input", &[("id", "t")])
            .close()
            .open("input", &[("id", "u")])
            .close()
    });
    let (t, u) = (id(&doc, "t"), id(&doc, "u"));
    let h = plain(doc);
    h.layout
        .incremental
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let full = layouts(&h);
    click(&h, point_of(&h, t));
    type_text(&h, "abc");
    named(&h, NamedKey::Backspace);
    press(&h, Key::Named(NamedKey::ArrowLeft), shift());
    let events = drain(&h, Duration::from_millis(150));
    assert_eq!(
        layouts(&h),
        full,
        "focus, insert, delete and select never lay out fully"
    );
    let partial = partials(&h);
    assert!(!partial.is_empty());
    assert!(partial.iter().all(|c| c == &[t]), "{partial:?}");
    // The caret follows the patched tree: "ab" with 1..2 selected.
    let Some(EngineEvent::TextInput(Some(state))) = events
        .iter()
        .rfind(|e| matches!(e, EngineEvent::TextInput(_)))
    else {
        panic!("no TextInput");
    };
    assert!(!state.show_caret);
    // Focus moves to the other field: both are relaid out, still no full layout.
    click(&h, point_of(&h, u));
    drain(&h, Duration::from_millis(150));
    assert_eq!(layouts(&h), full);
    let last = partials(&h).pop().unwrap();
    assert!(last.contains(&t) && last.contains(&u), "{last:?}");
    h.shutdown();
}

#[test]
fn layout_affecting_changes_relayout_the_parent() {
    let doc = page(|b| {
        b.open("input", &[("id", "t"), ("placeholder", "Search")])
            .close()
    });
    let t = id(&doc, "t");
    let parent = doc.node(t).parent().unwrap();
    let h = plain(doc);
    h.layout
        .incremental
        .store(true, std::sync::atomic::Ordering::SeqCst);
    click(&h, point_of(&h, t));
    drain(&h, Duration::from_millis(150));
    // A `:placeholder-shown` rule that resizes the field: the first
    // character flips the flag and the restyle reports layout damage.
    *h.style.state_damage.lock().unwrap() = lumen_common::style::StyleDamage::Relayout;
    let (full, partial) = (layouts(&h), partials(&h).len());
    type_text(&h, "a");
    settle(&h);
    assert_eq!(layouts(&h), full);
    assert_eq!(
        h.layout.subtrees.lock().unwrap().last(),
        Some(&vec![parent])
    );
    let partial = partial.max(partials(&h).len());
    // More typing changes no flag: incremental again.
    type_text(&h, "b");
    settle(&h);
    assert_eq!(layouts(&h), full);
    assert_eq!(partials(&h).len(), partial + 1);
    // Layout refuses the patch: a full layout instead.
    h.layout
        .incremental
        .store(false, std::sync::atomic::Ordering::SeqCst);
    type_text(&h, "c");
    let call = settle(&h);
    assert_eq!(layouts(&h), full + 1);
    assert_eq!(value_of(&call, t).as_deref(), Some("abc"));
    h.shutdown();
}

// --- activation ------------------------------------------------------------------------

#[test]
fn toggling_a_checkbox_relayouts_only_it() {
    let doc = page(|b| {
        b.open("p", &[])
            .text("before")
            .close()
            .open("input", &[("id", "c"), ("type", "checkbox")])
            .close()
            .open("input", &[("id", "t")])
            .close()
    });
    let c = id(&doc, "c");
    let h = plain(doc);
    h.layout
        .incremental
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let full = layouts(&h);
    click(&h, point_of(&h, c));
    drain(&h, Duration::from_millis(150));
    assert_eq!(layouts(&h), full, "no full layout");
    assert!(!h.layout.subtrees.lock().unwrap().is_empty());
    h.shutdown();
}

#[test]
fn checkbox_toggle_relayouts_without_style_rules() {
    let doc = page(|b| {
        b.open("input", &[("id", "c"), ("type", "checkbox")])
            .close()
    });
    let c = id(&doc, "c");
    let h = plain(doc);
    let layouts = h.layout.calls.lock().unwrap().len();
    click(&h, point_of(&h, c));
    h.until(|e| matches!(e, EngineEvent::FrameReady(_)));
    let call = settle(&h);
    assert!(h.layout.calls.lock().unwrap().len() > layouts);
    let fragment = call.tree.first_fragment_for(c).unwrap();
    let FragmentKind::Control(widget, flags) = &fragment.kind else {
        panic!("control fragment")
    };
    assert_eq!(
        *widget,
        Widget::Checkbox {
            checked: true,
            indeterminate: false
        }
    );
    assert!(flags.contains(ElementState::CHECKED));
    assert!(
        h.style
            .restyles
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.damage == lumen_common::style::StyleDamage::None),
        "no style rule reacted"
    );
    h.shutdown();
}

#[test]
fn checkbox_click_fires_input_change_and_cancel_restores() {
    let doc = page(|b| {
        b.open("script", &[])
            .text("log ready")
            .close()
            .open("input", &[("id", "c"), ("type", "checkbox")])
            .close()
            .open(
                "input",
                &[("id", "d"), ("type", "checkbox"), ("onclick", "prevent")],
            )
            .close()
    });
    let (c, d) = (id(&doc, "c"), id(&doc, "d"));
    let (h, shared) = with_js(doc);
    click(&h, point_of(&h, c));
    click(&h, point_of(&h, d));
    let call = settle(&h);
    assert!(call.checked.contains(&c));
    assert!(!call.checked.contains(&d), "canceled click reverts");
    h.shutdown();
    assert_eq!(
        events_for(&shared, "#c", &["click", "input", "change"]),
        ["event click #c", "event input #c", "event change #c"]
    );
    assert_eq!(
        events_for(&shared, "#d", &["click", "input", "change"]),
        ["event click #d"]
    );
}

#[test]
fn radio_groups_are_exclusive_per_form() {
    let doc = page(|b| {
        b.open("form", &[])
            .open(
                "input",
                &[
                    ("id", "r1"),
                    ("type", "radio"),
                    ("name", "g"),
                    ("checked", ""),
                ],
            )
            .close()
            .open("input", &[("id", "r2"), ("type", "radio"), ("name", "g")])
            .close()
            .close()
            .open(
                "input",
                &[
                    ("id", "r3"),
                    ("type", "radio"),
                    ("name", "g"),
                    ("checked", ""),
                ],
            )
            .close()
    });
    let (r1, r2, r3) = (id(&doc, "r1"), id(&doc, "r2"), id(&doc, "r3"));
    let h = plain(doc);
    let before = h.layout.last();
    assert!(before.checked.contains(&r1) && before.checked.contains(&r3));
    click(&h, point_of(&h, r2));
    let call = settle(&h);
    assert!(call.checked.contains(&r2) && call.checked.contains(&r3));
    assert!(!call.checked.contains(&r1));
    h.shutdown();
}

/// Radio buttons nobody named (React Aria's) are no group, but the arrow
/// keys go from one to the next.
#[test]
fn arrow_keys_reach_unnamed_radios() {
    let radio = |id: &'static str| [("id", id), ("type", "radio")];
    let doc = page(|b| {
        b.open("form", &[])
            .open("input", &radio("r1"))
            .close()
            .open("input", &radio("r2"))
            .close()
            .close()
    });
    let r2 = id(&doc, "r2");
    let h = plain(doc);
    named(&h, NamedKey::Tab);
    named(&h, NamedKey::ArrowDown);
    assert!(settle(&h).checked.contains(&r2));
    h.shutdown();
}

#[test]
fn labels_forward_clicks() {
    let doc = page(|b| {
        b.open("label", &[("id", "l1"), ("for", "c1")])
            .text("one")
            .close()
            .open("input", &[("id", "c1"), ("type", "checkbox")])
            .close()
            .open("label", &[("id", "l2")])
            .text("two")
            .open("input", &[("id", "c2"), ("type", "checkbox")])
            .close()
            .close()
    });
    let (l1, l2, c1, c2) = (
        id(&doc, "l1"),
        id(&doc, "l2"),
        id(&doc, "c1"),
        id(&doc, "c2"),
    );
    let h = plain(doc);
    click(&h, point_of(&h, l1));
    click(&h, point_of(&h, l2));
    let call = settle(&h);
    assert!(call.checked.contains(&c1), "label for");
    assert!(call.checked.contains(&c2), "wrapping label");
    // A click on the control itself is not forwarded again.
    click(&h, point_of(&h, c2));
    assert!(!settle(&h).checked.contains(&c2));
    h.shutdown();
}

#[test]
fn disabled_fieldset_spares_its_first_legend() {
    let doc = page(|b| {
        b.open("fieldset", &[("disabled", "")])
            .open("legend", &[])
            .open("input", &[("id", "a")])
            .close()
            .close()
            .open("input", &[("id", "b")])
            .close()
            .close()
    });
    let (a, b) = (id(&doc, "a"), id(&doc, "b"));
    let h = plain(doc);
    let call = h.layout.last();
    let flags = |n: NodeId| match &call.tree.first_fragment_for(n).unwrap().kind {
        FragmentKind::Control(_, flags) => *flags,
        _ => panic!("control"),
    };
    assert!(!flags(a).contains(ElementState::DISABLED));
    assert!(flags(b).contains(ElementState::DISABLED));
    // Disabled controls take no focus.
    click(&h, point_of(&h, b));
    let events = h.shutdown();
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, EngineEvent::TextInput(Some(_))))
    );
}

#[test]
fn summary_click_toggles_details_without_js() {
    let doc = page(|b| {
        b.open("details", &[("id", "d")])
            .open("summary", &[("id", "s")])
            .text("More")
            .close()
            .close()
    });
    let s = id(&doc, "s");
    let h = plain(doc);
    click(&h, point_of(&h, s));
    settle(&h);
    assert!(h.style.restyles.lock().unwrap().iter().any(|r| {
        r.changes
            .changes
            .iter()
            .any(|c| matches!(c, DomChange::Attribute { name, .. } if &**name == "open"))
    }));
    h.shutdown();
}

// --- validation and submission ------------------------------------------------------------

#[test]
fn required_empty_field_blocks_submission() {
    let doc = page(|b| {
        b.open("form", &[("action", "/s")])
            .open("input", &[("id", "q"), ("name", "q"), ("required", "")])
            .close()
            .open("input", &[("id", "go"), ("type", "submit")])
            .close()
            .close()
    });
    let go = id(&doc, "go");
    let h = plain(doc);
    click(&h, point_of(&h, go));
    let events = h.until(|e| matches!(e, EngineEvent::ValidationMessage(Some(_))));
    let Some(EngineEvent::ValidationMessage(Some(message))) = events.last() else {
        unreachable!()
    };
    assert_eq!(message.text, "Please fill out this field.");
    let rest = drain(&h, Duration::from_millis(150));
    let all: Vec<EngineEvent> = events.into_iter().chain(rest).collect();
    assert!(open_urls(&all).is_empty());
    assert!(
        all.iter()
            .any(|e| matches!(e, EngineEvent::TextInput(Some(_)))),
        "the invalid field got focus"
    );
    h.shutdown();
}

fn submit_page(form_attrs: &[(&str, &str)]) -> (Document, NodeId) {
    let mut attrs = vec![("id", "f")];
    attrs.extend_from_slice(form_attrs);
    let doc = page(|b| {
        b.open("form", &attrs)
            .open("input", &[("name", "q"), ("value", "a b")])
            .close()
            .open("input", &[("name", "x"), ("value", "é")])
            .close()
            .open("input", &[("id", "go"), ("type", "submit")])
            .close()
            .close()
    });
    let go = id(&doc, "go");
    (doc, go)
}

#[test]
fn get_submission_replaces_the_query() {
    let (doc, go) = submit_page(&[("action", "/search?old=1")]);
    let h = plain(doc);
    click(&h, point_of(&h, go));
    let events = h.until(|e| matches!(e, EngineEvent::OpenUrl { .. }));
    assert_eq!(
        events.last().unwrap(),
        &EngineEvent::OpenUrl {
            url: url_of("https://example.com/search?q=a+b&x=%C3%A9"),
            disposition: Disposition::CurrentTab,
            post: None,
            initiator: lumen_common::net::Initiator::of(&url_of(HOME)),
        }
    );
    h.shutdown();
}

fn posted(events: &[EngineEvent]) -> Arc<PostData> {
    match events.last() {
        Some(EngineEvent::OpenUrl {
            post: Some(post), ..
        }) => post.clone(),
        other => panic!("expected a POST OpenUrl, got {other:?}"),
    }
}

#[test]
fn post_bodies_are_byte_exact() {
    let (doc, go) = submit_page(&[("action", "/post"), ("method", "post")]);
    let h = plain(doc);
    click(&h, point_of(&h, go));
    let post = posted(&h.until(|e| matches!(e, EngineEvent::OpenUrl { .. })));
    assert_eq!(post.content_type, "application/x-www-form-urlencoded");
    assert_eq!(post.body, b"q=a+b&x=%C3%A9");
    h.shutdown();

    let (doc, go) = submit_page(&[
        ("action", "/post"),
        ("method", "POST"),
        ("enctype", "multipart/form-data"),
    ]);
    let h = plain(doc);
    click(&h, point_of(&h, go));
    let post = posted(&h.until(|e| matches!(e, EngineEvent::OpenUrl { .. })));
    let boundary = post
        .content_type
        .strip_prefix("multipart/form-data; boundary=")
        .expect("multipart content type");
    assert!(boundary.starts_with("----LumenFormBoundary") && boundary.len() == 21 + 16);
    let expected = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"q\"\r\n\r\na b\r\n\
         --{boundary}\r\nContent-Disposition: form-data; name=\"x\"\r\n\r\né\r\n--{boundary}--\r\n"
    );
    assert_eq!(String::from_utf8(post.body.clone()).unwrap(), expected);
    h.shutdown();
}

#[test]
fn navigate_with_post_fetches_a_post() {
    let fetcher = Arc::new(fetcher());
    let h = Harness::new(fetcher.clone(), vec![page(|b| b)]);
    h.send(EngineCommand::Navigate {
        url: url_of("https://example.com/post"),
        kind: LoadKind::Normal,
        post: Some(Arc::new(PostData {
            content_type: "application/x-www-form-urlencoded".into(),
            body: b"q=1".to_vec(),
        })),
        initiator: lumen_common::net::Initiator::of(&url_of("https://example.com/form")),
    });
    h.until_loaded();
    let request = fetcher.request_log().into_iter().next().unwrap();
    assert_eq!(request.method, Method::Post);
    assert_eq!(request.body.as_deref(), Some(&b"q=1"[..]));
    assert_eq!(request.cache, CacheMode::NoStore);
    assert_eq!(request.referrer, Some(url_of("https://example.com/form")));
    assert!(request.headers.contains(&(
        "Content-Type".into(),
        "application/x-www-form-urlencoded".into()
    )));
    let walk = lumen_common::fetch::Walk::new(&request).unwrap();
    assert_eq!(walk.origin_header().as_deref(), Some("https://example.com"));
    h.shutdown();
}

#[test]
fn enter_in_a_single_field_form_submits() {
    let doc = page(|b| {
        b.open("form", &[("action", "/s")])
            .open("input", &[("id", "q"), ("name", "q"), ("value", "v")])
            .close()
            .close()
    });
    let q = id(&doc, "q");
    let h = plain(doc);
    click(&h, point_of(&h, q));
    named(&h, NamedKey::Enter);
    let events = h.until(|e| matches!(e, EngineEvent::OpenUrl { .. }));
    assert!(
        matches!(events.last(), Some(EngineEvent::OpenUrl { url, .. }) if url.as_str() == "https://example.com/s?q=v")
    );
    h.shutdown();
}

#[test]
fn submitter_overrides_action_method_and_target() {
    let doc = page(|b| {
        b.open("form", &[("action", "/a")])
            .open("input", &[("name", "q"), ("value", "1")])
            .close()
            .open(
                "button",
                &[
                    ("id", "b"),
                    ("formaction", "/post"),
                    ("formmethod", "post"),
                    ("formtarget", "_blank"),
                ],
            )
            .text("Go")
            .close()
            .close()
    });
    let button = id(&doc, "b");
    let h = plain(doc);
    click(&h, point_of(&h, button));
    let events = h.until(|e| matches!(e, EngineEvent::OpenUrl { .. }));
    let Some(EngineEvent::OpenUrl {
        url,
        disposition,
        post: Some(post),
        ..
    }) = events.last()
    else {
        panic!("POST OpenUrl")
    };
    assert_eq!(url.as_str(), "https://example.com/post");
    assert_eq!(*disposition, Disposition::NewForegroundTab);
    assert_eq!(post.body, b"q=1");
    h.shutdown();
}

#[test]
fn reset_restores_defaults_and_drops_state() {
    let doc = page(|b| {
        b.open("form", &[])
            .open("input", &[("id", "t"), ("value", "x")])
            .close()
            .open("input", &[("id", "r"), ("type", "reset")])
            .close()
            .close()
    });
    let (t, r) = (id(&doc, "t"), id(&doc, "r"));
    let h = plain(doc);
    click(&h, point_of(&h, t));
    type_text(&h, "yz");
    // The click put the caret before the default value.
    assert_eq!(value_of(&settle(&h), t).as_deref(), Some("yzx"));
    click(&h, point_of(&h, r));
    let call = settle(&h);
    assert_eq!(call.controls.len(), 0, "{:?}", call.controls);
    h.shutdown();
}

// --- selects ------------------------------------------------------------------------------

#[test]
fn select_popup_round_trip_ignores_stale_replies() {
    let doc = page(|b| {
        b.open("script", &[])
            .text("log ready")
            .close()
            .open("select", &[("id", "s")])
            .open("option", &[("id", "o1")])
            .text("A")
            .close()
            .open("option", &[("id", "o2")])
            .text("B")
            .close()
            .open("option", &[("id", "o3")])
            .text("C")
            .close()
            .close()
    });
    let (s, o1, o3) = (id(&doc, "s"), id(&doc, "o1"), id(&doc, "o3"));
    let (h, shared) = with_js(doc);
    assert!(
        h.layout.last().checked.contains(&o1),
        "first option by default"
    );
    click(&h, point_of(&h, s));
    let events = h.until(|e| matches!(e, EngineEvent::SelectPopup(Some(_))));
    let Some(EngineEvent::SelectPopup(Some(popup))) = events.last() else {
        unreachable!()
    };
    let labels: Vec<&str> = popup.items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(labels, ["A", "B", "C"]);
    assert_eq!(popup.selected, Some(0));
    h.send(EngineCommand::SelectPopupReply {
        index: Some(2),
        click: true,
    });
    assert!(settle(&h).checked.contains(&o3));

    // Reopen, then let script add an option: the reply is stale.
    click(&h, point_of(&h, s));
    h.until(|e| matches!(e, EngineEvent::SelectPopup(Some(_))));
    h.send(EngineCommand::Eval {
        source: "append #s option".into(),
    });
    settle(&h);
    h.send(EngineCommand::SelectPopupReply {
        index: Some(0),
        click: true,
    });
    let call = settle(&h);
    assert!(call.checked.contains(&o3) && !call.checked.contains(&o1));
    h.shutdown();
    assert_eq!(
        events_for(&shared, "#s", &["input", "change"]),
        ["event input #s", "event change #s"]
    );
}

// --- script interplay and RAM ---------------------------------------------------------

#[test]
fn script_set_attribute_is_visible_to_form_sync() {
    let doc = page(|b| {
        b.open("input", &[("id", "c"), ("type", "checkbox")])
            .close()
            .open("script", &[])
            .text("set-attr #c checked x; log-checked #c")
            .close()
    });
    let (h, _) = scripted(Arc::new(fetcher()), vec![doc]);
    h.navigate(HOME);
    let events = h.until_loaded();
    assert!(consoles(&events).contains(&"checked true".to_owned()));
    h.shutdown();
}

#[test]
fn untouched_controls_have_no_state() {
    let mut b = DocBuilder::new(HOME)
        .open("html", &[])
        .open("body", &[])
        .open("form", &[]);
    for i in 0..100 {
        let name = format!("f{i}");
        b = match i % 4 {
            0 => b.open("input", &[("name", &name), ("value", "v")]),
            1 => b.open(
                "input",
                &[("name", &name), ("type", "checkbox"), ("checked", "")],
            ),
            2 => b.open("textarea", &[("name", &name)]).text("text"),
            _ => b
                .open("select", &[("name", &name)])
                .open("option", &[])
                .text("o")
                .close(),
        }
        .close();
    }
    let doc = b.close().close().close().finish();
    let h = plain(doc);
    assert_eq!(h.layout.last().controls.len(), 0);
    h.shutdown();
}

/// Disabled form controls get pointer events but no mouse events or
/// click (Chrome), so a disabled popup button cannot act.
#[test]
fn disabled_buttons_get_pointer_events_only() {
    let doc = page(|b| {
        b.open("script", &[])
            .text("log ready")
            .close()
            .open("button", &[("id", "d"), ("disabled", "")])
            .text("off")
            .close()
    });
    let d = id(&doc, "d");
    let (h, shared) = with_js(doc);
    click(&h, point_of(&h, d));
    settle(&h);
    h.shutdown();
    assert_eq!(
        events_for(
            &shared,
            "#d",
            &["pointerdown", "mousedown", "pointerup", "mouseup", "click"]
        ),
        ["event pointerdown #d", "event pointerup #d"]
    );
}

/// A click on a checkbox's `<label>` focuses the checkbox before its
/// synthetic click (Chrome), as for text fields.
#[test]
fn label_click_focuses_its_checkbox() {
    let doc = page(|b| {
        b.open("script", &[])
            .text("log ready")
            .close()
            .open("input", &[("id", "c"), ("type", "checkbox")])
            .close()
            .open("label", &[("id", "l"), ("for", "c")])
            .text("Remember me")
            .close()
    });
    let (l, c) = (id(&doc, "l"), id(&doc, "c"));
    let (h, shared) = with_js(doc);
    click(&h, point_of(&h, l));
    let call = settle(&h);
    h.shutdown();
    assert!(call.checked.contains(&c));
    assert_eq!(
        events_for(&shared, "#c", &["focus", "click"]),
        ["event focus #c", "event click #c"]
    );
}

// --- file inputs ---------------------------------------------------------------------

/// A file on disk named `name` with `contents` (a directory per test).
fn temp_file(test: &str, name: &str, contents: &str) -> SelectedFile {
    let dir = std::env::temp_dir().join(format!("lumen-page-{test}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, contents).unwrap();
    SelectedFile::from_path(&path).unwrap()
}

fn file_drag(h: &Harness, phase: FileDragPhase, at: NodeId, files: &[SelectedFile]) {
    h.send(EngineCommand::FileDrag {
        phase,
        pos: point_of(h, at),
        files: files.to_vec(),
    });
}

/// A click on a file input asks the shell for files; the answer becomes
/// the selection (`input`, `change`, Chrome's fake path), an empty answer
/// fires `cancel` and keeps it, and a multipart submission carries the
/// file's name, type and contents.
#[test]
fn file_chooser_round_trip_and_multipart_upload() {
    let doc = page(|b| {
        b.open("script", &[])
            .text("listen change log-value #up")
            .close()
            .open(
                "form",
                &[
                    ("id", "f"),
                    ("action", "/post"),
                    ("method", "post"),
                    ("enctype", "multipart/form-data"),
                ],
            )
            .open(
                "input",
                &[
                    ("id", "up"),
                    ("type", "file"),
                    ("name", "up"),
                    ("accept", ".TXT, image/*"),
                ],
            )
            .close()
            .open("input", &[("id", "go"), ("type", "submit")])
            .close()
            .close()
    });
    let (up, go) = (id(&doc, "up"), id(&doc, "go"));
    let (h, shared) = with_js(doc);
    let file = temp_file("chooser", "a.txt", "hello file");
    click(&h, point_of(&h, up));
    let request = |h: &Harness| {
        let events = h.until(|e| matches!(e, EngineEvent::FileChooser(_)));
        match events.last() {
            Some(EngineEvent::FileChooser(request)) => request.clone(),
            e => panic!("{e:?}"),
        }
    };
    let asked = request(&h);
    let chooser = asked.id;
    assert_eq!(
        asked,
        FileChooserRequest {
            id: chooser,
            multiple: false,
            directory: false,
            accept: vec![".txt".into(), "image/*".into()],
        }
    );
    h.send(EngineCommand::FilesChosen(chooser, vec![file.clone()]));
    let events = h.until(|e| matches!(e, EngineEvent::Console(m) if m.text.starts_with("value ")));
    assert_eq!(
        consoles(&events).pop().as_deref(),
        Some("value C:\\fakepath\\a.txt")
    );
    assert_eq!(
        settle(&h).controls.get(&up).map(|c| c.files.clone()),
        Some(vec![file.clone()])
    );
    click(&h, point_of(&h, up));
    let chooser = request(&h).id;
    h.send(EngineCommand::FilesChosen(chooser, Vec::new()));
    settle(&h);
    click(&h, point_of(&h, go));
    let post = posted(&h.until(|e| matches!(e, EngineEvent::OpenUrl { .. })));
    let body = String::from_utf8(post.body.clone()).unwrap();
    assert!(
        body.contains(
            "Content-Disposition: form-data; name=\"up\"; filename=\"a.txt\"\r\n\
             Content-Type: text/plain\r\n\r\nhello file\r\n--"
        ),
        "{body}"
    );
    h.shutdown();
    assert_eq!(
        events_for(&shared, "#up", &["input", "change", "cancel"]),
        ["event input #up", "event change #up", "event cancel #up"]
    );
}

/// Files dragged from the OS: a drop nobody handles lands in the file
/// input under it, or navigates to the file elsewhere (Chrome); a page
/// accepting `dragover` and canceling `drop` gets the events and keeps
/// the tab.
#[test]
fn os_file_drops_reach_file_inputs_and_drop_zones() {
    let a = temp_file("drop", "a.txt", "A");
    let b = temp_file("drop", "b.json", "{}");
    let doc = page(|d| {
        d.open("input", &[("id", "up"), ("type", "file"), ("multiple", "")])
            .close()
            .open("div", &[("id", "zone")])
            .text("drop here")
            .close()
    });
    let (up, zone) = (id(&doc, "up"), id(&doc, "zone"));
    let h = plain(doc);
    file_drag(&h, FileDragPhase::Over, up, &[a.clone(), b.clone()]);
    file_drag(&h, FileDragPhase::Drop, up, &[]);
    assert_eq!(
        settle(&h).controls.get(&up).map(|c| c.files.clone()),
        Some(vec![a.clone(), b.clone()])
    );
    file_drag(&h, FileDragPhase::Over, zone, std::slice::from_ref(&a));
    file_drag(&h, FileDragPhase::Drop, zone, &[]);
    let events = h.until(|e| matches!(e, EngineEvent::OpenUrl { .. }));
    assert_eq!(
        events.last(),
        Some(&EngineEvent::OpenUrl {
            url: lumen_common::Url::from_file_path(&a.path).unwrap(),
            disposition: Disposition::CurrentTab,
            post: None,
            initiator: lumen_common::net::Initiator::Browser,
        })
    );
    h.shutdown();

    let doc = page(|d| {
        d.open("script", &[])
            .text("listen dragover prevent; listen drop prevent")
            .close()
            .open("div", &[("id", "zone")])
            .text("drop here")
            .close()
    });
    let zone = id(&doc, "zone");
    let (h, shared) = with_js(doc);
    file_drag(&h, FileDragPhase::Over, zone, std::slice::from_ref(&a));
    file_drag(&h, FileDragPhase::Drop, zone, &[]);
    let events = drain(&h, Duration::from_millis(300));
    assert!(!names(&events).contains(&"OpenUrl"));
    h.shutdown();
    assert_eq!(
        events_for(
            &shared,
            "#zone",
            &["dragenter", "dragover", "drop", "dragleave"]
        ),
        [
            "event dragenter #zone",
            "event dragover #zone",
            "event dragover #zone",
            "event drop #zone"
        ]
    );
}

/// Focus fixup: a focused button hidden by its popup closing loses focus
/// (`blur`), instead of keeping keyboard focus inside the hidden popup.
#[test]
fn hidden_focused_element_is_blurred() {
    let doc = page(|b| {
        b.open("script", &[])
            .text("listen click set-attr #pop hidden x")
            .close()
            .open("div", &[("id", "pop")])
            .open("button", &[("id", "ok")])
            .text("OK")
            .close()
            .close()
    });
    let ok = id(&doc, "ok");
    let (h, shared) = with_js(doc);
    click(&h, point_of(&h, ok));
    settle(&h);
    h.shutdown();
    assert_eq!(
        events_for(&shared, "#ok", &["focus", "click", "blur"]),
        ["event focus #ok", "event click #ok", "event blur #ok"]
    );
}
