//! `<video>` through the real pipeline and decoders. What it shows before it
//! plays: its poster until playback starts or the position moves (gnu.org
//! has one over a film that begins black), without a poster the first frame.
//! And when `autoplay` plays: only on screen, as in Chromium.
#![cfg(windows)]

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use lumen_common::display::{DisplayItem, FrameBufferMut, RasterParams, Rasterizer};
use lumen_common::fakes::MapFetcher;
use lumen_common::media::VideoSurfaceRef;
use lumen_common::msg::{
    EngineCommand, EngineEvent, Frame, InputEvent, LoadKind, Modifiers, MouseButton, TabId,
};
use lumen_common::{EngineServices, Point, Rect, Size, Url};
use lumen_paint::Painter;

/// Its first picture comes 57 ms after its first sound; the upper left
/// quarter is green.
const LATE: &[u8] = include_bytes!("../../media/tests/data/late-video.mp4");
const WEBM: &[u8] = include_bytes!("../../media/tests/data/tiny-vp9-opus.webm");
/// 4:2:2, which no decoder takes, with sound.
const REFUSED: &[u8] = include_bytes!("../../media/tests/data/hevc-422-aac.mp4");
const POSTER: &[u8] = include_bytes!("../../paint/tests/fixtures/red_8x8.jpg");

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

struct Page {
    tx: Sender<EngineCommand>,
    rx: Receiver<(TabId, EngineEvent)>,
    frame: RefCell<Option<Frame>>,
}

impl Page {
    /// A blue page with `<video id=v {attributes}>` in its corner.
    fn open(attributes: &str) -> Page {
        let html = format!(
            "<!doctype html><body style='margin:0;background:blue'>\
             <video id=v muted style='display:block;width:320px;height:240px;object-fit:fill' {attributes}></video>"
        );
        let fetcher = MapFetcher::new()
            .with("https://v.test/", "text/html", html)
            .with("https://v.test/late.mp4", "video/mp4", LATE)
            .with("https://v.test/film.webm", "video/webm", WEBM)
            .with("https://v.test/refused.mp4", "video/mp4", REFUSED)
            .with("https://v.test/poster.jpg", "image/jpeg", POSTER);
        let services = EngineServices {
            fetcher: Arc::new(fetcher),
            html: Arc::new(lumen_html::Html5everParser::new()),
            style: Arc::new(lumen_css::CssEngine::new()),
            text: Arc::new(lumen_text::LumenTextSystem::new()),
            layout: Arc::new(lumen_layout::TaffyLayout::new()),
            display: Arc::new(Painter::new()),
            images: lumen_shell::isolate::images(env!("CARGO_BIN_EXE_lumen")),
            script: Some(Arc::new(lumen_script::ScriptEngine::new())),
            media: Arc::new(lumen_media::MediaEngine::new()),
            canvas: Arc::new(lumen_common::fakes::NoCanvas),
            visited: Arc::new(Never),
            prefs: Arc::default(),
        };
        let (sink, rx) = std::sync::mpsc::channel();
        let tx = lumen_shell::site_processes::engines(services, env!("CARGO_BIN_EXE_lumen"))
            .spawn(TabId(1), Arc::new(lumen_common::fakes::ChannelSink(sink)));
        tx.send(EngineCommand::Resize {
            viewport: Size::new(400.0, 300.0),
            scale: 1.0,
        })
        .unwrap();
        tx.send(EngineCommand::Navigate {
            url: Url::parse("https://v.test/").unwrap(),
            kind: LoadKind::Normal,
            post: None,
            initiator: lumen_common::net::Initiator::Browser,
        })
        .unwrap();
        let page = Page {
            tx,
            rx,
            frame: RefCell::new(None),
        };
        page.until(|e| matches!(e, EngineEvent::LoadFinished));
        page.eval("globalThis.v = document.querySelector('video'); 0");
        page
    }

    /// The first event `done` accepts; keeps the newest frame.
    fn until(&self, done: impl Fn(&EngineEvent) -> bool) -> EngineEvent {
        loop {
            let event = self.rx.recv_timeout(Duration::from_secs(60)).unwrap().1;
            if done(&event) {
                return event;
            }
            // As the shell answers.
            if let EngineEvent::ScrollTo(p) = event {
                self.tx.send(EngineCommand::ScrollPosition(p)).unwrap();
            }
            if let EngineEvent::FrameReady(frame) = event {
                *self.frame.borrow_mut() = Some(frame);
            }
        }
    }

    fn eval(&self, source: &str) -> String {
        self.tx
            .send(EngineCommand::Eval {
                source: source.to_owned(),
            })
            .unwrap();
        match self.until(|e| matches!(e, EngineEvent::EvalResult(_))) {
            EngineEvent::EvalResult(result) => result.unwrap(),
            _ => unreachable!(),
        }
    }

    /// The user clicks beside the film.
    fn click(&self) {
        let (pos, button, modifiers) = (
            Point::new(380.0, 290.0),
            MouseButton::Left,
            Modifiers::default(),
        );
        for event in [
            InputEvent::MouseDown {
                pos,
                button,
                modifiers,
            },
            InputEvent::MouseUp {
                pos,
                button,
                modifiers,
            },
        ] {
            self.tx.send(EngineCommand::Input(event)).unwrap();
        }
    }

    /// Until `done` holds; it sees the page's newest frame.
    fn wait(&self, what: &str, done: impl Fn(&Page) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            self.eval("0");
            if done(self) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "never {what}: {}, pixel {:06x?}",
                self.eval("[v.readyState, v.currentTime, v.error && v.error.message].join()"),
                self.pixel()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn surface(&self) -> Option<VideoSurfaceRef> {
        let frame = self.frame.borrow();
        let items = &frame.as_ref()?.display_list.items;
        items.iter().find_map(|i| match i {
            DisplayItem::Video { surface, .. } => Some(surface.clone()),
            _ => None,
        })
    }

    /// The decoder delivered a picture.
    fn decoded(&self) -> bool {
        // (In a process of its own only its pixels are seen here.)
        let frame = self.frame.borrow();
        let elsewhere = (frame.as_ref()).is_some_and(|f| f.display_list.remote.is_some());
        (elsewhere && self.pixel() != Some(0x00_00_FF))
            || self.surface().is_some_and(|s| s.current_frame().is_some())
    }

    /// What the screen shows inside the video's upper left quarter.
    fn pixel(&self) -> Option<u32> {
        let frame = self.frame.borrow();
        let mut pixels = vec![0u32; 400 * 300];
        Painter::new().rasterize(
            &frame.as_ref()?.display_list,
            &lumen_text::LumenTextSystem::new(),
            &mut FrameBufferMut {
                width: 400,
                height: 300,
                pixels: &mut pixels,
            },
            &RasterParams {
                dest: Rect::new(0.0, 0.0, 400.0, 300.0),
                scroll: Point::ZERO,
                scale: 1.0,
                fixed_offset: Point::ZERO,
            },
        );
        Some(pixels[30 * 400 + 80] & 0xFF_FF_FF)
    }

    /// The poster shows.
    fn poster(&self) -> bool {
        self.pixel().is_some_and(|p| {
            let [_, r, g, b] = p.to_be_bytes();
            r > 200 && g < 60 && b < 60
        })
    }

    /// A picture of the film shows (neither the poster nor the page).
    fn film(&self) -> bool {
        self.decoded() && !self.poster() && self.pixel() != Some(0x00_00_FF)
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        let _ = self.tx.send(EngineCommand::Shutdown);
    }
}

#[test]
fn the_poster_stays_until_playback_whatever_was_loaded() {
    for film in ["late.mp4", "film.webm"] {
        for preload in ["", "preload=metadata", "preload=auto"] {
            let page = Page::open(&format!("src={film} poster=poster.jpg controls {preload}"));
            page.wait("decoded", |p| p.decoded() && p.eval("v.readyState") == "4");
            page.wait("the poster", Page::poster);
            assert!(page.film() != page.poster(), "{film} {preload}");
            page.eval("v.loop = true; v.play(); 0");
            page.wait("the film", Page::film);
            // Pausing does not bring it back.
            page.eval("v.pause(); 0");
            assert!(page.film(), "{film} {preload}");
        }
    }
}

#[test]
fn a_poster_shows_while_nothing_loads_and_goes_with_play() {
    let page = Page::open("src=late.mp4 poster=poster.jpg preload=none");
    page.wait("the poster", Page::poster);
    assert_eq!(page.eval("v.readyState"), "0");
    page.eval("v.loop = true; v.play(); 0");
    page.wait("the film", Page::film);
}

#[test]
fn seeking_before_playback_shows_the_film() {
    for film in ["late.mp4", "film.webm"] {
        let page = Page::open(&format!("src={film} poster=poster.jpg"));
        page.wait("decoded", Page::decoded);
        page.wait("the poster", Page::poster);
        page.eval("v.currentTime = 0.4; 0");
        page.wait("the film", Page::film);
        // Another film starts over.
        page.eval("v.load(); 0");
        page.wait("the poster again", |p| p.decoded() && p.poster());
    }
}

#[test]
fn without_a_poster_the_first_frame_shows() {
    for film in ["late.mp4", "film.webm"] {
        for preload in ["", "preload=metadata", "preload=auto"] {
            let page = Page::open(&format!("src={film} {preload}"));
            page.wait("the film", Page::film);
            assert_eq!(page.eval("v.paused && v.currentTime === 0"), "true");
        }
    }
    let page = Page::open("src=late.mp4 preload=none");
    page.wait("a frame", |p| p.pixel() == Some(0x00_00_FF));
    assert!(!page.decoded());
}

/// Chromium's `paused` and events for the same page (muted, no gesture).
#[test]
fn muted_autoplay_plays_only_on_screen() {
    let page = Page::open("src=late.mp4");
    page.eval(
        "const log = [];
         window.films = {};
         const add = (name, top, attributes) => {
           const d = document.createElement('div');
           d.style.cssText = `position:absolute;left:0;top:${top}px`;
           d.innerHTML = `<video ${attributes} loop src=late.mp4 style='width:300px;height:100px;display:block'></video>`;
           films[name] = d.firstChild;
           for (const e of ['play', 'pause']) d.firstChild.addEventListener(e, () => log.push(name + ' ' + e));
           document.body.append(d);
         };
         add('end', 6000, '');
         add('top', 0, 'autoplay muted');
         add('below', 3000, 'autoplay muted');
         add('script', 3100, 'muted');
         films.script.play();
         window.state = () => ['top', 'below', 'script'].map(n => films[n].paused ? '-' : n).join() + ' ' + log.splice(0).sort().join();
         window.playing = names => ['top', 'below', 'script'].filter(n => !films[n].paused).join() === names;
         0",
    );
    let shows = |names: &str, what: &str, log: &str| {
        page.wait(what, |p| {
            p.eval(&format!("playing('{names}')")) == "true"
                && p.eval("Object.values(films).every(f => f.readyState === 4)") == "true"
        });
        assert_eq!(
            page.eval("state().split(' ').slice(1).join(' ')")
                .trim_matches('"'),
            log
        );
    };
    shows("top,script", "started", "script play,top play");
    page.eval("scrollTo(0, 3000); 0");
    shows("below,script", "scrolled", "below play,top pause");
    page.eval("scrollTo(0, 0); 0");
    shows("top,script", "back", "below pause,top play");
    // What script decides stays.
    page.eval("films.top.pause(); films.below.play(); scrollTo(0, 3000); 0");
    shows("below,script", "scripted", "below play,top pause");
    page.eval("scrollTo(0, 0); 0");
    page.eval("films.end.muted = true; films.end.play(); 0");
    page.wait("the last one", |p| p.eval("films.end.paused") == "false");
    shows("below,script", "unmanaged", "end play");
    page.eval("films.top.play(); films.top.style.display = 'none'; 0");
    page.wait("hidden", |p| p.eval("films.top.offsetHeight") == "0");
    shows("top,below,script", "unmanaged and hidden", "top play");
}

/// Chromium again: what the user did does not make silent films play that
/// nobody sees (cnn.com after its cookie window), and a film that could start
/// only because it was silent stops when script gives it a voice.
#[test]
fn a_voice_ends_what_silence_allowed() {
    let setup = "window.films = {}; window.states = {};
         for (const [name, top, attributes] of [['top', 0, 'autoplay muted'], ['below', 3000, 'autoplay muted'], ['loud', 3100, 'autoplay'], ['quiet', 0, 'autoplay']]) {
           const d = document.createElement('div');
           d.style.cssText = `position:absolute;left:0;top:${top}px`;
           d.innerHTML = `<video ${attributes} loop src=late.mp4 style='width:300px;height:100px;display:block'></video>`;
           const v = films[name] = d.firstChild;
           if (name === 'quiet') v.volume = 0;
           v.addEventListener('canplay', () => { states[name] ??= v.readyState; });
           v.addEventListener('play', () => { if (v.readyState !== 4) states[name] = 'early'; });
           document.body.append(d);
         }
         window.playing = () => Object.keys(films).filter(n => !films[n].paused).join(); 0";
    let plays = |page: &Page, what: &str, names: &str| {
        page.wait(what, |p| {
            p.eval("Object.values(films).every(f => f.readyState === 4)") == "true"
                && p.eval("playing()").trim_matches('"') == names
        });
    };

    let page = Page::open("src=late.mp4");
    page.eval(setup);
    plays(&page, "silent", "top,quiet");
    assert_eq!(page.eval("Object.values(states).join('')"), "\"4444\"");
    page.eval("films.top.muted = false; films.quiet.volume = 1; 0");
    plays(&page, "refused a voice", "");

    let page = Page::open("src=late.mp4");
    page.click();
    page.eval(setup);
    plays(&page, "after a click", "top,loud,quiet");
    page.eval("films.top.muted = false; scrollTo(0, 3000); 0");
    // (The one with a voice goes on out of sight.)
    plays(&page, "scrolled", "top,below,loud");
}

#[test]
fn a_poster_stays_over_a_film_that_does_not_decode() {
    let page = Page::open("src=refused.mp4 poster=poster.jpg");
    page.eval("globalThis.r = ''; v.play().catch(e => r = e.name); 0");
    page.wait("refused", |p| p.eval("v.error && v.error.code") == "4");
    page.wait("rejected", |p| p.eval("r").contains("NotSupportedError"));
    page.wait("the poster", Page::poster);
    assert_eq!(page.eval("v.readyState + v.videoWidth"), "0");

    // Another source is taken instead.
    page.eval(
        "v.removeAttribute('src');
         for (const src of ['refused.mp4', 'late.mp4']) {
           const s = document.createElement('source');
           s.src = src;
           v.append(s);
         }
         v.loop = true; v.load(); v.play(); 0",
    );
    page.wait("the film", Page::film);
    assert!(page.eval("v.currentSrc").contains("late.mp4"));
}
