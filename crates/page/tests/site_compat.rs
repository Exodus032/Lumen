//! Page-side fixes of the 2026-12-09 site triage (`target/sites/TRIAGE.md`):
//! inline `<svg>` and `<video poster>` images (bugs 2, 13), web font
//! fetching (bug 4) and shadow-tree stylesheets (bug 1).

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::script::{page, scripted};
use common::*;
use lumen_common::dom::{
    Attribute, Document, ElementData, ElementState, Namespace, NodeData, NodeId, ShadowRootData,
    ShadowRootMode,
};
use lumen_common::fakes::{DocBuilder, MapFetcher};

fn svg_el(doc: &mut Document, name: &str, attrs: Vec<Attribute>) -> NodeId {
    doc.create_node(NodeData::Element(ElementData {
        name: name.to_owned(),
        namespace: Namespace::Svg,
        attrs,
        state: ElementState::NONE,
    }))
}

/// Wait (pumping events) until `done` holds.
fn wait_for(h: &Harness, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        h.next_within(Duration::from_millis(20));
    }
}

#[test]
fn inline_svg_and_video_poster_become_images() {
    let mut doc = DocBuilder::new(HOME)
        .open("html", &[])
        .open("body", &[])
        .open("video", &[("poster", "poster.png"), ("width", "320")])
        .close()
        .finish();
    let body = doc.body().unwrap();
    let svg = svg_el(
        &mut doc,
        "svg",
        vec![
            Attribute::new("viewBox", "0 0 20 20"),
            Attribute::new("fill", "currentColor"),
        ],
    );
    doc.append_child(body, svg);
    let circle = svg_el(&mut doc, "circle", vec![Attribute::new("r", "8")]);
    doc.append_child(svg, circle);
    let video = doc.elements_by_tag("video").next().unwrap();
    let fetcher = Arc::new(MapFetcher::new().with(HOME, "text/html", "<html>").with(
        "https://example.com/poster.png",
        "image/png",
        "PNG",
    ));
    let h = Harness::new(fetcher, vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    wait_for(&h, "both images", || {
        let images = h.layout.last().images;
        images.contains(&video) && images.contains(&svg)
    });
    // The nested `<circle>` is part of the outermost `<svg>`'s image.
    assert!(!h.layout.last().images.contains(&circle));
    h.shutdown();
}

#[test]
fn used_web_fonts_are_fetched_source_by_source() {
    let doc = DocBuilder::new(HOME)
        .open("html", &[])
        .open("head", &[])
        .open("style", &[])
        .text("@font-face Used a.woff2 b.woff2;\n@font-face Unused c.woff2;")
        .close()
        .close()
        .open("body", &[])
        .open("p", &[("data-font", "Used")])
        .text("Rust")
        .close()
        .finish();
    let fetcher = Arc::new(
        MapFetcher::new()
            .with(HOME, "text/html", "<html>")
            .with("https://example.com/a.woff2", "font/woff2", "not a font")
            .with("https://example.com/b.woff2", "font/woff2", "not a font"),
    );
    let h = Harness::new(fetcher.clone(), vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    let count = |path: &str| {
        fetcher
            .requests()
            .iter()
            .filter(|u| u.path() == path)
            .count()
    };
    // The text system refuses the first source, so the second is tried.
    wait_for(&h, "the second source", || count("/b.woff2") == 1);
    h.shutdown();
    assert_eq!(count("/a.woff2"), 1);
    assert_eq!(count("/c.woff2"), 0, "unused families fetch nothing");
}

#[test]
fn shadow_root_styles_are_scoped_to_their_tree() {
    let mut doc = DocBuilder::new(HOME)
        .open("html", &[])
        .open("head", &[])
        .open("style", &[])
        .text("doc{}")
        .close()
        .close()
        .open("body", &[])
        .open("x-card", &[])
        .close()
        .finish();
    let host = doc.elements_by_tag("x-card").next().unwrap();
    let root = doc
        .attach_shadow(
            host,
            ShadowRootData {
                mode: ShadowRootMode::Open,
                delegates_focus: false,
                ..ShadowRootData::default()
            },
        )
        .unwrap();
    let style = doc.create_element("style", vec![]);
    doc.append_child(root, style);
    let text = doc.create_text("shadow{}");
    doc.append_child(style, text);
    let h = Harness::new(
        Arc::new(MapFetcher::new().with(HOME, "text/html", "<html>")),
        vec![doc],
    );
    h.navigate(HOME);
    h.until_loaded();
    let style = h.style.clone();
    h.shutdown();
    let (sheets, _) = h_last(&style.calls);
    assert_eq!(sheets, ["doc{}"], "shadow sheets stay out of the document");
    assert_eq!(h_last(&style.scoped), [(root, vec!["shadow{}".to_owned()])]);
}

fn h_last<T: Clone>(calls: &std::sync::Mutex<Vec<T>>) -> T {
    calls
        .lock()
        .unwrap()
        .last()
        .cloned()
        .expect("styles computed")
}

#[test]
fn shadow_root_attached_after_the_first_style_gets_its_sheets_scoped() {
    let doc = page(|b| {
        b.open("x-late", &[("id", "host")])
            .close()
            .open("script", &[])
            .text("shadow #host .late{opacity:0}")
            .close()
    });
    let (h, _shared) = scripted(Arc::new(home_fetcher()), vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    let style = h.style.clone();
    h.shutdown();
    let scoped = style.scoped.lock().unwrap().clone();
    assert!(
        scoped.first().is_some_and(Vec::is_empty),
        "the first compute (before the script) has no shadow roots: {scoped:?}"
    );
    let last = scoped.last().unwrap();
    assert_eq!(
        last.len(),
        1,
        "a shadow root created after the first compute reaches StyleInput.scoped_sheets: {scoped:?}"
    );
    assert_eq!(last[0].1, [".late{opacity:0}".to_owned()]);
}

#[test]
fn adopted_sheets_on_a_new_shadow_root_are_scoped() {
    let doc = page(|b| {
        b.open("x-late", &[("id", "host")])
            .close()
            .open("script", &[])
            .text("adopt #host .late{color:red}")
            .close()
    });
    let (h, _shared) = scripted(Arc::new(home_fetcher()), vec![doc]);
    h.navigate(HOME);
    h.until_loaded();
    let style = h.style.clone();
    h.shutdown();
    let scoped = style.scoped.lock().unwrap().clone();
    let last = scoped.last().unwrap();
    assert_eq!(
        last.len(),
        1,
        "adopted sheet reached the cascade: {scoped:?}"
    );
    assert_eq!(last[0].1, [".late{color:red}".to_owned()]);
}

/// Author sheets are parsed with the owning document's mode: quirks-mode
/// documents accept unitless lengths in `<style>` sheets (arngren.net),
/// standards-mode ones still reject them.
#[test]
fn sheets_are_parsed_with_the_document_quirks_mode() {
    for quirks in [true, false] {
        let mut doc = DocBuilder::new(HOME)
            .open("html", &[])
            .open("head", &[])
            .open("style", &[])
            .text("#q { width: 100 }")
            .close()
            .close()
            .open("body", &[])
            .open("div", &[("id", "q")])
            .close()
            .close()
            .close()
            .finish();
        if quirks {
            doc.quirks_mode = lumen_common::dom::QuirksMode::Quirks;
        }
        let h = Harness::new(
            Arc::new(MapFetcher::new().with(HOME, "text/html", "<html>")),
            vec![doc],
        );
        h.navigate(HOME);
        h.until_loaded();
        assert_eq!(*h.style.quirks.lock().unwrap(), [quirks], "{quirks}");
        h.shutdown();
    }
}
