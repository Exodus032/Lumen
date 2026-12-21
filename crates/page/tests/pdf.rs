//! The built-in PDF viewer: PDF navigations open in the tab (attachments
//! still download), the viewer's keys and print job, embedded PDFs.

mod common;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use common::*;
use lumen_common::Url;
use lumen_common::display::DisplayItem;
use lumen_common::fakes::{DocBuilder, MapFetcher};
use lumen_common::msg::{
    EngineCommand, EngineEvent, InputEvent, Key, KeyEvent, Modifiers, NamedKey, PrintSettings,
};
use lumen_common::net::Response;

const PDF: &str = "https://example.com/files/report.pdf";
/// Three pages for the fake renderer (one per `/Page`).
const PDF_BODY: &[u8] = b"%PDF-1.4 /Page /Page /Page";

fn fetcher() -> Arc<MapFetcher> {
    Arc::new(
        MapFetcher::new()
            .with("https://example.com/readme.txt", "text/plain", "hello")
            .with(PDF, "application/pdf", PDF_BODY)
            .with(
                "https://example.com/broken.pdf",
                "application/pdf",
                "garbage",
            )
            .with_response(
                "https://example.com/attached.pdf",
                Response {
                    url: Url::parse("https://example.com/attached.pdf").unwrap(),
                    status: 200,
                    headers: vec![
                        ("Content-Type".to_owned(), "application/pdf".to_owned()),
                        (
                            "Content-Disposition".to_owned(),
                            "attachment; filename=\"q3.pdf\"".to_owned(),
                        ),
                    ],
                    body: PDF_BODY.to_vec(),
                },
            ),
    )
}

fn ctrl(c: char) -> InputEvent {
    InputEvent::KeyDown(KeyEvent {
        key: Key::Character(c),
        modifiers: Modifiers {
            ctrl: true,
            ..Modifiers::default()
        },
        repeat: false,
    })
}

fn key(k: NamedKey) -> InputEvent {
    InputEvent::KeyDown(KeyEvent {
        key: Key::Named(k),
        modifiers: Modifiers::default(),
        repeat: false,
    })
}

/// Waits until the fake PDF was asked to render `render`.
fn rendered(h: &Harness, render: (usize, u32, u32)) -> bool {
    for _ in 0..100 {
        if h.media.pdf_renders.lock().unwrap().contains(&render) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// The zoom the viewer opens at in the harness' 800 px viewport: the
/// Letter page fits the width (minus a scrollbar, plus 5 px insets).
fn auto_zoom() -> f32 {
    (800.0 - 15.0) / (816.0 + 10.0)
}

#[test]
fn pdf_navigations_open_the_viewer_and_attachments_download() {
    let h = Harness::new(fetcher(), vec![]);
    h.media.pdf.store(true, Ordering::SeqCst);
    h.navigate("https://example.com/readme.txt");
    h.until_loaded();

    // An attachment still downloads (Chrome), the text stays.
    h.navigate("https://example.com/attached.pdf");
    let events = h.until_loaded();
    assert_eq!(names(&events), ["LoadStarted", "Download", "LoadFailed"]);
    let EngineEvent::Download(d) = &events[1] else {
        unreachable!()
    };
    assert_eq!(d.filename, "q3.pdf");

    // A PDF opens in the tab: the viewer document, titled by the file name.
    h.navigate(PDF);
    let events = h.until_loaded();
    let n = names(&events);
    assert!(!n.contains(&"Download"), "{n:?}");
    for expected in [
        "NavigationCommitted",
        "PdfViewer",
        "FrameReady",
        "LoadFinished",
    ] {
        assert!(n.contains(&expected), "{expected} missing from {n:?}");
    }
    assert!(events.contains(&EngineEvent::TitleChanged("report.pdf".to_owned())));
    // The first page (visible) and the next one render at the drawn size.
    let z = auto_zoom();
    let size = ((816.0 * z).round() as u32, (1056.0 * z).round() as u32);
    let renders = h.media.pdf_renders.lock().unwrap().clone();
    assert_eq!(renders, [(0, size.0, size.1), (1, size.0, size.1)]);

    // Ctrl+= zooms the PDF to the next level (100 %): renders at the new
    // size; the keydown is the viewer's (no KeyUnhandled).
    h.input(ctrl('='));
    let events = h.until(|e| matches!(e, EngineEvent::FrameReady(_)));
    assert!(!names(&events).contains(&"KeyUnhandled"));
    assert!(rendered(&h, (0, 816, 1056)));

    // Ctrl+0 goes back to the fitted zoom; → shows the next page.
    h.input(ctrl('0'));
    h.input(key(NamedKey::ArrowRight));
    let page2 = 1070.0 * z;
    let scrolled = h.until(|e| matches!(e, EngineEvent::ScrollTo(p) if (p.y - page2).abs() < 0.01));
    assert!(!names(&scrolled).contains(&"KeyUnhandled"));

    // No text layer: find reports nothing.
    h.send(EngineCommand::Find {
        query: "report".to_owned(),
        forward: true,
        next: false,
    });
    h.until(|e| {
        *e == EngineEvent::FindReply {
            matches: 0,
            active: 0,
        }
    });

    // Ctrl+S saves the original bytes.
    h.input(ctrl('s'));
    let events = h.until(|e| matches!(e, EngineEvent::Download(_)));
    let Some(EngineEvent::Download(d)) = events.last() else {
        unreachable!()
    };
    assert_eq!(d.filename, "report.pdf");
    assert_eq!(d.body.as_deref().map(Vec::as_slice), Some(PDF_BODY));

    // Printing prints the PDF's pages, one per sheet, fitted to the paper.
    h.send(EngineCommand::Print(PrintSettings::new(PrintSettings::A4)));
    let events = h.until(|e| matches!(e, EngineEvent::PrintJob(_)));
    let Some(EngineEvent::PrintJob(job)) = events.last() else {
        unreachable!()
    };
    assert_eq!(job.pages.len(), 3);
    assert_eq!(job.title, "report.pdf");
    let images = job
        .list
        .items
        .iter()
        .filter(|i| matches!(i, DisplayItem::Image { .. }))
        .count();
    assert_eq!(images, 3);
    h.send(EngineCommand::PrintDone);

    // "Download PDFs" on: the same PDF downloads.
    h.prefs.set(lumen_common::prefs::Prefs {
        download_pdfs: true,
        ..Default::default()
    });
    h.navigate(PDF);
    let events = h.until_loaded();
    assert_eq!(names(&events), ["LoadStarted", "Download", "LoadFailed"]);
    h.prefs.set(lumen_common::prefs::Prefs::default());

    // A body that is no PDF fails like a load error.
    h.navigate("https://example.com/broken.pdf");
    let events = h.until_loaded();
    assert!(matches!(
        events.last(),
        Some(EngineEvent::LoadFailed { .. })
    ));
    h.shutdown();
}

/// Without a PDF renderer (tests' default media) a PDF still downloads; see
/// `engine.rs` `attachments_and_unknown_types_download`.
#[test]
fn embedded_pdfs_open_the_viewer_in_a_frame() {
    let parent = DocBuilder::new(HOME)
        .open("html", &[])
        .open("body", &[])
        .open(
            "embed",
            &[("src", "/files/report.pdf"), ("type", "application/pdf")],
        )
        .close()
        .open("object", &[("data", "/files/other.bin")])
        .close()
        .close()
        .finish();
    let fetcher = Arc::new(
        MapFetcher::new()
            .with(HOME, "text/html", "<html></html>")
            .with(PDF, "application/pdf", PDF_BODY),
    );
    let h = Harness::new(fetcher, vec![parent]);
    h.media.pdf.store(true, Ordering::SeqCst);
    h.navigate(HOME);
    h.until_loaded();
    // The frame's viewer asks for its first page.
    let mut shown = false;
    for _ in 0..50 {
        if !h.media.pdf_renders.lock().unwrap().is_empty() {
            shown = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(shown, "the embedded PDF was not shown");
    // Only the top-level viewer tells the shell.
    while let Some(event) = h.next_within(Duration::from_millis(200)) {
        assert_ne!(event, EngineEvent::PdfViewer);
    }
    h.shutdown();
}
