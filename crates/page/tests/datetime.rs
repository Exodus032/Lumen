//! Date/time and color inputs on the engine: Chrome's segmented editor
//! keyboard sequences and their `input`/`change` events (recorded in
//! headless Chromium with an en-GB locale), and the picker round trip.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::script::*;
use common::*;
use lumen_common::datetime::{self, DateLocale};
use lumen_common::dom::{Document, NodeId};
use lumen_common::fakes::MapFetcher;
use lumen_common::forms::InputType;
use lumen_common::msg::{
    EngineCommand, EngineEvent, InputEvent, Key, KeyEvent, Modifiers, NamedKey,
};

fn with_js(doc: Document) -> (Harness, Arc<Shared>) {
    let (h, shared) = scripted(
        Arc::new(MapFetcher::new().with(HOME, "text/html", "<html>")),
        vec![doc],
    );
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

fn type_text(h: &Harness, text: &str) {
    for c in text.chars() {
        press(h, Key::Character(c), Modifiers::default());
        h.input(InputEvent::Text(c));
    }
}

fn value(h: &Harness, node: NodeId) -> Option<String> {
    drain(h, Duration::from_millis(150));
    h.layout
        .last()
        .controls
        .get(&node)
        .and_then(|c| c.value.clone())
}

fn changes(shared: &Shared) -> Vec<String> {
    shared
        .log()
        .into_iter()
        .filter(|e| e.starts_with("event input #") || e.starts_with("event change #"))
        .collect()
}

fn one_input(t: &str) -> (Document, NodeId) {
    let doc = page(|b| {
        b.open("script", &[])
            .text("log ready")
            .close()
            .open("input", &[("id", "d"), ("type", t)])
            .close()
            .open("input", &[("id", "after")])
            .close()
    });
    let d = doc.element_by_id("d").unwrap();
    (doc, d)
}

/// Tab into a date field, type 20/12/2026: digits fill fields and advance
/// (a second digit, or one that cannot start a two-digit value), and the
/// value — with `input` + `change` together — appears once every field
/// is set, then on each year digit (Chrome: 0002-…, 0020-…, 0202-…,
/// 2026-12-20). Tab then visits the picker indicator before leaving.
#[test]
fn typing_a_date_fires_input_and_change_per_complete_value() {
    datetime::set_locale(DateLocale::en_gb());
    let (doc, d) = one_input("date");
    let (h, shared) = with_js(doc);
    named(&h, NamedKey::Tab);
    type_text(&h, "20122026");
    assert_eq!(value(&h, d).as_deref(), Some("2026-12-20"));
    named(&h, NamedKey::Tab); // year → indicator
    named(&h, NamedKey::Tab); // indicator → the next control
    h.shutdown();
    assert_eq!(
        changes(&shared),
        [
            "event input #d",
            "event change #d",
            "event input #d",
            "event change #d",
            "event input #d",
            "event change #d",
            "event input #d",
            "event change #d",
        ]
    );
    let focus: Vec<String> = shared
        .log()
        .into_iter()
        .filter(|e| e.starts_with("event blur #") || e.starts_with("event focus #"))
        .collect();
    assert_eq!(
        focus,
        ["event focus #d", "event blur #d", "event focus #after"]
    );
}

/// Arrow keys: Up on an empty day/month starts at 1, on an empty year at
/// the current year; Down wraps (January → December); Backspace clears a
/// field and the value; Left/Right move between fields.
#[test]
fn arrows_step_and_wrap_fields() {
    datetime::set_locale(DateLocale::en_gb());
    let (doc, d) = one_input("date");
    let (h, _shared) = with_js(doc);
    named(&h, NamedKey::Tab);
    named(&h, NamedKey::ArrowUp);
    named(&h, NamedKey::ArrowUp);
    named(&h, NamedKey::ArrowRight);
    named(&h, NamedKey::ArrowUp);
    named(&h, NamedKey::ArrowRight);
    named(&h, NamedKey::ArrowUp);
    let year = datetime::today_utc().year;
    assert_eq!(value(&h, d), Some(format!("{year:04}-01-02")));
    named(&h, NamedKey::ArrowLeft);
    named(&h, NamedKey::ArrowDown);
    assert_eq!(value(&h, d), Some(format!("{year:04}-12-02")));
    named(&h, NamedKey::Backspace);
    assert_eq!(value(&h, d).as_deref(), Some(""));
    // A day past the month's end has no value until the month fits.
    named(&h, NamedKey::ArrowUp); // January again
    named(&h, NamedKey::ArrowLeft);
    type_text(&h, "31");
    assert_eq!(value(&h, d), Some(format!("{year:04}-01-31")));
    named(&h, NamedKey::ArrowUp); // February 31st
    assert_eq!(value(&h, d).as_deref(), Some(""));
    h.shutdown();
}

/// Time fields: 1, 3 → 13 (advance), 4 → 13:04, 5 → 13:45; a step of 15
/// minutes steps the minute field by 15 and wraps 45 → 00.
#[test]
fn time_fields_follow_the_step() {
    datetime::set_locale(DateLocale::en_gb());
    let doc = page(|b| {
        b.open("script", &[])
            .text("log ready")
            .close()
            .open("input", &[("id", "t"), ("type", "time"), ("step", "900")])
            .close()
    });
    let t = doc.element_by_id("t").unwrap();
    let (h, _shared) = with_js(doc);
    named(&h, NamedKey::Tab);
    type_text(&h, "134");
    assert_eq!(value(&h, t).as_deref(), Some("13:04"));
    type_text(&h, "5");
    assert_eq!(value(&h, t).as_deref(), Some("13:45"));
    named(&h, NamedKey::ArrowUp);
    assert_eq!(value(&h, t).as_deref(), Some("13:00"));
    h.shutdown();
}

/// Digits typed into a field settle when it loses focus: a lone 0 becomes
/// 01, by moving on or by the control's blur (`input` + `change` before
/// `blur`).
#[test]
fn typed_zero_settles_on_blur() {
    datetime::set_locale(DateLocale::en_gb());
    let (doc, d) = one_input("date");
    let (h, shared) = with_js(doc);
    named(&h, NamedKey::Tab);
    type_text(&h, "0");
    named(&h, NamedKey::Tab);
    type_text(&h, "0/"); // separators move nothing
    named(&h, NamedKey::ArrowRight);
    type_text(&h, "0");
    assert_eq!(value(&h, d), None, "still incomplete");
    // Shift+Tab ×3 leaves the control backwards from the year.
    for _ in 0..3 {
        press(
            &h,
            Key::Named(NamedKey::Tab),
            Modifiers {
                shift: true,
                ..Modifiers::default()
            },
        );
    }
    assert_eq!(value(&h, d).as_deref(), Some("0001-01-01"));
    // A typed zero in the first field settles before the control blurs.
    named(&h, NamedKey::Tab);
    type_text(&h, "0");
    press(
        &h,
        Key::Named(NamedKey::Tab),
        Modifiers {
            shift: true,
            ..Modifiers::default()
        },
    );
    h.shutdown();
    let log: Vec<String> = shared
        .log()
        .into_iter()
        .filter(|e| {
            ["input", "change", "blur"]
                .iter()
                .any(|t| e.starts_with(&format!("event {t} #d")))
        })
        .collect();
    assert_eq!(
        log,
        [
            "event input #d",
            "event change #d",
            "event blur #d",
            "event input #d", // the day emptied
            "event change #d",
            "event input #d", // settled as 01
            "event change #d",
            "event blur #d",
        ]
    );
}

/// A month picks by name prefix or number; Delete starts the search over.
#[test]
fn month_names_are_searched_like_chrome() {
    datetime::set_locale(DateLocale::en_gb());
    let doc = page(|b| {
        b.open("script", &[])
            .text("log ready")
            .close()
            .open(
                "input",
                &[("id", "m"), ("type", "month"), ("value", "2026-05")],
            )
            .close()
    });
    let m = doc.element_by_id("m").unwrap();
    let (h, _shared) = with_js(doc);
    named(&h, NamedKey::Tab);
    type_text(&h, "j"); // the next name after May
    assert_eq!(value(&h, m).as_deref(), Some("2026-06"));
    named(&h, NamedKey::Delete);
    type_text(&h, "j"); // from an empty field the search starts at February
    assert_eq!(value(&h, m).as_deref(), Some("2026-06"));
    named(&h, NamedKey::Delete);
    type_text(&h, "ja");
    assert_eq!(value(&h, m).as_deref(), Some("2026-01"));
    type_text(&h, "3"); // still searching: "ja3" names nothing
    assert_eq!(value(&h, m).as_deref(), Some("2026-01"));
    named(&h, NamedKey::Delete);
    type_text(&h, "12");
    assert_eq!(value(&h, m).as_deref(), Some("2026-12"));
    h.shutdown();
}

/// Seconds and ms may stay empty; filled ones show in the value even as
/// zeros. Steps go from the value to the next multiple.
#[test]
fn seconds_are_optional_and_kept_when_filled() {
    datetime::set_locale(DateLocale::en_gb());
    let doc = page(|b| {
        b.open("script", &[])
            .text("log ready")
            .close()
            .open("input", &[("id", "t"), ("type", "time"), ("step", "0.25")])
            .close()
    });
    let t = doc.element_by_id("t").unwrap();
    let (h, _shared) = with_js(doc);
    named(&h, NamedKey::Tab);
    type_text(&h, "0905");
    assert_eq!(value(&h, t).as_deref(), Some("09:05"));
    named(&h, NamedKey::ArrowUp);
    assert_eq!(value(&h, t).as_deref(), Some("09:05:00"));
    named(&h, NamedKey::ArrowRight);
    type_text(&h, "007");
    assert_eq!(value(&h, t).as_deref(), Some("09:05:00.007"));
    named(&h, NamedKey::ArrowUp);
    assert_eq!(value(&h, t).as_deref(), Some("09:05:00.250"));
    named(&h, NamedKey::ArrowDown);
    assert_eq!(value(&h, t).as_deref(), Some("09:05:00.000"));
    h.shutdown();
}

/// Alt+↓ opens the picker; its reply sets the value with `input` +
/// `change`; a color picker fires `input` live and `change` on closing.
#[test]
fn pickers_round_trip() {
    datetime::set_locale(DateLocale::en_gb());
    let doc = page(|b| {
        b.open("script", &[])
            .text("log ready")
            .close()
            .open(
                "input",
                &[("id", "d"), ("type", "date"), ("value", "2026-12-20")],
            )
            .close()
            .open("input", &[("id", "c"), ("type", "color")])
            .close()
    });
    let (d, c) = (
        doc.element_by_id("d").unwrap(),
        doc.element_by_id("c").unwrap(),
    );
    let (h, shared) = with_js(doc);
    named(&h, NamedKey::Tab);
    press(
        &h,
        Key::Named(NamedKey::ArrowDown),
        Modifiers {
            alt: true,
            ..Modifiers::default()
        },
    );
    let events = h.until(|e| matches!(e, EngineEvent::Picker(Some(_))));
    let Some(EngineEvent::Picker(Some(req))) = events.last() else {
        unreachable!()
    };
    assert_eq!(
        (req.input, req.value.as_str()),
        (InputType::Date, "2026-12-20")
    );
    h.send(EngineCommand::PickerReply {
        value: Some("2026-12-25".into()),
        close: true,
    });
    assert_eq!(value(&h, d).as_deref(), Some("2026-12-25"));
    // Tab past the fields and the indicator to the color input; Space
    // opens its chooser.
    for _ in 0..4 {
        named(&h, NamedKey::Tab);
    }
    type_text(&h, " ");
    h.until(|e| matches!(e, EngineEvent::Picker(Some(r)) if r.input == InputType::Color));
    h.send(EngineCommand::PickerReply {
        value: Some("#112233".into()),
        close: false,
    });
    h.send(EngineCommand::PickerReply {
        value: Some("#445566".into()),
        close: false,
    });
    h.send(EngineCommand::PickerReply {
        value: None,
        close: true,
    });
    assert_eq!(value(&h, c).as_deref(), Some("#445566"));
    h.shutdown();
    assert_eq!(
        changes(&shared),
        [
            "event input #d",
            "event change #d",
            "event input #c",
            "event input #c",
            "event change #c",
        ]
    );
}
