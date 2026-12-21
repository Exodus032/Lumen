//! Inner scroll containers: wheel routing into the nearest scrollable
//! ancestor, overscroll chaining to the document, `overscroll-behavior` and
//! element `scroll` events.

mod common;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use common::script::*;
use common::*;
use lumen_common::dom::Document;
use lumen_common::fakes::MapFetcher;
use lumen_common::msg::{EngineEvent, InputEvent};

/// `html > body > div#sc[data-scroll] > r1..r3` plus 40 filler rows (so the
/// document scrolls too) and a listener that logs the scroller's offset on
/// every `scroll` event.
fn scroller_page(attrs: &[(&str, &str)]) -> Document {
    page(|b| {
        let mut attrs = attrs.to_vec();
        attrs.push(("id", "sc"));
        attrs.push(("data-scroll", ""));
        let b = b
            .open("div", &attrs)
            .open("div", &[("id", "r1")])
            .text("one")
            .close()
            .open("div", &[("id", "r2")])
            .text("two")
            .close()
            .open("div", &[("id", "r3")])
            .text("three")
            .close()
            .close();
        let mut b = b;
        for _ in 0..40 {
            b = b.open("div", &[]).text("filler").close();
        }
        b.open("script", &[("id", "listener")])
            .text("listen scroll log-scroll #sc")
            .close()
    })
}

fn start(attrs: &[(&str, &str)]) -> (Harness, Document) {
    let doc = scroller_page(attrs);
    let fetcher = Arc::new(MapFetcher::new().with(HOME, "text/html", "<html>"));
    let (h, _shared) = scripted(fetcher, vec![doc.clone()]);
    h.layout.scroll.store(true, Ordering::SeqCst);
    h.navigate(HOME);
    h.until_loaded();
    (h, doc)
}

#[test]
fn wheel_latches_to_the_inner_container_then_chains_to_the_document() {
    let (h, doc) = start(&[]);
    let r2 = doc.element_by_id("r2").unwrap();
    let pos = point_of(&h, r2);

    // The container has 120 px of scroll range (140 px content, 20 px box).
    h.input(InputEvent::Wheel {
        pos,
        dx: 0.0,
        dy: 30.0,
    });
    let events = h.until(|e| matches!(e, EngineEvent::Console(m) if m.text.starts_with("scroll ")));
    assert!(
        !events.iter().any(|e| matches!(e, EngineEvent::ScrollTo(_))),
        "the document must not scroll while the container can"
    );
    let log = consoles(&events);
    assert!(
        log.iter().any(|l| l == "scroll 0 30 800 140 800 20"),
        "{log:?}"
    );

    // A wheel that runs the container to its end stops there (the scroll
    // latches to the scroller that moved, as in Chrome)…
    h.input(InputEvent::Wheel {
        pos,
        dx: 0.0,
        dy: 1000.0,
    });
    let events = h.until(|e| matches!(e, EngineEvent::Console(m) if m.text.starts_with("scroll ")));
    assert!(
        !events.iter().any(|e| matches!(e, EngineEvent::ScrollTo(_))),
        "the leftover must not scroll the document"
    );
    let log = consoles(&events);
    assert!(
        log.iter().any(|l| l == "scroll 0 120 800 140 800 20"),
        "the container reached its end: {log:?}"
    );

    // …and the next one, with the container at its end, chains to the
    // document.
    h.input(InputEvent::Wheel {
        pos,
        dx: 0.0,
        dy: 1000.0,
    });
    let events = h.until(|e| matches!(e, EngineEvent::ScrollTo(_)));
    let target = events
        .iter()
        .find_map(|e| match e {
            EngineEvent::ScrollTo(p) => Some(*p),
            _ => None,
        })
        .expect("document scroll");
    assert!(target.y > 900.0, "{target:?}");
    h.shutdown();
}

#[test]
fn overscroll_behavior_contain_stops_chaining_to_the_document() {
    let (h, doc) = start(&[("data-overscroll", "")]);
    let r2 = doc.element_by_id("r2").unwrap();
    let pos = point_of(&h, r2);
    h.input(InputEvent::Wheel {
        pos,
        dx: 0.0,
        dy: 1000.0,
    });
    let events = h.until(|e| matches!(e, EngineEvent::Console(m) if m.text.starts_with("scroll ")));
    assert!(
        !events.iter().any(|e| matches!(e, EngineEvent::ScrollTo(_))),
        "overscroll-behavior: contain keeps the leftover scroll"
    );
    let log = consoles(&events);
    assert!(
        log.iter().any(|l| l == "scroll 0 120 800 140 800 20"),
        "{log:?}"
    );
    // At its end the container still keeps the wheel from the document.
    h.input(InputEvent::Wheel {
        pos,
        dx: 0.0,
        dy: 1000.0,
    });
    let mut events = Vec::new();
    while let Some(e) = h.next_within(std::time::Duration::from_millis(300)) {
        events.push(e);
    }
    assert!(
        !events.iter().any(|e| matches!(e, EngineEvent::ScrollTo(_))),
        "overscroll-behavior: contain stops chaining: {events:?}"
    );
    h.shutdown();
}

/// An `overflow: hidden` container scrolls only programmatically: wheel
/// scrolling over it passes its whole delta on to the document.
#[test]
fn wheel_passes_through_overflow_hidden_containers() {
    let (h, doc) = start(&[("data-hidden-overflow", "")]);
    let r2 = doc.element_by_id("r2").unwrap();
    let pos = point_of(&h, r2);
    h.input(InputEvent::Wheel {
        pos,
        dx: 0.0,
        dy: 200.0,
    });
    let events = h.until(|e| matches!(e, EngineEvent::ScrollTo(_)));
    let target = events
        .iter()
        .find_map(|e| match e {
            EngineEvent::ScrollTo(p) => Some(*p),
            _ => None,
        })
        .expect("document scroll");
    assert!((target.y - 200.0).abs() < 0.5, "{target:?}");
    h.shutdown();
}
