//! Web fonts (`@font-face`): registration per document scope, WOFF/WOFF2
//! decoding, matching before system fonts, `unicode-range`, private-use
//! icon glyphs, and freeing with the scope.
//!
//! `fixtures/AlfaSlabOne.woff2` is Alfa Slab One (latin subset, as served by
//! rust-lang.org), © JM Solé, SIL Open Font License 1.1.

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::style::{FontDisplay, FontFace, FontFamily, FontStyle, FontWeight};
use lumen_common::text::{FontDescriptor, FontScope, FontSettings, GlyphKey, TextSystem};
use lumen_text::LumenTextSystem;

const ALFA_WOFF2: &[u8] = include_bytes!("fixtures/AlfaSlabOne.woff2");

fn face(family: &str, weight: (u16, u16), style: FontStyle, ranges: &[(u32, u32)]) -> FontFace {
    FontFace {
        family: family.into(),
        sources: Arc::from([lumen_common::style::FontSource::Url {
            url: Url::parse("https://example.com/f.woff2").unwrap(),
            format: None,
        }]),
        weight: Some((FontWeight(weight.0), FontWeight(weight.1))),
        style,
        unicode_range: Arc::from(ranges),
        display: FontDisplay::Auto,
        overrides: Default::default(),
        settings: None,
        order: 0,
    }
}

fn desc(family: &str, scope: FontScope) -> FontDescriptor {
    FontDescriptor {
        families: Arc::from([FontFamily::Named(family.into()), FontFamily::Serif]),
        size: 40.0,
        weight: FontWeight::NORMAL,
        style: FontStyle::Normal,
        scope,
        script: Default::default(),
        settings: None,
        spaced: false,
    }
}

/// A WOFF 1.0 file wrapping `sfnt` with every table stored uncompressed.
fn woff1(sfnt: &[u8]) -> Vec<u8> {
    let be16 = |at: usize| u16::from_be_bytes([sfnt[at], sfnt[at + 1]]);
    let be32 = |at: usize| u32::from_be_bytes(sfnt[at..at + 4].try_into().unwrap());
    let n = usize::from(be16(4));
    let records: Vec<(u32, u32, u32, u32)> = (0..n)
        .map(|i| {
            let r = 12 + 16 * i;
            (be32(r), be32(r + 4), be32(r + 8), be32(r + 12))
        })
        .collect();
    let pad = |len: usize| (len + 3) & !3;
    let total_sfnt = 12 + 16 * n + records.iter().map(|r| pad(r.3 as usize)).sum::<usize>();
    let mut out = Vec::new();
    let mut offset = 44 + 20 * n;
    let mut dir = Vec::new();
    let mut data = Vec::new();
    for &(tag, checksum, at, len) in &records {
        for v in [tag, offset as u32, len, len, checksum] {
            dir.extend_from_slice(&v.to_be_bytes());
        }
        data.extend_from_slice(&sfnt[at as usize..(at + len) as usize]);
        data.resize(pad(data.len()), 0);
        offset = 44 + 20 * n + data.len();
    }
    out.extend_from_slice(b"wOFF");
    out.extend_from_slice(&be32(0).to_be_bytes());
    out.extend_from_slice(&((44 + dir.len() + data.len()) as u32).to_be_bytes());
    out.extend_from_slice(&(n as u16).to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&(total_sfnt as u32).to_be_bytes());
    out.extend_from_slice(&[0, 1, 0, 0]);
    out.extend_from_slice(&[0; 20]);
    out.extend(dir);
    out.extend(data);
    out
}

fn system_font(file: &str) -> Option<Vec<u8>> {
    let path = std::path::Path::new("C:/Windows/Fonts").join(file);
    match std::fs::read(&path) {
        Ok(data) => Some(data),
        Err(_) => {
            eprintln!("skipping: {} is not installed", path.display());
            None
        }
    }
}

#[test]
fn woff2_face_matches_only_in_its_scope_and_is_freed_with_it() {
    let text = LumenTextSystem::new();
    let scope = FontScope::new_unique();
    let other = FontScope::new_unique();
    let before = text.shape("Rust", &desc("Alfa Test", scope));
    text.register_web_font(
        scope,
        &face("Alfa Test", (400, 400), FontStyle::Normal, &[]),
        ALFA_WOFF2.to_vec(),
    )
    .expect("Alfa Slab One WOFF2 registers");

    let web = text.shape("Rust", &desc("ALFA test", scope));
    assert!(web.glyphs.iter().all(|g| g.glyph_id != 0));
    assert_ne!(
        web.glyphs[0].font, before.glyphs[0].font,
        "cached fallback shape was dropped"
    );
    assert!(
        (web.width - before.width).abs() > 1.0,
        "Alfa Slab One {} vs fallback {}",
        web.width,
        before.width
    );
    let glyph = GlyphKey::new(web.glyphs[0].font, web.glyphs[0].glyph_id, 40.0, 0);
    assert!(text.rasterize_glyph(&glyph).is_some());

    // Another document (and the browser chrome) never sees it.
    let elsewhere = text.shape("Rust", &desc("Alfa Test", other));
    let unscoped = text.shape("Rust", &desc("Alfa Test", FontScope::NONE));
    assert_eq!(elsewhere.glyphs[0].font, unscoped.glyphs[0].font);
    assert_ne!(elsewhere.glyphs[0].font, web.glyphs[0].font);

    text.drop_font_scope(scope);
    let after = text.shape("Rust", &desc("Alfa Test", scope));
    assert_eq!(after.glyphs[0].font, unscoped.glyphs[0].font);
    assert!(
        text.rasterize_glyph(&glyph).is_none(),
        "the face's glyphs are gone"
    );
    text.drop_font_scope(scope);
}

#[test]
fn invalid_data_and_unscoped_registration_fail() {
    let text = LumenTextSystem::new();
    let f = face("X", (400, 400), FontStyle::Normal, &[]);
    assert!(
        text.register_web_font(FontScope::new_unique(), &f, b"<html>".to_vec())
            .is_err()
    );
    assert!(
        text.register_web_font(FontScope::NONE, &f, ALFA_WOFF2.to_vec())
            .is_err()
    );
    let mut truncated = ALFA_WOFF2.to_vec();
    truncated.truncate(400);
    assert!(
        text.register_web_font(FontScope::new_unique(), &f, truncated)
            .is_err()
    );
}

#[test]
fn woff1_icon_font_draws_private_use_glyphs() {
    let Some(ttf) = system_font("segmdl2.ttf") else {
        return;
    };
    let text = LumenTextSystem::new();
    let scope = FontScope::new_unique();
    let icon = "\u{E700}"; // GlobalNavigationButton
    assert_eq!(
        text.shape(icon, &desc("Icons", scope)).glyphs[0].glyph_id,
        0
    );
    text.register_web_font(
        scope,
        &face("Icons", (400, 400), FontStyle::Normal, &[]),
        woff1(&ttf),
    )
    .expect("WOFF1 registers");
    let shaped = text.shape(icon, &desc("Icons", scope));
    assert_ne!(shaped.glyphs[0].glyph_id, 0, "PUA glyph from the icon font");
    let key = GlyphKey::new(shaped.glyphs[0].font, shaped.glyphs[0].glyph_id, 40.0, 0);
    assert!(text.rasterize_glyph(&key).is_some());
    text.drop_font_scope(scope);
}

#[test]
fn unicode_range_limits_the_face_and_weights_pick_the_best_face() {
    let (Some(regular), Some(bold)) = (system_font("arial.ttf"), system_font("arialbd.ttf")) else {
        return;
    };
    let text = LumenTextSystem::new();
    let scope = FontScope::new_unique();
    // Upper case only: lower case falls back to the next family.
    text.register_web_font(
        scope,
        &face("Ranged", (400, 400), FontStyle::Normal, &[(0x41, 0x5A)]),
        regular.clone(),
    )
    .unwrap();
    let shaped = text.shape("Ab", &desc("Ranged", scope));
    assert_ne!(shaped.glyphs[0].font, shaped.glyphs[1].font);

    text.register_web_font(
        scope,
        &face("W", (100, 500), FontStyle::Normal, &[]),
        regular,
    )
    .unwrap();
    text.register_web_font(scope, &face("W", (600, 900), FontStyle::Normal, &[]), bold)
        .unwrap();
    let at = |weight: u16| {
        let d = FontDescriptor {
            weight: FontWeight(weight),
            ..desc("W", scope)
        };
        text.shape("Hello", &d)
    };
    let (light, normal, heavy) = (at(300), at(400), at(800));
    assert_eq!(light.glyphs[0].font, normal.glyphs[0].font);
    assert_ne!(heavy.glyphs[0].font, normal.glyphs[0].font);
    assert!(heavy.width > normal.width);
    text.drop_font_scope(scope);
}

/// A variable face registered without `font-weight` (`auto`) varies its
/// `wght` axis for bold requests, as Chrome does; with an explicit
/// `normal` it stays at 400 and is emboldened (same widths).
#[test]
fn auto_weight_variable_faces_follow_the_requested_weight() {
    let Some(data) = system_font("SegUIVar.ttf") else {
        return;
    };
    let text = LumenTextSystem::new();
    let width = |weight: Option<(u16, u16)>, request: u16| {
        let scope = FontScope::new_unique();
        let mut f = face("V", (400, 400), FontStyle::Normal, &[]);
        f.weight = weight.map(|(a, b)| (FontWeight(a), FontWeight(b)));
        text.register_web_font(scope, &f, data.clone())
            .expect("Segoe UI Variable registers");
        let shaped = text.shape(
            "Weight",
            &FontDescriptor {
                weight: FontWeight(request),
                ..desc("V", scope)
            },
        );
        text.drop_font_scope(scope);
        shaped.width
    };
    assert!(width(None, 700) > width(None, 400) + 1.0);
    assert_eq!(width(Some((400, 400)), 700), width(Some((400, 400)), 400));
}

/// Each optical size and variation setting is its own instance: its metrics
/// and outlines go together, and a setting outside the axis is clamped.
#[test]
fn variable_faces_take_sizes_and_settings() {
    let text = LumenTextSystem::new();
    let scope = FontScope::new_unique();
    let f = face("Axes", (100, 900), FontStyle::Normal, &[]);
    text.register_web_font(scope, &f, include_bytes!("fixtures/Axes.ttf").to_vec())
        .expect("the variable font registers");
    let glyph = |size: f32, axes: Option<&str>| {
        let d = FontDescriptor {
            size,
            settings: axes.map(|axes| {
                let axes = FontSettings::tagged(axes, |v| v.parse().ok().map(f32::to_bits));
                Arc::new(FontSettings {
                    axes,
                    ..FontSettings::default()
                })
            }),
            ..desc("Axes", scope)
        };
        let g = text.shape("a", &d).glyphs[0];
        let image = text.rasterize_glyph(&GlyphKey::new(g.font, g.glyph_id, size, 0));
        // The box of `a` is its advance less 0.05 em on each side.
        (
            g.x_advance,
            image.expect("an image").width as f32 + 0.1 * size,
        )
    };
    for (settings, advance) in [
        (None, 24.0),
        (Some("\"opsz\" 14"), 48.0),
        (Some("\"opsz\" 900"), 24.0),
        (Some("\"wght\" 900, \"opsz\" 14"), 64.0),
    ] {
        let (got, drawn) = glyph(80.0, settings);
        assert!((got - advance).abs() < 0.1, "{settings:?}: {got}");
        assert!((drawn - advance).abs() < 2.5, "{settings:?}: {drawn}");
    }
    text.drop_font_scope(scope);
}
