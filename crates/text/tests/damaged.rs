//! Web fonts over damaged files: decoding, metrics, shaping and glyphs.

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::style::{
    Direction, FontDisplay, FontFace, FontFamily, FontSource, FontStyle, FontWeight,
};
use lumen_common::text::{FontDescriptor, FontScope, GlyphKey, TextSystem};
use lumen_damage::{Check, Meter, shape};
use lumen_text::LumenTextSystem;

#[global_allocator]
static METER: Meter = Meter;

thread_local! {
    // (Not a part of what is measured but once.)
    static TEXT: LumenTextSystem = LumenTextSystem::new();
}

/// Uses a font as a page does; whether it was accepted.
fn read(bytes: &[u8]) -> bool {
    TEXT.with(|text| {
        let scope = FontScope::new_unique();
        let face = FontFace {
            family: "Damaged".into(),
            sources: Arc::from([FontSource::Url {
                url: Url::parse("https://a.example/f").expect("a URL"),
                format: None,
            }]),
            weight: None,
            style: FontStyle::Normal,
            unicode_range: Arc::from([]),
            display: FontDisplay::Auto,
            overrides: Default::default(),
            settings: None,
            order: 0,
        };
        if text
            .register_web_font(scope, &face, bytes.to_vec())
            .is_err()
        {
            return false;
        }
        for (size, weight, style) in [
            (13.0, 400, FontStyle::Normal),
            (90.0, 800, FontStyle::Italic),
        ] {
            let font = FontDescriptor {
                families: Arc::from([FontFamily::Named("Damaged".into())]),
                size,
                weight: FontWeight(weight),
                style,
                scope,
                script: Default::default(),
                settings: None,
                spaced: false,
            };
            text.font_metrics(&font);
            text.em_ascent(&font);
            text.control_char_widths(&font);
            for direction in [Direction::Ltr, Direction::Rtl] {
                let shaped = text.shape_with_direction("fi Ab1/2 g\u{301}!", &font, direction);
                for glyph in shaped.glyphs.iter().take(12) {
                    let key = GlyphKey::new(glyph.font, glyph.glyph_id, size, 1);
                    if let Some(image) = text.rasterize_glyph(&key) {
                        assert!(!image.data.is_empty());
                    }
                    text.glyph_outline(glyph.font, glyph.glyph_id);
                }
            }
        }
        text.drop_font_scope(scope);
        true
    })
}

fn fonts() -> Vec<Vec<u8>> {
    [
        &include_bytes!("fixtures/Axes.ttf")[..],
        include_bytes!("../../shell/tests/fixtures/features.ttf"),
        include_bytes!("../../shell/tests/fixtures/line_metrics.ttf"),
        include_bytes!("fixtures/Color.ttf"),
        include_bytes!("fixtures/Outlines.otf"),
    ]
    .map(<[u8]>::to_vec)
    .into()
}

const WOFF2: &[u8] = include_bytes!("fixtures/AlfaSlabOne.woff2");
const SMALL_WOFF2: &[u8] = include_bytes!("fixtures/Color.woff2");
const SMALL_WOFF: &[u8] = include_bytes!("fixtures/Color.woff");

#[test]
fn the_samples_are_read() {
    for font in fonts() {
        assert!(read(&font));
    }
    for font in [WOFF2, SMALL_WOFF2, SMALL_WOFF] {
        assert!(read(font));
    }
}

lumen_damage::checks! {
    sfnt => Check::new(fonts())
        .shape(shape::FONT)
        .words(&["glyf", "loca", "CFF ", "COLR", "CPAL", "GSUB", "GPOS", "fvar", "gvar", "cmap"])
        .time(5000)
        .memory(256)
        .quick(400)
        .run(|bytes| { read(bytes); });
    woff => Check::new([SMALL_WOFF.to_vec()])
        .shape(shape::FONT)
        .time(5000)
        .memory(256)
        .quick(600)
        .run(|bytes| { read(bytes); });
    woff2 => Check::new([SMALL_WOFF2.to_vec(), WOFF2.to_vec()])
        .shape(shape::FONT)
        .time(5000)
        .memory(256)
        .quick(600)
        .run(|bytes| { read(bytes); });
}
