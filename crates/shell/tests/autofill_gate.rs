//! A saved credential filled on load (before any user interaction) through
//! the real engine and JavaScript: script, submissions, `FormData`,
//! clones, selection, validity, metrics and selectors all see `""`, and
//! synthetic events do not unlock it; changing the field's type or value
//! drops the suggestion; the first press reveals the untouched fields;
//! cross-origin and sandboxed iframes are never filled on load (Chrome's
//! `PasswordValueGatekeeper` and frame rules).
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use lumen_common::autofill::{AutofillCommand, AutofillEvent};
use lumen_common::msg::{
    EngineCommand, EngineEvent, InputEvent, LoadKind, Modifiers, MouseButton, TabId, TabSpawner,
};
use lumen_common::{EngineServices, Point, Size, Url};

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

const PAGE: &str = "<!doctype html><style>input[value=s3cret]{color:rgb(255,0,0)} \
    #p:autofill{outline:1px solid} #u,#p{width:20px}</style>\
    <form id=f action=/done><input id=u name=user>\
    <input id=p name=pass type=password required minlength=3 pattern='s.*'></form>\
    <form id=f2><input name=user><input id=p2 type=password></form>\
    <iframe src='https://other.test/login' style='display:block;width:300px;height:100px'></iframe>\
    <iframe src='https://login.test/frame' sandbox='allow-scripts' \
    style='display:block;width:300px;height:100px'></iframe>\
    <script>document.title='ready'</script>";

const FRAME: &str = "<!doctype html><form><input id=u name=user>\
    <input id=p name=pass type=password></form>";

type Events = Receiver<(TabId, EngineEvent)>;

fn next_until(rx: &Events, mut done: impl FnMut(&EngineEvent) -> bool) -> Vec<EngineEvent> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut seen = Vec::new();
    while Instant::now() < deadline {
        if let Ok((_, e)) = rx.recv_timeout(Duration::from_millis(100)) {
            let stop = done(&e);
            seen.push(e);
            if stop {
                return seen;
            }
        }
    }
    panic!("timed out; saw {seen:?}");
}

fn eval(tx: &std::sync::mpsc::Sender<EngineCommand>, rx: &Events, source: &str) -> String {
    tx.send(EngineCommand::Eval {
        source: source.to_owned(),
    })
    .unwrap();
    let events = next_until(rx, |e| matches!(e, EngineEvent::EvalResult(_)));
    match events.last() {
        Some(EngineEvent::EvalResult(r)) => r.clone().unwrap_or_else(|e| format!("error: {e}")),
        _ => unreachable!(),
    }
}

fn click(tx: &std::sync::mpsc::Sender<EngineCommand>, pos: Point) {
    for event in [
        InputEvent::MouseDown {
            pos,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
        },
        InputEvent::MouseUp {
            pos,
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
        },
    ] {
        tx.send(EngineCommand::Input(event)).unwrap();
    }
}

#[test]
fn credentials_filled_on_load_have_no_script_side_channel() {
    let fetcher = lumen_common::fakes::MapFetcher::new()
        .with("https://login.test/", "text/html", PAGE)
        .with("https://other.test/login", "text/html", FRAME)
        .with("https://login.test/frame", "text/html", FRAME);
    let services = EngineServices {
        fetcher: Arc::new(fetcher),
        html: Arc::new(lumen_html::Html5everParser::new()),
        style: Arc::new(lumen_css::CssEngine::new()),
        text: Arc::new(lumen_text::LumenTextSystem::new()),
        layout: Arc::new(lumen_layout::TaffyLayout::new()),
        display: Arc::new(lumen_paint::Painter::new()),
        images: lumen_shell::isolate::images(env!("CARGO_BIN_EXE_lumen")),
        script: Some(Arc::new(lumen_script::ScriptEngine::new())),
        media: Arc::new(lumen_common::fakes::NoMedia),
        canvas: Arc::new(lumen_common::fakes::NoCanvas),
        visited: Arc::new(Never),
        prefs: Arc::default(),
    };
    let (tx_sink, rx) = std::sync::mpsc::channel();
    let tx = lumen_shell::site_processes::engines(services, env!("CARGO_BIN_EXE_lumen")).spawn(
        TabId(1),
        Arc::new(lumen_common::fakes::ChannelSink(tx_sink)),
    );
    tx.send(EngineCommand::Resize {
        viewport: Size::new(800.0, 600.0),
        scale: 1.0,
    })
    .unwrap();
    tx.send(EngineCommand::Navigate {
        url: Url::parse("https://login.test/").unwrap(),
        kind: LoadKind::Normal,
        post: None,
        initiator: lumen_common::net::Initiator::Browser,
    })
    .unwrap();
    let events = next_until(&rx, |e| matches!(e, EngineEvent::LoadFinished));
    let logins: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            EngineEvent::Autofill(AutofillEvent::LoginForm { origin }) => Some(origin.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        logins,
        ["https://login.test"],
        "the cross-origin and sandboxed frames' login forms are not reported for a fill on load"
    );
    for origin in ["https://login.test", "https://other.test"] {
        tx.send(EngineCommand::Autofill(AutofillCommand::FillLogin {
            origin: origin.into(),
            username: "alice".into(),
            password: "s3cret".into(),
        }))
        .unwrap();
    }
    let probes = eval(
        &tx,
        &rx,
        "(() => { const p = document.getElementById('p'), f = document.getElementById('f'); \
         let sub = null; \
         f.addEventListener('submit', e => { e.preventDefault(); \
           sub = [...new FormData(f)].map(x => x.join('=')).join('&'); }, { once: true }); \
         f.requestSubmit(); const blocked = sub === null; \
         f.noValidate = true; f.requestSubmit(); \
         const v = p.validity; \
         return [p.value, document.getElementById('u').value, \
           [...new FormData(f)].map(x => x.join('=')).join('&'), blocked, sub, \
           p.cloneNode(true).value, p.selectionStart, p.selectionEnd, \
           v.valueMissing, v.tooShort, v.patternMismatch, \
           document.querySelector('input[value]'), getComputedStyle(p).color, \
           p.outerHTML.includes('s3cret'), \
           p.scrollWidth === p.clientWidth, \
           document.getElementById('u').scrollWidth === document.getElementById('u').clientWidth]; })()",
    );
    assert_eq!(
        probes,
        r#"["","","user=&pass=",true,"user=&pass=","",0,0,true,false,false,null,"rgb(0, 0, 0)",false,true,true]"#,
        "value, username, FormData, requestSubmit (blocked by `required`, then without \
         validation: its FormData), clone, selection, \
         validity, [value] selectors, attribute-selector styles, markup, text widths"
    );
    // Selected text, synthetic input and setRangeText.
    let probes = eval(
        &tx,
        &rx,
        "(() => { const p = document.getElementById('p'), p2 = document.getElementById('p2'); \
         const s = getSelection(); s.selectAllChildren(document.body); \
         const text = s.toString(); s.removeAllRanges(); \
         for (const t of ['mousedown', 'mouseup', 'click']) \
           p.dispatchEvent(new MouseEvent(t, { bubbles: true })); \
         p.dispatchEvent(new KeyboardEvent('keydown', { key: 'a', bubbles: true })); \
         p.click(); p.select(); \
         p2.setRangeText('x'); \
         return [text.includes('alice'), document.body.innerText.includes('alice'), \
           p.value, p.selectionEnd, p2.value]; })()",
    );
    assert_eq!(probes, r#"[false,false,"",0,"x"]"#);
    // A script submission sends the empty values.
    tx.send(EngineCommand::Eval {
        source: "document.getElementById('f').submit()".into(),
    })
    .unwrap();
    let events = next_until(&rx, |e| matches!(e, EngineEvent::EvalResult(_)));
    let url = events
        .iter()
        .find_map(|e| match e {
            EngineEvent::OpenUrl { url, .. } => Some(url),
            _ => None,
        })
        .expect("a submission");
    assert_eq!(url.as_str(), "https://login.test/done?user=&pass=");
    // Changing the type drops the suggestion: nothing is revealed later.
    assert_eq!(
        eval(
            &tx,
            &rx,
            "(p => { p.type = 'text'; return p.value; })(document.getElementById('p'))"
        ),
        "\"\""
    );
    // The frames' fields were never filled; their own press reveals nothing.
    for i in 0..2 {
        let frame_rect = eval(
            &tx,
            &rx,
            &format!(
                "(r => r.x + ',' + r.y)(document.querySelectorAll('iframe')[{i}].getBoundingClientRect())"
            ),
        );
        let (fx, fy) = frame_rect
            .trim_matches('"')
            .split_once(',')
            .map(|(x, y)| (x.parse::<f32>().unwrap(), y.parse::<f32>().unwrap()))
            .unwrap();
        click(&tx, Point::new(fx + 250.0, fy + 80.0));
    }
    // The first press in the page reveals the untouched username only.
    click(&tx, Point::new(700.0, 500.0));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        eval(
            &tx,
            &rx,
            "[document.getElementById('u').value, document.getElementById('p').value, \
             document.getElementById('p2').value]"
        ),
        r#"["alice","","x"]"#
    );
    for i in 0..2 {
        assert_eq!(
            eval(
                &tx,
                &rx,
                &format!("@frame {i} document.getElementById('p').value")
            ),
            "\"\"",
            "frame {i}"
        );
    }
    let _ = tx.send(EngineCommand::Shutdown);
}
