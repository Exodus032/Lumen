//! The generated internal pages must survive the real pipeline: parse,
//! style, layout, paint.
use std::sync::Arc;

use lumen_common::msg::{EngineCommand, EngineEvent, LoadKind, TabId, TabSpawner};
use lumen_common::{EngineServices, Size, Url};
use lumen_shell::internal::{Bookmarks, Pages};

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

fn render(url: &str) -> Option<lumen_common::msg::Frame> {
    let pages = Arc::new(Pages::new(
        Arc::new(lumen_net::NetFetcher::new()),
        Bookmarks::default(),
    ));
    let services = EngineServices {
        fetcher: pages,
        html: Arc::new(lumen_html::Html5everParser::new()),
        style: Arc::new(lumen_css::CssEngine::new()),
        text: Arc::new(lumen_text::CosmicTextSystem::new()),
        layout: Arc::new(lumen_layout::TaffyLayout::new()),
        display: Arc::new(lumen_paint::Painter::new()),
        images: Arc::new(lumen_paint::ImageCodec::new()),
        script: None,
        visited: Arc::new(Never),
    };
    let (tx_sink, rx) = std::sync::mpsc::channel();
    let spawner = lumen_page::PageSpawner::new(services);
    let tx = spawner.spawn(TabId(1), Arc::new(lumen_common::fakes::ChannelSink(tx_sink)));
    tx.send(EngineCommand::Resize {
        viewport: Size::new(1280.0, 760.0),
        scale: 1.0,
    })
    .unwrap();
    tx.send(EngineCommand::Navigate {
        url: Url::parse(url).unwrap(),
        kind: LoadKind::Normal,
    })
    .unwrap();
    let mut last = None;
    while let Ok((_, event)) = rx.recv_timeout(std::time::Duration::from_secs(30)) {
        match event {
            EngineEvent::FrameReady(frame) => last = Some(frame),
            EngineEvent::LoadFinished | EngineEvent::LoadFailed { .. } => break,
            _ => {}
        }
    }
    let _ = tx.send(EngineCommand::Shutdown);
    last
}

fn text_len(frame: &lumen_common::msg::Frame) -> usize {
    frame
        .display_list
        .items
        .iter()
        .filter_map(|i| match i {
            lumen_common::display::DisplayItem::Glyphs { glyphs, .. } => Some(glyphs.len()),
            _ => None,
        })
        .sum()
}

#[test]
fn settings_page_renders_its_rows() {
    let frame = render("about:settings").expect("frame");
    // Title, section copy and one row per installed browser profile.
    assert!(text_len(&frame) > 100, "settings text");
    assert!(frame.document_size.height > 200.0);
    // Import links are anchors, so the page must have filled the whole width
    // with content rather than showing an error page.
    assert!(frame.display_list.items.len() > 20);
}

#[test]
fn bookmarks_page_renders_empty_state() {
    let frame = render("about:bookmarks").expect("frame");
    assert!(text_len(&frame) > 10);
}

#[test]
fn unknown_about_page_passes_through_to_the_fetcher() {
    assert!(render("about:no-such-page").is_none());
}

#[test]
fn dump_settings() {
    let pages = Pages::new(Arc::new(lumen_net::NetFetcher::new()), Bookmarks::default());
    let request = lumen_common::net::Request::get(
        Url::parse("about:settings").unwrap(),
        lumen_common::net::Destination::Document,
    );
    let response = lumen_common::net::Fetcher::fetch(&pages, &request).unwrap();
    println!("{}", String::from_utf8_lossy(&response.body));
}

fn fetch_body(pages: &Pages, path: &str) -> String {
    let request = lumen_common::net::Request::get(
        Url::parse(&format!("about:{path}")).unwrap(),
        lumen_common::net::Destination::Document,
    );
    let response = lumen_common::net::Fetcher::fetch(pages, &request).unwrap();
    String::from_utf8(response.body).unwrap()
}

#[test]
fn bookmarks_page_lists_stored_bookmarks_under_their_folder() {
    let dir = std::env::temp_dir().join(format!("lumen-bm-page-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("bookmarks.tsv");
    std::fs::write(&file, "Bookmarks bar\tA & B\thttps://example.com/?a=1&b=2\n").unwrap();

    let pages = Pages::new(
        Arc::new(lumen_net::NetFetcher::new()),
        Bookmarks::load(Some(file)),
    );
    let html = fetch_body(&pages, "bookmarks");
    assert!(html.contains("<h2>Bookmarks bar</h2>"), "{html}");
    assert!(html.contains("A &amp; B"), "{html}");
    assert!(
        html.contains("href=\"https://example.com/?a=1&amp;b=2\""),
        "{html}"
    );
    // The settings page links back, and the empty state is gone.
    assert!(!html.contains("No bookmarks yet"), "{html}");
}

#[test]
fn bookmarks_page_offers_settings_when_empty() {
    let pages = Pages::new(
        Arc::new(lumen_net::NetFetcher::new()),
        Bookmarks::default(),
    );
    let html = fetch_body(&pages, "bookmarks");
    assert!(html.contains("No bookmarks yet"), "{html}");
    assert!(html.contains("href=\"about:settings\""), "{html}");
}

#[test]
fn import_urls_on_the_settings_page_are_parsable() {
    let pages = Pages::new(
        Arc::new(lumen_net::NetFetcher::new()),
        Bookmarks::default(),
    );
    let html = fetch_body(&pages, "settings");
    let mut seen = 0;
    for href in html.split("href=\"about:import?").skip(1) {
        let end = href.find('"').unwrap();
        let url = Url::parse(&format!("about:import?{}", &href[..end])).unwrap();
        let request = lumen_shell::internal::ImportRequest::parse(&url).expect("parsable");
        assert!(!request.profile.is_empty());
        assert!(!request.browser.is_empty());
        seen += 1;
    }
    assert!(seen > 0, "no import links");
}
