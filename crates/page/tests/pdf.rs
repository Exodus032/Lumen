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
use lumen_common::geom::{Point, Rect};
use lumen_common::msg::{
    EngineCommand, EngineEvent, InputEvent, Key, KeyEvent, Modifiers, MouseButton, NamedKey,
    PrintSettings,
};
use lumen_common::net::Response;
use lumen_common::style::Color;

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
                    tainting: lumen_common::net::Tainting::Basic,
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

    // The body is no real PDF, so it has no text: find reports nothing.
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
    // (The document shown so far still paints.)
    let mut seen = names(&events);
    seen.retain(|n| *n != "FrameReady");
    assert_eq!(seen, ["LoadStarted", "Download", "LoadFailed"]);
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

/// A readable PDF of `pages`, each with 60 lines `Row NN <word>` 12 pt apart
/// from the top; `/Page` is written with an escape in all but the pages'
/// own `/Type` (the fake renderer counts them).
fn text_pdf(words: &[&str]) -> Vec<u8> {
    let kids: Vec<String> = (0..words.len())
        .map(|i| format!("{} 0 R", 4 + 2 * i))
        .collect();
    let mut objects = vec![
        "<< /Type /Catalog /#50ages 2 0 R >>".to_owned(),
        format!(
            "<< /Type /#50ages /Kids [{}] /Count {} /MediaBox [0 0 612 792]
            /Resources << /Font << /F1 3 0 R >> >> >>",
            kids.join(" "),
            words.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>".to_owned(),
    ];
    for (i, word) in words.iter().enumerate() {
        let mut text = String::from("BT /F1 10 Tf 12 TL 72 780 Td");
        for row in 0..60 {
            text += &format!(" (Row {row:02} {word}) '");
        }
        text += " ET";
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /Contents {} 0 R
            /Annots [<< /Subtype /Link /Rect [400 0 612 792]
            /A << /S /URI /URI (https://example.com/linked) >> >>] >>",
            5 + 2 * i
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{text}\nendstream",
            text.len()
        ));
    }
    let mut out = String::from("%PDF-1.4\n");
    let mut table = String::new();
    for (i, body) in objects.iter().enumerate() {
        table += &format!("{:010} 00000 n \n", out.len());
        out += &format!("{} 0 obj\n{body}\nendobj\n", i + 1);
    }
    let (n, at) = (objects.len() + 1, out.len());
    out += &format!(
        "xref\n0 {n}\n0000000000 65535 f \n{table}trailer\n<< /Size {n} /Root 1 0 R >>
startxref\n{at}\n%%EOF"
    );
    out.into_bytes()
}

/// The highlights (colour and rectangle) the last frame of `events` paints.
fn highlights(events: &[EngineEvent]) -> Vec<(Color, Rect)> {
    let list = &frames(events).last().expect("a frame").display_list;
    let items = list.items.iter();
    items
        .skip_while(|i| !matches!(i, DisplayItem::PushFilter { .. }))
        .take_while(|i| !matches!(i, DisplayItem::PopClip))
        .filter_map(|i| match i {
            DisplayItem::Rect { rect, color, .. } => Some((*color, *rect)),
            _ => None,
        })
        .collect()
}

fn find(h: &Harness, query: &str, forward: bool, next: bool) {
    h.send(EngineCommand::Find {
        query: query.to_owned(),
        forward,
        next,
    });
}

/// Waits for the find bar's counts `active` of `matches`.
fn counted(h: &Harness, active: u32, matches: u32) -> Vec<EngineEvent> {
    h.until(|e| *e == EngineEvent::FindReply { matches, active })
}

#[test]
fn text_is_found_selected_and_copied() {
    let fetcher = MapFetcher::new().with(
        PDF,
        "application/pdf",
        text_pdf(&["alpha beta", "gamma beta", "delta"]),
    );
    let h = Harness::new(Arc::new(fetcher), vec![]);
    h.media.pdf.store(true, Ordering::SeqCst);
    h.navigate(PDF);
    h.until_loaded();
    let z = auto_zoom();
    // Where row `r` of page `p` has character `c`: 6 pt wide, its baseline
    // 12 pt further down with every row.
    let left = (800.0 - 816.0 * z) / 2.0;
    let at = |p: f32, r: f32, c: f32| {
        Point::new(
            left + (72.0 + 6.0 * c) * 4.0 / 3.0 * z,
            56.0 + 3.0 * z + (1070.0 * p + (24.0 + 12.0 * r - 3.0) * 4.0 / 3.0) * z,
        )
    };

    // Find: all pages counted, the first match active; the highlight lies
    // on the word.
    find(&h, "BETA", true, false);
    counted(&h, 1, 120);
    let events = h.until(|e| {
        matches!(e, EngineEvent::FrameReady(_)) && highlights(std::slice::from_ref(e)).len() == 60
    });
    let marks = highlights(&events);
    let (active, other) = (Color::rgb(255, 150, 50), Color::rgb(255, 255, 0));
    assert_eq!((marks[0].0, marks[1].0), (active, other));
    let (a, b) = (at(0.0, 0.0, 13.0), at(0.0, 0.0, 17.0));
    assert!((marks[0].1.x - a.x).abs() < 0.1 && (marks[0].1.max_x() - b.x).abs() < 0.1);
    assert!(marks[0].1.y < a.y && a.y < marks[0].1.max_y());
    // Previous goes around the end and scrolls there.
    find(&h, "BETA", false, true);
    let events = counted(&h, 120, 120);
    let target = at(1.0, 59.0, 0.0).y - 56.0 - (600.0 - 56.0) / 2.0;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EngineEvent::ScrollTo(p) if (p.y - target).abs() < 10.0)),
        "{:?}",
        names(&events)
    );
    // A phrase over a line end; nothing.
    find(&h, "alpha beta row 01", true, false);
    counted(&h, 1, 1);
    find(&h, "omega", true, false);
    counted(&h, 0, 0);
    find(&h, "row 07 delta", true, false);
    counted(&h, 1, 1);
    // Closing the bar leaves the match selected.
    h.send(EngineCommand::StopFind);
    h.input(ctrl('c'));
    h.until(|e| *e == EngineEvent::SetClipboard("Row 07 delta".to_owned()));

    // The mouse: the fake layout puts the first page's element on a row of
    // its own; the text line there is what the pointer is on.
    h.send(EngineCommand::ScrollPosition(Point::new(0.0, 0.0)));
    // After the toolbar's icons, the three pages.
    let images = h.layout.last().images;
    let page = images[images.len() - 3];
    let y = point_of(&h, page).y;
    let row = ((y - at(0.0, 0.0, 0.0).y) / (16.0 * z)).round();
    let mouse = |c: f32, down: bool| {
        let (pos, button, modifiers) = (
            Point::new(at(0.0, row, c).x, y),
            MouseButton::Left,
            Modifiers::default(),
        );
        h.input(if down {
            InputEvent::MouseDown {
                pos,
                button,
                modifiers,
            }
        } else {
            InputEvent::MouseUp {
                pos,
                button,
                modifiers,
            }
        });
    };
    let copied = |text: String| {
        h.input(ctrl('c'));
        h.until(|e| matches!(e, EngineEvent::SetClipboard(t) if *t == text));
    };
    // The page's text is read again after the scrolling.
    find(&h, &format!("Row {row:02}"), true, false);
    counted(&h, 1, 3);
    h.send(EngineCommand::StopFind);
    // A drag from the middle of a character to the middle of another.
    mouse(4.1, true);
    h.input(InputEvent::MouseMove {
        pos: Point::new(at(0.0, row, 11.9).x, y),
    });
    mouse(11.9, false);
    copied(format!("{row:02} alpha"));
    // A click (not soon enough to be a double click) clears it: Ctrl+C is
    // not the page's any more.
    let pause = || std::thread::sleep(Duration::from_millis(700));
    pause();
    mouse(1.0, true);
    mouse(1.0, false);
    h.input(ctrl('c'));
    h.until(|e| matches!(e, EngineEvent::KeyUnhandled(_)));
    // Two clicks select a word, a third one the line.
    pause();
    for selected in [
        None,
        Some("alpha".to_owned()),
        Some(format!("Row {row:02} alpha beta")),
    ] {
        mouse(8.5, true);
        mouse(8.5, false);
        if let Some(text) = selected {
            copied(text);
        }
    }

    // Everything, page after page.
    h.input(ctrl('a'));
    h.input(ctrl('c'));
    let events = h.until(|e| matches!(e, EngineEvent::SetClipboard(_)));
    let Some(EngineEvent::SetClipboard(all)) = events.last() else {
        unreachable!()
    };
    assert_eq!(all.lines().count(), 180);
    assert!(all.starts_with("Row 00 alpha beta\nRow 01"));
    assert!(all.contains("Row 59 alpha beta\nRow 00 gamma beta\n"));
    assert!(all.ends_with("Row 59 delta"));

    // The link beside the text.
    mouse(60.0, true);
    mouse(60.0, false);
    let events = h.until(|e| matches!(e, EngineEvent::OpenUrl { .. }));
    assert!(matches!(
        events.last(),
        Some(EngineEvent::OpenUrl { url, .. }) if url.as_str() == "https://example.com/linked"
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
