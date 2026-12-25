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
