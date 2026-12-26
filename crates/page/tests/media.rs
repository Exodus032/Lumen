//! Page ⇄ script media wiring: a `<video src poster controls>` creates a
//! context, the scripted context attaches a surface, layout and paint see a
//! video, native-controls clicks reach `media_control`, and a removed
//! element loses its layout entry.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::script::{click, drain, page, scripted};
use common::*;
use lumen_common::display::DisplayItem;
use lumen_common::fakes::MapFetcher;
use lumen_common::geom::Point;
use lumen_common::layout::FragmentKind;
use lumen_common::media::{ControlsBar, controls_layout};

fn media_fetcher() -> MapFetcher {
    MapFetcher::new().with(HOME, "text/html", "<html>").with(
        "https://example.com/p.png",
        "image/png",
        "PNG",
    )
}

#[test]
fn video_surface_layout_paint_and_controls() {
    let doc = page(|b| {
        b.open(
            "video",
            &[
                ("id", "v"),
                ("src", "/clip.mp4"),
                ("poster", "/p.png"),
                ("controls", ""),
            ],
        )
        .close()
        .open("button", &[("id", "b"), ("onclick", "detach #v")])
        .text("x")
        .close()
    });
    let v = doc.element_by_id("v").expect("video");
    let b = doc.element_by_id("b").expect("button");
    let (h, shared) = scripted(Arc::new(media_fetcher()), vec![doc]);
    h.navigate(HOME);
    let events = h.until_loaded();
    let _ = drain(&h, Duration::from_millis(200));

    // Resource selection ran in a lazily created context.
    assert_eq!(
        shared
            .log()
            .iter()
            .filter(|e| e.starts_with("media-inserted"))
            .count(),
        1,
        "{:?}",
        shared.log()
    );
    let request = h.media.requests.lock().unwrap()[0]
        .clone()
        .expect("progressive player");
    assert_eq!(request.url.as_str(), "https://example.com/clip.mp4");
    assert_eq!(request.referrer.as_ref().map(|u| u.as_str()), Some(HOME));
    assert_eq!(request.top_level.as_ref().map(|u| u.as_str()), Some(HOME));
    assert_eq!(request.cache, lumen_common::net::CacheMode::NoStore);

    // Layout got the surface and the poster; paint emitted a Video item.
    assert!(
        h.layout.last().videos.contains(&v),
        "{:?}",
        h.layout.last().videos
    );
    let call = h.layout.last();
    let fragment = call
        .tree
        .fragments
        .iter()
        .find(|f| f.node == Some(v))
        .expect("video box");
    let FragmentKind::Video(video) = &fragment.kind else {
        panic!("expected a video fragment: {:?}", fragment.kind);
    };
    assert_eq!(video.controls, ControlsBar::VIDEO);
    assert!(video.poster.is_some(), "poster missing");
    let frames_list = frames(&events);
    let frame = *frames_list.last().expect("a frame");
    assert!(
        frame.display_list.items.iter().any(|item| matches!(
            item,
            DisplayItem::Video { rect, controls, .. }
                if *controls == ControlsBar::VIDEO && *rect == fragment.content_box()
        )),
        "{:?}",
        frame.display_list.items
    );

    // Native controls: the play rect starts playback.
    let content = fragment.content_box();
    let controls = controls_layout(content, ControlsBar::VIDEO, 10.0);
    click(&h, Point::new(controls.play.x + 2.0, controls.play.y + 2.0));
    let _ = drain(&h, Duration::from_millis(50));
    assert!(
        shared.log().iter().any(|e| e.contains("TogglePlay")),
        "{:?}",
        shared.log()
    );
    assert_eq!(h.media.player(0).calls.lock().unwrap().as_slice(), ["play"]);

    // A click at 50 % of the track seeks there.
    click(
        &h,
        Point::new(
            controls.track.x + controls.track.width / 2.0,
            controls.track.y + controls.track.height / 2.0,
        ),
    );
    let _ = drain(&h, Duration::from_millis(50));
    assert!(
        shared.log().iter().any(|e| e.contains("Seek(0.5")),
        "{:?}",
        shared.log()
    );
    assert!(
        h.media
            .player(0)
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c == "seek 5"),
        "{:?}",
        h.media.player(0).calls.lock().unwrap()
    );

    // A removed element has no box, but keeps its frames: canvases may draw
    // it, and it may be inserted again.
    click(&h, point_of(&h, b));
    let _ = drain(&h, Duration::from_millis(50));
    assert!(h.layout.last().videos.contains(&v));
    assert!(
        h.layout
            .last()
            .tree
            .fragments
            .iter()
            .all(|f| f.node != Some(v))
    );
    h.shutdown();
}
