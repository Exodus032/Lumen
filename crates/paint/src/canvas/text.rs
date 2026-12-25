//! Fonts and lines of text of canvases: what `font` and the text attributes
//! ask for, the glyphs of a line in both directions, and `measureText()`.

use std::borrow::Cow;
use std::sync::Arc;

use lumen_common::canvas::TextPlace;
use lumen_common::style::{Direction, FontFamily, FontStyle, FontWeight};
use lumen_common::text::{
    FontCaps, FontDescriptor, FontMetrics, FontScope, FontScript, FontSettings, GlyphKey,
    ShapedGlyph, TextSystem,
};
use unicode_bidi::{BidiInfo, Level};

/// The font of a canvas as the drawing commands name it: a `font` shorthand
/// as `ctx.font` returns it, without `small-caps`. When a text attribute is
/// not at its default lines follow with `fontVariantCaps`, `fontKerning`,
/// `textRendering`, `fontStretch`, `letterSpacing` and `wordSpacing` in px
/// and the language.
#[derive(Clone, Debug, PartialEq)]
pub struct FontSpec {
    pub size: f32,
    pub weight: FontWeight,
    pub style: FontStyle,
    pub families: Vec<FontFamily>,
    settings: Option<Arc<FontSettings>>,
    script: FontScript,
    letter: f32,
    word: f32,
    /// Kerning and ligatures were asked for: they also go across spaces.
    /// (Else Blink shapes each word by itself.)
    whole: bool,
}

impl FontSpec {
    pub fn parse(input: &str) -> Option<FontSpec> {
        let mut lines = input.split('\n');
        let mut rest = lines.next()?.trim_start();
        let mut weight = FontWeight::NORMAL;
        let mut style = FontStyle::Normal;
        let size = loop {
            let (word, after) = rest.split_once(' ')?;
            rest = after.trim_start();
            if let Some(size) = word.strip_suffix("px").and_then(|n| n.parse::<f32>().ok()) {
                break size;
            }
            match word {
                "italic" => style = FontStyle::Italic,
                "bold" => weight = FontWeight::BOLD,
                n => weight = n.parse().map_or(weight, FontWeight),
            }
        };
        let families = parse_families(rest);
        if !(size >= 0.0 && size.is_finite()) || families.is_empty() {
            return None;
        }
        let mut spec = FontSpec {
            size,
            weight,
            style,
            families,
            settings: None,
            script: FontScript::default(),
            letter: 0.0,
            word: 0.0,
            whole: false,
        };
        if let Some(caps) = lines.next() {
            let mut next = || lines.next().unwrap_or_default();
            spec.attributes(caps, [next(), next(), next(), next(), next(), next()]);
        }
        Some(spec)
    }

    fn attributes(
        &mut self,
        caps: &str,
        [kerning, rendering, stretch, letter, word, lang]: [&str; 6],
    ) {
        let mut settings = FontSettings {
            caps: match caps {
                "small-caps" => FontCaps::Small,
                "all-small-caps" => FontCaps::AllSmall,
                "petite-caps" => FontCaps::Petite,
                "all-petite-caps" => FontCaps::AllPetite,
                "unicase" => FontCaps::Unicase,
                "titling-caps" => FontCaps::Titling,
                _ => FontCaps::Normal,
            },
            stretch: match stretch {
                "ultra-condensed" => 500,
                "extra-condensed" => 625,
                "condensed" => 750,
                "semi-condensed" => 875,
                "semi-expanded" => 1125,
                "expanded" => 1250,
                "extra-expanded" => 1500,
                "ultra-expanded" => 2000,
                _ => 0,
            },
            ..FontSettings::default()
        };
        if rendering == "optimizeSpeed" {
            settings
                .variants
                .extend([(*b"liga", 0), (*b"clig", 0), (*b"calt", 0)]);
        }
        match kerning {
            "none" => settings.variants.push((*b"kern", 0)),
            "normal" => settings.variants.push((*b"kern", 1)),
            _ => {}
        }
        if !lang.is_empty() && lang.is_ascii() {
            settings.language = Some(lang.into());
            self.script = FontScript::of_lang(lang);
        }
        self.whole = kerning == "normal"
            || kerning == "auto"
                && matches!(rendering, "optimizeLegibility" | "geometricPrecision");
        self.letter = letter.parse().unwrap_or(0.0);
        self.word = word.parse().unwrap_or(0.0);
        if settings != FontSettings::default() {
            self.settings = Some(Arc::new(settings));
        }
    }

    pub fn descriptor(&self) -> FontDescriptor {
        FontDescriptor {
            families: self.families.clone().into(),
            size: self.size,
            weight: self.weight,
            style: self.style,
            scope: FontScope::NONE,
            script: self.script,
            settings: self.settings.clone(),
            spaced: self.letter != 0.0,
        }
    }

    /// `content` as one line.
    pub(super) fn line(&self, content: &str, rtl: bool, system: &dyn TextSystem) -> Line {
        let font = self.descriptor();
        let blank = |c: char| c.is_ascii_whitespace() && c != ' ';
        let content = match content.contains(blank) {
            true => Cow::Owned(content.replace(blank, " ")),
            false => Cow::Borrowed(content),
        };
        let mut line = Line {
            glyphs: Vec::new(),
            width: 0.0,
            metrics: system.font_metrics(&font),
            size: self.size,
            em_ascent: system.em_ascent(&font),
        };
        // (No character before Hebrew goes to the left.)
        if !rtl && content.chars().all(|c| c < '\u{590}') {
            self.add(&content, false, &font, system, &mut line);
            return line;
        }
        let base = if rtl { Level::rtl() } else { Level::ltr() };
        let bidi = BidiInfo::new(&content, Some(base));
        for paragraph in &bidi.paragraphs {
            let (levels, runs) = bidi.visual_runs(paragraph, paragraph.range.clone());
            for run in runs {
                let backwards = levels[run.start].is_rtl();
                self.add(&content[run], backwards, &font, system, &mut line);
            }
        }
        line
    }

    /// Adds a run of one direction to `line`.
    fn add(
        &self,
        text: &str,
        rtl: bool,
        font: &FontDescriptor,
        system: &dyn TextSystem,
        line: &mut Line,
    ) {
        let direction = if rtl { Direction::Rtl } else { Direction::Ltr };
        let from = line.glyphs.len();
        let mut shape = |start: usize, part: &str| {
            let shaped = system.shape_with_direction(part, font, direction);
            line.width += shaped.width;
            line.glyphs
                .extend(shaped.glyphs.iter().map(|g| ShapedGlyph {
                    cluster: g.cluster + start as u32,
                    ..*g
                }));
        };
        if self.whole || !text.contains(' ') {
            shape(0, text);
        } else {
            let mut words: Vec<(usize, &str)> = Vec::new();
            let mut start = 0;
            for word in text.split_inclusive(' ') {
                let bare = word.strip_suffix(' ').unwrap_or(word);
                words.extend([(start, bare), (start + bare.len(), &word[bare.len()..])]);
                start += word.len();
            }
            words.retain(|(_, word)| !word.is_empty());
            if rtl {
                words.reverse();
            }
            for (start, word) in words {
                shape(start, word);
            }
        }
        if self.letter == 0.0 && self.word == 0.0 {
            return;
        }
        // Space goes after each character: after the last glyph of its
        // cluster, or before the first in text to the left.
        let glyphs = &mut line.glyphs[from..];
        for i in 0..glyphs.len() {
            let beside = if rtl { i.checked_sub(1) } else { Some(i + 1) };
            let cluster = glyphs[i].cluster;
            let inside = beside
                .and_then(|j| glyphs.get(j))
                .is_some_and(|g| g.cluster == cluster);
            if inside {
                continue;
            }
            let c = text[cluster as usize..].chars().next();
            let mut space = self.letter;
            if matches!(c, Some(' ' | '\u{a0}')) {
                space += self.word;
            }
            glyphs[i].x_advance += space;
            if rtl {
                glyphs[i].x_offset += space;
            }
            line.width += space;
        }
    }
}

/// Families as CSS writes them: names (quoted, or words) with commas between.
pub fn parse_families(input: &str) -> Vec<FontFamily> {
    let mut out = Vec::new();
    let mut name = String::new();
    let mut quote = None;
    let mut quoted = false;
    let mut chars = input.chars();
    let mut end = |name: &mut String, quoted: &mut bool| {
        let family = std::mem::take(name);
        let family = family.trim();
        if !family.is_empty() {
            out.push(match std::mem::take(quoted) {
                true => FontFamily::Named(family.to_owned()),
                false => family_of(family),
            });
        }
    };
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(_), '\\') => name.extend(chars.next()),
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => (quote, quoted) = (Some(c), true),
            (None, ',') => end(&mut name, &mut quoted),
            _ => name.push(c),
        }
    }
    end(&mut name, &mut quoted);
    out
}

fn family_of(name: &str) -> FontFamily {
    match &*name.to_ascii_lowercase() {
        "serif" => FontFamily::Serif,
        "sans-serif" => FontFamily::SansSerif,
        "monospace" => FontFamily::Monospace,
        "cursive" => FontFamily::Cursive,
        "fantasy" => FontFamily::Fantasy,
        "system-ui" => FontFamily::SystemUi,
        _ => FontFamily::Named(name.to_owned()),
    }
}

/// A line of text, its glyphs from left to right.
#[derive(Clone)]
pub(super) struct Line {
    pub glyphs: Vec<ShapedGlyph>,
    pub width: f32,
    metrics: FontMetrics,
    pub size: f32,
    em_ascent: f32,
}

impl Line {
    /// From the anchor to the left end.
    pub fn start(&self, place: TextPlace) -> f32 {
        match (place.align, place.rtl) {
            (0, false) | (1, true) | (2, _) => 0.0,
            (4, _) => -self.width / 2.0,
            _ => -self.width,
        }
    }

    /// How far the baseline that text is placed on lies above the alphabetic
    /// one.
    pub fn baseline(&self, place: TextPlace) -> f32 {
        let em_descent = self.size - self.em_ascent;
        match place.baseline {
            1 => self.em_ascent,
            2 => (self.em_ascent - em_descent) / 2.0,
            3 => -em_descent,
            4 => self.hanging(),
            5 => -self.metrics.descent,
            _ => 0.0,
        }
    }

    fn hanging(&self) -> f32 {
        self.metrics.ascent * 0.8
    }

    /// What the glyphs cover, from the start of the line on the alphabetic
    /// baseline: left, right, above, below.
    fn ink(&self, system: &dyn TextSystem) -> [f32; 4] {
        let mut ink: Option<[f32; 4]> = None;
        let mut pen = 0.0;
        for g in &self.glyphs {
            if let Some([l, r, a, d]) = glyph_box(g, self.size, system) {
                let x = pen + g.x_offset;
                let b = [x + l, x + r, a - g.y_offset, d + g.y_offset];
                ink = Some(ink.map_or(b, |i| {
                    [
                        i[0].min(b[0]),
                        i[1].max(b[1]),
                        i[2].max(b[2]),
                        i[3].max(b[3]),
                    ]
                }));
            }
            pen += g.x_advance;
        }
        ink.unwrap_or_default()
    }
}

/// The pixels a glyph covers around its origin: left, right, above, below.
fn glyph_box(g: &ShapedGlyph, size: f32, system: &dyn TextSystem) -> Option<[f32; 4]> {
    if let Some(image) = system.rasterize_glyph(&GlyphKey::new(g.font, g.glyph_id, size, 0)) {
        let (left, top) = (image.left as f32, image.top as f32);
        return Some([
            left,
            left + image.width as f32,
            top,
            image.height as f32 - top,
        ]);
    }
    // (Too large for a picture, or blank.)
    let outline = system.glyph_outline(g.font, g.glyph_id)?;
    let scale = size / outline.units_per_em.max(1.0);
    let &(x, y) = outline.points.first()?;
    let b = outline.points.iter().fold([x, x, y, y], |b, p| {
        [b[0].min(p.0), b[1].max(p.0), b[2].max(p.1), b[3].min(p.1)]
    });
    Some([
        (b[0] * scale).floor(),
        (b[1] * scale).ceil(),
        (b[2] * scale).ceil(),
        (-b[3] * scale).ceil(),
    ])
}

/// `measureText()`, see [`lumen_common::canvas::CanvasService::measure_text`].
pub(super) fn measure(
    font: &str,
    content: &str,
    place: TextPlace,
    system: &dyn TextSystem,
) -> [f32; 12] {
    let Some(spec) = FontSpec::parse(font) else {
        return [0.0; 12];
    };
    let line = spec.line(content, place.rtl, system);
    let [left, right, above, below] = line.ink(system);
    let (start, base) = (line.start(place), line.baseline(place));
    let m = line.metrics;
    [
        line.width,
        -(start + left),
        start + right,
        m.ascent - base,
        m.descent + base,
        above - base,
        below + base,
        line.em_ascent - base,
        line.size - line.em_ascent + base,
        line.hanging() - base,
        -base,
        -m.descent - base,
    ]
    // (No negative zeros.)
    .map(|v| v + 0.0)
}
