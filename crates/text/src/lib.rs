//! # lumen-text (WP4) — text system
//!
//! [`CosmicTextSystem`] implements [`lumen_common::text::TextSystem`] on
//! cosmic-text: fontdb for system font discovery (metadata at startup, font
//! files memory-mapped on first use), harfrust for shaping, swash for glyph
//! rasterization, `unicode-linebreak` for UAX #14 break opportunities.
//!
//! All instances share **one** process-wide state, created on the first
//! [`CosmicTextSystem::new`]:
//!
//! * the font database, loaded faces and shape plans behind one mutex;
//! * an LRU of rasterized glyphs, ≤ [`GLYPH_CACHE_BUDGET`] bytes;
//! * an LRU of shaped runs keyed by text + descriptor, ≤ [`SHAPE_CACHE_BUDGET`] bytes.
//!
//! Cache hits only take the (short) cache lock, never the font lock.
//!
//! Font matching: CSS generic families map to Windows fonts (serif → Times
//! New Roman, sans-serif → Arial, monospace → Consolas, cursive → Comic Sans
//! MS, fantasy → Impact, system-ui → Segoe UI), named families match
//! case-insensitively with CSS weight/style matching; when nothing matches,
//! the serif default is used. Each character is shaped with the first font
//! that covers it: the descriptor's families, then per-script fallbacks (e.g.
//! Microsoft YaHei for Han), general fallbacks (Segoe UI, Segoe UI Symbol,
//! Segoe UI Emoji, …) and finally a memoized scan of every installed face.
//! Every glyph carries its own [`FontKey`]; keys are stable for the process
//! lifetime. Upright faces used for italic requests are skewed at raster time.
//!
//! Non-goals: web fonts, bidi/RTL reordering (all runs are shaped LTR),
//! vertical text, hyphenation, OpenType feature control, LCD antialiasing.

#![forbid(unsafe_code)]

mod breaks;
mod fallback;
mod fonts;
mod lru;

use std::collections::hash_map::DefaultHasher;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::mem::size_of;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use lumen_common::style::{Direction, FontFamily, FontStyle, FontWeight};
use lumen_common::text::{
    BreakOpportunity, FontDescriptor, FontMetrics, GlyphImage, GlyphKey, ShapedGlyph, ShapedText,
    TextSystem,
};

use crate::fonts::FontState;
use crate::lru::ByteLru;

/// Byte budget of the rasterized-glyph cache (bitmaps plus bookkeeping).
pub const GLYPH_CACHE_BUDGET: usize = 4 << 20;
/// Byte budget of the shaped-run cache (text, glyphs, breaks plus bookkeeping).
pub const SHAPE_CACHE_BUDGET: usize = 2 << 20;

/// Current size of the shared caches, see [`CosmicTextSystem::cache_usage`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheUsage {
    /// Accounted bytes of the glyph cache (≤ [`GLYPH_CACHE_BUDGET`]).
    pub glyph_bytes: usize,
    pub glyph_entries: usize,
    /// Accounted bytes of the shaped-run cache (≤ [`SHAPE_CACHE_BUDGET`]).
    pub shape_bytes: usize,
    pub shape_entries: usize,
}

/// One cached shaping result; the full key is stored to reject hash collisions.
struct ShapeEntry {
    text: Box<str>,
    families: Arc<[FontFamily]>,
    size_bits: u32,
    weight: FontWeight,
    style: FontStyle,
    shaped: ShapedText,
}

impl ShapeEntry {
    fn matches(&self, text: &str, font: &FontDescriptor) -> bool {
        &*self.text == text
            && self.size_bits == font.size.to_bits()
            && self.weight == font.weight
            && self.style == font.style
            && self.families == font.families
    }

    fn payload_bytes(&self) -> usize {
        self.text.len()
            + self.shaped.glyphs.capacity() * size_of::<ShapedGlyph>()
            + self.shaped.breaks.capacity() * size_of::<BreakOpportunity>()
    }
}

struct Shared {
    fonts: Mutex<FontState>,
    shapes: Mutex<ByteLru<u64, ShapeEntry>>,
    glyphs: Mutex<ByteLru<GlyphKey, Option<Arc<GlyphImage>>>>,
}

static SHARED: LazyLock<Shared> = LazyLock::new(|| Shared {
    fonts: Mutex::new(FontState::new()),
    shapes: Mutex::new(ByteLru::new(SHAPE_CACHE_BUDGET)),
    glyphs: Mutex::new(ByteLru::new(GLYPH_CACHE_BUDGET)),
});

/// Never fail on a poisoned lock: the guarded data stays consistent because
/// every mutation completes before anything that could panic.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn shape_hash(text: &str, font: &FontDescriptor, direction: Direction) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    font.families.hash(&mut hasher);
    font.size.to_bits().hash(&mut hasher);
    font.weight.hash(&mut hasher);
    font.style.hash(&mut hasher);
    direction.hash(&mut hasher);
    hasher.finish()
}

/// Process-wide text system (one font database + bounded caches).
///
/// Cheap to clone and to create after the first instance: every instance
/// shares the same state, so [`lumen_common::text::FontKey`]s are valid across
/// instances.
#[derive(Clone)]
pub struct CosmicTextSystem {
    shared: &'static Shared,
}

impl CosmicTextSystem {
    /// Returns a handle to the shared text system, scanning system fonts on
    /// the first call (metadata only).
    pub fn new() -> CosmicTextSystem {
        CosmicTextSystem {
            shared: LazyLock::force(&SHARED),
        }
    }

    /// Whether an installed font family is named `name` (case-insensitive).
    pub fn has_family(&self, name: &str) -> bool {
        lock(&self.shared.fonts).has_family(name)
    }

    /// Current accounted size of the shared caches.
    pub fn cache_usage(&self) -> CacheUsage {
        let (glyph_bytes, glyph_entries) = {
            let glyphs = lock(&self.shared.glyphs);
            (glyphs.bytes(), glyphs.len())
        };
        let shapes = lock(&self.shared.shapes);
        CacheUsage {
            glyph_bytes,
            glyph_entries,
            shape_bytes: shapes.bytes(),
            shape_entries: shapes.len(),
        }
    }
}

impl Default for CosmicTextSystem {
    fn default() -> Self {
        CosmicTextSystem::new()
    }
}

impl fmt::Debug for CosmicTextSystem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CosmicTextSystem")
            .field("cache_usage", &self.cache_usage())
            .finish()
    }
}

impl TextSystem for CosmicTextSystem {
    fn font_metrics(&self, font: &FontDescriptor) -> FontMetrics {
        lock(&self.shared.fonts).font_metrics(font)
    }

    fn shape_with_direction(
        &self,
        text: &str,
        font: &FontDescriptor,
        direction: Direction,
    ) -> ShapedText {
        let hash = shape_hash(text, font, direction);
        if let Some(entry) = lock(&self.shared.shapes).get(&hash)
            && entry.matches(text, font)
        {
            return entry.shaped.clone();
        }
        let shaped = lock(&self.shared.fonts).shape(text, font, direction);
        let entry = ShapeEntry {
            text: text.into(),
            families: Arc::clone(&font.families),
            size_bits: font.size.to_bits(),
            weight: font.weight,
            style: font.style,
            // A clone has exact capacities, keeping the accounting tight.
            shaped: shaped.clone(),
        };
        let bytes = entry.payload_bytes();
        lock(&self.shared.shapes).insert(hash, entry, bytes);
        shaped
    }

    fn rasterize_glyph(&self, key: &GlyphKey) -> Option<Arc<GlyphImage>> {
        if let Some(hit) = lock(&self.shared.glyphs).get(key) {
            return hit.clone();
        }
        let image = lock(&self.shared.fonts).rasterize(key).map(Arc::new);
        let bytes = image
            .as_ref()
            .map_or(0, |img| size_of::<GlyphImage>() + 16 + img.data.capacity());
        lock(&self.shared.glyphs).insert(*key, image.clone(), bytes);
        image
    }
}
