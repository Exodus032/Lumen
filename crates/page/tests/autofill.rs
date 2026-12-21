//! Form autofill on the engine side: datalist suggestions and their
//! filtering, Chrome's fill event sequence, login-form reporting, fill on
//! load hidden from script until the user interacts, submissions.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::script::*;
use common::*;
use lumen_common::autofill::{
    AutofillCommand, AutofillEvent, AutofillQuery, Fill, LoginRole, SubmittedCredential, Trigger,
};
use lumen_common::dom::{Document, NodeId};
use lumen_common::fakes::MapFetcher;
use lumen_common::geom::Point;
use lumen_common::msg::{EngineCommand, EngineEvent, InputEvent, Key, KeyEvent, Modifiers};

fn id(doc: &Document, value: &str) -> NodeId {
    doc.element_by_id(value).expect("element")
}

fn fetcher() -> MapFetcher {
    MapFetcher::new().with(HOME, "text/html", "<html>").with(
        "https://example.com/done",
        "text/html",
        "done",
    )
}

fn with_js(doc: Document) -> (Harness, Arc<Shared>, Vec<EngineEvent>) {
    let (h, shared) = scripted(Arc::new(fetcher()), vec![doc]);
    h.navigate(HOME);
    let events = h.until_loaded();
    (h, shared, events)
}

fn type_text(h: &Harness, text: &str) {
    for c in text.chars() {
        h.input(InputEvent::KeyDown(key(Key::Character(c))));
        h.input(InputEvent::Text(c));
    }
}

fn query(h: &Harness) -> AutofillQuery {
    let events = h.until(|e| matches!(e, EngineEvent::Autofill(AutofillEvent::Query(_))));
    match events.last() {
        Some(EngineEvent::Autofill(AutofillEvent::Query(q))) => q.clone(),
        _ => unreachable!(),
    }
}

/// The last query among the events of a quiet period.
fn last_query(h: &Harness) -> AutofillQuery {
    drain(h, Duration::from_millis(150))
        .into_iter()
        .rev()
        .find_map(|e| match e {
            EngineEvent::Autofill(AutofillEvent::Query(q)) => Some(q),
            _ => None,
        })
        .expect("a query")
}

fn values(q: &AutofillQuery) -> Vec<(&str, &str)> {
    q.datalist
        .iter()
        .map(|o| (o.value.as_str(), o.label.as_str()))
        .collect()
}

fn events_for(shared: &Shared, desc: &str) -> Vec<String> {
    shared
        .log()
        .into_iter()
        .filter(|e| e.starts_with("event ") && e.split(' ').nth(2) == Some(desc))
        .map(|e| e.split(' ').nth(1).unwrap().to_owned())
        .collect()
}

/// The console line a `keyup` listener writes (a key release is no user
/// gesture for autofill).
fn probe(h: &Harness, prefix: &str) -> String {
    h.input(InputEvent::KeyUp(key(Key::Named(
        lumen_common::msg::NamedKey::F(9),
    ))));
    let events = h.until(|e| matches!(e, EngineEvent::Console(m) if m.text.starts_with(prefix)));
    consoles(&events).pop().unwrap()
}

fn datalist_page() -> Document {
    page(|b| {
        b.open("script", &[])
            .text("log ready")
            .close()
            .open("form", &[("action", "/done")])
            .open("input", &[("id", "b"), ("name", "browser"), ("list", "dl")])
            .close()
            .open("input", &[("id", "other"), ("name", "other")])
            .close()
            .close()
            .open("datalist", &[("id", "dl")])
            .open("option", &[("value", "Chrome")])
            .close()
            .open("option", &[("value", "Firefox")])
            .close()
            .open("option", &[("value", "Edge"), ("label", "Microsoft Edge")])
            .close()
            .open("option", &[("value", "Opera"), ("disabled", "")])
            .close()
            .open("option", &[("value", "Brave")])
            .text("Brave browser")
            .close()
            .close()
    })
}

#[test]
fn datalist_suggestions_filter_by_substring_and_fill_like_chrome() {
    let doc = datalist_page();
    let (b, other) = (id(&doc, "b"), id(&doc, "other"));
    let (h, shared, _) = with_js(doc);
    click(&h, point_of(&h, b));
    let q = query(&h);
    assert_eq!(q.trigger, Trigger::Click);
    assert_eq!(q.name, "browser");
    assert!(q.entries && q.login.is_none());
    assert_eq!(
        values(&q),
        [
            ("Chrome", ""),
            ("Firefox", ""),
            ("Edge", "Microsoft Edge"),
            ("Brave", "Brave browser")
        ],
        "disabled options are left out, labels kept when they differ"
    );
    // Substring of the value or the label, case-insensitive.
    type_text(&h, "Ro");
    let q = last_query(&h);
    assert_eq!(q.trigger, Trigger::Typing);
    assert_eq!(q.value, "Ro");
    assert_eq!(
        values(&q),
        [
            ("Chrome", ""),
            ("Edge", "Microsoft Edge"),
            ("Brave", "Brave browser")
        ]
    );
    let before = events_for(&shared, "#b").len();
    h.send(EngineCommand::Autofill(AutofillCommand::Accept {
        token: q.token,
        value: "Edge".into(),
        fill: Fill::Datalist,
    }));
    drain(&h, Duration::from_millis(150));
    assert_eq!(
        h.layout
            .last()
            .controls
            .get(&b)
            .and_then(|c| c.value.clone())
            .as_deref(),
        Some("Edge")
    );
    // Plain events in SetAutofillValue's order, no focus change (focused).
    assert_eq!(
        events_for(&shared, "#b")[before..],
        ["keydown", "input", "change", "keyup"]
    );
    // The fill is the new "value at focus": leaving the field owes no change.
    click(&h, point_of(&h, other));
    drain(&h, Duration::from_millis(150));
    assert_eq!(
        events_for(&shared, "#b")
            .iter()
            .filter(|e| *e == "change")
            .count(),
        1
    );
    // A stale token is ignored.
    h.send(EngineCommand::Autofill(AutofillCommand::Accept {
        token: q.token,
        value: "Firefox".into(),
        fill: Fill::Datalist,
    }));
    let call = {
        drain(&h, Duration::from_millis(150));
        h.layout.last()
    };
    assert_eq!(
        call.controls
            .get(&b)
            .and_then(|c| c.value.clone())
            .as_deref(),
        Some("Edge")
    );
    h.shutdown();
}

#[test]
fn empty_typing_hides_and_blur_hides() {
    let doc = datalist_page();
    let (b, other) = (id(&doc, "b"), id(&doc, "other"));
    let (h, _shared, _) = with_js(doc);
    click(&h, point_of(&h, b));
    query(&h);
    type_text(&h, "z");
    let q = last_query(&h);
    assert!(q.datalist.is_empty(), "nothing contains z");
    h.input(InputEvent::KeyDown(key(Key::Named(
        lumen_common::msg::NamedKey::Backspace,
    ))));
    h.until(|e| matches!(e, EngineEvent::Autofill(AutofillEvent::Hide)));
    // Alt+↓ asks again, with every option.
    h.input(InputEvent::KeyDown(KeyEvent {
        key: Key::Named(lumen_common::msg::NamedKey::ArrowDown),
        modifiers: Modifiers {
            alt: true,
            ..Modifiers::default()
        },
        repeat: false,
    }));
    let q = query(&h);
    assert_eq!(q.trigger, Trigger::Key);
    assert_eq!(q.datalist.len(), 4);
    click(&h, point_of(&h, other));
    h.until(|e| matches!(e, EngineEvent::Autofill(AutofillEvent::Hide)));
    h.shutdown();
}

fn login_page() -> Document {
    page(|b| {
        b.open("script", &[])
            .text("listen keyup log-value #p|log-value #u|log-autofill #p")
            .close()
            .open(
                "form",
                &[("id", "f"), ("action", "/done"), ("method", "post")],
            )
            .open("input", &[("id", "u"), ("name", "user")])
            .close()
            .open(
                "input",
                &[("id", "p"), ("name", "pass"), ("type", "password")],
            )
            .close()
            .open("button", &[("id", "go")])
            .text("Sign in")
            .close()
            .close()
    })
}

#[test]
fn credentials_filled_on_load_are_hidden_from_script_until_interaction() {
    let doc = login_page();
    let (u, p) = (id(&doc, "u"), id(&doc, "p"));
    let (h, shared, events) = with_js(doc);
    assert!(
        events.iter().any(|e| matches!(
            e,
            EngineEvent::Autofill(AutofillEvent::LoginForm { origin }) if origin == "https://example.com"
        )),
        "{:?}",
        names(&events)
    );
    // Another origin's credential is ignored.
    h.send(EngineCommand::Autofill(AutofillCommand::FillLogin {
        origin: "https://evil.example".into(),
        username: "x".into(),
        password: "y".into(),
    }));
    h.send(EngineCommand::Autofill(AutofillCommand::FillLogin {
        origin: "https://example.com".into(),
        username: "alice".into(),
        password: "s3cret".into(),
    }));
    drain(&h, Duration::from_millis(150));
    let call = h.layout.last();
    let shown = |n: NodeId| call.controls.get(&n).and_then(|c| c.value.clone());
    assert_eq!(shown(u).as_deref(), Some("alice"), "rendered filled");
    assert_eq!(shown(p).as_deref(), Some("s3cret"));
    let log = |h: &Harness| {
        h.input(InputEvent::KeyUp(key(Key::Named(
            lumen_common::msg::NamedKey::F(9),
        ))));
        consoles(
            &h.until(|e| matches!(e, EngineEvent::Console(m) if m.text.starts_with("autofill"))),
        )
        .into_iter()
        .filter(|l| l.starts_with("value") || l.starts_with("autofill"))
        .collect::<Vec<_>>()
    };
    // A key release is no interaction: script reads "".
    assert_eq!(log(&h), ["value ", "value ", "autofill true"]);
    assert!(
        events_for(&shared, "#p").is_empty(),
        "no events while hidden"
    );
    // The first press reveals both values with a fill's events.
    click(&h, Point::new(5.0, 700.0));
    drain(&h, Duration::from_millis(150));
    assert_eq!(
        events_for(&shared, "#p"),
        ["focus", "keydown", "input", "change", "keyup", "blur"]
    );
    assert_eq!(log(&h), ["value s3cret", "value alice", "autofill true"]);
    h.shutdown();
}

#[test]
fn login_fields_offer_credentials_and_accept_fills_both() {
    let doc = login_page();
    let (u, p) = (id(&doc, "u"), id(&doc, "p"));
    let (h, shared, _) = with_js(doc);
    click(&h, point_of(&h, u));
    let q = query(&h);
    assert_eq!(q.login, Some(LoginRole::Username));
    assert_eq!(q.origin, "https://example.com");
    h.send(EngineCommand::Autofill(AutofillCommand::Accept {
        token: q.token,
        value: "bob".into(),
        fill: Fill::Credential {
            password: "hunter2".into(),
        },
    }));
    drain(&h, Duration::from_millis(150));
    let call = h.layout.last();
    assert_eq!(
        call.controls
            .get(&p)
            .and_then(|c| c.value.clone())
            .as_deref(),
        Some("hunter2")
    );
    // The unfocused password field gets the fake focus/blur pair.
    assert_eq!(
        events_for(&shared, "#p"),
        ["focus", "keydown", "input", "change", "keyup", "blur"]
    );
    // Editing drops the autofill state.
    assert_eq!(probe(&h, "autofill"), "autofill true");
    click(&h, point_of(&h, p));
    let q = query(&h);
    assert_eq!(q.login, Some(LoginRole::Password));
    assert!(!q.entries, "no entries for passwords");
    type_text(&h, "x");
    assert_eq!(probe(&h, "autofill"), "autofill false");
    h.shutdown();
}

#[test]
fn submission_reports_entries_and_the_typed_credential() {
    let doc = page(|b| {
        b.open("script", &[])
            .text("log ready")
            .close()
            .open("form", &[("id", "f"), ("action", "/done")])
            .open(
                "input",
                &[("id", "e"), ("name", "email"), ("autocomplete", "username")],
            )
            .close()
            .open("input", &[("id", "q"), ("name", "city")])
            .close()
            .open(
                "input",
                &[("id", "off"), ("name", "secret"), ("autocomplete", "off")],
            )
            .close()
            .open("input", &[("id", "cc"), ("name", "card")])
            .close()
            .open(
                "input",
                &[
                    ("id", "np"),
                    ("type", "password"),
                    ("autocomplete", "new-password"),
                ],
            )
            .close()
            .open("button", &[("id", "go")])
            .text("Go")
            .close()
            .close()
    });
    let ids: Vec<NodeId> = ["e", "q", "off", "cc", "np"]
        .iter()
        .map(|s| id(&doc, s))
        .collect();
    let go = id(&doc, "go");
    let (h, _shared, _) = with_js(doc);
    for (&el, text) in ids.iter().zip([
        "me@example.com",
        "Paris",
        "hidden",
        "4111 1111 1111 1111",
        "pw1",
    ]) {
        click(&h, point_of(&h, el));
        type_text(&h, text);
    }
    click(&h, point_of(&h, go));
    let events = h.until(|e| matches!(e, EngineEvent::OpenUrl { .. }));
    let submitted = events
        .iter()
        .find_map(|e| match e {
            EngineEvent::Autofill(AutofillEvent::Submitted(s)) => Some(s.clone()),
            _ => None,
        })
        .expect("submitted");
    assert_eq!(submitted.origin, "https://example.com");
    assert_eq!(
        submitted.entries,
        [
            ("email".to_owned(), "me@example.com".to_owned()),
            ("city".to_owned(), "Paris".to_owned())
        ]
    );
    assert_eq!(
        submitted.credential,
        Some(SubmittedCredential {
            username: "me@example.com".into(),
            password: "pw1".into(),
            new_password: true,
        })
    );
    h.shutdown();
}
