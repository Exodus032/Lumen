//! Dark pages through the real pipeline: what a light page looks like when it
//! is to be dark, pixel by pixel, and that the page cannot tell.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use lumen_common::display::{DisplayItem, DisplayList, FrameBufferMut, RasterParams, Rasterizer};
use lumen_common::fakes::MapFetcher;
use lumen_common::geom::{Point, Rect};
use lumen_common::msg::{EngineCommand, EngineEvent, LoadKind, PrintSettings};
use lumen_common::prefs::Prefs;
use lumen_common::style::{Color, ColorScheme};
use support::Page;

/// Everything on its way has arrived: the next frame is a new one.
fn settle(page: &Page) {
    page.run("await new Promise(r => setTimeout(r, 300)); return 1");
}

fn set_dark(page: &Page, dark_pages: bool) {
    settle(page);
    page.prefs.set(Prefs {
        dark_pages,
        ..page.prefs.get()
    });
    page.prefs_changed();
    page.send(EngineCommand::SetColorScheme(ColorScheme::Light));
}

/// The list of the next frame that shows the page after `set_dark`.
fn next_list(page: &Page) -> Arc<DisplayList> {
    match page.until(|e| matches!(e, EngineEvent::FrameReady(_))) {
        EngineEvent::FrameReady(frame) => frame.display_list,
        _ => unreachable!(),
    }
}

struct Shot {
    width: u32,
    pixels: Vec<u32>,
}

impl Shot {
    fn of(list: &DisplayList) -> Shot {
        let (width, height) = (1280, 724);
        let mut pixels = vec![0; (width * height) as usize];
        let params = RasterParams {
            dest: Rect::new(0.0, 0.0, width as f32, height as f32),
            scroll: Point::ZERO,
            scale: 1.0,
            fixed_offset: Point::ZERO,
        };
        let mut target = FrameBufferMut {
            width,
            height,
            pixels: &mut pixels,
        };
        let text = lumen_text::LumenTextSystem::new();
        lumen_paint::Painter::new().rasterize(list, &text, &mut target, &params);
        Shot { width, pixels }
    }

    fn at(&self, x: u32, y: u32) -> [i32; 3] {
        let p = self.pixels[(y * self.width + x) as usize];
        [16, 8, 0].map(|s| (p >> s & 255) as i32)
    }

    /// The pixel in the box that differs most from `ground`.
    fn ink(&self, [x, y, w, h]: [u32; 4], ground: [i32; 3]) -> [i32; 3] {
        let all = (y..y + h).flat_map(|y| (x..x + w).map(move |x| self.at(x, y)));
        all.max_by_key(|c| {
            c.iter()
                .zip(ground)
                .map(|(a, b)| (a - b).pow(2))
                .sum::<i32>()
        })
        .unwrap()
    }
}

fn luminance(c: [i32; 3]) -> f32 {
    let [r, g, b] = c.map(|v| v as u8);
    lumen_common::dark::luminance(Color::rgb(r, g, b))
}

fn contrast(a: [i32; 3], b: [i32; 3]) -> f32 {
    let (a, b) = (luminance(a) + 0.05, luminance(b) + 0.05);
    a.max(b) / a.min(b)
}

/// `body` on a page of boxes placed by hand: before and after.
fn both(body: &str) -> (Shot, Shot) {
    let page = Page::open(&format!(
        "<!doctype html><style>body{{margin:0;font:bold 40px/40px Arial}}\
         body>*{{position:absolute;box-sizing:border-box}}</style>{body}"
    ));
    settle(&page);
    page.send(EngineCommand::SetColorScheme(ColorScheme::Light));
    let before = Shot::of(&next_list(&page));
    set_dark(&page, true);
    let after = Shot::of(&next_list(&page));
    page.close();
    (before, after)
}

const PAGE: [i32; 3] = [0x20; 3];
const WHITE: [i32; 3] = [255; 3];

#[test]
fn surfaces() {
    let (before, after) = both(
        "<div style='left:0;top:100px;width:600px;height:200px;background:#f4f4f4'></div>\
         <div style='left:50px;top:120px;width:400px;height:150px;background:#fff'></div>\
         <div style='left:0;top:400px;width:1280px;height:200px;background:#111'></div>\
         <div style='left:50px;top:420px;width:400px;height:150px;background:#fff'></div>\
         <div style='left:800px;top:100px;width:200px;height:50px;background:#000'></div>\
         <div style='left:800px;top:200px;width:200px;height:50px;background:#0a58ca'></div>\
         <div style='left:0;top:650px;width:1280px;height:60px;background:linear-gradient(#fff,#e8e8ff)'></div>",
    );
    assert_eq!((before.at(1200, 50), after.at(1200, 50)), (WHITE, PAGE));
    // The card was the lighter one and still is.
    let (around, card) = (after.at(10, 110), after.at(100, 200));
    assert!(luminance(around) < luminance(card), "{around:?} {card:?}");
    assert!(luminance(card) < 0.02);
    // A dark area stays, the card on it is turned.
    assert_eq!(after.at(1000, 500), [0x11; 3]);
    assert_eq!(after.at(100, 500), PAGE);
    // A black button is light now, a colored one is what it was.
    assert!(luminance(after.at(900, 120)) > 0.9);
    assert_eq!(after.at(900, 220), before.at(900, 220));
    assert!(luminance(after.at(600, 700)) < 0.05);
    assert!(contrast(after.at(600, 651), PAGE) < 1.02);
}

/// Glyphs, decorations, strokes and shadows on every kind of ground.
#[test]
fn text() {
    let line = |x: u32, y: u32, style: &str| {
        format!("<div style='left:{x}px;top:{y}px;width:200px;height:50px;{style}'>HHHH</div>")
    };
    let body = [
        line(0, 0, "color:#000"),
        line(0, 60, "color:#767676"),
        line(0, 120, "color:#00c"),
        line(0, 180, "background:#000;color:#fff"),
        line(0, 240, "background:#0a58ca;color:#fff"),
        line(0, 300, "background:#ffd814;color:#111"),
        line(0, 360, "background:#fff3cd;color:#664d03"),
        line(0, 420, "color:#a00;text-decoration:underline"),
        line(
            0,
            480,
            "color:transparent;background:linear-gradient(90deg,#000,#206);-webkit-background-clip:text",
        ),
        "<div style='left:400px;top:0;width:800px;height:400px;background:#222;color:#fff'>HHHH</div>".into(),
    ]
    .concat();
    let (before, after) = both(&body);
    let mut boxes: Vec<[u32; 4]> = (0..9).map(|i| [4, i * 60 + 2, 90, 34]).collect();
    boxes.push([404, 2, 90, 34]);
    for b in boxes {
        // (Left of the first stem.)
        let (x, y) = (b[0] - 3, b[1] + 10);
        let was = contrast(before.ink(b, before.at(x, y)), before.at(x, y));
        let is = contrast(after.ink(b, after.at(x, y)), after.at(x, y));
        assert!(was >= 4.5, "{b:?}: {was}");
        assert!(is >= 4.4, "{b:?}: {was} became {is}");
    }
    // The link is still blue.
    let [r, _, b] = after.ink([4, 122, 90, 34], PAGE);
    assert!(b > r + 40, "{r} {b}");
}

#[test]
fn lines_and_shadows() {
    let (before, after) = both(
        "<div style='left:10px;top:10px;width:200px;height:100px;border:4px solid #000'></div>\
         <div style='left:10px;top:150px;width:200px;height:100px;border:4px solid #ddd'></div>\
         <div style='left:10px;top:300px;width:200px;height:4px;background:#333'></div>\
         <div style='left:300px;top:50px;width:200px;height:100px;background:#fff;box-shadow:0 0 0 4px #888'></div>\
         <div style='left:300px;top:300px;width:200px;height:100px;background:#0a58ca;border:4px solid #0a58ca'></div>\
         <div style='left:600px;top:300px;width:200px;height:100px;background:#fff;box-shadow:0 0 20px 10px #fff'></div>",
    );
    let line = |x, y| {
        (
            contrast(before.at(x, y), WHITE),
            contrast(after.at(x, y), PAGE),
        )
    };
    for (x, y) in [(12, 50), (12, 200), (100, 302), (298, 100)] {
        let (was, is) = line(x, y);
        // (Nothing is lighter than white.)
        assert!(is >= was.min(15.0) * 0.95, "{x} {y}: {was} became {is}");
    }
    assert!(line(12, 200).1 < 2.0, "a quiet line stays one");
    assert_eq!(
        after.at(302, 350),
        after.at(400, 350),
        "button and its edge"
    );
    assert_eq!(after.at(595, 350), PAGE, "no glow");
}

/// A canvas filled with `color`, as the address of a PNG file.
const PNG: &str = "const png=(f,w=64,h=64)=>{const c=document.createElement('canvas');\
    c.width=w;c.height=h;f(c.getContext('2d'));return c.toDataURL()};";

#[test]
fn pictures() {
    let page = Page::open(&format!(
        "<!doctype html><style>body{{margin:0;font:bold 40px/40px Arial}}\
         body>*{{position:absolute}}</style>\
         <svg style='left:0;top:0' width=64 height=64><circle cx=32 cy=32 r=20 /></svg>\
         <svg style='left:0;top:100px' width=64 height=64><circle cx=32 cy=32 r=20 fill='#e22' /></svg>\
         <img id=icon style='left:0;top:200px'>\
         <img id=photo style='left:100px;top:0;width:300px;height:200px'>\
         <div style='left:110px;top:10px;color:#fff'>HHHH</div>\
         <div id=hero style='left:500px;top:0;width:300px;height:200px;color:#111'>HHHH</div>\
         <canvas id=c style='left:900px;top:0' width=100 height=100></canvas>\
         <div style='left:0;top:300px;width:64px;height:64px;background:#000;\
         -webkit-mask:linear-gradient(#000,#000)'></div>\
         <div style='left:500px;top:300px;width:100px;height:50px;background:#111'>\
         <svg width=40 height=40 fill='#fff'><rect width=40 height=40 /></svg></div>\
         <img id=black style='left:0;top:400px;filter:brightness(0)'>\
         <img id=orange style='left:100px;top:400px;\
         filter:invert(57%) sepia(33%) saturate(6194%) hue-rotate(333deg) brightness(100%) contrast(90%)'>\
         <script>{PNG}\
         icon.src=orange.src=png(c=>{{c.fillRect(16,16,32,32)}});\
         black.src=png(c=>{{c.fillStyle='#36c';c.fillRect(16,16,32,32)}});\
         photo.src=png(c=>{{c.fillStyle='#345';c.fillRect(0,0,64,64)}});\
         hero.style.backgroundImage=`url(${{png(c=>{{c.fillStyle='#eda';c.fillRect(0,0,300,200)}},300,200)}})`;\
         const x=c.getContext('2d');x.fillStyle='#fff';x.fillRect(0,0,100,100);x.fillStyle='#000';x.fillRect(20,20,20,20);\
         </script>"
    ));
    let loaded = "[icon, photo, black, orange].filter(i => i.complete && i.naturalWidth).length";
    for _ in 0..100 {
        if page.eval(loaded) == "4" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert_eq!(page.eval(loaded), "4");
    set_dark(&page, true);
    let seen = Shot::of(&next_list(&page));
    assert!(
        luminance(seen.at(32, 32)) > 0.9,
        "black icon: {:?}",
        seen.at(32, 32)
    );
    assert_eq!(seen.at(32, 132), [0xEE, 0x22, 0x22], "red icon");
    assert!(luminance(seen.at(32, 232)) > 0.9, "icon from a file");
    assert_eq!(seen.at(390, 150), [0x33, 0x44, 0x55], "photograph");
    assert!(luminance(seen.ink([112, 12, 90, 30], [0x33, 0x44, 0x55])) > 0.9);
    assert_eq!(
        seen.at(790, 190),
        [0xEE, 0xDD, 0xAA],
        "photograph as background"
    );
    assert!(luminance(seen.ink([502, 2, 90, 30], [0xEE, 0xDD, 0xAA])) < 0.02);
    assert_eq!(seen.at(980, 90), WHITE, "canvas");
    assert_eq!(seen.at(930, 30), [0; 3]);
    assert!(luminance(seen.at(32, 332)) > 0.9, "icon cut by a mask");
    // The button turned, and its white icon with it.
    let (button, icon) = (seen.at(590, 340), seen.at(520, 320));
    assert!(contrast(button, icon) > 10.0, "{button:?} {icon:?}");
    assert!(luminance(seen.at(32, 432)) > 0.9, "made black by a filter");
    let [r, g, b] = seen.at(132, 432);
    assert!(
        r > 200 && g < 160 && b < 120,
        "colored by a filter: {r} {g} {b}"
    );
    page.close();
}

#[test]
fn form_controls() {
    let (_, after) = both(
        "<input style='left:10px;top:10px;width:300px;height:50px;font:bold 30px Arial' value=HHHH>\
         <input type=checkbox style='left:10px;top:100px;width:40px;height:40px;margin:0'>\
         <button style='left:10px;top:200px;width:300px;height:60px;font:bold 30px Arial'>HHHH</button>\
         <select style='left:10px;top:300px;width:300px;height:60px;font:bold 30px Arial'><option>HHHH</select>\
         <textarea style='left:10px;top:400px;width:300px;height:100px;font:bold 30px Arial'>HHHH</textarea>",
    );
    for (name, y, h) in [
        ("input", 10, 50),
        ("button", 200, 60),
        ("select", 300, 60),
        ("textarea", 400, 60),
    ] {
        let ground = after.at(290, y + 8);
        assert!(luminance(ground) < 0.06, "{name}: {ground:?}");
        let ink = after.ink([16, y + 6, 200, h - 12], ground);
        assert!(
            contrast(ink, ground) > 10.0,
            "{name}: {ink:?} on {ground:?}"
        );
    }
    assert!(luminance(after.at(30, 120)) < 0.06, "checkbox");
    assert!(contrast(after.at(10, 120), PAGE) > 2.0, "its frame");
}

#[test]
fn pages_cannot_tell() {
    let page = Page::open(
        "<!doctype html><style>body{background:#fff;color:#123456}</style>\
         <p id=p style='border:1px solid #ddd'>text</p><canvas id=c width=4 height=4></canvas>",
    );
    let look = "(() => { const s = getComputedStyle(p), x = c.getContext('2d', {willReadFrequently: true});\
         x.fillStyle = '#fff'; x.fillRect(0, 0, 4, 4);\
         return [s.color, s.borderTopColor, getComputedStyle(document.body).backgroundColor,\
         x.getImageData(1, 1, 1, 1).data.join(), s.colorScheme].join(' ') })()";
    let before = page.eval(look);
    page.eval("window.heard = []; matchMedia('(prefers-color-scheme: dark)').onchange = e => heard.push(e.matches); 0");
    set_dark(&page, true);
    let list = next_list(&page);
    assert_eq!(list.background, lumen_common::dark::PAGE);
    assert_eq!(page.eval(look), before);
    // Like a browser with a dark theme, and nothing else.
    assert_eq!(
        page.run("await new Promise(r => setTimeout(r, 50)); return heard"),
        "true"
    );
    // Paper is white, and the page is dark again afterwards.
    page.send(EngineCommand::Print(PrintSettings {
        backgrounds: true,
        ..PrintSettings::new(PrintSettings::A4)
    }));
    let EngineEvent::PrintJob(job) = page.until(|e| matches!(e, EngineEvent::PrintJob(_))) else {
        unreachable!()
    };
    assert_eq!(job.list.background, Color::WHITE);
    page.send(EngineCommand::PrintDone);
    set_dark(&page, false);
    assert_eq!(next_list(&page).background, Color::WHITE);
    page.close();
}

#[test]
fn sites_with_a_dark_version_show_it() {
    let own = "<!doctype html><style>:root{color-scheme:light dark}\
         @media (prefers-color-scheme:dark){body{background:#123;color:#eee}}</style>\
         <div style='width:300px;height:300px;background:#fff'></div>";
    let page = Page::open(own);
    set_dark(&page, true);
    let list = next_list(&page);
    assert_eq!(list.background, Color::rgb(0x11, 0x22, 0x33));
    let white =
        |i: &DisplayItem| matches!(i, DisplayItem::Rect { color, .. } if *color == Color::WHITE);
    assert!(list.items.iter().any(white), "it knows what it does");
    page.close();
}

/// The first frame is dark, in frames and in processes of their own, and a
/// site's switch counts for everything in its tab.
#[test]
fn from_the_first_frame_on() {
    let fetcher = || {
        let a = "<!doctype html><body>a<iframe src='https://b.test/'></iframe>";
        let b = "<!doctype html><body style='background:#fff'>b";
        let web = MapFetcher::new()
            .with("https://a.test/", "text/html", a)
            .with("https://a.test/?again", "text/html", a)
            .with("https://b.test/", "text/html", b);
        Arc::new(web)
    };
    let seen = AtomicU32::new(0);
    let check = |page: Page, how: &str| {
        set_dark(&page, true);
        let dark = |e: &EngineEvent| match e {
            EngineEvent::FrameReady(f) => f.display_list.background != Color::WHITE,
            _ => false,
        };
        page.until(dark);
        page.send(EngineCommand::Navigate {
            url: lumen_common::Url::parse("https://a.test/?again").unwrap(),
            kind: LoadKind::Normal,
            post: None,
            initiator: lumen_common::net::Initiator::Browser,
        });
        // Nothing white from here on.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        page.until(|e| {
            if let EngineEvent::FrameReady(f) = e {
                assert_ne!(f.display_list.background, Color::WHITE, "{how}");
                seen.fetch_add(1, Ordering::Relaxed);
            }
            matches!(e, EngineEvent::LoadFinished) || std::time::Instant::now() > deadline
        });
        page.close();
    };
    check(Page::visit(fetcher(), "https://a.test/"), "together");
    #[cfg(windows)]
    check(Page::visit_apart(fetcher(), "https://a.test/"), "apart");
    assert!(seen.load(Ordering::Relaxed) > 0);
}
