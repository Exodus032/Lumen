//! Font database, font matching, per-character fallback, shaping and
//! rasterization. Everything here runs under the process-wide font mutex.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use cosmic_text::fontdb::{self, Family, Query, Stretch, Style, Weight};
use cosmic_text::harfrust::{Direction as HbDirection, Script, ShapePlan, UnicodeBuffer};
use cosmic_text::skrifa::{self, MetadataProvider, Tag};
use cosmic_text::{
    CacheKey, CacheKeyFlags, Font, FontSystem, SubpixelBin, SwashCache, SwashContent,
};
use lumen_common::style::{Direction, FontFamily, FontStyle};
use lumen_common::text::{
    FontDescriptor, FontKey, FontMetrics, GlyphFormat, GlyphImage, GlyphKey, ShapedGlyph,
    ShapedText,
};

use crate::breaks::break_opportunities;
use crate::fallback;

/// Shape plans kept (plans are expensive to build, a few KiB each).
const MAX_PLANS: usize = 16;
/// Memoized family-list → font chain resolutions.
const MAX_CHAINS: usize = 256;
/// Memoized `(family name, weight, style)` lookups.
const MAX_NAMED: usize = 1024;
/// Memoized whole-database fallback scans (one per uncovered character).
const MAX_LAST_RESORT: usize = 4096;
/// Largest glyph size (device px) that is rasterized; larger → `None`.
pub(crate) const MAX_GLYPH_SIZE: f32 = 2048.0;

/// Key used when the system has no fonts at all; never rasterizes.
const NO_FONT: FontKey = FontKey(u32::MAX);

/// One concrete face instance behind a [`FontKey`] (index into `faces`).
struct Face {
    id: fontdb::ID,
    /// Effective weight: the face's own weight, or the requested instance of
    /// a variable `wght` axis.
    weight: Weight,
    /// Upright face used for an italic/oblique request: skewed at raster time.
    fake_italic: bool,
    /// Face index inside the font file (collections).
    index: u32,
    font: Arc<Font>,
    /// Memo of cmap lookups for U+0000..U+00FF (bit per code point).
    latin1_known: [u64; 4],
    latin1_has: [u64; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct FaceSpec {
    id: fontdb::ID,
    weight: u16,
    fake_italic: bool,
}

type ChainKey = (Arc<[FontFamily]>, u16, FontStyle);

/// State behind the font mutex. `FontKey(n)` is `faces[n]`; faces are never
/// removed, so keys stay valid for the process lifetime.
pub(crate) struct FontState {
    system: FontSystem,
    swash: SwashCache,
    /// Lowercased family name → name as stored in fontdb (CSS family names are
    /// case-insensitive, fontdb matching is not).
    family_names: HashMap<String, String>,
    faces: Vec<Face>,
    face_keys: HashMap<FaceSpec, FontKey>,
    /// `wght` axis range per face; `None` for static fonts.
    weight_axes: HashMap<fontdb::ID, Option<(f32, f32)>>,
    chains: HashMap<ChainKey, Arc<[FontKey]>>,
    named: HashMap<(&'static str, u16, FontStyle), Option<FontKey>>,
    /// HarfBuzz shape plans per (face, script, direction), bounded.
    plans: VecDeque<(FontKey, Script, HbDirection, ShapePlan)>,
    /// Scratch list of `(byte range, face)` font runs, reused across calls.
    runs: Vec<(std::ops::Range<usize>, FontKey)>,
    /// Per-character memo of the full-font scan in `last_resort`.
    last_resort: HashMap<char, Option<fontdb::ID>>,
    buffer: Option<UnicodeBuffer>,
}

impl FontState {
    /// Scans system fonts (metadata only; font files are memory-mapped later,
    /// on first use of each face).
    pub(crate) fn new() -> FontState {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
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
            system: FontSystem::new_with_locale_and_db("en-US".to_owned(), db),
            swash: SwashCache::new(),
            family_names,
            faces: Vec::new(),
            face_keys: HashMap::new(),
            weight_axes: HashMap::new(),
            chains: HashMap::new(),
            named: HashMap::new(),
            plans: VecDeque::new(),
            runs: Vec::new(),
            last_resort: HashMap::new(),
            buffer: None,
        }
    }

    pub(crate) fn has_family(&self, name: &str) -> bool {
        self.family_names.contains_key(&name.to_lowercase())
    }

    // ---- matching -------------------------------------------------------

    /// Best face of family `name` (case-insensitive) for weight/style.
    fn query_family(&self, name: &str, weight: u16, style: FontStyle) -> Option<fontdb::ID> {
        let canonical = self.family_names.get(&name.to_lowercase())?;
        self.system.db().query(&Query {
            families: &[Family::Name(canonical)],
            weight: Weight(weight),
            stretch: Stretch::Normal,
            style: match style {
                FontStyle::Normal => Style::Normal,
                FontStyle::Italic => Style::Italic,
                FontStyle::Oblique => Style::Oblique,
            },
        })
    }

    /// Key of face `id` instanced for the requested weight/style; loads the
    /// face (mmap + shaper tables) the first time.
    fn face_for(&mut self, id: fontdb::ID, weight: u16, style: FontStyle) -> Option<FontKey> {
        let db = self.system.db();
        let info = db.face(id)?;
        let (face_weight, face_style, index) = (info.weight, info.style, info.index);
        let axis = *self.weight_axes.entry(id).or_insert_with(|| {
            db.with_face_data(id, |data, index| {
                let font = skrifa::FontRef::from_index(data, index).ok()?;
                let axis = font.axes().get_by_tag(Tag::new(b"wght"))?;
                Some((axis.min_value(), axis.max_value()))
            })
            .flatten()
        });
        let weight = match axis {
            Some((lo, hi)) => (f32::from(weight)).clamp(lo, hi).round() as u16,
            None => face_weight.0,
        };
        let spec = FaceSpec {
            id,
            weight,
            fake_italic: style != FontStyle::Normal && face_style == Style::Normal,
        };
        if let Some(&key) = self.face_keys.get(&spec) {
            return Some(key);
        }
        let font = self.system.get_font(id, Weight(weight))?;
        let key = FontKey(u32::try_from(self.faces.len()).ok()?);
        self.faces.push(Face {
            id,
            weight: Weight(weight),
            fake_italic: spec.fake_italic,
            index,
            font,
            latin1_known: [0; 4],
            latin1_has: [0; 4],
        });
        self.face_keys.insert(spec, key);
        Some(key)
    }

    /// Memoized face for a static family name (generic tables, fallbacks).
    fn named_face(&mut self, name: &'static str, weight: u16, style: FontStyle) -> Option<FontKey> {
        if let Some(&key) = self.named.get(&(name, weight, style)) {
            return key;
        }
        let key = self
            .query_family(name, weight, style)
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

    /// Faces for the descriptor's family list, in preference order, deduped.
    /// Falls back to the default (serif) family, then to any installed face.
    /// Empty only when the system has no fonts.
    fn chain(&mut self, font: &FontDescriptor) -> Arc<[FontKey]> {
        let (weight, style) = (font.weight.0.clamp(1, 1000), font.style);
        let key: ChainKey = (Arc::clone(&font.families), weight, style);
        if let Some(chain) = self.chains.get(&key) {
            return Arc::clone(chain);
        }
        let mut chain = Vec::new();
        for family in font.families.iter() {
            let found = match (family, fallback::generic_names(family)) {
                (_, Some(names)) => self.first_named(names, weight, style),
                (FontFamily::Named(name), None) => match self.query_family(name, weight, style) {
                    Some(id) => self.face_for(id, weight, style),
                    None => fallback::alias_names(&name.to_lowercase())
                        .and_then(|names| self.first_named(names, weight, style)),
                },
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
                    let db = self.system.db();
                    let id = db
                        .faces()
                        .find(|f| f.style == Style::Normal)
                        .or_else(|| db.faces().next())?
                        .id;
                    self.face_for(id, weight, style)
                });
            chain.extend(any);
        }
        let chain: Arc<[FontKey]> = chain.into();
        if self.chains.len() >= MAX_CHAINS {
            self.chains.clear();
        }
        self.chains.insert(key, Arc::clone(&chain));
        chain
    }

    /// Whether face `key` maps `c` to a glyph.
    fn covers(&mut self, key: FontKey, c: char) -> bool {
        let face = &mut self.faces[key.0 as usize];
        let cp = c as u32;
        let (word, bit) = ((cp / 64) as usize, 1u64 << (cp % 64));
        if cp < 256 && face.latin1_known[word] & bit != 0 {
            return face.latin1_has[word] & bit != 0;
        }
        let has = skrifa::FontRef::from_index(face.font.data(), face.index)
            .is_ok_and(|font| font.charmap().map(c).is_some());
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
        let db = self.system.db();
        let mut any = None;
        let mut upright = None;
        for face in db.faces() {
            let has = db
                .with_face_data(face.id, |data, index| {
                    skrifa::FontRef::from_index(data, index)
                        .is_ok_and(|font| font.charmap().map(c).is_some())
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
    fn pick_font(
        &mut self,
        c: char,
        next: Option<char>,
        prev: Option<FontKey>,
        chain: &[FontKey],
        weight: u16,
        style: FontStyle,
    ) -> Option<FontKey> {
        if prev.is_some() && fallback::continues_cluster(c) {
            return prev;
        }
        if fallback::skip_fallback(c) {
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
        if let Some(key) = self.first_covering(fallback::script_fallback(c), c, weight, style) {
            return Some(key);
        }
        if let Some(key) = self.first_covering(fallback::GENERAL, c, weight, style) {
            return Some(key);
        }
        let id = self.last_resort(c)?;
        self.face_for(id, weight, style)
    }

    // ---- metrics & shaping ----------------------------------------------

    fn metrics_of(&self, key: FontKey, size: f32) -> FontMetrics {
        let m = self.faces[key.0 as usize].font.metrics();
        let scale = size / f32::from(m.units_per_em.max(1));
        let (underline_offset, underline_thickness) = match m.underline {
            Some(d) if d.thickness > 0.0 => (-d.offset * scale, d.thickness * scale),
            _ => (size / 10.0, size / 14.0),
        };
        FontMetrics {
            ascent: (m.ascent * scale).max(0.0),
            descent: (-m.descent * scale).max(0.0),
            line_gap: (m.leading * scale).max(0.0),
            x_height: m
                .x_height
                .filter(|x| *x > 0.0)
                .map_or(0.5 * size, |x| x * scale),
            underline_offset: underline_offset.max(0.0),
            underline_thickness: underline_thickness.max(0.0),
        }
    }

    pub(crate) fn font_metrics(&mut self, font: &FontDescriptor) -> FontMetrics {
        let size = sanitize_size(font.size);
        match self.chain(font).first() {
            Some(&primary) => self.metrics_of(primary, size),
            None => fallback_metrics(size),
        }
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
            let prev = runs.last().map(|(_, key)| *key);
            let key = self
                .pick_font(c, next, prev, &chain, weight, style)
                .unwrap_or(primary);
            match runs.last_mut() {
                Some((range, current)) if *current == key => range.end = i + c.len_utf8(),
                _ => runs.push((i..i + c.len_utf8(), key)),
            }
        }
        let mut glyphs = Vec::with_capacity(text.len());
        match direction {
            Direction::Ltr => {
                for (range, key) in &runs {
                    self.shape_run(*key, text, range.clone(), size, direction, &mut glyphs);
                }
            }
            Direction::Rtl => {
                for (range, key) in runs.iter().rev() {
                    self.shape_run(*key, text, range.clone(), size, direction, &mut glyphs);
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

    /// Shapes `text[range]` with one face in `direction`, appending glyphs in
    /// visual order. ASCII controls shape as spaces; all but TAB get zero
    /// advance.
    fn shape_run(
        &mut self,
        key: FontKey,
        text: &str,
        range: std::ops::Range<usize>,
        size: f32,
        direction: Direction,
        out: &mut Vec<ShapedGlyph>,
    ) {
        let font = Arc::clone(&self.faces[key.0 as usize].font);
        let run = &text[range.clone()];
        let has_controls = run.bytes().any(|b| b.is_ascii_control());
        let hb_direction = match direction {
            Direction::Ltr => HbDirection::LeftToRight,
            Direction::Rtl => HbDirection::RightToLeft,
        };
        let mut buffer = self.buffer.take().unwrap_or_default();
        buffer.set_direction(hb_direction);
        if has_controls {
            let cleaned: String = run
                .chars()
                .map(|c| if c.is_ascii_control() { ' ' } else { c })
                .collect();
            buffer.push_str(&cleaned);
        } else {
            buffer.push_str(run);
        }
        buffer.set_pre_context(&text[..range.start]);
        buffer.set_post_context(&text[range.end..]);
        buffer.guess_segment_properties();
        let script = buffer.script();

        let plan_index = match self
            .plans
            .iter()
            .position(|(k, s, d, _)| *k == key && *s == script && *d == hb_direction)
        {
            Some(i) => i,
            None => {
                if self.plans.len() >= MAX_PLANS {
                    self.plans.pop_front();
                }
                let plan = ShapePlan::new(font.shaper(), hb_direction, Some(script), None, &[]);
                self.plans.push_back((key, script, hb_direction, plan));
                self.plans.len() - 1
            }
        };
        let shaped = font
            .shaper()
            .shape_with_plan(&self.plans[plan_index].3, buffer, &[]);
        let scale = size / f32::from(font.metrics().units_per_em.max(1));
        let bytes = text.as_bytes();
        out.reserve(shaped.len());
        for (info, pos) in shaped.glyph_infos().iter().zip(shaped.glyph_positions()) {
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
        self.buffer = Some(shaped.clear());
    }

    // ---- rasterization ----------------------------------------------------

    pub(crate) fn rasterize(&mut self, key: &GlyphKey) -> Option<GlyphImage> {
        let size = key.size_px();
        if !(size > 0.0 && size <= MAX_GLYPH_SIZE) {
            return None;
        }
        let face = self.faces.get(key.font.0 as usize)?;
        let cache_key = CacheKey {
            font_id: face.id,
            glyph_id: key.glyph_id,
            font_size_bits: key.size_bits,
            x_bin: match key.subpixel_x {
                0 => SubpixelBin::Zero,
                1 => SubpixelBin::One,
                2 => SubpixelBin::Two,
                _ => SubpixelBin::Three,
            },
            y_bin: SubpixelBin::Zero,
            font_weight: face.weight,
            flags: if face.fake_italic {
                CacheKeyFlags::FAKE_ITALIC
            } else {
                CacheKeyFlags::empty()
            },
        };
        let image = self.swash.get_image_uncached(&mut self.system, cache_key)?;
        let (width, height) = (image.placement.width, image.placement.height);
        if width == 0 || height == 0 {
            return None;
        }
        let (format, mut data) = match image.content {
            SwashContent::Mask => (GlyphFormat::Alpha, image.data),
            SwashContent::SubpixelMask => (
                GlyphFormat::Alpha,
                image
                    .data
                    .chunks_exact(4)
                    .map(|p| p[0].max(p[1]).max(p[2]))
                    .collect(),
            ),
            SwashContent::Color => {
                let mut data = image.data;
                // Color outlines are composited premultiplied by swash; embedded
                // PNG bitmaps (sbix/CBDT) come out straight-alpha.
                if format!("{:?}", image.source).starts_with("ColorBitmap") {
                    premultiply(&mut data);
                }
                (GlyphFormat::Rgba, data)
            }
        };
        let bpp = if format == GlyphFormat::Rgba { 4 } else { 1 };
        if data.len() != width as usize * height as usize * bpp {
            return None;
        }
        data.shrink_to_fit();
        Some(GlyphImage {
            left: image.placement.left,
            top: image.placement.top,
            width,
            height,
            format,
            data,
        })
    }
}

fn premultiply(rgba: &mut [u8]) {
    for px in rgba.chunks_exact_mut(4) {
        let a = u16::from(px[3]);
        for c in &mut px[..3] {
            *c = ((u16::from(*c) * a + 127) / 255) as u8;
        }
    }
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
        underline_offset: 0.1 * size,
        underline_thickness: size / 14.0,
    }
}

/// Degenerate shaping when no font is installed: one `.notdef` per char.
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

    #[test]
    fn premultiply_scales_color_by_alpha() {
        let mut px = [255, 128, 0, 128, 10, 20, 30, 255, 200, 200, 200, 0];
        premultiply(&mut px);
        assert_eq!(px, [128, 64, 0, 128, 10, 20, 30, 255, 0, 0, 0, 0]);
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
