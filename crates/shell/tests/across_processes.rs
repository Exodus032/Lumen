//! What a page's process has the browser do for it: other browsers to talk
//! to, a window for a video. (Without processes for sites the same works in
//! one.)
#![cfg(windows)]

mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::fakes::MapFetcher;
use lumen_common::msg::{
    EngineCommand, EngineEvent, InputEvent, Modifiers, MouseButton, PictureInPictureNews,
};
use lumen_common::{Point, rtc};
use support::Page;

#[test]
fn pages_talk_to_each_other_over_the_browsers_network() {
    let page = Page::open("<!doctype html><title>calls</title>");
    let said = page.run(
        "const a = window.a = new RTCPeerConnection(), b = window.b = new RTCPeerConnection();
         a.onicecandidate = e => e.candidate && b.addIceCandidate(e.candidate);
         b.onicecandidate = e => e.candidate && a.addIceCandidate(e.candidate);
         const names = []; a.addEventListener('icecandidate', e => e.candidate && names.push(e.candidate.address));
         const channel = a.createDataChannel('c');
         const answer = new Promise(r => channel.onmessage = e => r(e.data));
         b.ondatachannel = e => e.channel.onmessage = m => e.channel.send(m.data.toUpperCase());
         await a.setLocalDescription(); await b.setRemoteDescription(a.localDescription);
         await b.setLocalDescription(); await a.setRemoteDescription(b.localDescription);
         await new Promise(r => channel.onopen = r); channel.send('hello');
         return [await answer, names.every(n => n.endsWith('.local'))].join();",
    );
    assert_eq!(said, "HELLO,true");
    let until = Instant::now() + Duration::from_secs(20);
    let used = |on: bool| {
        while rtc::in_use(lumen_common::msg::TabId(1)) != on {
            assert!(Instant::now() < until, "the tab is in use: {on}");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    used(true);
    page.eval("a.close(); b.close(); 0");
    used(false);
    page.close();
}

#[test]
fn a_video_has_a_window_of_its_own() {
    const FILM: &[u8] = include_bytes!("../../media/tests/data/tiny-vp9-opus.webm");
    let html = "<!doctype html><body style='margin:0'>\
        <video id=v muted loop src=/film.webm style='width:320px;height:240px'></video>\
        <script>const said = [];\
        for (const t of ['enterpictureinpicture', 'leavepictureinpicture']) v.addEventListener(t, () => said.push(t.slice(0, 5)));\
        onclick = () => v.requestPictureInPicture().then(w => said.push(w.width), e => said.push(e.name));</script>";
    let web = MapFetcher::new()
        .with("https://v.test/", "text/html", html)
        .with("https://v.test/film.webm", "video/webm", FILM);
    let media = Arc::new(lumen_media::MediaEngine::new());
    let page = Page::watch(Arc::new(web), media, "https://v.test/");
    page.run("await v.play(); return 1;");
    let (pos, button) = (Point::new(20.0, 280.0), MouseButton::Left);
    let modifiers = Modifiers::default();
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
    let EngineEvent::PictureInPicture(Some(film)) =
        page.until(|e| matches!(e, EngineEvent::PictureInPicture(Some(_))))
    else {
        unreachable!();
    };
    let surface = film.surface;
    let news = |news| page.send(EngineCommand::PictureInPicture(news));
    news(PictureInPictureNews::Shown {
        width: 300,
        height: 200,
    });
    surface.shown_at(300, 200);
    let until = |what: &str, done: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    until("a picture", &|| surface.current_frame().is_some());
    assert_eq!(film.size, surface.video_size().unwrap());
    let first = surface.serial();
    until("the next", &|| surface.serial() > first + 2);
    assert!(surface.is_away() && !surface.controls().paused);
    news(PictureInPictureNews::TogglePlay);
    until("paused", &|| surface.controls().paused);
    news(PictureInPictureNews::Closed { pause: false });
    until("back in the page", &|| !surface.is_away());
    let said = page.run(
        "while (said.length < 3) await new Promise(r => setTimeout(r, 5)); return said.join();",
    );
    assert_eq!(said, "enter,300,leave");
    page.close();
}
