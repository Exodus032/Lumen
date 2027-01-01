//! Pictures keep their pixels only near the viewport, and no page can tell.

mod support;

use std::fmt::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::Point;
use lumen_common::fakes::MapFetcher;
use lumen_common::msg::{EngineCommand, EngineEvent};
use support::Page;

const SIZE: (u32, u32) = (1600, 1200);
/// One picture's pixels.
const WHOLE: u64 = 1600 * 1200 * 4;

/// A picture that compresses well, of one colour.
fn picture(red: u8) -> Vec<u8> {
    let mut file = Vec::new();
    let mut encoder = png::Encoder::new(&mut file, SIZE.0, SIZE.1);
    encoder.set_color(png::ColorType::Rgb);
    let mut writer = encoder.write_header().unwrap();
    let pixels = [red, 0, 0].repeat((SIZE.0 * SIZE.1) as usize);
    writer.write_image_data(&pixels).unwrap();
    drop(writer);
    file
}

fn image_bytes(page: &Page) -> u64 {
    page.send(EngineCommand::ReportMemory);
    match page.until(|e| matches!(e, EngineEvent::Memory(_))) {
        EngineEvent::Memory(memory) => memory.images,
        _ => unreachable!(),
    }
}

/// Wait until the pictures' bytes are as `wanted`.
fn settles(page: &Page, what: &str, wanted: impl Fn(u64) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let bytes = image_bytes(page);
        if wanted(bytes) {
            return;
        }
        assert!(Instant::now() < deadline, "{what}: {bytes} bytes");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A small picture at the top, five in their full size 10,000 px below.
fn page() -> Page {
    let mut html = String::from(
        "<!doctype html><body style='margin:0;height:20000px'>\
         <img id=top src=/0.png style='width:400px;height:300px'>",
    );
    let mut web = MapFetcher::new().with("https://a.test/0.png", "image/png", picture(10));
    for i in 1..=5u32 {
        write!(
            html,
            "<img id=p{i} src=/{i}.png style='position:absolute;left:0;top:{}px;\
             width:1600px;height:1200px'>",
            9000 + i * 100
        )
        .unwrap();
        let url = format!("https://a.test/{i}.png");
        web = web.with(&url, "image/png", picture(10 + i as u8));
    }
    let web = web.with("https://a.test/", "text/html", html);
    Page::visit(Arc::new(web), "https://a.test/")
}

#[test]
fn pixels_come_and_go_with_the_viewport() {
    let page = page();
    // Shown at a quarter of its size, the near one has a sixteenth of its
    // pixels; the others are loaded, but were never decoded.
    settles(&page, "after the load", |b| b < WHOLE / 8);
    assert_eq!(
        page.eval("[...document.images].map(i => i.complete + ':' + i.naturalWidth).join()"),
        ["true:1600"; 6].join(",")
    );

    page.send(EngineCommand::ScrollPosition(Point::new(0.0, 9000.0)));
    settles(&page, "in view", |b| b > 5 * WHOLE);
    page.send(EngineCommand::ScrollPosition(Point::new(0.0, 0.0)));
    settles(&page, "out of view", |b| b < 5 * WHOLE / 2);

    page.send(EngineCommand::ScrollPosition(Point::new(0.0, 9000.0)));
    settles(&page, "in view again", |b| b > 5 * WHOLE);
    page.send(EngineCommand::SetVisible(false));
    settles(&page, "in a hidden tab", |b| b < WHOLE / 8);
    page.close();
}

#[test]
fn script_reads_pictures_that_were_never_drawn() {
    let page = page();
    let read = "const c = document.createElement('canvas').getContext('2d');\
        const red = i => { c.drawImage(i, 0, 0); return c.getImageData(5, 5, 1, 1).data[0]; };\
        const loose = new Image(); loose.src = '/2.png'; await loose.decode();\
        return [red(p3), red(loose), red(p5)].join();";
    assert_eq!(page.run(read), "13,12,15");
    // What script used rests after a while.
    settles(&page, "after drawing", |b| b < 5 * WHOLE / 2);
    page.close();
}

/// One file is decoded once, however the page asks for it, and stays while
/// one of its uses is near.
#[test]
fn an_element_and_a_background_share_a_picture() {
    let html = "<!doctype html><body style='margin:0;height:20000px'>\
        <img src=/a.png style='width:1600px;height:1200px'>\
        <div style='position:absolute;top:9000px;width:1600px;height:1200px;background:url(/a.png)'></div>\
        <img src=/copy.png style='position:absolute;top:9000px;left:0'>";
    let web = MapFetcher::new()
        .with("https://a.test/a.png", "image/png", picture(9))
        .with("https://a.test/copy.png", "image/png", picture(9))
        .with("https://a.test/", "text/html", html);
    let page = Page::visit(Arc::new(web), "https://a.test/");
    let once = |b: u64| (WHOLE..WHOLE * 3 / 2).contains(&b);
    settles(&page, "at the top", once);
    // (Longer than pixels nobody needs would rest.)
    std::thread::sleep(Duration::from_millis(3500));
    assert!(once(image_bytes(&page)), "{}", image_bytes(&page));
    page.eval("scrollTo(0, 9000)");
    std::thread::sleep(Duration::from_millis(3500));
    assert!(once(image_bytes(&page)), "{}", image_bytes(&page));
    page.close();
}

/// Chromium's sizes of pictures that had loaded before script inserted them,
/// asked for in the same task. Without a size of their own they fill the
/// width, and are for script as large as fits into 300×150.
#[test]
fn a_loaded_picture_has_its_size_as_soon_as_it_is_inserted() {
    let page = Page::open("<!doctype html><div id=box style='width:200px'></div>");
    let sizes = page.run(
        r#"const out = [];
        for (const attributes of ['width="60" height="40"', 'viewBox="0 0 135 48"', 'viewBox="0 0 48 135"', 'viewBox="0 0 48 135" width="20"']) {
          const i = new Image();
          i.src = 'data:image/svg+xml,' + encodeURIComponent(`<svg xmlns="http://www.w3.org/2000/svg" ${attributes}/>`);
          await i.decode();
          i.style.display = 'block';
          document.getElementById('box').append(i);
          const r = i.getBoundingClientRect();
          out.push([i.naturalWidth, i.naturalHeight, Math.round(r.width), Math.round(r.height)].join('x'));
        }
        return out.join()"#,
    );
    assert_eq!(
        sizes,
        "60x40x60x40,300x107x200x71,53x150x200x563,20x56x20x56"
    );
    page.close();
}
