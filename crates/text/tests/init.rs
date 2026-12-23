//! Start-up behaviour, in its own test binary (= its own process) so the
//! font scan has not run yet when the test starts (PLAN.md §10.7:
//! `LumenTextSystem::new` ≤ 3 ms on the UI thread; the scan itself takes
//! 12–26 ms and now runs on a background thread).

use std::sync::Arc;
use std::time::Instant;

use lumen_common::style::{Direction, FontFamily, FontStyle, FontWeight};
use lumen_common::text::{FontDescriptor, TextSystem};
use lumen_text::LumenTextSystem;

#[test]
fn new_returns_before_the_font_scan_and_first_users_share_it() {
    let start = Instant::now();
    let text = LumenTextSystem::new();
    let new_ms = start.elapsed().as_secs_f64() * 1000.0;
    eprintln!("LumenTextSystem::new: {new_ms:.3} ms");
    // Generous bound for loaded machines; release builds measure ≈ 0.1 ms.
    assert!(new_ms < 8.0, "new() took {new_ms:.3} ms");

    // Several threads hit the text system while the scan may still be
    // running: they all wait for the one scan (no second database) and get
    // identical results, also identical to a later shape.
    let font = FontDescriptor {
        families: Arc::from([FontFamily::SansSerif]),
        size: 16.0,
        weight: FontWeight::NORMAL,
        style: FontStyle::Normal,
        scope: lumen_common::text::FontScope::NONE,
        script: Default::default(),
        settings: None,
        spaced: false,
    };
    let sample = "Lumen first shape";
    let results: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let text = LumenTextSystem::new();
                let font = font.clone();
                scope.spawn(move || {
                    (
                        text.shape_uncached(sample, &font, Direction::Ltr),
                        text.font_metrics(&font),
                    )
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let later = text.shape(sample, &font);
    assert!(!later.glyphs.is_empty());
    for (shaped, metrics) in &results {
        assert_eq!(shaped, &later);
        assert_eq!(metrics, &text.font_metrics(&font));
    }
}
