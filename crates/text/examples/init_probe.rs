//! Start-up timing of the text system (PLAN.md §10.7: `LumenTextSystem::new`
//! ≤ 3 ms on the UI thread). Prints wall time of `new()`, of the first shape
//! (which waits for the font scan if it is still running) and of a second,
//! uncached shape.
//!
//! `cargo run --release -p lumen-text --example init_probe`

use std::sync::Arc;
use std::time::Instant;

use lumen_common::style::{FontFamily, FontStyle, FontWeight};
use lumen_common::text::{FontDescriptor, TextSystem};
use lumen_text::LumenTextSystem;

fn ms(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1000.0
}

fn main() {
    let start = Instant::now();
    let text = LumenTextSystem::new();
    let new_ms = ms(start);

    let font = FontDescriptor {
        families: Arc::from([FontFamily::SansSerif]),
        size: 16.0,
        weight: FontWeight(400),
        style: FontStyle::Normal,
        scope: lumen_common::text::FontScope::NONE,
        script: Default::default(),
        settings: None,
        spaced: false,
    };
    let t = Instant::now();
    let first = text.shape("about:blank - Lumen", &font);
    let first_ms = ms(t);
    let t = Instant::now();
    let second = text.shape("New tab", &font);
    let second_ms = ms(t);
    println!(
        "new {new_ms:.3} ms; first shape {first_ms:.3} ms ({} glyphs); second shape {second_ms:.3} ms ({} glyphs); total {:.3} ms",
        first.glyphs.len(),
        second.glyphs.len(),
        ms(start)
    );
}
