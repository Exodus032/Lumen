//! The page as assistive technology sees it, through the real pipeline
//! (html, css, layout, script).

mod support;

use std::sync::Arc;

use lumen_common::a11y::{Action, Landmark, Node, Role, States, Tree};
use lumen_common::msg::{EngineCommand, EngineEvent};
use support::Page;

const HEAD: &str = "<!doctype html><title>Test</title>\
    <style>body{margin:0;font:16px/20px Arial}</style>";

/// The first tree of the page `done` accepts.
fn tree(page: &Page, done: impl Fn(&Tree) -> bool) -> Arc<Tree> {
    let event = page.until(|e| matches!(e, EngineEvent::Accessibility(t) if done(t)));
    match event {
        EngineEvent::Accessibility(tree) => tree,
        _ => unreachable!(),
    }
}

fn listen(body: &str) -> (Page, Arc<Tree>) {
    let page = Page::open(&format!("{HEAD}{body}"));
    page.send(EngineCommand::Accessibility(true));
    let first = tree(&page, |_| true);
    (page, first)
}

fn named<'a>(tree: &'a Tree, role: Role, name: &str) -> &'a Node {
    let found = tree.nodes.iter().find(|n| n.role == role && n.name == name);
    found.unwrap_or_else(|| {
        let all: Vec<_> = tree.nodes.iter().map(|n| (n.role, &n.name)).collect();
        panic!("{role:?} {name:?} in {all:?}")
    })
}

#[test]
fn things_have_their_roles_and_names() {
    let (_page, t) = listen(
        "<nav aria-labelledby=n><span id=n hidden>Primary</span><a href=/x>Go  <b>home</b></a></nav>
        <h2>Title</h2><div role=heading aria-level=5>Other</div>
        <label for=a>Name</label><input id=a required value=Ada>
        <label><input type=checkbox checked> Agree to <input size=2 value=7> days</label>
        <label>Pin <input type=password value=abc></label>
        <button aria-label='Close it'>x</button><button><img alt=Save src=x></button>
        <img alt='' src=x><p aria-hidden=true>Nobody hears</p><p style='display:none'>Nor this</p>
        <select aria-label=Fruit><option>Apple<option selected>Pear</select>
        <div role=button tabindex=0 aria-pressed=mixed aria-disabled=true>Half</div>
        <a>no link</a>",
    );
    named(&t, Role::Landmark(Landmark::Navigation), "Primary");
    named(&t, Role::Link, "Go home");
    assert_eq!(named(&t, Role::Heading, "Title").level, 2);
    assert_eq!(named(&t, Role::Heading, "Other").level, 5);
    let field = named(&t, Role::Edit, "Name");
    assert_eq!(field.value.as_deref(), Some("Ada"));
    assert!(field.states.has(States::REQUIRED.with(States::FOCUSABLE)));
    let agree = named(&t, Role::CheckBox, "Agree to 7 days");
    assert!(agree.states.has(States::TOGGLES.with(States::ON)));
    let pin = named(&t, Role::Edit, "Pin");
    assert_eq!(pin.value.as_deref(), Some("\u{2022}\u{2022}\u{2022}"));
    assert!(!t.text.contains("abc"));
    named(&t, Role::Button, "Close it");
    named(&t, Role::Button, "Save");
    let fruit = named(&t, Role::ComboBox, "Fruit");
    assert_eq!(fruit.value.as_deref(), Some("Pear"));
    assert_eq!(fruit.children.len(), 2);
    let half = named(&t, Role::Button, "Half").states;
    assert!(half.has(States::MIXED) && half.has(States::DISABLED));
    named(&t, Role::Text, "no link");
    assert!(!t.text.contains("Nobody") && !t.text.contains("Nor this"));
}

#[test]
fn text_is_told_with_its_lines_and_places() {
    let (_page, t) = listen(
        "<p style='margin:0;width:100px'>One two three four five</p>
        <p style='margin:0'>Next   <i>part</i>\n of it</p><pre style='margin:0'>a\n  b</pre>",
    );
    assert_eq!(t.text, "One two three four five\nNext part of it\na\n  b\n");
    let at = t.text.find("five").unwrap();
    let places = t.places(&(at..at + 4));
    assert_eq!(places.len(), 1);
    assert!(places[0].y >= 20.0 && places[0].x < 100.0, "{places:?}");
}

#[test]
fn they_can_press_fill_and_focus() {
    let (page, t) = listen(
        "<input id=a aria-label=Name oninput='o.textContent=this.value'>
        <button onclick='o.textContent=\"pressed\"'>Press</button><div role=status id=o></div>
        <select aria-label=Fruit onchange='o.textContent=value'><option>Apple<option>Pear</select>",
    );
    let act = |target: u64, action| {
        page.send(EngineCommand::AccessibilityAction { target, action });
    };
    let says = |t: &Tree, what: &str| {
        let status = t.nodes.iter().find(|n| n.role == Role::Status).unwrap();
        status.name == what && status.states.has(States::LIVE)
    };
    let field = named(&t, Role::Edit, "Name").id;
    act(field, Action::SetValue("Ada".into()));
    let t = tree(&page, |t| says(t, "Ada"));
    assert_eq!(t.get(field).unwrap().value.as_deref(), Some("Ada"));
    act(field, Action::Focus);
    act(field, Action::Select(1, 3));
    let t = tree(&page, |t| {
        t.focus == Some(field) && t.selection.as_ref().is_some_and(|s| s.len() == 2)
    });
    assert_eq!(&t.text[t.selection.clone().unwrap()], "da");
    act(named(&t, Role::Button, "Press").id, Action::Click);
    let t = tree(&page, |t| says(t, "pressed"));
    act(named(&t, Role::Option, "Pear").id, Action::Click);
    let t = tree(&page, |t| says(t, "Pear"));
    assert!(named(&t, Role::Option, "Pear").states.has(States::SELECTED));
}

#[test]
fn frames_are_part_of_the_document() {
    let (page, first) = listen(
        "<div style='height:100px'>Above</div><iframe style='border:0;display:block' title=Inside
         srcdoc='<body style=margin:0><button onclick=\"textContent=1+1\">In</button>'></iframe>",
    );
    let inside = |t: &Tree| t.nodes.iter().any(|n| n.role == Role::Button);
    // (It may take a moment to load.)
    let t = match inside(&first) {
        true => first,
        false => tree(&page, inside),
    };
    let button = named(&t, Role::Button, "In");
    assert!(button.rect.y >= 100.0 && button.rect.y < 130.0);
    let frame = named(&t, Role::Group, "Inside");
    assert_eq!(t.children(frame).next().unwrap().role, Role::Document);
    let (target, action) = (button.id, Action::Click);
    page.send(EngineCommand::AccessibilityAction { target, action });
    tree(&page, |t| t.get(target).is_some_and(|n| n.name == "2"));
}

/// A script can nest far deeper than any parser: the tree ends somewhere,
/// the browser does not.
#[test]
fn deep_documents_are_told_up_to_a_depth() {
    let (_page, t) = listen(
        "<p>First</p><div id=top></div><p>Last</p><script>
        let low = top.firstChild || document.getElementById('top');
        for (let i = 0; i < 3000; i++) low = low.appendChild(document.createElement('div'));
        low.textContent = 'Deep';</script>",
    );
    assert_eq!(t.text, "First\nLast\n");
}
