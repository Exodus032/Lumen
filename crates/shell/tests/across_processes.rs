//! What a page's process has the browser do for it: other browsers to talk
//! to, a window for a video. (Without processes for sites the same works in
//! one.)
#![cfg(windows)]

mod support;

use std::cell::Cell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::fakes::MapFetcher;
use lumen_common::forms::SelectedFile;
use lumen_common::msg::{
    EngineCommand, EngineEvent, FileDragPhase, InputEvent, LoadKind, Modifiers, MouseButton,
    PictureInPictureNews, PrintSettings,
};
use lumen_common::net::{Fetcher, Initiator, Request, Response};
use lumen_common::{Point, Url, rtc};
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

/// The window takes no frame for a newer one that has a lower number: a page
/// did not show until it had changed as often as the one before it. (And from
/// a site to a page of the browser's own the site's process was ended.)
#[test]
fn frames_count_on_from_page_to_page() {
    let mut web = MapFetcher::new();
    let pages = [
        "about:newtab",
        "https://a.test/",
        "https://b.test/",
        "about:newtab",
    ];
    for url in pages {
        web = web.with(url, "text/html", "<!doctype html><p id=p>0");
    }
    let page = Page::visit_apart(Arc::new(web), pages[0]);
    let last = Cell::new(0);
    let is_frame = |e: &EngineEvent| {
        let EngineEvent::FrameReady(frame) = e else {
            return false;
        };
        assert!(frame.generation > last.replace(frame.generation));
        true
    };
    for url in pages {
        page.send(EngineCommand::Navigate {
            url: Url::parse(url).unwrap(),
            kind: LoadKind::Normal,
            post: None,
            initiator: Initiator::Browser,
        });
        let before = last.get();
        page.until(|e| !is_frame(e) && matches!(e, EngineEvent::LoadFinished));
        for change in 0..5 {
            page.send(EngineCommand::Eval {
                source: format!("p.textContent = 'change {change}'"),
            });
            page.until(|e| !is_frame(e) && matches!(e, EngineEvent::EvalResult(_)));
        }
        if last.get() == before {
            page.until(is_frame);
        }
    }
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
    let sites = of(page.residents());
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
        of(page.residents())[1],
        "Web(\"https://page.test\"): https://page.test/ https://page.test/"
    );
    page.close();
}

/// The page of a frame goes on to nothing of another site: its process does
/// not say that it shows that.
#[test]
fn frames_go_on_to_nothing_elsewhere() {
    let html = "<!doctype html><script>let loads = 0</script>\
        <iframe onload=loads++ src=https://b.test/></iframe>";
    let leaves = "<script>onmessage = () => location = 'https://empty.test/'</script>";
    let web = MapFetcher::new()
        .with("https://a.test/", "text/html", html)
        .with("https://b.test/", "text/html", leaves)
        .with("https://empty.test/", "text/html", "");
    let page = Page::visit_apart(Arc::new(web), "https://a.test/");
    assert_eq!(page.eval("loads"), "1");
    let gone = page.run(
        "const f = document.querySelector('iframe');
         return await new Promise(r => {
             f.onload = () => r('there'); setTimeout(r, 5000, 'not there');
             frames[0].postMessage(0, '*');
         });",
    );
    assert_eq!(gone, "there");
    let sites = page.residents();
    assert!(
        sites
            .iter()
            .any(|(_, s)| s.contains("empty.test\"): https")),
        "{sites:?}"
    );
    page.close();
}

/// The server of `b.test` takes its time.
struct Slow(MapFetcher);

impl Fetcher for Slow {
    fn fetch(&self, request: &Request) -> lumen_common::Result<Response> {
        if request.url.host_str() == Some("b.test") {
            std::thread::sleep(Duration::from_millis(200));
        }
        self.0.fetch(request)
    }
}

/// What is asked while the tab is on its way to another site, the page there
/// answers: the one that leaves no longer does.
#[test]
fn questions_outlive_a_change_of_processes() {
    let web = MapFetcher::new()
        .with("https://a.test/", "text/html", "<!doctype html>")
        .with("https://b.test/", "text/html", "<!doctype html>");
    let page = Page::visit_apart(Arc::new(Slow(web)), "https://a.test/");
    page.send(EngineCommand::Navigate {
        url: Url::parse("https://b.test/").unwrap(),
        kind: LoadKind::Normal,
        post: None,
        initiator: Initiator::Browser,
    });
    assert_eq!(page.eval("location.host"), "b.test");
    page.close();
}

/// A page that has not loaded yet is loaded again: the end of the first load
/// is not that of the second. (Pages do that themselves when they have set
/// their first cookies.)
#[test]
fn pages_load_again_while_they_load() {
    let html = "<!doctype html><img src=https://b.test/>";
    let web = MapFetcher::new().with("https://a.test/", "text/html", html);
    let page = Page::visit_apart(Arc::new(Slow(web)), "https://a.test/");
    for _ in 0..2 {
        page.send(EngineCommand::Navigate {
            url: Url::parse("https://a.test/").unwrap(),
            kind: LoadKind::Normal,
            post: None,
            initiator: Initiator::Browser,
        });
        page.until(|e| matches!(e, EngineEvent::NavigationCommitted { .. }));
    }
    page.until(|e| matches!(e, EngineEvent::LoadFinished));
    assert_eq!(page.eval("document.images.length"), "1");
    page.close();
}

/// A frame of a frame of a page, each in its process, answers automation.
#[test]
fn frames_in_frames_elsewhere_are_asked() {
    let holds = |site| format!("<!doctype html><iframe src=https://{site}.test/></iframe>");
    let web = MapFetcher::new()
        .with("https://a.test/", "text/html", holds("b"))
        .with("https://b.test/", "text/html", holds("c"))
        .with("https://c.test/", "text/html", "<!doctype html>");
    let page = Page::visit_apart(Arc::new(web), "https://a.test/");
    assert_eq!(page.eval("@frame 0 @frame 0 location.host"), "c.test");
    assert_eq!(page.eval("@frame 0 location.host"), "b.test");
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

/// What is dragged into a frame of another site: text from the page, files.
#[test]
fn drags_go_into_frames_of_other_sites() {
    let html = "<!doctype html><body style='margin:0'>\
        <div id=from draggable=true style='width:100px;height:50px'>x</div>\
        <iframe src=https://b.test/ style='width:200px;height:200px;border:0;display:block'></iframe>\
        <script>const got = []; onmessage = e => got.push(e.data);\
        from.ondragstart = e => e.dataTransfer.setData('text/plain', 'dragged')</script>";
    let frame = "<!doctype html><body style='margin:0;height:900px'><div id=to style='height:60px'></div>\
        <script>to.ondragover = e => e.preventDefault();\
        to.ondrop = async e => { e.preventDefault(); const f = e.dataTransfer.files[0];\
        parent.postMessage(f ? f.name + ':' + await f.text() : e.dataTransfer.getData('text/plain'), '*') }</script>";
    let web = MapFetcher::new()
        .with("https://a.test/", "text/html", html)
        .with("https://b.test/", "text/html", frame);
    let page = Page::visit_apart(Arc::new(web), "https://a.test/");
    let (button, modifiers) = (MouseButton::Left, Modifiers::default());
    let input = |event| page.send(EngineCommand::Input(event));
    let wait = |what: &str| {
        for _ in 0..1000 {
            if page.eval("got.join()") == what {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("{what} did not arrive: {}", page.eval("got.join()"));
    };
    let pos = Point::new(20.0, 20.0);
    input(InputEvent::MouseMove { pos });
    input(InputEvent::MouseDown {
        pos,
        button,
        modifiers,
    });
    for y in [30.0, 60.0, 80.0, 81.0, 82.0] {
        input(InputEvent::MouseMove {
            pos: Point::new(30.0, y),
        });
        std::thread::sleep(Duration::from_millis(50));
    }
    input(InputEvent::MouseUp {
        pos: Point::new(30.0, 82.0),
        button,
        modifiers,
    });
    wait("dragged");

    let file = std::env::temp_dir().join(format!("lumen-drag-{}.txt", std::process::id()));
    std::fs::write(&file, "inside").unwrap();
    let name = file.file_name().unwrap().to_string_lossy().into_owned();
    let files = vec![SelectedFile {
        path: file.clone(),
        data: None,
        name: name.clone(),
        mime: "text/plain".to_owned(),
        size: 6,
        last_modified: 0.0,
        relative_path: String::new(),
    }];
    let pos = Point::new(30.0, 82.0);
    for phase in [
        FileDragPhase::Over,
        FileDragPhase::Over,
        FileDragPhase::Drop,
    ] {
        let files = files.clone();
        page.send(EngineCommand::FileDrag { phase, pos, files });
        std::thread::sleep(Duration::from_millis(50));
    }
    wait(&format!("dragged,{name}:inside"));
    let _ = std::fs::remove_file(&file);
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

/// The page's process writes the file, and never sees what is in the frame.
#[test]
fn printed_pages_have_their_frames() {
    let html = "<!doctype html><p>text</p>\
        <iframe src=https://b.test/ style='width:200px;height:100px;border:0'></iframe>";
    let web = MapFetcher::new()
        .with("https://a.test/", "text/html", html)
        .with(
            "https://b.test/",
            "text/html",
            "<!doctype html><body style='background:rgb(200,10,20)'>",
        );
    let page = Page::visit_apart(Arc::new(web), "https://a.test/");
    page.send(EngineCommand::Print(PrintSettings::new(PrintSettings::A4)));
    let EngineEvent::PrintJob(job) = page.until(|e| matches!(e, EngineEvent::PrintJob(_))) else {
        unreachable!();
    };
    let remote = job.list.remote.clone().expect("a page of another process");
    let file = remote.pdf(&job).expect("a file");
    let row = [200, 10, 20].repeat(150);
    assert!(file.starts_with(b"%PDF"));
    assert!(file.windows(row.len()).any(|bytes| bytes == row));
    page.close();
}
