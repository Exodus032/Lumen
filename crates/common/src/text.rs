//! Text contract: font matching, shaping, metrics and glyph rasterization.
//!
//! Implemented by `lumen-text` (`LumenTextSystem`). **One** instance per
//! process is shared by every tab and by the shell chrome, so font data and
//! glyph caches exist once. Layout does line breaking itself using
//! [`ShapedText::breaks`]; the text system never wraps.

use std::ops::Range;
use std::sync::Arc;

use crate::style::{ComputedStyle, Direction, FontFace, FontFamily, FontStyle, FontWeight};

/// The web fonts of one document: faces registered with
/// [`TextSystem::register_web_font`] are matched only by descriptors of the
/// same scope (before system fonts), so two tabs defining the same family
/// name never see each other's fonts. [`FontScope::NONE`] = system fonts
/// only (browser chrome, documents without `@font-face`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FontScope(pub u64);

impl FontScope {
    /// No web fonts.
    pub const NONE: FontScope = FontScope(0);

    /// A scope no other caller in this process has received (the page
    /// engine takes one per document).
    pub fn new_unique() -> FontScope {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        FontScope(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }
}

/// Opaque handle to a concrete font face, assigned by the [`TextSystem`] that
/// produced it. Only meaningful to that same instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FontKey(pub u32);

/// The scripts whose languages (`lang`) have their own platform fonts for the
/// generic families, and for the ideographs they share.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FontScript {
    #[default]
    Common,
    Japanese,
    Korean,
    SimplifiedHan,
    TraditionalHan,
    /// Cyrillic and Greek.
    Cyrillic,
    Arabic,
    Devanagari,
}

impl FontScript {
    /// The script of a language tag (`zh-Hant-TW`).
    pub fn of_lang(tag: &str) -> FontScript {
        let mut parts = tag.trim().split(['-', '_']);
        let language = parts.next().unwrap_or_default().to_ascii_lowercase();
        match language.as_str() {
            "ja" => FontScript::Japanese,
            "ko" => FontScript::Korean,
            "zh" => {
                let traditional = |p: &str| {
                    ["hant", "tw", "hk", "mo"]
                        .iter()
                        .any(|t| p.eq_ignore_ascii_case(t))
                };
                match parts.next() {
                    Some(p) if traditional(p) => FontScript::TraditionalHan,
                    _ => FontScript::SimplifiedHan,
                }
            }
            "ru" | "uk" | "be" | "bg" | "mk" | "sr" | "kk" | "ky" | "mn" | "tg" | "tt" | "el" => {
                FontScript::Cyrillic
            }
            "ar" | "fa" | "ur" | "ps" => FontScript::Arabic,
            "hi" | "mr" | "ne" => FontScript::Devanagari,
            _ => FontScript::Common,
        }
    }
}

/// `font-variant-caps`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FontCaps {
    #[default]
    Normal,
    Small,
    AllSmall,
    Petite,
    AllPetite,
    Unicase,
    Titling,
}

/// An OpenType tag and its value. Of several of one tag the last applies.
pub type TagValue = ([u8; 4], u32);

/// The font properties beyond family, size, weight and style, when some are
/// not initial (of an `@font-face` rule only `axes` and `features`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct FontSettings {
    /// `font-variation-settings` (values: `f32` bits).
    pub axes: Vec<TagValue>,
    /// `font-optical-sizing: none`.
    pub no_optical_sizing: bool,
    /// The features `font-kerning`, `font-variant-*` and `text-rendering`
    /// turn on and off.
    pub variants: Vec<TagValue>,
    /// `font-variant-alternates` features of single families (lowercase
    /// name), named by `@font-feature-values`.
    pub alternates: Vec<(Box<str>, Vec<TagValue>)>,
    pub caps: FontCaps,
    /// `font-feature-settings`.
    pub features: Vec<TagValue>,
    /// `font-synthesis-weight: none`, `-style`, `-small-caps`.
    pub no_fake_bold: bool,
    pub no_fake_italic: bool,
    pub no_fake_caps: bool,
    /// `font-stretch` in tenths of a percent (0: `normal`).
    pub stretch: u16,
    /// The language system: `font-language-override`, else the content
    /// language (`None` for English, whose forms are the fonts' default).
    pub language: Option<Box<str>>,
}

impl FontSettings {
    /// `"wght" 500, "opsz" 30` (`normal`: none), as `value` reads the parts
    /// after the tags.
    pub fn tagged(text: &str, value: impl Fn(&str) -> Option<u32>) -> Vec<TagValue> {
        let mut out = Vec::new();
        let mut rest = text;
        while let Some((_, tagged)) = rest.split_once('"') {
            let Some((tag, after)) = tagged.split_at_checked(4) else {
                break;
            };
            let after = after.strip_prefix('"').unwrap_or(after);
            let (part, next) = after.split_once(',').unwrap_or((after, ""));
            if let (Ok(tag), Some(value)) = (tag.as_bytes().try_into(), value(part.trim())) {
                out.push((tag, value));
            }
            rest = next;
        }
        out
    }
}

/// What font to use: the CSS font properties relevant for matching.
#[derive(Clone, Debug, PartialEq)]
pub struct FontDescriptor {
    /// Preference order; generic families map to platform fonts.
    pub families: Arc<[FontFamily]>,
    /// px.
    pub size: f32,
    pub weight: FontWeight,
    pub style: FontStyle,
    /// Whose web fonts may match (see [`FontScope`]).
    pub scope: FontScope,
    /// Which platform fonts the generic families are.
    pub script: FontScript,
    pub settings: Option<Arc<FontSettings>>,
    /// There is space between the letters: they form no ligatures.
    pub spaced: bool,
}

impl FontDescriptor {
    pub fn from_style(style: &ComputedStyle) -> FontDescriptor {
        FontDescriptor {
            families: style.font_family.clone(),
            size: style.font_size,
            weight: style.font_weight,
            style: style.font_style,
            scope: style.font_scope,
            script: style.font_script,
            settings: style.font_settings.clone(),
            spaced: style.letter_spacing != 0.0,
        }
    }
}

/// A text system whose descriptors without web fonts get those of a document
/// (canvases name fonts, not styles).
pub struct ScopedText<'a> {
    pub system: &'a dyn TextSystem,
    pub scope: FontScope,
}

impl ScopedText<'_> {
    fn scoped(&self, font: &FontDescriptor) -> FontDescriptor {
        FontDescriptor {
            scope: self.scope,
            ..font.clone()
        }
    }
}

impl TextSystem for ScopedText<'_> {
    fn font_metrics(&self, font: &FontDescriptor) -> FontMetrics {
        self.system.font_metrics(&self.scoped(font))
    }

    fn face_metrics(&self, key: FontKey, size: f32) -> Option<FontMetrics> {
        self.system.face_metrics(key, size)
    }

    fn control_char_widths(&self, font: &FontDescriptor) -> ControlCharWidths {
        self.system.control_char_widths(&self.scoped(font))
    }

    fn em_ascent(&self, font: &FontDescriptor) -> f32 {
        self.system.em_ascent(&self.scoped(font))
    }

    fn shape_with_direction(
        &self,
        text: &str,
        font: &FontDescriptor,
        direction: Direction,
    ) -> ShapedText {
        self.system
            .shape_with_direction(text, &self.scoped(font), direction)
    }

    fn shape_words(&self, text: &str, font: &FontDescriptor, direction: Direction) -> ShapedText {
        self.system.shape_words(text, &self.scoped(font), direction)
    }

    fn rasterize_glyph(&self, key: &GlyphKey) -> Option<Arc<GlyphImage>> {
        self.system.rasterize_glyph(key)
    }

    fn glyph_outline(&self, font: FontKey, glyph_id: u16) -> Option<GlyphOutline> {
        self.system.glyph_outline(font, glyph_id)
    }
}

/// Vertical metrics of the primary font in px (all non-negative).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FontMetrics {
    /// Distance from baseline up to the top of the em box / ascender.
    pub ascent: f32,
    /// Distance from baseline down to the descender.
    pub descent: f32,
    pub line_gap: f32,
    pub x_height: f32,
    /// Height of capital letters above the baseline (`text-box-edge: cap`).
    pub cap_height: f32,
    /// Distance **below** the baseline to the top of the underline.
    pub underline_offset: f32,
    pub underline_thickness: f32,
}

/// One shaped glyph. Glyphs are in **visual** order (left to right on
/// screen): for a right-to-left run the clusters therefore descend.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShapedGlyph {
    /// The face this glyph comes from (may differ per glyph due to fallback).
    pub font: FontKey,
    pub glyph_id: u16,
    /// Byte offset in the shaped text of the cluster this glyph belongs to.
    pub cluster: u32,
    /// Pen advance in px.
    pub x_advance: f32,
    /// Offsets from the pen position in px (y positive = down).
    pub x_offset: f32,
    pub y_offset: f32,
}

/// A position where a line may start (UAX #14).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BreakOpportunity {
    /// Byte offset of the first character of the next line.
    pub offset: usize,
    /// Forced break (after a newline character).
    pub mandatory: bool,
}

/// Result of shaping one run of text with one [`FontDescriptor`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShapedText {
    pub glyphs: Vec<ShapedGlyph>,
    /// Sum of advances, px.
    pub width: f32,
    /// Metrics of the primary (first matched) font.
    pub metrics: FontMetrics,
    /// Ascending; never contains offset 0; the end of text is included only
    /// if it is a mandatory break.
    pub breaks: Vec<BreakOpportunity>,
}

impl ShapedText {
    /// Total advance of the glyphs whose cluster lies in `bytes`.
    pub fn width_of(&self, bytes: Range<usize>) -> f32 {
        self.glyphs
            .iter()
            .filter(|g| bytes.contains(&(g.cluster as usize)))
            .map(|g| g.x_advance)
            .sum()
    }
}

/// Identifies one rasterized glyph image (cache key).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GlyphKey {
    pub font: FontKey,
    pub glyph_id: u16,
    /// `f32::to_bits` of the size in **device** px (CSS size × scale).
    pub size_bits: u32,
    /// Horizontal sub-pixel position bucket, 0..4 (quarter pixels).
    pub subpixel_x: u8,
}

impl GlyphKey {
    pub fn new(font: FontKey, glyph_id: u16, size_px: f32, subpixel_x: u8) -> GlyphKey {
        GlyphKey {
            font,
            glyph_id,
            size_bits: size_px.to_bits(),
            subpixel_x: subpixel_x.min(3),
        }
    }

    pub fn size_px(&self) -> f32 {
        f32::from_bits(self.size_bits)
    }
}

/// Pixel format of a [`GlyphImage`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GlyphFormat {
    /// 1 byte coverage per pixel; tinted with the text color.
    Alpha,
    /// 4 bytes premultiplied RGBA per pixel (color emoji); not tinted.
    Rgba,
}

/// A rasterized glyph bitmap in device pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlyphImage {
    /// Offset from the pen position (on the baseline) to the bitmap's left edge.
    pub left: i32,
    /// Distance from the baseline **up** to the bitmap's top edge.
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub format: GlyphFormat,
    /// Row-major, no padding; `width * height * bytes_per_pixel` bytes.
    pub data: Vec<u8>,
}

/// One verb of a [`GlyphOutline`] (`Close` consumes no points).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutlineVerb {
    Move,
    Line,
    Quad,
    Cubic,
    Close,
}

/// A glyph outline in font units for `strokeText`/`isPointInStroke`-style
/// stroking: `points` holds `(x, y)` pairs in the order the verbs consume
/// them (move/line 1, quad 2, cubic 3; y is up).
#[derive(Clone, Debug, PartialEq)]
pub struct GlyphOutline {
    /// Font units per em (font units → px = size / units_per_em).
    pub units_per_em: f32,
    pub verbs: Vec<OutlineVerb>,
    pub points: Vec<(f32, f32)>,
}

/// What the glyphs of a face are (for a PDF, whose text can be copied).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FaceGlyphs {
    /// The character a glyph is for.
    pub chars: std::collections::HashMap<u16, char>,
    /// By glyph, in em.
    pub advances: Vec<f32>,
}

/// Character widths text controls are sized with (Chrome's
/// `LayoutTextControl`): `size`/`cols` × `avg`, and single-line fields add
/// `max - avg` (the widest glyph's overhang).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ControlCharWidths {
    pub avg: f32,
    pub max: f32,
}

/// [`TextSystem::shape_words`] out of what `shape` makes of the words and the
/// spaces between them.
pub fn join_words(
    text: &str,
    direction: Direction,
    shape: impl Fn(&str) -> ShapedText,
) -> ShapedText {
    let mut words: Vec<(usize, &str)> = Vec::new();
    let mut start = 0;
    for word in text.split_inclusive(' ') {
        let bare = word.strip_suffix(' ').unwrap_or(word);
        words.extend([(start, bare), (start + bare.len(), &word[bare.len()..])]);
        start += word.len();
    }
    words.retain(|(_, word)| !word.is_empty());
    if direction == Direction::Rtl {
        words.reverse();
    }
    let mut line: Option<ShapedText> = None;
    for (start, word) in words {
        let mut shaped = shape(word);
        for glyph in &mut shaped.glyphs {
            glyph.cluster += start as u32;
        }
        match &mut line {
            None => line = Some(shaped),
            Some(line) => {
                line.width += shaped.width;
                line.glyphs.append(&mut shaped.glyphs);
            }
        }
    }
    let mut line = line.unwrap_or_else(|| shape(""));
    line.breaks.clear();
    line
}

/// Text contract. Implemented by `lumen-text`; `fakes::FixedWidthText` for tests.
///
/// Implementations cache aggressively but **bounded** (PLAN.md: glyph cache
/// ≤ 4 MiB, shape cache ≤ 2 MiB) and must be cheap to call from many threads.
pub trait TextSystem: Send + Sync {
    /// Metrics of the primary font matched by `font`.
    fn font_metrics(&self, font: &FontDescriptor) -> FontMetrics;

    /// Metrics of the font `key` of a glyph at `size` px (fallback fonts
    /// widen a line of `line-height: normal`).
    fn face_metrics(&self, _key: FontKey, _size: f32) -> Option<FontMetrics> {
        None
    }

    /// How much of the em box (`font.size` px) of the primary font matched
    /// by `font` is above the baseline.
    fn em_ascent(&self, font: &FontDescriptor) -> f32 {
        let m = self.font_metrics(font);
        let height = m.ascent + m.descent;
        if height > 0.0 {
            m.ascent * font.size / height
        } else {
            font.size
        }
    }

    /// Shape `text` (already whitespace-processed by layout, and a single
    /// bidi level: layout splits paragraphs into level runs with UAX #9
    /// first) on one line in `direction`, with per-character font fallback
    /// and script itemization. Never wraps; never fails (missing glyphs
    /// become `.notdef`, glyph id 0). Break opportunities stay in logical
    /// byte offsets.
    fn shape_with_direction(
        &self,
        text: &str,
        font: &FontDescriptor,
        direction: Direction,
    ) -> ShapedText;

    /// The line [`Self::shape_with_direction`] would make of `text` if words
    /// and spaces did not know of each other (a font may kern or join them).
    /// It names no break opportunities.
    fn shape_words(&self, text: &str, font: &FontDescriptor, direction: Direction) -> ShapedText {
        join_words(text, direction, |word| {
            self.shape_with_direction(word, font, direction)
        })
    }

    /// [`Self::shape_with_direction`] for left-to-right text (UI strings,
    /// LTR runs).
    fn shape(&self, text: &str, font: &FontDescriptor) -> ShapedText {
        self.shape_with_direction(text, font, Direction::Ltr)
    }

    /// [`Self::shape_with_direction`] for transient text (the value of the
    /// text control being edited): may read a shape cache but must not add
    /// to it, so typing does not evict the page's own runs.
    fn shape_uncached(
        &self,
        text: &str,
        font: &FontDescriptor,
        direction: Direction,
    ) -> ShapedText {
        self.shape_with_direction(text, font, direction)
    }

    /// [`ControlCharWidths`] of the primary font matched by `font`. The
    /// default (test fakes) averages `a`–`z` and adds no overhang.
    fn control_char_widths(&self, font: &FontDescriptor) -> ControlCharWidths {
        const SAMPLE: &str = "abcdefghijklmnopqrstuvwxyz";
        let avg = self.shape(SAMPLE, font).width / SAMPLE.len() as f32;
        ControlCharWidths { avg, max: avg }
    }

    /// Rasterize a glyph; `None` for empty glyphs (e.g. space).
    fn rasterize_glyph(&self, key: &GlyphKey) -> Option<Arc<GlyphImage>>;

    /// The advance of a glyph at `size` px, for glyphs no text shapes to.
    fn glyph_advance(&self, font: FontKey, glyph_id: u16, size: f32) -> Option<f32> {
        let _ = (font, glyph_id, size);
        None
    }

    /// What the font of a glyph says about formulas (its `MATH` table).
    fn math_font(&self, font: FontKey) -> Option<Arc<crate::mathfont::MathFont>> {
        let _ = font;
        None
    }

    /// Outline of a glyph in font units (canvas `strokeText`); `None` when
    /// the face has no outline (bitmap color glyphs) or the system cannot
    /// provide outlines.
    fn glyph_outline(&self, font: FontKey, glyph_id: u16) -> Option<GlyphOutline> {
        let _ = (font, glyph_id);
        None
    }

    /// The family a face belongs to, and whether a page brought it.
    fn face_name(&self, font: FontKey) -> Option<(String, bool)> {
        let _ = font;
        None
    }

    /// What the glyphs of face `font` stand for, and their widths.
    fn face_glyphs(&self, font: FontKey) -> Option<FaceGlyphs> {
        let _ = font;
        None
    }

    /// Register the font file `data` (TrueType/OpenType/collection, WOFF or
    /// WOFF2; sniffed, not trusted from the `format()` hint) as the face
    /// described by the `@font-face` rule `face` (family, weight range,
    /// style, `unicode-range`) for documents of `scope`. From now on, a
    /// descriptor of that scope naming `face.family` matches it (CSS font
    /// matching over the family's registered faces) before any system font;
    /// characters outside its `unicode-range` or cmap fall back as usual.
    /// Shapes cached for the scope are dropped, so the caller relays out.
    /// The text system keeps the decoded font (not `data`) until
    /// [`Self::drop_font_scope`]. Errors: not a font, unsupported format,
    /// [`FontScope::NONE`], or a text system without web-font support.
    fn register_web_font(
        &self,
        scope: FontScope,
        face: &FontFace,
        data: Vec<u8>,
    ) -> crate::Result<()> {
        let _ = (scope, face, data);
        Err(crate::Error::Other(
            "web fonts are not supported by this text system".to_owned(),
        ))
    }

    /// Register the installed font with the full or PostScript name `name`
    /// (case-insensitive) as `face`, like [`Self::register_web_font`]
    /// (`src: local(name)`). `false` when no such font is installed.
    fn register_local_font(&self, scope: FontScope, face: &FontFace, name: &str) -> bool {
        let _ = (scope, face, name);
        false
    }

    /// Free every web font of `scope` and the caches derived from them (the
    /// page calls this when the document goes away). Idempotent.
    fn drop_font_scope(&self, scope: FontScope) {
        let _ = scope;
    }
}
