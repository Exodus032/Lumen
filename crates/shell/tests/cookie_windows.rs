//! Lumen answers cookie windows, through the real pipeline: when it looks,
//! what it presses, when it stops. (Which button refuses is
//! `crates/css/tests/consent.rs`.)
mod support;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use lumen_common::Point;
use lumen_common::msg::{EngineCommand, EngineEvent, InputEvent, Modifiers, MouseButton};
use lumen_common::net::{Fetcher, Request, Response, Tainting};
use lumen_common::permissions::{PermissionName, PermissionStore, Setting};
use lumen_common::prefs::Prefs;
use support::Page;

/// Pages by address.
struct Web(HashMap<&'static str, String>);

impl Fetcher for Web {
    fn fetch(&self, request: &Request) -> lumen_common::Result<Response> {
        let mut plain = request.url.clone();
        plain.set_query(None);
        let body = self.0.get(plain.as_str());
        Ok(Response {
            url: request.url.clone(),
            status: if body.is_some() { 200 } else { 404 },
            headers: vec![("Content-Type".into(), "text/html; charset=utf-8".into())],
            body: body.cloned().unwrap_or_default().into_bytes(),
            tainting: Tainting::Basic,
        })
    }
}

const HOME: &str = "https://shop.test/";
const LONG: Duration = Duration::from_secs(12);
/// So long nothing may happen where nothing should.
const QUIET: Duration = Duration::from_millis(1800);

/// A page whose scripts write down what was pressed (`log`), with `press`
/// for buttons and `bar`, which makes a cookie window.
fn html(body: &str) -> String {
    format!(
        "<!DOCTYPE html><meta charset=utf-8><style>.w{{position:fixed;left:0;right:0;bottom:0;padding:20px;background:#eee}}</style>
         <body><p>Text</p><script>
         const log = []; const gone = e => e.closest('.w').remove();
         const bar = (buttons, id = 'w') => {{ const d = document.createElement('div'); d.className = 'w'; d.id = id;
           d.innerHTML = '<p>We use cookies.</p>' + buttons; document.body.append(d); return d; }};
         const two = '<button onclick=\"log.push(1);gone(this)\">Accept all</button><button id=no onclick=\"log.push(0);gone(this)\">Reject all</button>';
         </script>{body}</body>"
    )
}

fn web(pages: &[(&'static str, String)]) -> Arc<dyn Fetcher> {
    Arc::new(Web(pages.iter().cloned().collect()))
}

fn on() -> Prefs {
    Prefs {
        answer_cookie_windows: true,
        ..Prefs::default()
    }
}

fn visit(body: &str) -> Page {
    let web = web(&[(HOME, html(body))]);
    Page::visit_as(web, HOME, false, on(), PermissionStore::in_memory())
}

fn rejected(event: &EngineEvent) -> bool {
    matches!(event, EngineEvent::CookieWindow(_))
}

fn press(page: &Page, x: f32, y: f32) {
    let (pos, button, modifiers) = (Point::new(x, y), MouseButton::Left, Modifiers::default());
    page.send(EngineCommand::Input(InputEvent::MouseDown {
        pos,
        button,
        modifiers,
    }));
    page.send(EngineCommand::Input(InputEvent::MouseUp {
        pos,
        button,
        modifiers,
    }));
}

#[test]
fn a_window_is_refused_once_and_said_so() {
    // It comes after the load, and again when it was answered.
    let page = visit("<script>setTimeout(() => bar(two), 300);</script>");
    assert!(page.within(LONG, rejected));
    assert_eq!(page.eval("log.join()"), "0");
    page.eval("bar(two); 0");
    assert!(!page.within(QUIET, rejected));
    assert_eq!(page.eval("log.join()"), "0", "once in a visit");
    // The next page of the site belongs to the same visit.
    page.load(&format!("{HOME}?2"));
    assert!(!page.within(QUIET, rejected));
    assert_eq!(page.eval("log.join()"), "");
}

#[test]
fn a_refusal_that_loads_the_page_again_counts() {
    let page = visit(
        "<script>if (!location.search) bar('<button>Accept</button><button onclick=\"location.href=`/?done`\">Reject</button>');</script>",
    );
    assert!(page.within(LONG, |e| matches!(e, EngineEvent::OpenUrl { .. })));
    page.load(&format!("{HOME}?done"));
    assert!(page.within(LONG, rejected));
}

#[test]
fn the_choices_are_opened_turned_off_and_saved() {
    let page = visit(
        "<script>
        const more = () => { gone(document.querySelector('#w button')); bar(
          `<label><input type=checkbox id=n checked disabled> Necessary</label>
           <label><input type=checkbox id=m checked onchange=\"log.push('m' + this.checked)\"> Marketing</label>
           <button role=switch id=l aria-label='Measurement' aria-checked=true onclick=\"this.setAttribute('aria-checked', 'false');log.push('l')\">x</button>
           <button onclick=\"log.push('all')\">Accept all</button>
           <button onclick=\"log.push('save');gone(this)\">Save settings</button>`, 'c'); };
        bar('<button onclick=\"log.push(1)\">Accept all</button><button onclick=\"setTimeout(more, 500)\">Cookie settings</button>');
        </script>",
    );
    assert!(page.within(LONG, rejected));
    assert_eq!(page.eval("log.join()"), "mfalse,l,save");
}

#[test]
fn a_press_that_came_too_early_is_repeated_but_not_for_ever() {
    let page = visit(
        "<script>const w = bar('<button>Accept all</button><button id=no>Reject all</button>'); let n = 0;
         no.addEventListener('click', () => { if (++n === 2) w.remove(); });</script>",
    );
    assert!(page.within(LONG, rejected));
    assert_eq!(page.eval("n"), "2");
    let page = visit(
        "<script>bar('<button>Accept all</button><button id=no>Reject all</button>'); let n = 0;
         no.addEventListener('click', () => n++);</script>",
    );
    assert!(!page.within(Duration::from_secs(9), rejected));
    let n: u32 = page.eval("n").parse().unwrap();
    assert!((1..=3).contains(&n), "{n}");
}

#[test]
fn the_users_press_ends_it() {
    // While a window is being answered.
    let page = visit(
        "<script>bar('<button>Accept all</button><button id=no>Reject all</button>'); let n = 0;
         no.addEventListener('click', () => n++);</script>",
    );
    std::thread::sleep(Duration::from_millis(600));
    press(&page, 300.0, 30.0);
    let before = page.eval("n");
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(page.eval("n"), before);
    // The way to the settings, pressed by the user: they want to see them.
    let page = visit(
        "<button style='position:absolute;left:0;top:0;width:200px;height:60px' onclick='bar(two)'>Cookie settings</button>",
    );
    press(&page, 50.0, 30.0);
    assert!(!page.within(QUIET, rejected));
    assert_eq!(page.eval("document.querySelectorAll('.w').length"), "1");
    // Any other press may bring a window, which is answered.
    let page = visit(
        "<button style='position:absolute;left:0;top:0;width:200px;height:60px' onclick='bar(two)'>News</button>",
    );
    press(&page, 50.0, 30.0);
    assert!(page.within(LONG, rejected));
}

#[test]
fn off_for_all_or_for_the_site() {
    let page = html("<script>bar(two);</script>");
    let pages = [(HOME, page)];
    let off = Page::visit_as(
        web(&pages),
        HOME,
        false,
        Prefs::default(),
        PermissionStore::in_memory(),
    );
    assert!(!off.within(QUIET, rejected));
    let store = PermissionStore::in_memory();
    store.set(
        "https://shop.test",
        PermissionName::CookieWindows,
        Setting::Block,
    );
    let site = Page::visit_as(web(&pages), HOME, false, on(), store);
    assert!(!site.within(QUIET, rejected));
    assert_eq!(site.eval("log.length"), "0");
    let store = PermissionStore::in_memory();
    store.set(
        "https://shop.test",
        PermissionName::CookieWindows,
        Setting::Allow,
    );
    let site = Page::visit_as(web(&pages), HOME, false, Prefs::default(), store);
    assert!(site.within(LONG, rejected), "on for this site alone");
}

#[test]
fn a_window_to_pay_is_left_alone() {
    let page = visit(
        "<script>bar('<p>Oder PUR-Abo für 4,99 € im Monat</p><button onclick=\"log.push(1)\">Akzeptieren</button>\
         <button onclick=\"log.push(2)\">Ablehnen</button><button onclick=\"log.push(3)\">Abonnieren</button>');</script>",
    );
    assert!(!page.within(QUIET, rejected));
    assert_eq!(page.eval("log.join()"), "");
}

#[test]
fn a_window_in_a_shadow_tree() {
    let page = visit(
        "<div id=host></div><script>const root = host.attachShadow({mode: 'closed'});
         root.innerHTML = `<style>div{position:fixed;inset:auto 0 0 0;height:100px}</style>
           <div>We use cookies<button>Accept</button><button id=no><slot></slot>Decline</button></div>`;
         root.querySelector('#no').onclick = () => { log.push('no'); root.innerHTML = ''; };</script>",
    );
    assert!(page.within(LONG, rejected));
    assert_eq!(page.eval("log.join()"), "no");
}

fn framed(apart: bool) -> Page {
    let message = "<!DOCTYPE html><body><p>We and our 200 partners use cookies.</p>
        <button onclick=\"parent.postMessage('yes','*')\">Accept</button>
        <button class=sp_choice_type_13 onclick=\"parent.postMessage('no','*')\">Reject all</button>";
    // (A frame of another site that is no window.)
    let advert = "<!DOCTYPE html><body><p>We use cookies</p><button onclick=\"parent.postMessage('advert','*')\">Reject all</button>";
    let home = html(
        "<iframe src='https://advert.test/' width=300 height=250></iframe><script>
         onmessage = e => { log.push(e.data); if (e.data !== 'advert') document.getElementById('sp_message_container_1').remove(); };
         document.body.insertAdjacentHTML('beforeend', '<div class=w id=sp_message_container_1><iframe src=\"https://cmp.test/\" width=600 height=300></iframe></div>');
         </script>",
    );
    let pages = [
        (HOME, home),
        ("https://cmp.test/", message.to_owned()),
        ("https://advert.test/", advert.to_owned()),
    ];
    Page::visit_as(web(&pages), HOME, apart, on(), PermissionStore::in_memory())
}

#[test]
fn a_window_in_a_frame_of_another_site() {
    let page = framed(false);
    assert!(page.within(LONG, rejected));
    assert_eq!(page.eval("log.join()"), "no");
}

#[cfg(windows)]
#[test]
fn a_window_in_a_frame_of_another_process() {
    let page = framed(true);
    assert!(page.within(LONG, rejected));
    assert_eq!(page.eval("log.join()"), "no");
    assert!(page.residents().len() >= 2);
}

#[test]
fn what_the_page_gets_is_no_gesture() {
    let page = visit(
        "<script>bar('<button>Accept</button><button onclick=\"log.push(event.isTrusted, navigator.userActivation.hasBeenActive, !!window.open(`https://pop.test/`));gone(this)\">Reject</button>');</script>",
    );
    assert!(page.within(LONG, rejected));
    assert_eq!(page.eval("log.join()"), "true,false,false");
}
