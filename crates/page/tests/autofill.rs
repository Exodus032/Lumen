//! Form autofill on the engine side: datalist suggestions and their
//! filtering, Chrome's fill event sequence, login-form reporting, fill on
//! load hidden from script until the user interacts, submissions.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::script::*;
use common::*;
use lumen_common::address::{Address, AddressField};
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
        origin: q.origin.clone(),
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
        origin: q.origin.clone(),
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
    let shown = |n: NodeId| {
        let c = call.controls.get(&n);
        (
            c.and_then(|c| c.value.clone()),
            c.and_then(|c| c.suggested.as_deref().map(str::to_owned)),
        )
    };
    // Rendered as a suggested value; the value itself stays empty.
    assert_eq!(shown(u), (None, Some("alice".to_owned())));
    assert_eq!(shown(p), (None, Some("s3cret".to_owned())));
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
    // A choice made for a document of another origin is ignored, even with
    // the right token.
    h.send(EngineCommand::Autofill(AutofillCommand::Accept {
        origin: "https://evil.example".into(),
        token: q.token,
        value: "bob".into(),
        fill: Fill::Credential {
            password: "hunter2".into(),
        },
    }));
    drain(&h, Duration::from_millis(150));
    assert!(events_for(&shared, "#p").is_empty());
    assert_eq!(probe(&h, "autofill"), "autofill false");
    h.send(EngineCommand::Autofill(AutofillCommand::Accept {
        origin: q.origin.clone(),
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
    assert_eq!(q.value, "", "the password stays in the engine");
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

/// The page of the side-channel test: three login forms (the first one
/// submitted by script, the second one's field set by script, the third
/// one's type changed) and a probe on key release.
fn gated_page() -> Document {
    page(|b| {
        let mut b = b
            .open("script", &[])
            .text("listen keyup log-value #p1|log-value #p2|log-value #p3|log-autofill #p2|log-autofill #p3|log done")
            .close();
        for i in 1..=3 {
            let (f, u, p) = (format!("f{i}"), format!("u{i}"), format!("p{i}"));
            b = b
                .open("form", &[("id", f.as_str()), ("action", "/done")])
                .open("input", &[("id", u.as_str()), ("name", "user")])
                .close()
                .open(
                    "input",
                    &[
                        ("id", p.as_str()),
                        ("name", "pass"),
                        ("type", "password"),
                        ("minlength", "20"),
                        ("pattern", "x+"),
                    ],
                )
                .close()
                .close();
        }
        b
    })
}

#[test]
fn suggested_credentials_leak_through_no_side_channel() {
    let doc = gated_page();
    let (p1, p2, p3) = (id(&doc, "p1"), id(&doc, "p2"), id(&doc, "p3"));
    let (h, _shared, _) = with_js(doc);
    h.send(EngineCommand::Autofill(AutofillCommand::FillLogin {
        origin: "https://example.com".into(),
        username: "alice".into(),
        password: "s3cret".into(),
    }));
    drain(&h, Duration::from_millis(150));
    // No user interaction yet. Validation sees an empty field (minlength
    // and pattern do not apply to ""): every field is valid.
    let call = h.layout.last();
    assert!(
        [p1, p2, p3]
            .iter()
            .all(|p| call.controls[p].value.is_none()),
        "no value in the control state"
    );
    // Script sets one field (setRangeText goes through the same setter)
    // and changes another one's type: both lose their suggestion.
    h.send(EngineCommand::Eval {
        source: "set-value #p2 mine; set-attr #p3 type text".into(),
    });
    drain(&h, Duration::from_millis(150));
    let call = h.layout.last();
    assert!(call.controls[&p2].suggested.is_none());
    assert!(call.controls.get(&p3).is_none_or(|c| c.suggested.is_none()));
    // A script submission sends the empty value.
    h.send(EngineCommand::Eval {
        source: "submit #f1".into(),
    });
    let events = h.until(|e| matches!(e, EngineEvent::OpenUrl { .. }));
    let url = events
        .iter()
        .find_map(|e| match e {
            EngineEvent::OpenUrl { url, .. } => Some(url.to_string()),
            _ => None,
        })
        .unwrap();
    assert!(url.ends_with("user=&pass="), "{url}");
    assert!(
        !events.iter().any(|e| matches!(e, EngineEvent::Autofill(AutofillEvent::Submitted(s)) if s.credential.is_some())),
        "no credential from a suggestion"
    );
    // The first interaction reveals only the untouched field.
    click(&h, Point::new(5.0, 700.0));
    drain(&h, Duration::from_millis(150));
    h.input(InputEvent::KeyUp(key(Key::Named(
        lumen_common::msg::NamedKey::F(9),
    ))));
    let lines: Vec<String> =
        consoles(&h.until(|e| matches!(e, EngineEvent::Console(m) if m.text == "done")));
    let lines: Vec<&str> = lines
        .iter()
        .map(String::as_str)
        .filter(|l| l.starts_with("value") || l.starts_with("autofill"))
        .collect();
    assert_eq!(
        lines[lines.len() - 5..],
        [
            "value s3cret",
            "value mine",
            "value ",
            "autofill false",
            "autofill false"
        ]
    );
    h.shutdown();
}

fn script_login_page(on_click: &str) -> Document {
    page(move |b| {
        b.open("script", &[])
            .text("log ready")
            .close()
            .open("form", &[("id", "f")])
            .open("input", &[("id", "u"), ("name", "user")])
            .close()
            .open(
                "input",
                &[("id", "p"), ("name", "pass"), ("type", "password")],
            )
            .close()
            .open(
                "button",
                &[("id", "b"), ("type", "button"), ("onclick", on_click)],
            )
            .text("Sign in")
            .close()
            .close()
    })
}

fn script_login_events(on_click: &str, gesture: bool) -> Vec<EngineEvent> {
    let doc = script_login_page(on_click);
    let (u, p, b) = (id(&doc, "u"), id(&doc, "p"), id(&doc, "b"));
    let fetcher = fetcher().with("https://example.com/api", "application/json", "{}");
    let (h, _shared) = scripted(Arc::new(fetcher), vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    click(&h, point_of(&h, u));
    type_text(&h, "alice");
    click(&h, point_of(&h, p));
    type_text(&h, "pw1");
    if gesture {
        click(&h, point_of(&h, b));
    } else {
        h.send(EngineCommand::Eval {
            source: on_click.replace('|', ";"),
        });
    }
    let events = drain(&h, Duration::from_millis(300));
    h.shutdown();
    events
}

fn script_login(events: &[EngineEvent]) -> Option<SubmittedCredential> {
    events.iter().find_map(|e| match e {
        EngineEvent::Autofill(AutofillEvent::ScriptLogin { origin, credential }) => {
            assert_eq!(origin, "https://example.com");
            Some(credential.clone())
        }
        _ => None,
    })
}

#[test]
fn script_sign_ins_are_offered_after_a_request_and_a_vanished_form() {
    let alice = SubmittedCredential {
        username: "alice".into(),
        password: "pw1".into(),
        new_password: false,
    };
    // fetch, then the form goes away: success.
    let events = script_login_events("fetch https://example.com/api|detach #f", true);
    assert_eq!(script_login(&events), Some(alice.clone()));
    // fetch, then pushState: success.
    let events = script_login_events(
        "fetch https://example.com/api|push https://example.com/home",
        true,
    );
    assert_eq!(script_login(&events), Some(alice));
    // The form stays with the password cleared (an error): nothing.
    let events = script_login_events("fetch https://example.com/api|set-value #p", true);
    assert_eq!(script_login(&events), None);
    // The form goes away without a finished request: nothing (yet).
    let events = script_login_events("detach #f", true);
    assert_eq!(script_login(&events), None);
    // No user gesture: nothing.
    let events = script_login_events("fetch https://example.com/api|detach #f", false);
    assert_eq!(script_login(&events), None);
}

/// Sign in by a click whose handler fetches, then navigate to `target`.
fn script_login_then_navigate(target: &str) -> Vec<EngineEvent> {
    let doc = script_login_page("fetch https://example.com/api");
    let (p, b) = (id(&doc, "p"), id(&doc, "b"));
    let fetcher = fetcher()
        .with("https://example.com/api", "application/json", "{}")
        .with(target, "text/html", "next");
    let (h, _shared) = scripted(Arc::new(fetcher), vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    click(&h, point_of(&h, p));
    type_text(&h, "pw1");
    click(&h, point_of(&h, b));
    drain(&h, Duration::from_millis(100));
    h.navigate(target);
    let events = h.until_loaded();
    h.shutdown();
    events
}

#[test]
fn a_script_sign_in_that_navigates_is_reported_as_submitted_before_the_commit() {
    let events = script_login_then_navigate("https://example.com/home");
    let submitted = events.iter().position(|e| {
        matches!(e, EngineEvent::Autofill(AutofillEvent::Submitted(s))
            if s.credential.as_ref().is_some_and(|c| c.password == "pw1"))
    });
    let committed = events
        .iter()
        .position(|e| matches!(e, EngineEvent::NavigationCommitted { .. }));
    assert!(submitted.is_some() && submitted < committed, "{events:?}");
    // Another origin: the credential is dropped.
    let events = script_login_then_navigate("https://other.example/home");
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, EngineEvent::Autofill(AutofillEvent::Submitted(_))))
            && script_login(&events).is_none(),
        "{events:?}"
    );
}

#[test]
fn a_submission_without_a_user_gesture_reports_no_credential() {
    let (h, _shared, _) = with_js(gated_page());
    h.send(EngineCommand::Eval {
        source: "set-value #u1 mallory; set-value #p1 made-up; submit #f1".into(),
    });
    let events = h.until(|e| matches!(e, EngineEvent::OpenUrl { .. }));
    let submitted = events.iter().find_map(|e| match e {
        EngineEvent::Autofill(AutofillEvent::Submitted(s)) => Some(s),
        _ => None,
    });
    assert!(submitted.is_some_and(|s| s.credential.is_none()));
    h.shutdown();
}

#[test]
fn a_press_on_the_datalist_indicator_lists_every_option() {
    let doc = datalist_page();
    let b = id(&doc, "b");
    let (h, _shared, _) = with_js(doc);
    click(&h, point_of(&h, b));
    query(&h);
    type_text(&h, "zz");
    assert!(last_query(&h).datalist.is_empty());
    // The fake layout gives the field the whole 20 px row: its inline end
    // (a while later, so the press is no double click).
    std::thread::sleep(Duration::from_millis(700));
    let width = h.layout.last().viewport.width;
    click(&h, Point::new(width - 3.0, point_of(&h, b).y));
    let q = last_query(&h);
    assert_eq!(q.value, "zz");
    assert_eq!(q.datalist.len(), 4, "every option despite the typed text");
    h.shutdown();
}

/// A contact form, its fields named in different ways, and a card field.
fn address_page() -> Document {
    page(|b| {
        b.open("script", &[])
            .text("log ready")
            .close()
            .open("form", &[("id", "f"), ("action", "/done")])
            .open("input", &[("id", "n"), ("name", "fullname")])
            .close()
            .open("input", &[("id", "e"), ("type", "email"), ("name", "mail")])
            .close()
            .open("input", &[("id", "c"), ("autocomplete", "address-level2")])
            .close()
            .open("input", &[("id", "z"), ("placeholder", "ZIP code")])
            .close()
            .open("input", &[("id", "card"), ("name", "cc-number")])
            .close()
            .open("input", &[("id", "code"), ("name", "card_cvc")])
            .close()
            .open(
                "input",
                &[
                    ("id", "until"),
                    ("autocomplete", "billing cc-exp"),
                    ("name", "until"),
                ],
            )
            .close()
            .open("select", &[("id", "k"), ("name", "country")])
            .open("option", &[("value", "")])
            .text("Choose")
            .close()
            .open("option", &[("id", "gb"), ("value", "GB")])
            .text("United Kingdom")
            .close()
            .close()
            .open("button", &[("id", "go")])
            .text("Go")
            .close()
            .close()
    })
}

fn ada() -> Address {
    let mut a = Address::default();
    for (field, value) in [
        (AddressField::FullName, "Ada Lovelace"),
        (AddressField::City, "London"),
        (AddressField::PostalCode, "EC1A 1BB"),
        (AddressField::Email, "ada@example.org"),
        (AddressField::Country, "United Kingdom"),
    ] {
        a.add(field, value.to_owned());
    }
    a
}

#[test]
fn a_saved_address_previews_unseen_and_fills_the_form() {
    let doc = address_page();
    let [n, e, c, z, card, gb] = ["n", "e", "c", "z", "card", "gb"].map(|i| id(&doc, i));
    let (h, shared, _) = with_js(doc);
    // The user's own text stays.
    click(&h, point_of(&h, c));
    type_text(&h, "Paris");
    click(&h, point_of(&h, n));
    h.until(
        |e| matches!(e, EngineEvent::Autofill(AutofillEvent::Query(q)) if q.name == "fullname"),
    );
    type_text(&h, "A");
    let q = last_query(&h);
    assert_eq!(q.address, Some(AddressField::FullName));
    let fill = || ("Ada Lovelace".to_owned(), Fill::Address(ada()));
    let preview = |fill| {
        h.send(EngineCommand::Autofill(AutofillCommand::Preview {
            origin: q.origin.clone(),
            token: q.token,
            fill,
        }));
        drain(&h, Duration::from_millis(150));
        h.layout.last()
    };
    let before = shared.log().len();
    let call = preview(Some(fill()));
    let shown = |el| call.controls.get(&el).and_then(|c| c.suggested.clone());
    assert_eq!(shown(n).as_deref(), Some("Ada Lovelace"));
    assert_eq!(shown(e).as_deref(), Some("ada@example.org"));
    assert_eq!(shown(z).as_deref(), Some("EC1A 1BB"));
    assert_eq!(shown(c), None);
    assert_eq!(shown(card), None);
    let value = |call: &LayoutCall, el| {
        let c = call.controls.get(&el);
        c.and_then(|c| c.value.clone())
            .unwrap_or_default()
            .to_string()
    };
    assert_eq!((value(&call, n), value(&call, e)), ("A".into(), "".into()));
    assert_eq!(shared.log().len(), before, "no event tells the page");
    let call = preview(None);
    assert!(
        [n, e, z]
            .iter()
            .all(|el| { call.controls.get(el).is_none_or(|c| c.suggested.is_none()) })
    );

    let (value_, fill) = fill();
    h.send(EngineCommand::Autofill(AutofillCommand::Accept {
        origin: q.origin.clone(),
        token: q.token,
        value: value_,
        fill,
    }));
    drain(&h, Duration::from_millis(150));
    let call = h.layout.last();
    let got: Vec<String> = [n, e, c, z, card]
        .iter()
        .map(|&el| value(&call, el))
        .collect();
    assert_eq!(
        got,
        ["Ada Lovelace", "ada@example.org", "Paris", "EC1A 1BB", ""]
    );
    assert!(call.checked.contains(&gb), "the country is picked");
    assert_eq!(
        events_for(&shared, "#e"),
        ["focus", "keydown", "input", "change", "keyup", "blur"]
    );
    h.shutdown();
}

#[test]
fn a_submitted_address_is_reported_without_card_fields() {
    let doc = address_page();
    let ids = ["n", "e", "c", "card", "code", "until"].map(|i| id(&doc, i));
    let go = id(&doc, "go");
    let (h, _, _) = with_js(doc);
    for (el, text) in ids.into_iter().zip([
        "Ada",
        "a@b.org",
        "London",
        "4111111111111111",
        "737",
        "03/30",
    ]) {
        click(&h, point_of(&h, el));
        type_text(&h, text);
    }
    click(&h, point_of(&h, go));
    let events = h.until(|e| matches!(e, EngineEvent::OpenUrl { .. }));
    let form = events
        .iter()
        .find_map(|e| match e {
            EngineEvent::Autofill(AutofillEvent::Submitted(s)) => Some(s.clone()),
            _ => None,
        })
        .expect("a submission");
    let saved: Vec<_> = form.address.iter().collect();
    assert_eq!(
        saved,
        [
            (AddressField::FullName, "Ada"),
            (AddressField::Email, "a@b.org"),
            (AddressField::City, "London"),
        ]
    );
    let names: Vec<_> = form.entries.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["fullname", "mail", "c"], "nothing of the card");
    h.shutdown();
}
