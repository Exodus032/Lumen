//! iframe: nested documents, painting, input and teardown.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::*;
use lumen_common::display::DisplayItem;
use lumen_common::fakes::{DocBuilder, MapFetcher};
use lumen_common::geom::Point;
use lumen_common::msg::{EngineCommand, EngineEvent, InputEvent, Modifiers, MouseButton};

fn home_with_frame(src: &str) -> lumen_common::dom::Document {
    DocBuilder::new(HOME)
        .open("html", &[])
        .open("body", &[])
        .open("p", &[])
        .text("before")
        .close()
        .open(
            "iframe",
            &[("src", src), ("width", "200"), ("height", "100")],
        )
        .close()
        .close()
        .finish()
}

fn frame_items(list: &lumen_common::display::DisplayList) -> Vec<&DisplayItem> {
    list.items
        .iter()
        .filter(|i| matches!(i, DisplayItem::Frame { .. }))
        .collect()
}

#[test]
fn same_origin_frame_renders_inside_the_parent_list() {
    let fetcher = Arc::new(
        MapFetcher::new()
            .with(HOME, "text/html", "<html><body>parent</body></html>")
            .with(
                "https://example.com/child.html",
                "text/html",
                "<html><body><p>inside</p></body></html>",
            ),
    );
    let parent = home_with_frame("/child.html");
    let h = Harness::new(fetcher, vec![parent]);
    h.navigate(HOME);
    let mut child_seen = false;
    for _ in 0..30 {
        let Some(event) = h.next_within(Duration::from_secs(5)) else {
            break;
        };
        if let EngineEvent::FrameReady(frame) = &event {
            for item in frame_items(&frame.display_list) {
                if let DisplayItem::Frame { content, rect, .. } = item
                    && let (Some(list), _, size) = content.snapshot()
                    && !list.items.is_empty()
                    && size.width > 0.0
                {
                    assert!(rect.width > 0.0 && rect.height > 0.0);
                    child_seen = true;
                }
            }
            if child_seen {
                break;
            }
        }
    }
    assert!(child_seen, "child frame painted inside the parent list");
    h.send(EngineCommand::Shutdown);
}

#[test]
fn srcdoc_frame_renders() {
    let fetcher =
        Arc::new(MapFetcher::new().with(HOME, "text/html", "<html><body>parent</body></html>"));
    let parent = DocBuilder::new(HOME)
        .open("html", &[])
        .open("body", &[])
        .open(
            "iframe",
            &[
                ("srcdoc", "<p>inside</p>"),
                ("width", "120"),
                ("height", "80"),
            ],
        )
        .close()
        .close()
        .finish();
    let h = Harness::new(fetcher, vec![parent]);
    h.navigate(HOME);
    let mut child_seen = false;
    for _ in 0..30 {
        let Some(event) = h.next_within(Duration::from_secs(5)) else {
            break;
        };
        if let EngineEvent::FrameReady(frame) = &event {
            for item in frame_items(&frame.display_list) {
                if let DisplayItem::Frame { content, rect, .. } = item
                    && let (Some(list), _, _) = content.snapshot()
                    && !list.items.is_empty()
                {
                    assert!(rect.width > 0.0 && rect.height > 0.0);
                    child_seen = true;
                }
            }
            if child_seen {
                break;
            }
        }
    }
    assert!(child_seen, "srcdoc frame painted");
    h.send(EngineCommand::Shutdown);
}

#[test]
fn clicks_inside_a_frame_do_not_activate_parent_links() {
    let fetcher = Arc::new(
        MapFetcher::new()
            .with(
                HOME,
                "text/html",
                "<html><body><a href='/away'>x</a></body></html>",
            )
            .with(
                "https://example.com/child.html",
                "text/html",
                "<html><body><a href='/inside'>in</a></body></html>",
            ),
    );
    let parent = home_with_frame("/child.html");
    let h = Harness::new(fetcher, vec![parent]);
    h.navigate(HOME);
    // Let the parent load and the frame paint.
    while h.next_within(Duration::from_millis(300)).is_some() {}
    let pos = Point::new(10.0, 30.0);
    h.input(InputEvent::MouseDown {
        pos,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
    });
    h.input(InputEvent::MouseUp {
        pos,
        button: MouseButton::Left,
        modifiers: Modifiers::default(),
    });
    let mut events = Vec::new();
    while let Some(event) = h.next_within(Duration::from_millis(500)) {
        events.push(event);
    }
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, EngineEvent::OpenUrl { .. })),
        "parent link must not activate: {events:?}"
    );
    h.send(EngineCommand::Shutdown);
}
