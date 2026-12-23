//! `trim_caches`, in its own test binary so no concurrent test refills the
//! shared shape cache between the trim and the check.

use std::sync::Arc;

use lumen_common::style::{FontFamily, FontStyle, FontWeight};
use lumen_common::text::{FontDescriptor, TextSystem};
use lumen_text::LumenTextSystem;

#[test]
fn trim_empties_the_shape_cache_and_shaping_is_unchanged() {
    let text = LumenTextSystem::new();
    let font = FontDescriptor {
        families: Arc::from([FontFamily::SansSerif]),
        size: 15.0,
        weight: FontWeight::NORMAL,
        style: FontStyle::Normal,
        scope: lumen_common::text::FontScope::NONE,
        script: Default::default(),
        settings: None,
        spaced: false,
    };
    let runs: Vec<String> = (0..50).map(|i| format!("run number {i} of text")).collect();
    let before: Vec<_> = runs.iter().map(|r| text.shape(r, &font)).collect();
    let filled = text.cache_usage();
    assert!(filled.shape_entries >= runs.len());
    assert!(filled.shape_bytes > 0);

    // Another handle trims the same shared cache; glyphs stay.
    let glyph = before[0].glyphs[0];
    let key = lumen_common::text::GlyphKey::new(glyph.font, glyph.glyph_id, 15.0, 0);
    text.rasterize_glyph(&key);
    let glyphs = text.cache_usage().glyph_entries;
    LumenTextSystem::new().trim_caches();
    let trimmed = text.cache_usage();
    assert_eq!((trimmed.shape_entries, trimmed.shape_bytes), (0, 0));
    assert_eq!(trimmed.glyph_entries, glyphs);

    let misses = trimmed.shape_misses;
    for (run, old) in runs.iter().zip(&before) {
        assert_eq!(&text.shape(run, &font), old, "{run}");
    }
    assert_eq!(text.cache_usage().shape_misses, misses + runs.len() as u64);
}
