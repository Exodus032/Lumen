//! Acceptance tests against the real system fonts. Tests needing a specific
//! font skip (with a message) when it is not installed.

use std::sync::Arc;

use lumen_common::style::{Direction, FontFamily, FontStyle, FontWeight};
use lumen_common::text::{
    BreakOpportunity, FontDescriptor, GlyphFormat, GlyphKey, ShapedText, TextSystem,
};
use lumen_text::{GLYPH_CACHE_BUDGET, LumenTextSystem, SHAPE_CACHE_BUDGET};

fn desc(
    families: &[FontFamily],
    size: f32,
    weight: FontWeight,
    style: FontStyle,
) -> FontDescriptor {
    FontDescriptor {
        families: Arc::from(families),
        size,
        weight,
        style,
        scope: lumen_common::text::FontScope::NONE,
        script: Default::default(),
        settings: None,
        spaced: false,
    }
}

fn arial(size: f32) -> FontDescriptor {
    desc(
        &[FontFamily::Named("Arial".into()), FontFamily::SansSerif],
        size,
        FontWeight::NORMAL,
        FontStyle::Normal,
    )
}

fn system_with(families: &[&str]) -> Option<LumenTextSystem> {
    let text = LumenTextSystem::new();
    match families.iter().find(|f| !text.has_family(f)) {
        Some(missing) => {
            eprintln!("skipping: font family {missing:?} is not installed");
            None
        }
        None => Some(text),
    }
}

fn system_with_any(families: &[&str]) -> Option<LumenTextSystem> {
    let text = LumenTextSystem::new();
    if families.iter().any(|f| text.has_family(f)) {
        Some(text)
    } else {
        eprintln!("skipping: none of {families:?} is installed");
        None
    }
}

#[test]
fn arial_metrics() {
    let Some(text) = system_with(&["Arial"]) else {
        return;
    };
    let m = text.font_metrics(&arial(16.0));
    assert!((m.ascent - 14.5).abs() <= 1.5, "ascent {}", m.ascent);
    assert!(m.descent > 0.0 && m.descent < 8.0, "descent {}", m.descent);
    assert!(
        m.x_height > 4.0 && m.x_height < 12.0,
        "x-height {}",
        m.x_height
    );
    assert!(
        m.underline_offset > 0.0 && m.underline_thickness > 0.0,
        "{m:?}"
    );
    assert!(m.line_gap >= 0.0);
    // Metrics scale with size (whole pixels, as Chrome's) and match
    // shape()'s metrics.
    let m32 = text.font_metrics(&arial(32.0));
    assert!((m32.ascent - 2.0 * m.ascent).abs() <= 1.0);
    assert_eq!(m.ascent.fract(), 0.0);
    // Chrome's `normal` line height for 16 px Arial.
    assert_eq!(m.ascent + m.descent + m.line_gap, 18.0);
    assert_eq!(text.shape("x", &arial(16.0)).metrics, m);
}

#[test]
fn advance_widths() {
    let Some(text) = system_with(&["Arial"]) else {
        return;
    };
    let hello = text.shape("Hello", &arial(16.0));
    let hello_world = text.shape("Hello World", &arial(16.0));
    assert!(hello.width > 0.0);
    assert!(hello_world.width > hello.width);
    assert_eq!(hello.glyphs.len(), 5);
    let clusters: Vec<u32> = hello.glyphs.iter().map(|g| g.cluster).collect();
    assert_eq!(clusters, [0, 1, 2, 3, 4]);
    assert!(
        hello
            .glyphs
            .iter()
            .all(|g| g.glyph_id != 0 && g.font == hello.glyphs[0].font)
    );
    let sum: f32 = hello.glyphs.iter().map(|g| g.x_advance).sum();
    assert!((sum - hello.width).abs() < 1e-3);
    // width_of over the first word of "Hello World" equals "Hello" (no kerning across the space in Arial).
    assert!((hello_world.width_of(0..5) - hello.width).abs() < 0.5);
    // Twice the size, twice the width.
    let big = text.shape("Hello", &arial(32.0));
    assert!((big.width - 2.0 * hello.width).abs() < 0.01);
}

#[test]
fn bold_is_wider_than_regular() {
    let Some(text) = system_with(&["Arial"]) else {
        return;
    };
    let regular = text.shape("Hello World", &arial(16.0));
    let bold_desc = FontDescriptor {
        weight: FontWeight::BOLD,
        ..arial(16.0)
    };
    let bold = text.shape("Hello World", &bold_desc);
    assert!(
        bold.width > regular.width,
        "bold {} regular {}",
        bold.width,
        regular.width
    );
    assert_ne!(bold.glyphs[0].font, regular.glyphs[0].font);
}

/// A family without a bold face is emboldened for bold requests, as in
/// Chrome: more ink, the regular widths (Impact ships one weight).
#[test]
fn bold_without_a_bold_face_is_synthesized() {
    let Some(text) = system_with(&["Impact"]) else {
        return;
    };
    let impact = |weight| {
        desc(
            &[FontFamily::Named("Impact".into())],
            36.0,
            weight,
            FontStyle::Normal,
        )
    };
    let regular = text.shape("Hello", &impact(FontWeight::NORMAL));
    let bold = text.shape("Hello", &impact(FontWeight::BOLD));
    assert_eq!(bold.width, regular.width);
    assert_ne!(bold.glyphs[0].font, regular.glyphs[0].font);
    let ink = |shaped: &ShapedText| {
        let g = &shaped.glyphs[0];
        let image = text
            .rasterize_glyph(&GlyphKey::new(g.font, g.glyph_id, 36.0, 0))
            .expect("glyph");
        image.data.iter().map(|&a| u32::from(a)).sum::<u32>()
    };
    assert!(
        ink(&bold) > ink(&regular) * 11 / 10,
        "{} vs {}",
        ink(&bold),
        ink(&regular)
    );
}

#[test]
fn italic_uses_a_distinct_face() {
    let Some(text) = system_with(&["Arial"]) else {
        return;
    };
    let italic = text.shape(
        "Hi",
        &FontDescriptor {
            style: FontStyle::Italic,
            ..arial(16.0)
        },
    );
    let regular = text.shape("Hi", &arial(16.0));
    assert_ne!(italic.glyphs[0].font, regular.glyphs[0].font);
    let key = GlyphKey::new(italic.glyphs[0].font, italic.glyphs[0].glyph_id, 16.0, 0);
    assert!(text.rasterize_glyph(&key).is_some());
}

#[test]
fn monospace_advances_are_equal() {
    let Some(text) = system_with(&["Consolas"]) else {
        return;
    };
    let mono = desc(
        &[FontFamily::Monospace],
        13.0,
        FontWeight::NORMAL,
        FontStyle::Normal,
    );
    let shaped = text.shape("iiWW.mm", &mono);
    let first = shaped.glyphs[0].x_advance;
    assert!(first > 0.0);
    assert!(
        shaped
            .glyphs
            .iter()
            .all(|g| (g.x_advance - first).abs() < 1e-4),
        "{:?}",
        shaped.glyphs
    );
}

#[test]
fn generic_and_unknown_families_resolve() {
    let Some(text) = system_with(&["Times New Roman", "Arial"]) else {
        return;
    };
    let size = 20.0;
    let serif = text.font_metrics(&desc(
        &[FontFamily::Serif],
        size,
        FontWeight::NORMAL,
        FontStyle::Normal,
    ));
    let unknown = text.font_metrics(&desc(
        &[FontFamily::Named("No Such Font Family 123".into())],
        size,
        FontWeight::NORMAL,
        FontStyle::Normal,
    ));
    let empty = text.font_metrics(&desc(&[], size, FontWeight::NORMAL, FontStyle::Normal));
    assert_eq!(
        unknown, serif,
        "unknown family falls back to the serif default"
    );
    assert_eq!(empty, serif);
    // Case-insensitive family names and the Helvetica alias reach Arial.
    let lower = text.shape(
        "abc",
        &desc(
            &[FontFamily::Named("aRiAl".into())],
            size,
            FontWeight::NORMAL,
            FontStyle::Normal,
        ),
    );
    let helvetica = text.shape(
        "abc",
        &desc(
            &[FontFamily::Named("Helvetica".into())],
            size,
            FontWeight::NORMAL,
            FontStyle::Normal,
        ),
    );
    let reference = text.shape("abc", &arial(size));
    assert_eq!(lower.glyphs, reference.glyphs);
    assert_eq!(helvetica.glyphs, reference.glyphs);
}

#[test]
fn line_breaks() {
    let text = LumenTextSystem::new();
    let font = arial(16.0);
    let shaped = text.shape("hello world", &font);
    assert_eq!(
        shaped.breaks,
        vec![BreakOpportunity {
            offset: 6,
            mandatory: false
        }]
    );
    let shaped = text.shape("a\nb", &font);
    assert_eq!(
        shaped.breaks,
        vec![BreakOpportunity {
            offset: 2,
            mandatory: true
        }]
    );
    // The newline itself is invisible: zero advance.
    let newline = shaped
        .glyphs
        .iter()
        .find(|g| g.cluster == 1)
        .expect("glyph for newline");
    assert_eq!(newline.x_advance, 0.0);
    assert!(text.shape("", &font).breaks.is_empty());
}

#[test]
fn cjk_falls_back_per_character() {
    let Some(text) =
        system_with_any(&["Microsoft YaHei", "SimSun", "Yu Gothic", "Noto Sans CJK SC"])
    else {
        return;
    };
    let shaped = text.shape("a你好b", &arial(16.0));
    assert_eq!(shaped.glyphs.len(), 4);
    assert!(
        shaped.glyphs.iter().all(|g| g.glyph_id != 0),
        "{:?}",
        shaped.glyphs
    );
    let clusters: Vec<u32> = shaped.glyphs.iter().map(|g| g.cluster).collect();
    assert_eq!(clusters, [0, 1, 4, 7]);
    let latin = shaped.glyphs[0].font;
    assert_ne!(
        shaped.glyphs[1].font, latin,
        "CJK glyphs come from a fallback face"
    );
    assert_eq!(
        shaped.glyphs[3].font, latin,
        "Latin after CJK returns to the primary face"
    );
    // Primary-font metrics even though most glyphs are from the fallback.
    assert_eq!(shaped.metrics, text.font_metrics(&arial(16.0)));
    // Fallback glyphs rasterize via their own key.
    let g = shaped.glyphs[1];
    let img = text
        .rasterize_glyph(&GlyphKey::new(g.font, g.glyph_id, 16.0, 0))
        .expect("CJK glyph image");
    assert_eq!(img.format, GlyphFormat::Alpha);
}

#[test]
fn combining_marks_stay_with_their_base() {
    let Some(text) = system_with(&["Arial"]) else {
        return;
    };
    let shaped = text.shape("e\u{301}x", &arial(16.0));
    assert!(
        shaped
            .glyphs
            .iter()
            .all(|g| g.font == shaped.glyphs[0].font)
    );
    assert!(shaped.glyphs.iter().all(|g| g.glyph_id != 0));
}

#[test]
fn emoji_rasterizes_to_rgba() {
    let Some(text) = system_with_any(&["Segoe UI Emoji", "Noto Color Emoji"]) else {
        return;
    };
    let shaped = text.shape("ok 😀", &arial(32.0));
    let emoji = shaped
        .glyphs
        .iter()
        .find(|g| g.cluster == 3)
        .expect("emoji glyph");
    assert_ne!(emoji.glyph_id, 0);
    assert_ne!(emoji.font, shaped.glyphs[0].font);
    let img = text
        .rasterize_glyph(&GlyphKey::new(emoji.font, emoji.glyph_id, 32.0, 0))
        .expect("emoji image");
    assert_eq!(img.format, GlyphFormat::Rgba);
    assert_eq!(img.data.len(), (img.width * img.height * 4) as usize);
    assert!(img.data.chunks_exact(4).any(|px| px[3] > 0));
    // Premultiplied: no channel exceeds alpha.
    assert!(
        img.data
            .chunks_exact(4)
            .all(|px| px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3])
    );
}

#[test]
fn glyph_a_rasterizes_to_alpha_mask() {
    let Some(text) = system_with(&["Arial"]) else {
        return;
    };
    let shaped = text.shape("A ", &arial(16.0));
    let a = shaped.glyphs[0];
    let img = text
        .rasterize_glyph(&GlyphKey::new(a.font, a.glyph_id, 16.0, 0))
        .expect("image for 'A'");
    assert_eq!(img.format, GlyphFormat::Alpha);
    assert!(img.width > 0 && img.height > 0);
    assert_eq!(img.data.len(), (img.width * img.height) as usize);
    assert!(img.data.iter().any(|&c| c > 128));
    // 'A' sits on the baseline: top ≈ cap height (~11.5 px for Arial 16 px).
    assert!((9..=14).contains(&img.top), "top {}", img.top);
    // Cached: the same Arc comes back.
    let again = text
        .rasterize_glyph(&GlyphKey::new(a.font, a.glyph_id, 16.0, 0))
        .unwrap();
    assert!(Arc::ptr_eq(&img, &again));
    // Space is empty.
    let space = shaped.glyphs[1];
    assert!(
        text.rasterize_glyph(&GlyphKey::new(space.font, space.glyph_id, 16.0, 0))
            .is_none()
    );
    // Unknown keys and absurd sizes never panic.
    assert!(
        text.rasterize_glyph(&GlyphKey::new(
            lumen_common::text::FontKey(u32::MAX - 1),
            1,
            16.0,
            0
        ))
        .is_none()
    );
    assert!(
        text.rasterize_glyph(&GlyphKey::new(a.font, a.glyph_id, f32::NAN, 0))
            .is_none()
    );
}

#[test]
fn caches_stay_under_budget() {
    let Some(text) = system_with(&["Arial"]) else {
        return;
    };
    let font = text.shape("A", &arial(16.0)).glyphs[0].font;
    let mut produced = 0usize;
    for i in 0..10_000u32 {
        let glyph_id = 1 + (i / 4) as u16 % 1500;
        let size = 40.0 + (i / 6000) as f32;
        let key = GlyphKey::new(font, glyph_id, size, (i % 4) as u8);
        if let Some(img) = text.rasterize_glyph(&key) {
            produced += img.data.len();
        }
        assert!(text.cache_usage().glyph_bytes <= GLYPH_CACHE_BUDGET);
    }
    assert!(
        produced > GLYPH_CACHE_BUDGET,
        "test must overflow the cache (produced {produced} bytes)"
    );
    let usage = text.cache_usage();
    assert!(usage.glyph_entries > 0);

    let long = "the quick brown fox jumps over the lazy dog ".repeat(4);
    for i in 0..3_000 {
        text.shape(&format!("{i} {long}"), &arial(12.0));
        assert!(text.cache_usage().shape_bytes <= SHAPE_CACHE_BUDGET);
    }
    assert!(text.cache_usage().shape_entries > 0);
}

#[test]
fn uncached_shaping_matches_cached_shaping() {
    let text = LumenTextSystem::new();
    let font = arial(14.0);
    for (s, dir) in [
        ("uncached field value r", Direction::Ltr),
        ("uncached field value ru", Direction::Ltr),
        ("שלום uncached", Direction::Rtl),
    ] {
        let uncached = text.shape_uncached(s, &font, dir);
        assert_eq!(uncached, text.shape_with_direction(s, &font, dir), "{s:?}");
        // A cache hit is served too.
        assert_eq!(text.shape_uncached(s, &font, dir), uncached, "{s:?}");
    }
}

#[test]
fn shape_results_are_cached_and_stable() {
    let text = LumenTextSystem::new();
    let font = arial(14.0);
    let before = text.cache_usage();
    let first = text.shape("cache me if you can", &font);
    let mid = text.cache_usage();
    let second = text.shape("cache me if you can", &font);
    let after = text.cache_usage();
    assert_eq!(first, second);
    // Counters are process-wide (other tests run concurrently): only lower
    // bounds hold.
    assert!(mid.shape_misses > before.shape_misses);
    assert!(after.shape_hits > mid.shape_hits);
    // A different descriptor is a different cache entry.
    let bigger = text.shape("cache me if you can", &arial(28.0));
    assert!(bigger.width > first.width);
    // Separate handles share state (and therefore FontKeys).
    let other = LumenTextSystem::new();
    assert_eq!(other.shape("cache me if you can", &font), first);
}

#[test]
fn concurrent_shaping_from_8_threads() {
    let text = Arc::new(LumenTextSystem::new());
    let samples = [
        "Hello World",
        "a你好b",
        "monospace",
        "emoji 😀!",
        "line\nbreak",
        "e\u{301}",
    ];
    let reference: Vec<_> = samples
        .iter()
        .map(|s| text.shape(s, &arial(15.0)))
        .collect();
    let threads: Vec<_> = (0..8)
        .map(|t| {
            let text = Arc::clone(&text);
            let reference = reference.clone();
            std::thread::spawn(move || {
                for round in 0..50 {
                    for (s, expected) in samples.iter().zip(&reference) {
                        assert_eq!(&text.shape(s, &arial(15.0)), expected);
                    }
                    let unique = format!("thread {t} round {round}");
                    let shaped = text.shape(&unique, &arial(11.0 + t as f32));
                    assert_eq!(shaped.glyphs.len(), unique.chars().count());
                    let g = shaped.glyphs[0];
                    text.rasterize_glyph(&GlyphKey::new(
                        g.font,
                        g.glyph_id,
                        11.0 + t as f32,
                        (round % 4) as u8,
                    ));
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().expect("shaping thread panicked");
    }
}

fn clusters(shaped: &ShapedText) -> Vec<u32> {
    shaped.glyphs.iter().map(|g| g.cluster).collect()
}

#[test]
fn hebrew_shapes_right_to_left_in_visual_order() {
    let Some(text) = system_with(&["Arial"]) else {
        return;
    };
    let word = "שלום";
    let rtl = text.shape_with_direction(word, &arial(16.0), Direction::Rtl);
    let ltr = text.shape(word, &arial(16.0));
    assert_eq!(rtl.glyphs.len(), 4);
    assert!(rtl.glyphs.iter().all(|g| g.glyph_id != 0));
    // Visual order: the logically first letter is drawn rightmost.
    assert_eq!(clusters(&rtl), [6, 4, 2, 0]);
    assert_eq!(clusters(&ltr), [0, 2, 4, 6]);
    assert!(
        (rtl.width - ltr.width).abs() < 0.01,
        "{} vs {}",
        rtl.width,
        ltr.width
    );
    assert_eq!(rtl.breaks, ltr.breaks, "breaks stay logical");
    // Same glyphs, mirrored order.
    let mut ids: Vec<u16> = rtl.glyphs.iter().map(|g| g.glyph_id).collect();
    ids.reverse();
    assert_eq!(
        ids,
        ltr.glyphs.iter().map(|g| g.glyph_id).collect::<Vec<_>>()
    );
    // Logical break offsets and width_of still work on RTL output.
    let spaced = text.shape_with_direction("שלום עולם", &arial(16.0), Direction::Rtl);
    assert_eq!(
        spaced.breaks,
        [BreakOpportunity {
            offset: 9,
            mandatory: false
        }]
    );
    let first = spaced.width_of(0..9);
    assert!(first > 0.0 && first < spaced.width);
}

#[test]
fn rtl_brackets_are_mirrored() {
    let Some(text) = system_with(&["Arial"]) else {
        return;
    };
    let font = arial(16.0);
    let rtl = text.shape_with_direction("(א)", &font, Direction::Rtl);
    let close = text.shape(")", &font).glyphs[0].glyph_id;
    let open = text.shape("(", &font).glyphs[0].glyph_id;
    assert_eq!(clusters(&rtl), [3, 1, 0]);
    // Logical "(" (cluster 0, drawn rightmost) uses the ")" glyph.
    assert_eq!(rtl.glyphs[2].glyph_id, close);
    assert_eq!(rtl.glyphs[0].glyph_id, open);
}

#[test]
fn arabic_joins() {
    let Some(text) = system_with_any(&["Arial", "Segoe UI", "Tahoma"]) else {
        return;
    };
    let font = arial(20.0);
    // "سلام": lam + alef form a mandatory ligature, so fewer glyphs than chars.
    let word = "سلام";
    let shaped = text.shape_with_direction(word, &font, Direction::Rtl);
    assert!(shaped.glyphs.iter().all(|g| g.glyph_id != 0), "{shaped:?}");
    assert!(
        shaped.glyphs.len() < word.chars().count(),
        "{} glyphs for {} chars",
        shaped.glyphs.len(),
        word.chars().count()
    );
    let cl = clusters(&shaped);
    assert!(cl.windows(2).all(|w| w[0] >= w[1]), "descending: {cl:?}");
    // Joined forms differ from the isolated letters: initial seen differs.
    let joined = text.shape_with_direction("سس", &font, Direction::Rtl);
    let isolated = text.shape_with_direction("س", &font, Direction::Rtl);
    assert_eq!(joined.glyphs.len(), 2);
    assert_ne!(joined.glyphs[1].glyph_id, isolated.glyphs[0].glyph_id);
}

#[test]
fn rtl_mixed_script_falls_back_per_glyph() {
    let Some(text) = system_with(&["Arial"]) else {
        return;
    };
    if system_with_any(&["Microsoft YaHei", "SimSun", "Yu Gothic", "Noto Sans CJK SC"]).is_none() {
        return;
    }
    // Hebrew (Arial) then Han (fallback face) in one RTL run.
    let shaped = text.shape_with_direction("שלום你", &arial(16.0), Direction::Rtl);
    assert_eq!(shaped.glyphs.len(), 5);
    assert!(shaped.glyphs.iter().all(|g| g.glyph_id != 0), "{shaped:?}");
    // Logically last character is visually first (leftmost).
    assert_eq!(clusters(&shaped), [8, 6, 4, 2, 0]);
    let han = shaped.glyphs[0].font;
    assert!(shaped.glyphs[1..].iter().all(|g| g.font != han));
    assert!(
        shaped.glyphs[1..]
            .iter()
            .all(|g| g.font == shaped.glyphs[1].font)
    );
}

#[test]
fn shape_cache_distinguishes_directions() {
    let text = LumenTextSystem::new();
    let font = arial(13.0);
    let ltr = text.shape("direction key", &font);
    let rtl = text.shape_with_direction("direction key", &font, Direction::Rtl);
    let ltr_again = text.shape_with_direction("direction key", &font, Direction::Ltr);
    assert_eq!(ltr, ltr_again);
    assert_ne!(ltr.glyphs, rtl.glyphs);
    assert_eq!(rtl.glyphs.first().map(|g| g.cluster), Some(12));
    assert_eq!(ltr.glyphs.first().map(|g| g.cluster), Some(0));
    assert_eq!(
        text.shape_with_direction("direction key", &font, Direction::Rtl),
        rtl
    );
}

/// `font-stretch` picks a face of that width, or sets the `wdth` axis of a
/// variable font (Bahnschrift comes with Windows 10).
#[test]
fn font_stretch_narrows_a_variable_font() {
    let Some(system) = system_with(&["Bahnschrift"]) else {
        return;
    };
    let width = |stretch| {
        let families = [FontFamily::Named("Bahnschrift".into())];
        let mut font = desc(&families, 40.0, FontWeight::NORMAL, FontStyle::Normal);
        font.settings = Some(Arc::new(lumen_common::text::FontSettings {
            stretch,
            ..Default::default()
        }));
        system.shape("Hamburg", &font).width
    };
    assert!(width(750) < width(0) * 0.9, "{} {}", width(750), width(0));
    assert_eq!(width(1000), width(0));
}

/// A line shaped by word is its words and spaces one behind the other, also
/// out of the cache, which keeps it apart from the line shaped as a whole.
#[test]
fn words_are_shaped_by_themselves() {
    let text = LumenTextSystem::new();
    let font = arial(16.0);
    for (line, direction, parts) in [
        (
            "AV To  a",
            Direction::Ltr,
            vec!["AV", " ", "To", " ", " ", "a"],
        ),
        ("שלום עולם", Direction::Rtl, vec!["עולם", " ", "שלום"]),
    ] {
        let whole = text.shape_with_direction(line, &font, direction);
        let first = text.shape_words(line, &font, direction);
        assert_eq!(first, text.shape_words(line, &font, direction), "{line}");
        assert_eq!(whole, text.shape_with_direction(line, &font, direction));
        let shaped: Vec<_> = parts
            .iter()
            .map(|part| text.shape_with_direction(part, &font, direction))
            .collect();
        let width: f32 = shaped.iter().map(|s| s.width).sum();
        assert_eq!(first.width, width, "{line}");
        let ids = |s: &lumen_common::text::ShapedText| -> Vec<u16> {
            s.glyphs.iter().map(|g| g.glyph_id).collect()
        };
        let joined: Vec<u16> = shaped.iter().flat_map(ids).collect();
        assert_eq!(ids(&first), joined);
        // The clusters are those of the line.
        let clusters: Vec<u32> = first.glyphs.iter().map(|g| g.cluster).collect();
        assert_eq!(clusters.len(), line.chars().count());
        let mut sorted = clusters.clone();
        sorted.sort_unstable();
        let offsets: Vec<u32> = line.char_indices().map(|(i, _)| i as u32).collect();
        assert_eq!(sorted, offsets);
    }
}
