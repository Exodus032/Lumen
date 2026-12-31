//! Font database, font matching, per-character fallback, shaping and
//! rasterization. Everything here runs under the process-wide font mutex.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fontdb::{Database, Family, Query, Source, Stretch, Style, Weight};
use harfrust::{
    Buffer, Direction as HbDirection, Feature, Language, ShapeOptions, ShapePlan, ShaperFont,
};
use lumen_common::mathfont::MathFont;
use lumen_common::style::{
    Direction, FontFace, FontFamily, FontMetricOverrides, FontStyle, font_rank,
};
use lumen_common::text::{
    ControlCharWidths, FaceGlyphs, FontCaps, FontDescriptor, FontKey, FontMetrics, FontScope,
    FontScript, FontSettings, GlyphImage, GlyphKey, GlyphOutline, OutlineVerb, ShapedGlyph,
    ShapedText,
};
use skrifa::font::glyph::outline::DrawOptions;
use skrifa::font::variation::Variation;
use skrifa::font::{Blob, Kind, Source as FontData};
use skrifa::raw::{FontRef, TableProvider};
use skrifa::string::StringId;
use skrifa::{DrawMemory, Font, GlyphId, HintOptions, PathSink, RasterTarget, ScalerFont, Tag};

use crate::breaks::break_opportunities;
use crate::{fallback, raster};

/// Shape plans kept (plans are expensive to build, a few KiB each).
const MAX_PLANS: usize = 16;
/// Scalers kept (a hinted scaler runs the font's setup programs for its
/// size; glyphs of one face and size are usually rasterized together).
const MAX_SCALERS: usize = 8;
/// Memoized family-list → font chain resolutions.
const MAX_CHAINS: usize = 256;
/// Memoized `(family name, weight, style)` lookups.
const MAX_NAMED: usize = 1024;
/// Memoized whole-database fallback scans (one per uncovered character).
const MAX_LAST_RESORT: usize = 4096;
/// Instances of variable fonts made for optical sizes and variation settings
/// (script may animate those); past it, new ones are drawn without them.
const MAX_VARIED_FACES: usize = 4096;
/// Largest glyph size (device px) that is rasterized; larger → `None`.
pub(crate) const MAX_GLYPH_SIZE: f32 = 2048.0;
/// Skew of upright faces used for italic requests (tan 14°, as swash and
/// cosmic-text did before).
const FAKE_ITALIC_SKEW: f32 = 0.249_328;
/// Size of synthetic small capitals (Chrome's).
const SMALL_CAPS_SCALE: f32 = 0.7;

/// Key used when the system has no fonts at all; never rasterizes.
const NO_FONT: FontKey = FontKey(u32::MAX);

/// Keys of web-font faces have this bit set (system faces index `faces`).
const WEB_KEY: u32 = 1 << 31;

/// Where a face's data comes from: the system database or the n-th web
/// font registered in its scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum FaceId {
    System(fontdb::ID),
    Web(u32),
}

/// Synthetic bold's stroke width at `size` px (Skia's fake bold: 1/24 of the
/// size at 9 px down to 1/32 at 36 px and up): outlines grow by half of it
/// on every side. Advances stay (Chrome lays out synthetic bold with the
/// regular face's widths).
fn fake_bold_extra(size: f32) -> f32 {
    let t = ((size - 9.0) / 27.0).clamp(0.0, 1.0);
    size * (1.0 / 24.0 + t * (1.0 / 32.0 - 1.0 / 24.0))
}

/// One concrete face instance behind a [`FontKey`].
#[derive(Clone)]
struct Face {
    spec: FaceSpec,
    /// The face at its instance location. Owns its data
    /// (a memory map for system fonts); clones share it.
    font: Font,
    /// A web font's `unicode-range` (`None` = all characters).
    ranges: Option<Arc<[(u32, u32)]>>,
    /// An `@font-face` rule's `size-adjust` and metric overrides.
    overrides: FontMetricOverrides,
    /// A variable face at the weight asked for: [`FontState::chain`] picks an
    /// instance for the font size and `font-variation-settings` instead.
    variable: bool,
    /// The settings of its `@font-face` rule.
    settings: Option<Arc<FontSettings>>,
    /// Memo of cmap lookups for U+0000..U+00FF (bit per code point).
    latin1_known: [u64; 4],
    latin1_has: [u64; 4],
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct FaceSpec {
    /// Whose fonts the face belongs to ([`FontScope::NONE`] = system fonts).
    scope: FontScope,
    id: FaceId,
    weight: u16,
    /// Upright face used for an italic/oblique request: skewed at raster time.
    fake_italic: bool,
    /// Face lighter than 600 used for a bold (≥ 600) request: emboldened at
    /// raster time (Chrome's synthetic bold).
    fake_bold: bool,
    /// At [`SMALL_CAPS_SCALE`] of the font size.
    small: bool,
    /// Tags and values (`f32` bits) of the axes that are neither at `weight`
    /// nor at their default, by tag.
    axes: Vec<([u8; 4], u32)>,
}

/// A stretch of the text drawn with one face.
struct FontRun {
    /// Bytes of the text.
    range: std::ops::Range<usize>,
    key: FontKey,
    /// The features for `font-variant-caps`.
    caps: &'static [[u8; 4]],
    /// Its letters are shaped as capitals.
    upper: bool,
}

fn feature((tag, value): ([u8; 4], u32)) -> Feature {
    Feature::new(harfrust::Tag::new(&tag), value, ..)
}

/// What space between the letters turns off (as Chrome, whatever
/// `font-variant-ligatures` says).
fn no_ligatures(spaced: bool) -> impl Iterator<Item = ([u8; 4], u32)> {
    let tags = [*b"liga", *b"clig", *b"calt"];
    tags.into_iter().filter(move |_| spaced).map(|tag| (tag, 0))
}

fn has_feature(font: &Font, tag: [u8; 4]) -> bool {
    let Ok(list) = font.tables().gsub().and_then(|gsub| gsub.feature_list()) else {
        return false;
    };
    let mut records = list.feature_records().iter();
    records.any(|record| record.feature_tag().to_be_bytes() == tag)
}

/// (Last: `font-stretch`.)
type ChainKey = (
    Arc<[FontFamily]>,
    u16,
    FontStyle,
    FontScope,
    FontScript,
    u16,
);

/// The `font-stretch` asked for, as [`FontSettings::stretch`].
fn stretch_of(font: &FontDescriptor) -> u16 {
    font.settings.as_ref().map_or(0, |s| s.stretch)
}

fn nearest_stretch(tenths: u16) -> Stretch {
    if tenths == 0 {
        return Stretch::Normal;
    }
    match tenths {
        0..563 => Stretch::UltraCondensed,
        563..688 => Stretch::ExtraCondensed,
        688..813 => Stretch::Condensed,
        813..938 => Stretch::SemiCondensed,
        938..1063 => Stretch::Normal,
        1063..1188 => Stretch::SemiExpanded,
        1188..1375 => Stretch::Expanded,
        1375..1750 => Stretch::ExtraExpanded,
        _ => Stretch::UltraExpanded,
    }
}

/// One registered `@font-face` of a document.
struct WebFace {
    /// Lowercased.
    family: Box<str>,
    /// Inclusive weight range of the rule.
    weight: (u16, u16),
    style: FontStyle,
    /// Empty = all characters.
    ranges: Arc<[(u32, u32)]>,
    /// The decoded file's first face at its default location.
    font: Font,
    overrides: FontMetricOverrides,
    settings: Option<Arc<FontSettings>>,
    order: u32,
}

/// State behind the font mutex. System faces: `FontKey(n)` is `faces[n]`,
/// never removed, so those keys stay valid for the process lifetime. Web
/// faces: keys with [`WEB_KEY`] set, never reused, removed with their scope.
pub(crate) struct FontState {
    db: Arc<Database>,
    /// Lowercased family name → name as stored in fontdb (CSS family names are
    /// case-insensitive, fontdb matching is not).
    family_names: HashMap<String, String>,
    /// Memory maps of the system font files used so far (one per file, so
    /// the faces of a collection share it); kept for the process lifetime.
    maps: HashMap<PathBuf, Option<Blob>>,
    /// Loaded system faces at their default location.
    bases: HashMap<fontdb::ID, Option<Font>>,
    faces: Vec<Face>,
    /// Made by [`Self::varied`] and still alive.
    varied_faces: usize,
    face_keys: HashMap<FaceSpec, FontKey>,
    /// (With whether a face is variable.)
    chains: HashMap<ChainKey, (Arc<[FontKey]>, bool)>,
    named: HashMap<(&'static str, u16, FontStyle), Option<FontKey>>,
    /// HarfBuzz shape plans, bounded.
    plans: VecDeque<(FontKey, Box<[Feature]>, ShapePlan)>,
    /// Hinted scalers per (face, size bits), bounded.
    scalers: VecDeque<(FontKey, u32, ScalerFont)>,
    /// Scratch list of font runs, reused across calls.
    runs: Vec<FontRun>,
    /// Per-character memo of the full-font scan in `last_resort`.
    last_resort: HashMap<char, Option<fontdb::ID>>,
    /// The last answer of [`Self::math_font`].
    math_font: Option<(FontKey, Option<Arc<MathFont>>)>,
    buffer: Option<Buffer>,
    /// Web fonts per document scope (empty without `@font-face`).
    web: HashMap<FontScope, Vec<WebFace>>,
    /// Instanced web faces by key.
    web_faces: HashMap<u32, Face>,
    next_web_key: u32,
}

impl FontState {
    /// Font state over the system font database `db` (metadata only; font
    /// files are memory-mapped on first use of each face).
    pub(crate) fn new(db: Arc<Database>) -> FontState {
        let mut family_names = HashMap::new();
        for face in db.faces() {
            for (name, _) in &face.families {
                family_names
                    .entry(name.to_lowercase())
                    .or_insert_with(|| name.clone());
            }
        }
        family_names.shrink_to_fit();
        FontState {
            db,
            family_names,
            maps: HashMap::new(),
            bases: HashMap::new(),
            faces: Vec::new(),
            varied_faces: 0,
            face_keys: HashMap::new(),
            chains: HashMap::new(),
            named: HashMap::new(),
            plans: VecDeque::new(),
            scalers: VecDeque::new(),
            runs: Vec::new(),
            last_resort: HashMap::new(),
            math_font: None,
            buffer: None,
            web: HashMap::new(),
            web_faces: HashMap::new(),
            next_web_key: 0,
        }
    }

    /// The face behind `key` (system or web).
    fn face(&self, key: FontKey) -> Option<&Face> {
        if key.0 & WEB_KEY != 0 {
            self.web_faces.get(&key.0)
        } else {
            self.faces.get(key.0 as usize)
        }
    }

    fn face_mut(&mut self, key: FontKey) -> Option<&mut Face> {
        if key.0 & WEB_KEY != 0 {
            self.web_faces.get_mut(&key.0)
        } else {
            self.faces.get_mut(key.0 as usize)
        }
    }

    // ---- web fonts ------------------------------------------------------

    /// Registers the font file `data` ([`crate::webfont::decode`]) as `face` for `scope`.
    pub(crate) fn register_web_font(
        &mut self,
        scope: FontScope,
        face: &FontFace,
        data: Vec<u8>,
    ) -> Result<(), String> {
        if scope == FontScope::NONE {
            return Err("web fonts need a document font scope".to_owned());
        }
        if let Err(e) = FontRef::from_index(&data, 0) {
            return Err(format!("unreadable font: {e}"));
        }
        let Some(font) = Font::new(data, 0) else {
            return Err("the font file has no usable face".to_owned());
        };
        self.add_web_face(scope, face, font);
        Ok(())
    }

    /// Registers the installed font with the full or PostScript name `name`
    /// as `face` for `scope`; `false` when there is none.
    pub(crate) fn register_local_font(
        &mut self,
        scope: FontScope,
        face: &FontFace,
        name: &str,
    ) -> bool {
        if scope == FontScope::NONE {
            return false;
        }
        let Some(font) = self.local_font(name) else {
            return false;
        };
        self.add_web_face(scope, face, font);
        true
    }

    /// The installed font whose full or PostScript name is `name`.
    fn local_font(&mut self, name: &str) -> Option<Font> {
        let wanted = name.to_lowercase();
        let db = Arc::clone(&self.db);
        let named = db
            .faces()
            .find(|f| f.post_script_name.eq_ignore_ascii_case(name));
        if let Some(face) = named {
            return self.system_base(face.id);
        }
        // Full names start with the family's, so few files are opened.
        db.faces()
            .filter(|f| {
                let mut families = f.families.iter();
                families.any(|(family, _)| wanted.starts_with(&family.to_lowercase()))
            })
            .find_map(|f| {
                let font = self.system_base(f.id)?;
                let full = font.names().get(StringId::FULL_NAME)?;
                let is_named = full.iter().any(|n| {
                    n.name()
                        .chars()
                        .flat_map(char::to_lowercase)
                        .eq(wanted.chars())
                });
                is_named.then_some(font)
            })
    }

    fn add_web_face(&mut self, scope: FontScope, face: &FontFace, font: Font) {
        // `auto`: a variable font's own `wght` range (Chrome applies a bold
        // request to the axis: Anthropic's headline), else `normal`.
        let (lo, hi) = match face.weight {
            Some((lo, hi)) => (lo.0, hi.0),
            None => match font.axes().get_by_tag(Tag::new(b"wght")) {
                Some(axis) => (
                    axis.min_value().round() as u16,
                    axis.max_value().round() as u16,
                ),
                None => (400, 400),
            },
        };
        self.web.entry(scope).or_default().push(WebFace {
            family: face.family.to_lowercase().into(),
            weight: (lo.min(hi).clamp(1, 1000), hi.max(lo).clamp(1, 1000)),
            style: face.style,
            ranges: face.unicode_range.clone(),
            font,
            overrides: face.overrides,
            settings: face.settings.clone(),
            order: face.order,
        });
        self.chains.retain(|k, _| k.3 != scope);
    }

    /// Frees `scope`'s web fonts; returns the keys that became invalid.
    pub(crate) fn drop_scope(&mut self, scope: FontScope) -> Vec<FontKey> {
        if self.web.remove(&scope).is_none() {
            return Vec::new();
        }
        let gone: Vec<FontKey> = self
            .web_faces
            .iter()
            .filter(|(_, f)| f.spec.scope == scope)
            .map(|(&k, _)| FontKey(k))
            .collect();
        for key in &gone {
            self.web_faces.remove(&key.0);
        }
        self.face_keys.retain(|spec, _| spec.scope != scope);
        let varied = self.face_keys.keys().filter(|spec| !spec.axes.is_empty());
        self.varied_faces = varied.count();
        self.chains.retain(|k, _| k.3 != scope);
        self.plans.retain(|(k, ..)| !gone.contains(k));
        self.scalers.retain(|(k, ..)| !gone.contains(k));
        gone
    }

    /// Keys of the web faces of `scope` that CSS font matching selects for
    /// family `name` at `weight`/`style`: the best style class, then the
    /// best weight (CSS Fonts 4 §5.2), all faces with that match (subsets
    /// differing in `unicode-range`), the last-defined first.
    fn web_family(
        &mut self,
        scope: FontScope,
        name: &str,
        weight: u16,
        style: FontStyle,
    ) -> Vec<FontKey> {
        let Some(faces) = self.web.get(&scope) else {
            return Vec::new();
        };
        let name = name.to_lowercase();
        let score = |f: &WebFace| font_rank(style, weight, f.style, f.weight);
        let Some(best) = faces.iter().filter(|f| *f.family == *name).map(score).min() else {
            return Vec::new();
        };
        /// Face, base font, weight within the rule's range, synthetic
        /// italic, unicode ranges, metric overrides, settings.
        type Pick = (
            FaceId,
            Font,
            u16,
            bool,
            Option<Arc<[(u32, u32)]>>,
            FontMetricOverrides,
            Option<Arc<FontSettings>>,
        );
        let mut matching: Vec<(usize, &WebFace)> = faces
            .iter()
            .enumerate()
            .filter(|(_, f)| *f.family == *name && score(f) == best)
            .collect();
        matching.sort_unstable_by_key(|(i, f)| std::cmp::Reverse((f.order, *i)));
        let picked: Vec<Pick> = matching
            .into_iter()
            .map(|(i, f)| {
                (
                    FaceId::Web(i as u32),
                    f.font.clone(),
                    weight.clamp(f.weight.0, f.weight.1),
                    style != FontStyle::Normal && f.style == FontStyle::Normal,
                    (!f.ranges.is_empty()).then(|| Arc::clone(&f.ranges)),
                    f.overrides,
                    f.settings.clone(),
                )
            })
            .collect();
        picked
            .into_iter()
            .filter_map(|(id, base, w, fake, ranges, overrides, settings)| {
                let own = base.default_attributes().weight.value().round() as u16;
                let key = self.instance(scope, id, &base, own, w, weight, fake, ranges)?;
                if let Some(face) = self.face_mut(key) {
                    (face.overrides, face.settings) = (overrides, settings);
                }
                Some(key)
            })
            .collect()
    }

    pub(crate) fn has_family(&self, name: &str) -> bool {
        self.family_names.contains_key(&name.to_lowercase())
    }

    // ---- matching -------------------------------------------------------

    /// Best face of family `name` (case-insensitive) for weight/style. The
    /// weight is matched as DirectWrite does for Chrome, not as CSS says:
    /// the nearest one, of two equally near the heavier (below 400 the
    /// lighter), so `font-weight: 500` is Segoe UI Semibold.
    fn query_family(
        &self,
        name: &str,
        weight: u16,
        style: FontStyle,
        stretch: u16,
    ) -> Option<fontdb::ID> {
        let canonical = self.family_names.get(&name.to_lowercase())?;
        let found = self.db.query(&Query {
            families: &[Family::Name(canonical)],
            weight: Weight(weight),
            stretch: nearest_stretch(stretch),
            style: match style {
                FontStyle::Normal => Style::Normal,
                FontStyle::Italic => Style::Italic,
                FontStyle::Oblique => Style::Oblique,
            },
        })?;
        let best = self.db.face(found)?;
        self.db
            .faces()
            .filter(|f| {
                (f.style, f.stretch) == (best.style, best.stretch)
                    && f.families.iter().any(|(family, _)| family == canonical)
            })
            .min_by_key(|f| {
                let w = f.weight.0;
                (w.abs_diff(weight), (w < weight) == (weight >= 400))
            })
            .map(|f| f.id)
    }

    /// The memory map of system font file `path` (mapped once per file).
    fn map_file(&mut self, path: &Path) -> Option<Blob> {
        if let Some(blob) = self.maps.get(path) {
            return blob.clone();
        }
        let blob = map_font_file(path);
        self.maps.insert(path.to_owned(), blob.clone());
        blob
    }

    /// System face `id` at its default location, loaded on first use.
    fn system_base(&mut self, id: fontdb::ID) -> Option<Font> {
        if let Some(font) = self.bases.get(&id) {
            return font.clone();
        }
        let info = self.db.face(id)?;
        let index = info.index;
        let font = match &info.source {
            Source::File(path) => {
                let path = path.clone();
                self.map_file(&path).and_then(|blob| Font::new(blob, index))
            }
            // The system scan only adds files; anything else is read once.
            _ => self
                .db
                .with_face_data(id, |data, index| Font::new(data.to_vec(), index))
                .flatten(),
        };
        self.bases.insert(id, font.clone());
        font
    }

    /// Key of system face `id` instanced for the requested weight/style.
    fn face_for(&mut self, id: fontdb::ID, weight: u16, style: FontStyle) -> Option<FontKey> {
        let info = self.db.face(id)?;
        let (upright, face_weight) = (info.style == Style::Normal, info.weight.0);
        let fake_italic = style != FontStyle::Normal && upright;
        let base = self.system_base(id)?;
        self.instance(
            FontScope::NONE,
            FaceId::System(id),
            &base,
            face_weight,
            weight,
            weight,
            fake_italic,
            None,
        )
    }

    /// Key of face `id` of `scope` instanced at `weight` (clamped to a
    /// variable `wght` axis; static faces keep their own `face_weight`).
    /// A `requested` weight of 600 or more on a lighter result is
    /// synthesized.
    #[allow(clippy::too_many_arguments)]
    fn instance(
        &mut self,
        scope: FontScope,
        id: FaceId,
        base: &Font,
        face_weight: u16,
        weight: u16,
        requested: u16,
        fake_italic: bool,
        ranges: Option<Arc<[(u32, u32)]>>,
    ) -> Option<FontKey> {
        let axis = base.axes().get_by_tag(Tag::new(b"wght"));
        let weight = match &axis {
            Some(axis) => (f32::from(weight))
                .max(axis.min_value())
                .min(axis.max_value())
                .round() as u16,
            None => face_weight,
        };
        let fake_bold = requested >= 600 && weight < 600;
        let spec = FaceSpec {
            scope,
            id,
            weight,
            fake_italic,
            fake_bold,
            small: false,
            axes: Vec::new(),
        };
        if let Some(&key) = self.face_keys.get(&spec) {
            return Some(key);
        }
        let font = match axis {
            Some(_) => base
                .instance_builder()
                .variations([Variation::new(Tag::new(b"wght"), f32::from(weight))])
                .build(),
            None => base.clone(),
        };
        self.add_face(Face {
            spec,
            font,
            ranges,
            overrides: FontMetricOverrides::default(),
            variable: !base.axes().is_empty(),
            settings: None,
            latin1_known: [0; 4],
            latin1_has: [0; 4],
        })
    }

    /// `key` at the optical size of the font size and its
    /// `font-variation-settings`, which win over it and the weight.
    fn varied(&mut self, key: FontKey, font: &FontDescriptor) -> FontKey {
        let Some(face) = self.face(key) else {
            return key;
        };
        if !face.variable {
            return key;
        }
        let spec = &face.spec;
        let mut axes = Vec::new();
        for axis in face.font.axes().iter() {
            let tag = axis.tag().to_be_bytes();
            let set = [&font.settings, &face.settings]
                .into_iter()
                .flatten()
                .find_map(|s| s.axes.iter().rev().find(|(t, _)| *t == tag));
            let value = match set {
                Some(&(_, bits)) => f32::from_bits(bits),
                None if tag == *b"wdth" && stretch_of(font) != 0 => {
                    f32::from(stretch_of(font)) / 10.0
                }
                None if tag == *b"opsz"
                    && !font.settings.as_ref().is_some_and(|s| s.no_optical_sizing) =>
                {
                    // Eighths of a px: a bounded number of instances.
                    (sanitize_size(font.size) * 8.0).round() / 8.0
                }
                None => continue,
            };
            // (A damaged font's limits can be the wrong way round.)
            let value = value.max(axis.min_value()).min(axis.max_value());
            let usual = if tag == *b"wght" {
                f32::from(spec.weight)
            } else {
                axis.default_value()
            };
            if value != usual {
                axes.push((tag, value.to_bits()));
            }
        }
        if axes.is_empty() {
            return key;
        }
        let spec = FaceSpec {
            axes,
            ..spec.clone()
        };
        if let Some(&sized) = self.face_keys.get(&spec) {
            return sized;
        }
        if self.varied_faces >= MAX_VARIED_FACES {
            return key;
        }
        // (The last of a tag applies.)
        let weight = Variation::new(Tag::new(b"wght"), f32::from(spec.weight));
        let set = spec.axes.iter();
        let set = set.map(|(tag, bits)| Variation::new(Tag::new(tag), f32::from_bits(*bits)));
        let font = face
            .font
            .instance_builder()
            .variations(std::iter::once(weight).chain(set))
            .build();
        let sized = Face {
            spec,
            font,
            variable: false,
            ..face.clone()
        };
        self.varied_faces += 1;
        self.add_face(sized).unwrap_or(key)
    }

    /// `key` with another synthesis.
    fn synthesized(&mut self, key: FontKey, change: impl FnOnce(&mut FaceSpec)) -> FontKey {
        let Some(face) = self.face(key) else {
            return key;
        };
        let mut spec = face.spec.clone();
        change(&mut spec);
        if spec == face.spec {
            return key;
        }
        if let Some(&found) = self.face_keys.get(&spec) {
            return found;
        }
        let mut face = Face {
            spec,
            ..face.clone()
        };
        if face.spec.small {
            face.overrides.size_adjust *= SMALL_CAPS_SCALE;
        }
        self.add_face(face).unwrap_or(key)
    }

    /// `key` without the synthesis `font-synthesis` forbids.
    fn unfaked(&mut self, key: FontKey, font: &FontDescriptor) -> FontKey {
        match &font.settings {
            Some(s) if s.no_fake_bold || s.no_fake_italic => self.synthesized(key, |spec| {
                spec.fake_bold &= !s.no_fake_bold;
                spec.fake_italic &= !s.no_fake_italic;
            }),
            _ => key,
        }
    }

    fn add_face(&mut self, face: Face) -> Option<FontKey> {
        let spec = face.spec.clone();
        let key = if spec.scope == FontScope::NONE {
            let key = FontKey(
                u32::try_from(self.faces.len())
                    .ok()
                    .filter(|&n| n < WEB_KEY)?,
            );
            self.faces.push(face);
            key
        } else {
            // Never reused: a dropped scope's keys must not alias new faces
            // in the glyph cache. 2^31 − 1 web faces per process.
            let n = self.next_web_key;
            if n >= WEB_KEY - 1 {
                return None;
            }
            self.next_web_key += 1;
            let key = FontKey(WEB_KEY | n);
            self.web_faces.insert(key.0, face);
            key
        };
        self.face_keys.insert(spec, key);
        Some(key)
    }

    /// Memoized face for a static family name (generic tables, fallbacks).
    fn named_face(&mut self, name: &'static str, weight: u16, style: FontStyle) -> Option<FontKey> {
        if let Some(&key) = self.named.get(&(name, weight, style)) {
            return key;
        }
        let key = self
            .query_family(name, weight, style, 0)
            .and_then(|id| self.face_for(id, weight, style));
        if self.named.len() >= MAX_NAMED {
            self.named.clear();
        }
        self.named.insert((name, weight, style), key);
        key
    }

    /// First face found among `names`.
    fn first_named(
        &mut self,
        names: &'static [&'static str],
        weight: u16,
        style: FontStyle,
    ) -> Option<FontKey> {
        names
            .iter()
            .find_map(|name| self.named_face(name, weight, style))
    }

    /// [`Self::base_chain`] at the optical size and variation settings.
    fn chain(&mut self, font: &FontDescriptor) -> Arc<[FontKey]> {
        let (chain, variable) = self.base_chain(font);
        if !variable && font.settings.is_none() {
            return chain;
        }
        chain
            .iter()
            .map(|&key| {
                let key = self.unfaked(key, font);
                self.varied(key, font)
            })
            .collect()
    }

    /// Faces for the descriptor's family list, in preference order, deduped.
    /// A named family with web fonts registered in the descriptor's scope
    /// resolves to those (all `unicode-range` subsets of the best match)
    /// instead of system fonts. Falls back to the default (serif) family,
    /// then to any installed face. Empty only when the system has no fonts.
    fn base_chain(&mut self, font: &FontDescriptor) -> (Arc<[FontKey]>, bool) {
        let (weight, style) = (font.weight.0.clamp(1, 1000), font.style);
        let key: ChainKey = (
            Arc::clone(&font.families),
            weight,
            style,
            font.scope,
            font.script,
            stretch_of(font),
        );
        if let Some(chain) = self.chains.get(&key) {
            return chain.clone();
        }
        let mut chain = Vec::new();
        for family in font.families.iter() {
            if let FontFamily::Named(name) = family
                && self.web.contains_key(&font.scope)
            {
                let web = self.web_family(font.scope, name, weight, style);
                if !web.is_empty() {
                    for key in web {
                        if !chain.contains(&key) {
                            chain.push(key);
                        }
                    }
                    continue;
                }
            }
            let of_script = fallback::script_names(family, font.script);
            if let Some(found) = self.first_named(of_script, weight, style) {
                if !chain.contains(&found) {
                    chain.push(found);
                }
                continue;
            }
            let found = match (family, fallback::generic_names(family)) {
                (_, Some(names)) => self.first_named(names, weight, style),
                (FontFamily::Named(name), None) => {
                    match self.query_family(name, weight, style, stretch_of(font)) {
                        Some(id) => self.face_for(id, weight, style),
                        None => fallback::alias_names(&name.to_lowercase())
                            .and_then(|names| self.first_named(names, weight, style)),
                    }
                }
                _ => None,
            };
            if let Some(found) = found
                && !chain.contains(&found)
            {
                chain.push(found);
            }
        }
        if chain.is_empty() {
            let any = self
                .first_named(fallback::DEFAULT_FAMILY, weight, style)
                .or_else(|| {
                    let id = self
                        .db
                        .faces()
                        .find(|f| f.style == Style::Normal)
                        .or_else(|| self.db.faces().next())?
                        .id;
                    self.face_for(id, weight, style)
                });
            chain.extend(any);
        }
        let variable = chain
            .iter()
            .any(|&key| self.face(key).is_some_and(|f| f.variable));
        let chain = (Arc::from(chain), variable);
        if self.chains.len() >= MAX_CHAINS {
            self.chains.clear();
        }
        self.chains.insert(key, chain.clone());
        chain
    }

    /// Whether face `key` maps `c` to a glyph (within its `unicode-range`).
    fn covers(&mut self, key: FontKey, c: char) -> bool {
        let Some(face) = self.face_mut(key) else {
            return false;
        };
        let cp = c as u32;
        if let Some(ranges) = &face.ranges
            && !ranges.iter().any(|&(lo, hi)| lo <= cp && cp <= hi)
        {
            return false;
        }
        let (word, bit) = ((cp / 64) as usize, 1u64 << (cp % 64));
        if cp < 256 && face.latin1_known[word] & bit != 0 {
            return face.latin1_has[word] & bit != 0;
        }
        let has = face.font.charmap().map_unicode(c).is_some();
        if cp < 256 {
            face.latin1_known[word] |= bit;
            if has {
                face.latin1_has[word] |= bit;
            }
        }
        has
    }

    fn first_covering(
        &mut self,
        names: &'static [&'static str],
        c: char,
        weight: u16,
        style: FontStyle,
    ) -> Option<FontKey> {
        for name in names {
            if let Some(key) = self.named_face(name, weight, style)
                && self.covers(key, c)
            {
                return Some(key);
            }
        }
        None
    }

    /// Scans every installed face for `c` (memoized per character); prefers
    /// upright faces.
    fn last_resort(&mut self, c: char) -> Option<fontdb::ID> {
        if let Some(&id) = self.last_resort.get(&c) {
            return id;
        }
        let db = &self.db;
        let mut any = None;
        let mut upright = None;
        for face in db.faces() {
            let has = db
                .with_face_data(face.id, |data, index| {
                    FontRef::from_index(data, index)
                        .ok()
                        .and_then(|font| font.cmap().ok())
                        .is_some_and(|cmap| cmap.map_codepoint(c).is_some())
                })
                .unwrap_or(false);
            if has {
                any.get_or_insert(face.id);
                if face.style == Style::Normal {
                    upright = Some(face.id);
                    break;
                }
            }
        }
        let found = upright.or(any);
        if self.last_resort.len() >= MAX_LAST_RESORT {
            self.last_resort.clear();
        }
        self.last_resort.insert(c, found);
        found
    }

    /// Font for one character: cluster continuations stay with the previous
    /// font; emoji prefer the emoji font; then the descriptor's chain, script
    /// fallbacks, general fallbacks, and finally a scan of all fonts. `None`
    /// means no font covers `c` (it shapes to `.notdef`).
    #[allow(clippy::too_many_arguments)]
    fn pick_font(
        &mut self,
        c: char,
        next: Option<char>,
        prev: Option<FontKey>,
        chain: &[FontKey],
        weight: u16,
        style: FontStyle,
        script: FontScript,
    ) -> Option<FontKey> {
        if prev.is_some() && fallback::continues_cluster(c) {
            return prev;
        }
        if fallback::skip_fallback(c) {
            // Private use (icon fonts): only a face of the family list that
            // maps it, never a fallback search.
            if !c.is_control()
                && let Some(&key) = chain.iter().find(|&&key| self.covers(key, c))
            {
                return Some(key);
            }
            return prev.or_else(|| chain.first().copied());
        }
        if fallback::wants_emoji(c, next)
            && let Some(key) = self.first_covering(fallback::EMOJI, c, weight, style)
        {
            return Some(key);
        }
        for &key in chain {
            if self.covers(key, c) {
                return Some(key);
            }
        }
        if let Some(key) =
            self.first_covering(fallback::script_fallback(c, script), c, weight, style)
        {
            return Some(key);
        }
        if let Some(key) = self.first_covering(fallback::GENERAL, c, weight, style) {
            return Some(key);
        }
        let id = self.last_resort(c)?;
        self.face_for(id, weight, style)
    }

    // ---- metrics & shaping ----------------------------------------------

    pub(crate) fn metrics_of(&self, key: FontKey, size: f32) -> FontMetrics {
        let Some(face) = self.face(key) else {
            return fallback_metrics(size);
        };
        let m = face.font.metrics();
        let given = face.overrides;
        let size = size * given.size_adjust;
        let scale = size / f32::from(m.units_per_em.max(1));
        let (ascent, descent, line_gap) = directwrite_line(&face.font).unwrap_or_else(|| {
            let line = m.h_line().unwrap_or_default();
            (
                line.ascender.to_f32(),
                -line.descender.to_f32(),
                line.line_gap.to_f32(),
            )
        });
        let pixels =
            |given: Option<f32>, own: f32| given.map_or(own * scale, |g| g * size).round().max(0.0);
        let (underline_offset, underline_thickness) = match face.font.style_metrics().underline {
            Some(d) if d.thickness.to_f32() > 0.0 => {
                (-d.position.to_f32() * scale, d.thickness.to_f32() * scale)
            }
            _ => (size / 10.0, size / 14.0),
        };
        // Whole pixels, as Chrome's font metrics on Windows (so `normal`
        // line heights and baselines match it).
        FontMetrics {
            ascent: pixels(given.ascent, ascent),
            descent: pixels(given.descent, descent),
            line_gap: pixels(given.line_gap, line_gap),
            x_height: m
                .x_height
                .map(|x| x.to_f32())
                .filter(|x| *x > 0.0)
                .map_or(0.5 * size, |x| x * scale),
            cap_height: m
                .cap_height
                .map(|x| x.to_f32())
                .filter(|x| *x > 0.0)
                .map_or(0.7 * size, |x| x * scale),
            underline_offset: underline_offset.max(0.0),
            underline_thickness: underline_thickness.max(0.0),
        }
    }

    /// Chrome's text-control character widths for the primary font (matched
    /// against Chrome 159 on Windows for Arial, Times New Roman, Verdana,
    /// Segoe UI, Consolas and Courier New): the advance of `x`, rounded when
    /// the OS/2 average is narrower than it; the maximum is the rounded
    /// width of the `head` bounding box. `None` without a usable face.
    pub(crate) fn control_char_widths(
        &mut self,
        font: &FontDescriptor,
    ) -> Option<ControlCharWidths> {
        let size = sanitize_size(font.size);
        let &primary = self.chain(font).first()?;
        let face = self.face(primary)?;
        let m = face.font.metrics();
        let scale = size * face.overrides.size_adjust / f32::from(m.units_per_em.max(1));
        let x = face.font.charmap().map_unicode('x')?;
        let x = face.font.glyph_metrics().h_advance(x) * scale;
        let avg = match m.average_char_width.map(|a| a.to_f32()) {
            Some(a) if a * scale < x - 0.01 => x.round(),
            _ => x,
        };
        let width = (m.bounds.x_max - m.bounds.x_min).to_f32();
        let max = if width > 0.0 {
            (width * scale).round().max(avg)
        } else {
            avg
        };
        Some(ControlCharWidths { avg, max })
    }

    pub(crate) fn font_metrics(&mut self, font: &FontDescriptor) -> FontMetrics {
        let size = sanitize_size(font.size);
        match self.chain(font).first() {
            Some(&primary) => self.metrics_of(primary, size),
            None => fallback_metrics(size),
        }
    }

    /// The part of the em box above the baseline: the typographic ascent and
    /// descent stretched to the font size (Blink's
    /// `NormalizedTypoAscentAndDescent`, in 1/64 px).
    pub(crate) fn em_ascent(&mut self, font: &FontDescriptor) -> Option<f32> {
        let size = sanitize_size(font.size);
        let &primary = self.chain(font).first()?;
        let tables = self.face(primary)?.font.tables();
        let typographic = tables
            .os2()
            .map(|t| {
                let t = (t.s_typo_ascender(), t.s_typo_descender());
                (f32::from(t.0), -f32::from(t.1))
            })
            .ok();
        let usable = |&(a, d): &(f32, f32)| a >= 0.0 && d >= 0.0 && a + d > 0.0;
        let (ascent, descent) = typographic.filter(usable).unwrap_or_else(|| {
            let m = self.metrics_of(primary, size);
            (m.ascent, m.descent)
        });
        let height = ascent + descent;
        (height > 0.0).then(|| (ascent * size / height * 64.0).round() / 64.0)
    }

    /// Shapes `text` on one line in `direction`. Font runs are itemized in
    /// logical order (per-character fallback); each run is shaped in
    /// `direction` by harfrust, which returns its glyphs in visual order
    /// (descending clusters for RTL, mirrored brackets via `rtlm`/Unicode
    /// mirroring). For RTL the runs are then emitted last-to-first, so the
    /// whole glyph list is in visual (left-to-right on screen) order.
    pub(crate) fn shape(
        &mut self,
        text: &str,
        font: &FontDescriptor,
        direction: Direction,
    ) -> ShapedText {
        let size = sanitize_size(font.size);
        let breaks = break_opportunities(text);
        let chain = self.chain(font);
        let Some(&primary) = chain.first() else {
            return shape_without_fonts(text, size, breaks, direction);
        };
        let (weight, style) = (font.weight.0.clamp(1, 1000), font.style);
        let mut runs = std::mem::take(&mut self.runs);
        runs.clear();
        let mut chars = text.char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            let next = chars.peek().map(|&(_, n)| n);
            let prev = runs.last().map(|run| run.key);
            let key = self
                .pick_font(c, next, prev, &chain, weight, style, font.script)
                .unwrap_or(primary);
            let range = i..i + c.len_utf8();
            match runs.last_mut() {
                Some(run) if run.key == key => run.range.end = range.end,
                _ => runs.push(FontRun {
                    range,
                    key,
                    caps: &[],
                    upper: false,
                }),
            }
        }
        if let Some(settings) = &font.settings {
            for run in &mut runs {
                run.key = self.unfaked(run.key, font);
            }
            if settings.caps != FontCaps::Normal {
                runs = self.capital_runs(text, runs, settings);
            }
        }
        let mut glyphs = Vec::with_capacity(text.len());
        match direction {
            Direction::Ltr => {
                for run in &runs {
                    self.shape_run(run, text, font, size, direction, &mut glyphs);
                }
            }
            Direction::Rtl => {
                for run in runs.iter().rev() {
                    self.shape_run(run, text, font, size, direction, &mut glyphs);
                }
            }
        }
        self.runs = runs;
        ShapedText {
            width: glyphs.iter().map(|g| g.x_advance).sum(),
            glyphs,
            metrics: self.metrics_of(primary, size),
            breaks,
        }
    }

    /// `runs` with the features for `font-variant-caps`, split where small
    /// capitals have to be made of scaled capitals (Blink's
    /// `OpenTypeCapsSupport`: petite capitals fall back to small ones).
    fn capital_runs(
        &mut self,
        text: &str,
        runs: Vec<FontRun>,
        settings: &FontSettings,
    ) -> Vec<FontRun> {
        let wanted: &[&'static [[u8; 4]]] = match settings.caps {
            FontCaps::Normal => &[],
            FontCaps::Small => const { &[&[*b"smcp"]] },
            FontCaps::AllSmall => const { &[&[*b"smcp", *b"c2sc"]] },
            FontCaps::Petite => const { &[&[*b"pcap"], &[*b"smcp"]] },
            FontCaps::AllPetite => const { &[&[*b"pcap", *b"c2pc"], &[*b"smcp", *b"c2sc"]] },
            FontCaps::Unicase => const { &[&[*b"unic"]] },
            FontCaps::Titling => const { &[&[*b"titl"]] },
        };
        let all = matches!(settings.caps, FontCaps::AllSmall | FontCaps::AllPetite);
        let made = all || matches!(settings.caps, FontCaps::Small | FontCaps::Petite);
        let mut out = Vec::with_capacity(runs.len());
        for mut run in runs {
            let has = |tag: &[u8; 4]| {
                let face = self.face(run.key);
                face.is_some_and(|f| has_feature(&f.font, *tag))
            };
            if let Some(caps) = wanted.iter().find(|tags| tags.iter().all(has)) {
                run.caps = caps;
                out.push(run);
                continue;
            }
            if !made || settings.no_fake_caps {
                out.push(run);
                continue;
            }
            let small = self.synthesized(run.key, |spec| spec.small = true);
            if all {
                (run.key, run.upper) = (small, true);
                out.push(run);
                continue;
            }
            let from = out.len();
            for (i, c) in text[run.range.clone()].char_indices() {
                let at = run.range.start + i;
                let upper = !c.to_uppercase().eq(std::iter::once(c));
                match out[from..].last_mut() {
                    Some(last) if last.upper == upper => last.range.end = at + c.len_utf8(),
                    _ => out.push(FontRun {
                        range: at..at + c.len_utf8(),
                        key: if upper { small } else { run.key },
                        caps: &[],
                        upper,
                    }),
                }
            }
        }
        out
    }

    /// The features `font` asks of the face of `run`; of several of one tag
    /// the last applies.
    fn features(&self, run: &FontRun, face: &Face, font: &FontDescriptor) -> Vec<Feature> {
        let Some(settings) = &font.settings else {
            // (Neither allocates.)
            if !font.spaced && face.settings.is_none() {
                return Vec::new();
            }
            let given = face
                .settings
                .iter()
                .flat_map(|s| s.features.iter().copied());
            return given
                .chain(no_ligatures(font.spaced))
                .map(feature)
                .collect();
        };
        let given = face
            .settings
            .iter()
            .flat_map(|s| s.features.iter().copied());
        let alternates = settings
            .alternates
            .iter()
            .filter(|(family, _)| self.is_of_family(&face.spec, family))
            .flat_map(|(_, features)| features.iter().copied());
        given
            .chain(settings.variants.iter().copied())
            .chain(no_ligatures(font.spaced))
            .chain(alternates)
            .chain(run.caps.iter().map(|&tag| (tag, 1)))
            .chain(settings.features.iter().copied())
            .map(feature)
            .collect()
    }

    /// Whether the face belongs to the family `name` (lowercase).
    fn is_of_family(&self, spec: &FaceSpec, name: &str) -> bool {
        match spec.id {
            FaceId::Web(i) => {
                let faces = self.web.get(&spec.scope);
                faces.is_some_and(|f| f.get(i as usize).is_some_and(|f| *f.family == *name))
            }
            FaceId::System(id) => self.db.face(id).is_some_and(|f| {
                let mut families = f.families.iter();
                families.any(|(family, _)| family.to_lowercase() == name)
            }),
        }
    }

    /// Shapes the text of `run` in `direction`, appending glyphs in visual
    /// order. ASCII controls shape as spaces; all but TAB get zero advance.
    fn shape_run(
        &mut self,
        run: &FontRun,
        text: &str,
        descriptor: &FontDescriptor,
        size: f32,
        direction: Direction,
        out: &mut Vec<ShapedGlyph>,
    ) {
        let (key, range) = (run.key, run.range.clone());
        let Some(face) = self.face(key) else {
            return;
        };
        let features = self.features(run, face, descriptor);
        let font = face.font.clone();
        let size = size * face.overrides.size_adjust;
        let part = &text[range.clone()];
        let has_controls = part.bytes().any(|b| b.is_ascii_control());
        let hb_direction = match direction {
            Direction::Ltr => HbDirection::LeftToRight,
            Direction::Rtl => HbDirection::RightToLeft,
        };
        let mut buffer = self.buffer.take().unwrap_or_default();
        buffer.clear();
        buffer.set_direction(hb_direction);
        if run.upper {
            for (i, c) in part.char_indices() {
                let c = if c.is_ascii_control() { ' ' } else { c };
                for upper in c.to_uppercase() {
                    buffer.push(upper as u32, i as u32);
                }
            }
        } else if has_controls {
            let cleaned: String = part
                .chars()
                .map(|c| if c.is_ascii_control() { ' ' } else { c })
                .collect();
            buffer.push_str(&cleaned);
        } else {
            buffer.push_str(part);
        }
        buffer.set_pre_context(&text[..range.start]);
        buffer.set_post_context(&text[range.end..]);
        buffer.guess_segment_properties();
        let language = descriptor.settings.as_ref();
        if let Some(language) = language.and_then(|s| s.language.as_deref()) {
            buffer.set_language(Language::new(language));
        }
        let (script, language) = (buffer.script(), buffer.language());

        let plan_index = match self.plans.iter().position(|(k, f, plan)| {
            *k == key
                && plan.script() == script
                && plan.direction() == hb_direction
                && plan.language() == language
                && **f == *features
        }) {
            Some(i) => i,
            None => {
                if self.plans.len() >= MAX_PLANS {
                    self.plans.pop_front();
                }
                let plan = ShapePlan::new(&font, hb_direction, script, language, &features);
                self.plans
                    .push_back((key, features.as_slice().into(), plan));
                self.plans.len() - 1
            }
        };
        let shaper = ShaperFont::new(&font);
        let options = ShapeOptions::new()
            .plan(Some(&self.plans[plan_index].2))
            .features(&features);
        if harfrust::shape(&shaper, &mut buffer, options).is_ok() {
            let scale = size / f32::from(font.units_per_em().max(1));
            let bytes = text.as_bytes();
            out.reserve(buffer.len());
            for (info, pos) in buffer.glyph_infos().iter().zip(buffer.glyph_positions()) {
                let cluster = range.start + info.cluster as usize;
                let zero_width =
                    has_controls && bytes[cluster].is_ascii_control() && bytes[cluster] != b'\t';
                out.push(ShapedGlyph {
                    font: key,
                    glyph_id: u16::try_from(info.glyph_id).unwrap_or(0),
                    cluster: cluster as u32,
                    x_advance: if zero_width {
                        0.0
                    } else {
                        pos.x_advance as f32 * scale
                    },
                    x_offset: pos.x_offset as f32 * scale,
                    y_offset: -(pos.y_offset as f32) * scale,
                });
            }
        }
        self.buffer = Some(buffer);
    }

    // ---- rasterization ----------------------------------------------------

    /// Glyph outline in font units (canvas `strokeText`).
    /// The advance of a glyph at `size` px.
    pub(crate) fn advance(&self, key: FontKey, glyph_id: u16, size: f32) -> Option<f32> {
        let face = self.face(key)?;
        let units = f32::from(face.font.units_per_em().max(1));
        let glyph = GlyphId::new(u32::from(glyph_id));
        let wide = face.font.glyph_metrics().h_advance(glyph);
        Some(wide * size * face.overrides.size_adjust / units)
    }

    /// The `MATH` table of the face `key` (the last one asked for is kept).
    pub(crate) fn math_font(&mut self, key: FontKey) -> Option<Arc<MathFont>> {
        if let Some((of, table)) = &self.math_font
            && *of == key
        {
            return table.clone();
        }
        let face = self.face(key)?;
        let units = face.font.units_per_em();
        // (`tables()` only knows the tables skrifa itself reads.)
        let file = match (face.font.source(), face.font.kind()) {
            (FontData::Blob(data), Kind::Sfnt(_, index)) => FontRef::from_index(data, index).ok(),
            _ => None,
        };
        let table = file
            .and_then(|f| f.data_for_tag(Tag::new(b"MATH")))
            .and_then(|t| MathFont::new(t.as_bytes(), units))
            .map(Arc::new);
        self.math_font = Some((key, table.clone()));
        table
    }

    pub(crate) fn outline(&mut self, key: FontKey, glyph_id: u16) -> Option<GlyphOutline> {
        let face = self.face(key)?;
        let adjust = face.overrides.size_adjust.max(f32::MIN_POSITIVE);
        let units_per_em = f32::from(face.font.units_per_em().max(1)) / adjust;
        let skew = if face.spec.fake_italic {
            FAKE_ITALIC_SKEW
        } else {
            0.0
        };
        let glyph = face
            .font
            .outline_glyphs()
            .get(GlyphId::new(u32::from(glyph_id)))?;
        let mut pen = OutlinePen::default();
        glyph
            .draw(&DrawOptions::new(), DrawMemory::Scratch, &mut pen)
            .ok()?;
        for p in &mut pen.points {
            p.0 += skew * p.1;
        }
        Some(GlyphOutline {
            units_per_em,
            verbs: pen.verbs,
            points: pen.points,
        })
    }

    /// The family of face `key`, and whether it is a web font.
    pub(crate) fn name(&self, key: FontKey) -> Option<(String, bool)> {
        let spec = &self.face(key)?.spec;
        Some(match spec.id {
            FaceId::System(id) => (self.db.face(id)?.families.first()?.0.clone(), false),
            FaceId::Web(i) => (
                self.web
                    .get(&spec.scope)?
                    .get(i as usize)?
                    .family
                    .to_string(),
                true,
            ),
        })
    }

    /// The characters and widths of the glyphs of face `key`.
    pub(crate) fn glyphs(&self, key: FontKey) -> Option<FaceGlyphs> {
        let face = self.face(key)?;
        let metrics = face.font.metrics();
        let scale = face.overrides.size_adjust / f32::from(metrics.units_per_em.max(1));
        let mut chars = HashMap::new();
        for (c, glyph) in face.font.charmap().unicodes() {
            let (Some(c), Ok(glyph)) = (char::from_u32(c), u16::try_from(glyph.to_u32())) else {
                continue;
            };
            // (Of several the plainest: a hyphen, not the soft one.)
            let plain = |c: char| c != '\u{ad}' && c != '\u{a0}';
            let known = chars.entry(glyph).or_insert(c);
            if !plain(*known) && plain(c) {
                *known = c;
            }
        }
        let widths = face.font.glyph_metrics();
        let advances = (0..face.font.num_glyphs())
            .map(|g| widths.h_advance(GlyphId::new(g)) * scale)
            .collect();
        Some(FaceGlyphs { chars, advances })
    }

    /// The hinted scaler of face `key` at `size` px (cached).
    fn scaler(&mut self, key: FontKey, font: &Font, size: f32) -> &ScalerFont {
        let bits = size.to_bits();
        let index = match self
            .scalers
            .iter()
            .position(|(k, b, _)| *k == key && *b == bits)
        {
            Some(i) => i,
            None => {
                if self.scalers.len() >= MAX_SCALERS {
                    self.scalers.pop_front();
                }
                // swash's hinting before: FreeType-style light LCD hinting
                // that keeps horizontal metrics, classic ClearType rounding.
                let hinting = HintOptions::auto_fallback()
                    .with_target(RasterTarget::Lcd)
                    .with_preserve_linear_metrics(true)
                    .with_classic_cleartype(true);
                let mut scaler = ScalerFont::hinted(font.clone(), size, hinting);
                if scaler.hinting_error().is_some() {
                    // Broken hinting programs: draw unhinted, as swash did.
                    scaler = ScalerFont::force_unhinted(font.clone(), Some(size));
                }
                self.scalers.push_back((key, bits, scaler));
                self.scalers.len() - 1
            }
        };
        &self.scalers[index].2
    }

    /// Rasterizes one glyph: a COLR color glyph, else a color bitmap
    /// (`sbix`/`CBDT`), else the hinted outline as a coverage mask. Fake
    /// italics are skewed; `subpixel_x` shifts the glyph by quarter pixels.
    pub(crate) fn rasterize(&mut self, key: &GlyphKey) -> Option<GlyphImage> {
        let face = self.face(key.font)?;
        let size = key.size_px() * face.overrides.size_adjust;
        if !(size > 0.0 && size <= MAX_GLYPH_SIZE) {
            return None;
        }
        let font = face.font.clone();
        let skew = if face.spec.fake_italic {
            FAKE_ITALIC_SKEW
        } else {
            0.0
        };
        let embolden = if face.spec.fake_bold {
            fake_bold_extra(size) / 2.0
        } else {
            0.0
        };
        let offset = f32::from(key.subpixel_x.min(3)) * 0.25;
        let glyph = GlyphId::new(u32::from(key.glyph_id));
        let image = if let Some(color) = font.color_glyphs().get(glyph) {
            raster::color_image(&font, &color, size, skew, offset)
        } else if let Some(bitmap) = raster::bitmap_image(&font, glyph, size) {
            Some(bitmap)
        } else {
            let scaler = self.scaler(key.font, &font, size);
            raster::outline_image(scaler, glyph, skew, offset, embolden)
        }?;
        (image.width > 0 && image.height > 0).then_some(image)
    }
}

/// Memory-maps a system font file (read-only, shared with other processes
/// that map it).
#[allow(unsafe_code)]
fn map_font_file(path: &Path) -> Option<Blob> {
    let file = std::fs::File::open(path).ok()?;
    // SAFETY: the map is read-only; a font file changed on disk while mapped
    // could show torn data, the same trade-off fontdb's `memmap` feature and
    // every browser make for installed fonts (Windows also refuses to
    // replace a mapped file). Parsing tolerates arbitrary bytes.
    let map = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    Some(Blob::Shared(Arc::new(map)))
}

/// Collects an outline as [`GlyphOutline`] verbs and points.
#[derive(Default)]
struct OutlinePen {
    verbs: Vec<OutlineVerb>,
    points: Vec<(f32, f32)>,
}

impl PathSink for OutlinePen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.verbs.push(OutlineVerb::Move);
        self.points.push((x, y));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.verbs.push(OutlineVerb::Line);
        self.points.push((x, y));
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.verbs.push(OutlineVerb::Quad);
        self.points.extend([(cx0, cy0), (x, y)]);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.verbs.push(OutlineVerb::Cubic);
        self.points.extend([(cx0, cy0), (cx1, cy1), (x, y)]);
    }

    fn close(&mut self) {
        self.verbs.push(OutlineVerb::Close);
    }
}

/// Ascent, descent and line gap of a font in font units as
/// DirectWrite reports them (and Chrome uses them): the Windows metrics,
/// which leave less of the `hhea` line gap, unless the font asks for its
/// typographic ones. Consolas is 1.17 em high, 1 em by `hhea`.
fn directwrite_line(font: &Font) -> Option<(f32, f32, f32)> {
    let os2 = font.tables().os2().ok()?;
    if os2
        .fs_selection()
        .contains(skrifa::raw::tables::os2::SelectionFlags::USE_TYPO_METRICS)
    {
        return Some((
            f32::from(os2.s_typo_ascender()),
            -f32::from(os2.s_typo_descender()),
            f32::from(os2.s_typo_line_gap()),
        ));
    }
    let (ascent, descent) = (
        f32::from(os2.us_win_ascent()),
        f32::from(os2.us_win_descent()),
    );
    if ascent + descent <= 0.0 {
        return None;
    }
    let gap = font.tables().hhea().map_or(0.0, |h| {
        let line = f32::from(h.ascender().to_i16()) - f32::from(h.descender().to_i16());
        f32::from(h.line_gap().to_i16()) - (ascent + descent - line)
    });
    Some((ascent, descent, gap.max(0.0)))
}

fn sanitize_size(size: f32) -> f32 {
    if size.is_finite() && size > 0.0 {
        size
    } else {
        0.0
    }
}

fn fallback_metrics(size: f32) -> FontMetrics {
    FontMetrics {
        ascent: 0.8 * size,
        descent: 0.2 * size,
        line_gap: 0.0,
        x_height: 0.5 * size,
        cap_height: 0.7 * size,
        underline_offset: 0.1 * size,
        underline_thickness: size / 14.0,
    }
}

/// Degenerate shaping when no font is installed: one `.notdef` per char, in
/// visual order.
fn shape_without_fonts(
    text: &str,
    size: f32,
    breaks: Vec<lumen_common::text::BreakOpportunity>,
    direction: Direction,
) -> ShapedText {
    let advance = 0.5 * size;
    let mut glyphs: Vec<ShapedGlyph> = text
        .char_indices()
        .map(|(i, _)| ShapedGlyph {
            font: NO_FONT,
            glyph_id: 0,
            cluster: i as u32,
            x_advance: advance,
            x_offset: 0.0,
            y_offset: 0.0,
        })
        .collect();
    if direction == Direction::Rtl {
        glyphs.reverse();
    }
    ShapedText {
        width: advance * glyphs.len() as f32,
        glyphs,
        metrics: fallback_metrics(size),
        breaks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::style::{style_rank, weight_rank};

    #[test]
    fn css_weight_and_style_matching_order() {
        let best = |wanted: u16, faces: &[(u16, u16)]| {
            *faces
                .iter()
                .min_by_key(|&&range| weight_rank(wanted, range))
                .unwrap()
        };
        let faces = [(300, 300), (400, 400), (500, 500), (700, 700)];
        assert_eq!(best(400, &faces), (400, 400));
        assert_eq!(best(450, &[(300, 300), (500, 500), (700, 700)]), (500, 500));
        assert_eq!(best(450, &[(300, 300), (700, 700)]), (300, 300));
        assert_eq!(best(600, &faces), (700, 700));
        assert_eq!(best(600, &[(300, 300), (500, 500)]), (500, 500));
        assert_eq!(best(200, &[(300, 300), (100, 100)]), (100, 100));
        assert_eq!(best(800, &[(100, 900)]), (100, 900));
        assert_eq!(style_rank(FontStyle::Italic, FontStyle::Italic), 0);
        assert!(
            style_rank(FontStyle::Italic, FontStyle::Oblique)
                < style_rank(FontStyle::Italic, FontStyle::Normal)
        );
        assert!(
            style_rank(FontStyle::Normal, FontStyle::Oblique)
                < style_rank(FontStyle::Normal, FontStyle::Italic)
        );
    }

    #[test]
    fn degenerate_shaping_is_well_formed() {
        let shaped = shape_without_fonts("ab", 10.0, Vec::new(), Direction::Ltr);
        assert_eq!(shaped.glyphs.len(), 2);
        assert_eq!(shaped.glyphs[1].cluster, 1);
        assert_eq!(shaped.width, 10.0);
        let rtl = shape_without_fonts("ab", 10.0, Vec::new(), Direction::Rtl);
        assert_eq!(rtl.glyphs[0].cluster, 1);
        assert_eq!(rtl.glyphs[1].cluster, 0);
        assert_eq!(sanitize_size(f32::NAN), 0.0);
        assert_eq!(sanitize_size(-3.0), 0.0);
    }
}
