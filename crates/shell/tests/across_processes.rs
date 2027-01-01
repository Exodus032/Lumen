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

/// reCAPTCHA, payment forms and players talk to their frames over a port.
#[test]
fn ports_reach_frames_of_other_sites() {
    let frame = "<!doctype html><script>onmessage = e => {
        const [port, extra] = e.ports;
        port.onmessage = m => {
            // (A port in a message of a port goes home again.)
            if (m.ports[0]) m.ports[0].postMessage('back: ' + m.data);
            else port.postMessage(m.data + '!');
        };
        port.postMessage(typeof extra + (e.data.port === port));
    };</script>";
    let web = MapFetcher::new()
        .with(
            "https://a.test/",
            "text/html",
            "<!doctype html><iframe id=f src=https://b.test/></iframe>",
        )
        .with("https://b.test/", "text/html", frame);
    let page = Page::visit_apart(Arc::new(web), "https://a.test/");
    let said = page.run(
        "const c = new MessageChannel(), said = [];
         const next = () => new Promise(r => c.port1.onmessage = e => r(e.data));
         let got = next();
         c.port1.postMessage('early');
         f.contentWindow.postMessage({ port: c.port2 }, 'https://b.test', [c.port2]);
         said.push(await got); got = next(); said.push(await got);
         got = next(); c.port1.postMessage('late'); said.push(await got);
         const d = new MessageChannel();
         const home = new Promise(r => d.port1.onmessage = e => r(e.data));
         c.port1.postMessage('x', [d.port2]);
         said.push(await home);
         return said.join();",
    );
    assert_eq!(said, "undefinedtrue,early!,late!,back: x");
    page.close();
}

/// Dozens of frames in pages with adverts only count a visit.
#[test]
fn frames_with_nothing_in_them_get_no_process() {
    const PIXEL: &[u8] = include_bytes!("fixtures/pixel.gif");
    let html = "<!doctype html><script>let loads = 0</script>\
        <iframe onload=loads++ src=https://empty.test/></iframe>\
        <iframe onload=loads++ src=https://pixel.test/></iframe>\
        <iframe id=f onload=loads++ src=https://page.test/></iframe>";
    let web = MapFetcher::new()
        .with("https://a.test/", "text/html", html)
        .with("https://empty.test/", "text/html", "")
        .with("https://pixel.test/", "image/gif", PIXEL)
        .with("https://page.test/", "text/html", "<p>text");
    let page = Page::visit_apart(Arc::new(web), "https://a.test/");
    let shut = "[...document.querySelectorAll('iframe')].every(f => !f.contentDocument)";
    assert_eq!(page.eval(&format!("[loads, {shut}].join()")), "3,true");
    let of = |sites: Vec<(u32, String)>| {
        let mut sites: Vec<_> = sites.into_iter().map(|(_, pages)| pages).collect();
        sites.sort();
        sites
    };
    let sites = of(page.engines.residents());
    assert_eq!(
        sites,
        [
            "Web(\"https://a.test\"): https://a.test/",
            "Web(\"https://page.test\"): https://page.test/"
        ]
    );
    // One of them goes on to a page that does.
    page.run(
        "const f = document.querySelector('iframe');
         await new Promise(r => { f.onload = r; f.src = 'https://page.test/' }); return 1;",
    );
    assert_eq!(
        of(page.engines.residents())[1],
        "Web(\"https://page.test\"): https://page.test/ https://page.test/"
    );
    page.close();
}

/// Without that a page moves half as often, and dates are American.
#[test]
fn time_is_as_fine_there() {
    let web = MapFetcher::new().with("https://a.test/", "text/html", "<!doctype html>");
    let page = Page::visit_apart(Arc::new(web), "https://a.test/");
    let waited = page.run(
        "const all = []; for (let n = 0; n < 40; n++) {
            const from = performance.now(); await new Promise(r => setTimeout(r, 5));
            all.push(performance.now() - from);
         }
         return all.sort((a, b) => a - b)[10];",
    );
    let waited: f64 = waited.parse().unwrap();
    assert!(waited < 10.0, "{waited} ms instead of 5");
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
