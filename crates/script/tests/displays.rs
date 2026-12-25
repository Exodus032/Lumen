//! `getDisplayMedia()` over the fake displays of `lumen_media`: what the page
//! may ask, what the shell is told, and what tracks of a display say and do.
//! The messages are Chromium's (159, measured with requests it refuses).

mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::EngineServices;
use lumen_common::display_capture::{Focus, Grant, Options, Refusal, Request, Surface};
use lumen_common::dom::NodeId;
use lumen_common::fakes::MapFetcher;
use lumen_common::geom::Point;
use lumen_common::msg::{EngineEvent, Modifiers, MouseButton};
use lumen_common::permissions::PermissionStore;
use lumen_common::script::{DomEvent, EventDetail, EventTarget, MouseDetail, ScriptService as _};
use lumen_common::tracks::TrackSource;
use lumen_media::capture::{display, fake};
use lumen_script::ScriptEngine;
use support::*;

struct Page(Fixture);

fn page() -> Page {
    let engine = ScriptEngine::new().with_permissions(PermissionStore::in_memory());
    let mut f = fixture_with(&engine, doc(), MapFetcher::new());
    let canvas = f.canvas.clone();
    let services = EngineServices {
        media: Arc::new(lumen_media::MediaEngine::new()),
        canvas: canvas.clone(),
        ..services(f.style.clone(), f.fetcher.clone())
    };
    f.host.borrow_mut().canvas = Some(canvas);
    f.host.borrow_mut().prompts = true;
    f.ctx = engine.create_context(f.host.clone(), &services);
    f.services = services;
    f.run(
        "globalThis.md = navigator.mediaDevices;\n\
         globalThis.ask = o => { globalThis.out = undefined; md.getDisplayMedia(o).then(s => { globalThis.s = s; [globalThis.v] = s.getVideoTracks(); out = 'ok'; }, e => { out = e.name + ': ' + e.message; }); };",
    );
    Page(f)
}

impl Page {
    fn wait(&mut self, expr: &str) {
        let until = Instant::now() + Duration::from_secs(60);
        while self.0.eval(expr) != "true" {
            assert!(
                Instant::now() < until,
                "never: {expr}; {:?}",
                self.0.errors()
            );
            // (A page may only log so much: ask seldom.)
            for _ in 0..10 {
                self.0.ctx.run_pending(Instant::now());
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    fn click(&mut self) {
        let press = DomEvent {
            event_type: "mousedown",
            bubbles: true,
            cancelable: true,
            detail: EventDetail::Mouse(MouseDetail {
                pos: Point::new(1.0, 1.0),
                button: MouseButton::Left,
                buttons: 1,
                modifiers: Modifiers::default(),
                related: None,
                click_count: 1,
                movement: Point::ZERO,
            }),
        };
        let page = EventTarget::Node(NodeId::ROOT);
        self.0.ctx.dispatch_event(page, &press);
    }

    fn out(&mut self) -> String {
        self.wait("globalThis.out !== undefined");
        self.0.eval("out")
    }

    /// Ask with a gesture; what the shell hears.
    fn request(&mut self, options: &str) -> Request {
        self.click();
        self.0.run(&format!("ask({options})"));
        let mut events = std::mem::take(&mut self.0.host.borrow_mut().events);
        let at = events
            .iter()
            .position(|e| matches!(e, EngineEvent::DisplayCapture(_)))
            .expect("the shell is asked");
        match events.remove(at) {
            EngineEvent::DisplayCapture(request) => request,
            _ => unreachable!(),
        }
    }

    /// Share fake display `id` and wait for the stream.
    fn share(&mut self, options: &str, id: usize) -> Arc<TrackSource> {
        let request = self.request(options);
        let target = &fake::displays()[id];
        let video = display::feed({
            let id = target.id;
            move |_| fake::display(id)
        })
        .unwrap();
        let audio = request.options.system_audio;
        request.answer.give(Ok(Grant {
            video: Arc::clone(&video),
            audio: audio.then(|| fake::system_audio().unwrap()),
            surface: target.surface,
            focus: None,
        }));
        assert_eq!(self.out(), "ok");
        video
    }
}

#[test]
fn wrong_requests_fail_like_in_chromium() {
    let mut p = page();
    const API: &str = "Failed to execute 'getDisplayMedia' on 'MediaDevices': ";
    let choice = |name: &str, kind: &str| {
        format!(
            "TypeError: {API}Failed to read the '{name}' property from 'DisplayMediaStreamOptions': The provided value 'foo' is not a valid enum value of type {kind}."
        )
    };
    let include = "DisplayMediaIncludeOrExclude";
    let plain = |why: &str| format!("TypeError: {API}{why}");
    for (options, wanted) in [
        (
            "{ video: false }",
            plain("either audio or video must be requested"),
        ),
        (
            "{ video: false, audio: true }",
            "NotSupportedError: Not supported".into(),
        ),
        (
            "{ video: { width: { min: 5 } } }",
            plain("min constraints are not supported"),
        ),
        (
            "{ video: { width: { max: 1, min: 3 } } }",
            plain("min constraints are not supported"),
        ),
        (
            "{ video: { displaySurface: { exact: 'window' } } }",
            plain("exact constraints are not supported"),
        ),
        (
            "{ audio: { echoCancellation: { exact: true } } }",
            plain("exact constraints are not supported"),
        ),
        (
            "{ video: { advanced: [{ width: 5 }] } }",
            plain("Advanced constraints are not supported"),
        ),
        (
            "{ video: { width: { min: 5 } }, selfBrowserSurface: 'foo' }",
            choice("selfBrowserSurface", include),
        ),
        (
            "{ surfaceSwitching: 'foo' }",
            choice("surfaceSwitching", include),
        ),
        ("{ systemAudio: 'foo' }", choice("systemAudio", include)),
        (
            "{ monitorTypeSurfaces: 'foo' }",
            choice("monitorTypeSurfaces", include),
        ),
        (
            "{ windowAudio: 'foo' }",
            choice("windowAudio", "DisplayMediaSystemWindowOrExclude"),
        ),
        (
            "5",
            plain("The provided value is not of type 'DisplayMediaStreamOptions'."),
        ),
        (
            "{ controller: {} }",
            plain(
                "Failed to read the 'controller' property from 'DisplayMediaStreamOptions': Failed to convert value to 'CaptureController'.",
            ),
        ),
        (
            "{ preferCurrentTab: true, selfBrowserSurface: 'exclude' }",
            plain("Self-contradictory configuration (selfBrowserSurface and preferCurrentTab)."),
        ),
    ] {
        p.0.run(&format!("ask({options})"));
        assert_eq!(p.out(), wanted, "{options}");
    }
    // A good one needs the user.
    p.0.run("ask({ video: true })");
    assert_eq!(
        p.out(),
        format!(
            "InvalidStateError: {API}getDisplayMedia() requires transient activation (user gesture)."
        )
    );
    let host = p.0.host.borrow();
    let asked = |e: &EngineEvent| matches!(e, EngineEvent::DisplayCapture(_));
    assert!(!host.events.iter().any(asked), "the user was bothered");
}

#[test]
fn the_shell_learns_the_wishes_and_the_page_its_refusal() {
    let mut p = page();
    let request = p.request("undefined");
    assert_eq!(request.origin, "https://example.com");
    assert_eq!(
        request.options,
        Options {
            monitors: true,
            ..Options::default()
        }
    );
    request.answer.give(Err(Refusal::Denied));
    assert_eq!(p.out(), "NotAllowedError: Permission denied by user");
    let request = p.request(
        "{ audio: true, video: { displaySurface: 'window' }, selfBrowserSurface: 'include', surfaceSwitching: 'include', monitorTypeSurfaces: 'exclude', systemAudio: 'exclude' }",
    );
    assert_eq!(
        request.options,
        Options {
            audio: true,
            prefer: Some(Surface::Window),
            offer_self: true,
            switching: true,
            ..Options::default()
        }
    );
    request.answer.give(Err(Refusal::Failed));
    assert_eq!(p.out(), "NotReadableError: Could not start video source");
    // Nobody answers: the tab closed, or the picker.
    drop(p.request("{ preferCurrentTab: true }"));
    assert_eq!(p.out(), "NotAllowedError: Permission denied by user");
}

#[test]
fn a_track_of_a_screen_describes_it_and_follows_constraints() {
    let mut p = page();
    let source = p.share("{ video: true, audio: true }", 1);
    let settings = "JSON.stringify(Object.fromEntries(Object.entries(v.getSettings()).filter(([k]) => k !== 'deviceId')))";
    assert_eq!(
        p.0.eval(settings),
        r#"{"aspectRatio":1.7777777777777777,"cursor":"motion","displaySurface":"monitor","frameRate":30,"height":1080,"logicalSurface":true,"resizeMode":"none","width":1920}"#
    );
    assert_eq!(
        p.0.eval("[/^screen:\\d+:0$/.test(v.label), v.getSettings().deviceId === v.label, v.kind, s.getAudioTracks()[0].label, String(v)].join()"),
        "true,true,video,System Audio,[object MediaStreamTrack]"
    );
    // A size bounds the picture and keeps its shape.
    p.0.run("globalThis.r = undefined; v.applyConstraints({ width: 1280, height: 1280, frameRate: { max: 10 } }).then(() => { r = 'ok'; });");
    p.wait("globalThis.r === 'ok'");
    assert_eq!(
        p.0.eval("(({ width, height, frameRate, resizeMode }) => [width, height, frameRate, resizeMode].join())(v.getSettings())"),
        "1280,720,10,crop-and-scale"
    );
    p.0.run("globalThis.r = undefined; v.applyConstraints({ width: { min: 5000 } }).catch(e => { r = e.name + ' ' + e.constraint; });");
    p.wait("globalThis.r === 'OverconstrainedError width'");
    // Pictures come in the size asked for; the hint reaches encoders.
    p.0.run(
        "globalThis.e = document.createElement('video'); e.muted = true; e.srcObject = s; e.play(); v.contentHint = 'motion'; globalThis.c = v.clone();",
    );
    p.wait("e.videoWidth === 1280 && e.videoHeight === 720");
    assert!(source.demand().is_some_and(|d| d.fit && d.max_rate == 10.0));
    // The user stops it: the page hears so, from the clone too.
    p.0.run("globalThis.ends = 0; v.onended = c.onended = () => { ends++; };");
    source.end();
    p.wait("ends === 2 && v.readyState === 'ended' && s.getAudioTracks()[0].readyState === 'live'");
}

#[test]
fn a_window_that_closes_ends_its_track_and_a_stopped_one_is_let_go() {
    let mut p = page();
    let source = p.share("{ video: { height: 180 } }", 3);
    p.0.run(
        "globalThis.over = false; v.onended = () => { over = true; }; globalThis.e = document.createElement('video'); e.muted = true; e.srcObject = s; e.play();",
    );
    p.wait("e.videoHeight === 180");
    p.wait("over && !s.active");
    assert!(source.ended());
    let source = p.share("{ video: true }", 2);
    assert_eq!(p.0.eval("v.getSettings().displaySurface"), "window");
    p.0.run("v.onended = () => { over = 'never'; }; v.stop();");
    assert!(!source.in_use());
    // A page that goes away lets go too.
    let source = p.share("{ video: true }", 0);
    assert!(source.in_use());
    drop(p);
    assert!(!source.in_use());
}

#[test]
fn the_page_decides_once_whether_a_shared_tab_comes_to_the_front() {
    let mut p = page();
    let shown = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let share = |p: &mut Page, options: &str| {
        let request = p.request(options);
        let count = Arc::clone(&shown);
        request.answer.give(Ok(Grant {
            video: display::feed(|_| fake::display(1)).unwrap(),
            audio: None,
            surface: Surface::Browser,
            focus: Some(Focus(Arc::new(move || {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }))),
        }));
        assert_eq!(p.out(), "ok");
        p.0.run("globalThis.t = 0; setTimeout(() => { t = 1; }, 1);");
        p.wait("t === 1");
        shown.load(std::sync::atomic::Ordering::SeqCst)
    };
    assert_eq!(share(&mut p, "{}"), 1, "by default");
    p.0.run("globalThis.k = new CaptureController(); k.setFocusBehavior('no-focus-change');");
    assert_eq!(share(&mut p, "{ controller: k }"), 1);
    assert!(
        p.0.eval("v.label")
            .starts_with("web-contents-media-stream://")
    );
    assert_eq!(
        p.0.eval("(() => { try { k.setFocusBehavior('focus-captured-surface'); } catch (e) { return e.name; } })()"),
        "InvalidStateError"
    );
    p.click();
    p.0.run("ask({ controller: k })");
    assert!(p.out().starts_with("InvalidStateError"), "one share each");
}
