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

fn click(h: &Harness, at: Point) {
    let (button, modifiers) = (MouseButton::Left, Modifiers::default());
    h.input(InputEvent::MouseMove { pos: at });
    h.input(InputEvent::MouseDown {
        pos: at,
        button,
        modifiers,
    });
    h.input(InputEvent::MouseUp {
        pos: at,
        button,
        modifiers,
    });
}

/// Click the viewer's button or row that does `action`.
fn choose(h: &Harness, action: &str) {
    let node = until_layout(h, |l| l.actions.get(action).copied());
    // It may be hidden until the layout after its menu opened.
    for _ in 0..200 {
        let last = h.layout.last();
        if last.tree.first_fragment_for(node).is_some() {
            return click(h, point_of(h, node));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("{action} is not shown");
}

/// Waits for a layout `found` finds something in.
fn until_layout<R>(h: &Harness, found: impl Fn(&LayoutCall) -> Option<R>) -> R {
    for _ in 0..200 {
        if let Some(r) = found(&h.layout.last()) {
            return r;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("not laid out: {}", h.layout.last().text);
}

fn type_text(h: &Harness, text: &str) {
    for c in text.chars() {
        h.input(InputEvent::Text(c));
    }
}

fn open(body: Vec<u8>) -> Harness {
    let h = Harness::new(
        Arc::new(MapFetcher::new().with(PDF, "application/pdf", body)),
        vec![],
    );
    h.media.pdf.store(true, Ordering::SeqCst);
    h.navigate(PDF);
    h.until_loaded();
    h
}

fn saved(h: &Harness) -> (String, Vec<u8>) {
    let events = h.until(|e| matches!(e, EngineEvent::Download(_)));
    let Some(EngineEvent::Download(d)) = events.last() else {
        unreachable!()
    };
    (d.filename.clone(), d.body.as_deref().unwrap().clone())
}

#[test]
fn locked_files_ask_for_their_password() {
    let body = include_bytes!("../src/pdf/text/fixtures/r4.pdf");
    let h = open(body.to_vec());
    until_layout(&h, |l| l.text.contains("Password required").then_some(()));
    assert!(h.media.pdf_renders.lock().unwrap().is_empty());
    // Nothing to search or save yet.
    find(&h, "Secret", true, false);
    counted(&h, 0, 0);

    // The field has the focus. A wrong password is said to be wrong, and
    // typing replaces it.
    type_text(&h, "nope");
    h.input(key(NamedKey::Enter));
    until_layout(&h, |l| l.text.contains("Incorrect password").then_some(()));
    type_text(&h, "user");
    h.input(key(NamedKey::Enter));
    until_layout(&h, |l| {
        (!l.text.contains("Password required")).then_some(())
    });
    let mut shown = false;
    for _ in 0..200 {
        shown = !h.media.pdf_renders.lock().unwrap().is_empty();
        if shown {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(shown);
    find(&h, "secret", true, false);
    let events = counted(&h, 1, 1);
    // The title inside the file is known now; the password is not offered
    // for saving and stays in no control.
    let titled = |e: &EngineEvent| *e == EngineEvent::TitleChanged("Locked".to_owned());
    if !events.iter().any(titled) {
        h.until(titled);
    }
    let last = h.layout.last();
    assert!(
        last.controls
            .values()
            .all(|c| c.value.as_deref() != Some("user"))
    );
    // A saved copy is still encrypted.
    h.input(ctrl('s'));
    assert_eq!(saved(&h), ("report.pdf".to_owned(), body.to_vec()));
    let events = h.shutdown();
    assert!(!events.iter().any(|e| matches!(e, EngineEvent::Autofill(_))));
}

/// A document with an outline, an attached file and a form.
fn rich_pdf() -> Vec<u8> {
    let mut objects: Vec<String> = [
        "<< /Type /Catalog /#50ages 2 0 R /Outlines 7 0 R /AcroForm << /Fields [10 0 R 11 0 R 12 0 R]
         /DA (/Helv 12 Tf 0 g) >> /Names << /EmbeddedFiles << /Names [(a) 13 0 R] >> >> >>",
        "<< /Type /#50ages /Kids [3 0 R 5 0 R 6 0 R] /Count 3 /MediaBox [0 0 612 792] >>",
        "<< /Type /Page /Parent 2 0 R /Annots [10 0 R 11 0 R 12 0 R] >>",
        "<< /Title (Rich file) /Author (Ada) /CreationDate (D:20240102030405Z) >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /Type /Page /Parent 2 0 R >>",
        "<< /First 8 0 R >>",
        "<< /Title (Part one) /First 9 0 R /Dest [3 0 R] >>",
        "<< /Title (Section) /Dest [5 0 R /XYZ 0 396 0] >>",
        "<< /Subtype /Widget /FT /Tx /T (name) /V (old) /Rect [100 700 300 720] >>",
        "<< /Subtype /Widget /FT /Btn /T (ok) /AS /Off /Rect [100 660 120 680]
         /AP << /N << /Yes 15 0 R /Off 15 0 R >> >> >>",
        "<< /Subtype /Widget /FT /Ch /Ff 131072 /T (pick) /V (b) /Opt [(a) (b)] /Rect [100 600 300 620] >>",
        "<< /Type /Filespec /UF (../notes.txt) /EF << /F 14 0 R >> >>",
        "<< /Length 5 >>\nstream\nhello\nendstream",
        "<< /Subtype /Form /BBox [0 0 1 1] /Length 0 >>\nstream\n\nendstream",
    ]
    .map(str::to_owned)
    .to_vec();
    let mut out = String::from("%PDF-1.6\n");
    let mut table = String::new();
    for (i, body) in objects.iter_mut().enumerate() {
        table += &format!("{:010} 00000 n \n", out.len());
        out += &format!("{} 0 obj\n{body}\nendobj\n", i + 1);
    }
    let (n, at) = (objects.len() + 1, out.len());
    out += &format!(
        "xref\n0 {n}\n0000000000 65535 f \n{table}trailer\n<< /Size {n} /Root 1 0 R /Info 4 0 R >>
startxref\n{at}\n%%EOF"
    );
    out.into_bytes()
}

#[test]
fn the_sidebar_leads_through_the_document() {
    let h = open(rich_pdf());
    // Outline rows open one level at a time and scroll to their place.
    until_layout(&h, |l| l.text.contains("Part one").then_some(()));
    assert!(!h.layout.last().text.contains("Section"));
    choose(&h, "sidebar");
    choose(&h, "tab:1");
    choose(&h, "open:0");
    choose(&h, "item:1");
    let half = |e: &EngineEvent| matches!(e, EngineEvent::ScrollTo(p) if p.y > 1000.0);
    h.until(half);
    // A thumbnail goes to its page.
    choose(&h, "tab:0");
    choose(&h, "page:0");
    h.until(|e| matches!(e, EngineEvent::ScrollTo(p) if p.y == 0.0));
    let small = |r: &(usize, u32, u32)| r.1 == 108;
    assert!(!h.media.pdf_renders.lock().unwrap().iter().any(small));

    // Attached files are saved under a plain name.
    choose(&h, "tab:2");
    choose(&h, "file:0");
    let (name, body) = saved(&h);
    assert_eq!(body, b"hello");
    assert!(
        name.ends_with("notes.txt") && !name.contains(['/', '\\']),
        "{name}"
    );

    // The properties, closed with Escape.
    choose(&h, "more");
    choose(&h, "properties");
    let text = until_layout(&h, |l| {
        l.text
            .contains("Document properties")
            .then(|| l.text.clone())
            .filter(|t| t.contains("File name:"))
    });
    for fact in [
        "report.pdf",
        "Ada",
        "1/2/24, 3:04:05 AM",
        "1.6",
        "8.50 \u{D7} 11.00 in",
    ] {
        assert!(text.contains(fact), "{fact} is missing in {text}");
    }
    h.input(key(NamedKey::Escape));
    until_layout(&h, |l| (!l.text.contains("File name:")).then_some(()));

    // Two pages side by side: page 3 is in the second row, the rows are
    // 10 px apart.
    choose(&h, "more");
    choose(&h, "spreads");
    choose(&h, "tab:0");
    choose(&h, "page:2");
    let row = 1066.0 * auto_zoom();
    h.until(|e| matches!(e, EngineEvent::ScrollTo(p) if (p.y - row).abs() < 1.0));
    choose(&h, "page:1");
    h.until(|e| matches!(e, EngineEvent::ScrollTo(p) if p.y == 0.0));
    choose(&h, "more");
    choose(&h, "spreads");

    // Presenting fits the page's height; the space bar turns pages and
    // Escape ends it.
    choose(&h, "more");
    choose(&h, "present");
    let z = 600.0 / 1066.0;
    assert!(rendered(
        &h,
        (
            0,
            (816.0f32 * z).round() as u32,
            (1056.0f32 * z).round() as u32
        )
    ));
    h.input(InputEvent::KeyDown(KeyEvent {
        key: Key::Character(' '),
        modifiers: Modifiers::default(),
        repeat: false,
    }));
    let page = 1070.0 * z;
    h.until(|e| matches!(e, EngineEvent::ScrollTo(p) if (p.y - page).abs() < 0.1));
    h.input(key(NamedKey::Escape));
    h.shutdown();
}

#[test]
fn form_fields_are_filled_in_and_saved() {
    let body = rich_pdf();
    let h = open(body.clone());
    let fields = until_layout(&h, |l| (l.fields.len() == 3).then(|| l.fields.clone()));
    let before = h.media.pdf_updates.lock().unwrap().len();
    let changed = |count: usize| {
        for _ in 0..200 {
            let updates = h.media.pdf_updates.lock().unwrap();
            if updates.len() >= before + count {
                return updates.last().unwrap().clone();
            }
            drop(updates);
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the change did not reach the renderer");
    };
    // Typing in a text field; Enter makes it take effect.
    click(&h, point_of(&h, fields[0]));
    h.input(ctrl('a'));
    type_text(&h, "Zo\u{EB}");
    h.input(key(NamedKey::Enter));
    let update = String::from_utf8_lossy(&changed(1)).into_owned();
    // As UTF-16, and written out for the renderer.
    assert!(
        update.contains("FEFF005A006F00EB") && update.contains("<5A6FEB> Tj"),
        "{update}"
    );
    // A check box.
    click(&h, point_of(&h, fields[1]));
    assert!(String::from_utf8_lossy(&changed(2)).contains("/AS /Yes"));

    // Ctrl+S asks which version to save.
    h.input(ctrl('s'));
    choose(&h, "save-original");
    assert_eq!(saved(&h).1, body);
    h.input(ctrl('s'));
    choose(&h, "save-changed");
    let (name, copy) = saved(&h);
    assert_eq!(name, "report.pdf");
    assert!(copy.starts_with(&body) && copy.len() > body.len());
    h.shutdown();
    // The copy opens with the values, and is not changed any more.
    let h = open(copy.clone());
    let l = until_layout(&h, |l| (l.fields.len() == 3).then(|| l.clone()));
    let name = l.controls.get(&l.fields[0]).and_then(|c| c.value.clone());
    assert_eq!(name.as_deref(), Some("Zo\u{EB}"));
    assert!(l.checked.contains(&l.fields[1]));
    h.input(ctrl('s'));
    assert_eq!(saved(&h).1, copy);
    h.shutdown();
}

#[test]
fn large_zooms_render_tiles_of_what_is_in_view() {
    let h = open(PDF_BODY.to_vec());
    h.media.pdf_renders.lock().unwrap().clear();
    h.navigate(&format!("{PDF}#zoom=500"));
    // 4080 × 5280 px would be 82 MB: a small backdrop and tiles instead.
    assert!(rendered(&h, (0, 768, 768)));
    std::thread::sleep(Duration::from_millis(100));
    let renders = h.media.pdf_renders.lock().unwrap().clone();
    assert!(renders.iter().all(|r| r.1 * r.2 <= 1 << 20), "{renders:?}");
    // The 800 × 544 px in view touch four tiles at most.
    let tiles = renders
        .iter()
        .filter(|r| r.0 == 0 && r.1 <= 768 && r.2 <= 768);
    assert!((1..=4).contains(&tiles.count()), "{renders:?}");
    // They are drawn pixel for pixel.
    let events = h.until(|e| {
        let list = frames(std::slice::from_ref(e))
            .pop()
            .map(|f| f.display_list.clone());
        list.is_some_and(|l| {
            l.items.iter().any(|i| {
                matches!(i, DisplayItem::Image { rect, image, .. }
                    if image.width == 768 && rect.width == 768.0 && rect.x.fract() == 0.0)
            })
        })
    });
    assert!(!events.is_empty());
    h.shutdown();
}
