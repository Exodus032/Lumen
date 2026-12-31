//! # lumen-text (WP4) — text system
//!
//! [`LumenTextSystem`]
//! implements [`lumen_common::text::TextSystem`] directly on the OpenType
//! stack resvg/usvg uses too, so the binary links one copy of it: fontdb for
//! system font discovery (metadata at startup, font files memory-mapped on
//! first use), harfrust for shaping, skrifa for metrics, hinted outlines,
//! COLR color glyphs and embedded bitmaps, an exact-area coverage rasterizer
//! of our own (`raster.rs`), `unicode-linebreak` for UAX #14 break
//! opportunities. [`system_fonts`] hands the same font database to usvg, so
//! the process scans system fonts once.
//!
//! All instances share **one** process-wide state, created on the first
//! [`LumenTextSystem::new`]:
//!
//! * the font database, loaded faces, shape plans and hinted scalers behind
//!   one mutex. The system-font scan (≈ 12–15 ms on Windows) runs on a short-lived
//!   background thread started by the first `new`, so `new` itself returns
//!   in well under a millisecond; the first call that needs fonts (shaping,
//!   metrics, rasterization, [`LumenTextSystem::has_family`]) waits for
//!   that one scan instead of starting its own;
//! * an LRU of rasterized glyphs, ≤ [`GLYPH_CACHE_BUDGET`] bytes;
//! * an LRU of shaped runs keyed by text + descriptor + direction, ≤ [`SHAPE_CACHE_BUDGET`] bytes.
//!
//! Cache hits only take the (short) cache lock, never the font lock (and
//! never wait for the font scan).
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
//! lifetime. Upright faces used for italic requests are skewed at raster time,
//! faces lighter than 600 used for bold (≥ 600) requests are emboldened
//! (outlines grown, advances kept, like Chrome's synthetic bold).
//!
//! Direction: [`TextSystem::shape_with_direction`] shapes a single-level run
//! in its direction (harfrust with the run's direction and script, so Arabic
//! joins and brackets mirror); glyphs come back in visual order, i.e. with
//! descending clusters for right-to-left runs, and per-glyph fallback faces
//! are kept. Paragraph-level bidi (UAX #9) is layout's job.
//!
//! Web fonts: [`TextSystem::register_web_font`] decodes WOFF/WOFF2 (wuff)
//! or takes TrueType/OpenType as is and keeps it in a font database of its
//! own per document [`FontScope`]; descriptors of that scope match its
//! families (CSS weight/style matching, `unicode-range` subsets) before
//! system fonts. [`TextSystem::drop_font_scope`] frees the scope's fonts,
//! faces, shapes and glyphs. Descriptors of scopes without web fonts are
//! cached as unscoped, so documents without `@font-face` share shapes.
//!
//! Color glyphs: COLRv1 paint graphs (gradients, transforms, composite
//! modes) or COLRv0 layers in palette 0, then `sbix`/`CBDT` bitmaps, become
//! premultiplied RGBA images; everything else is a coverage mask with
//! quarter-pixel horizontal positioning.
//!
//! OpenType features: a descriptor's [`FontSettings`] choose axes, features
//! and the language system; small capitals a font lacks are its capitals at
//! 0.7 of the size.
//!
//! Non-goals: vertical text, hyphenation, LCD antialiasing.

// The only `unsafe` is memory-mapping font files (`fonts::map_font_file`).
#![deny(unsafe_code)]

mod breaks;
mod entry;
mod fallback;
mod fonts;
mod lru;
mod raster;
pub mod webfont;

use std::borrow::Cow;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::mem::size_of;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Once, PoisonError};

use lumen_common::style::{Direction, FontFace};
use lumen_common::text::{
    ControlCharWidths, FontDescriptor, FontKey, FontMetrics, FontScope, GlyphImage, GlyphKey,
    ShapedText, TextSystem, join_words,
};

use crate::entry::ShapeEntry;
use crate::fonts::FontState;
use crate::lru::ByteLru;

/// Byte budget of the rasterized-glyph cache (bitmaps plus bookkeeping).
pub const GLYPH_CACHE_BUDGET: usize = 4 << 20;
/// Byte budget of the shaped-run cache (packed text, glyphs, breaks plus
/// bookkeeping; see `entry.rs`).
///
/// Measured with the shell's probe on Wikipedia "Rust (programming
/// language)", JS on, load + 8 s settling + 25 typed characters (PLAN.md
/// §10.8 P4-NetText): with the old unpacked entries the page's text needed
/// ≈ 2.5 MiB, so the 2 MiB LRU was walked in document order on every full
/// layout and hit only 62–63 % of ≈ 160,000 lookups (≈ 59,000 misses, at
/// any budget from 0.5 to 2 MiB). Packed, the same text takes ≈ 1.6 MB and
/// the hit rate is 98.1 % (≈ 3,070 misses, i.e. only first shapes) at both
/// 2 MiB and this 1.5 MiB; at 1 MiB it falls back to 62–63 %, which is
/// why the budget is not lower.
pub const SHAPE_CACHE_BUDGET: usize = 3 << 19;

/// Current size of the shared caches, see [`LumenTextSystem::cache_usage`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheUsage {
    /// Accounted bytes of the glyph cache (≤ [`GLYPH_CACHE_BUDGET`]).
    pub glyph_bytes: usize,
    pub glyph_entries: usize,
    /// Accounted bytes of the shaped-run cache (≤ [`SHAPE_CACHE_BUDGET`]).
    pub shape_bytes: usize,
    pub shape_entries: usize,
    /// Shaped-run cache lookups answered from the cache since start-up.
    pub shape_hits: u64,
    /// Shaped-run cache lookups that had to shape since start-up.
    pub shape_misses: u64,
}

struct Shared {
    /// The system font scan, shared with usvg ([`system_fonts`]).
    db: LazyLock<Arc<fontdb::Database>>,
    /// Forced by the background scan started in [`LumenTextSystem::new`]
    /// (or by the first user, if that thread could not be spawned).
    fonts: LazyLock<Mutex<FontState>>,
    /// Boxed: the table then holds a pointer, not the whole entry.
    shapes: Mutex<ByteLru<u64, Box<ShapeEntry>>>,
    glyphs: Mutex<ByteLru<GlyphKey, Option<Arc<GlyphImage>>>>,
    shape_hits: AtomicU64,
    shape_misses: AtomicU64,
    /// Scopes with registered web fonts (few; read on every scoped shape).
    web_scopes: Mutex<Vec<FontScope>>,
}

impl Shared {
    /// The font state; blocks until the system-font scan has finished (a
    /// concurrent scan is waited for, never repeated).
    fn fonts(&self) -> MutexGuard<'_, FontState> {
        lock(&self.fonts)
    }

    /// A cached shaping result for `(text, font, direction)`, counted as a
    /// hit or a miss.
    fn cached_shape(
        &self,
        hash: u64,
        text: &str,
        font: &FontDescriptor,
        direction: Direction,
    ) -> Option<ShapedText> {
        self.cached_line(hash, text, font, direction, false)
    }

    fn cached_line(
        &self,
        hash: u64,
        text: &str,
        font: &FontDescriptor,
        direction: Direction,
        words: bool,
    ) -> Option<ShapedText> {
        let hit = lock(&self.shapes)
            .get(&hash)
            .filter(|entry| entry.words == words && entry.matches(text, font, direction))
            .map(|entry| entry.unpack());
        let counter = if hit.is_some() {
            &self.shape_hits
        } else {
            &self.shape_misses
        };
        counter.fetch_add(1, Ordering::Relaxed);
        hit
    }

    fn keep_shape(
        &self,
        hash: u64,
        text: &str,
        font: &FontDescriptor,
        direction: Direction,
        shaped: &ShapedText,
        words: bool,
    ) {
        // Runs over a quarter of the budget are never cached: skip packing.
        if text.len() <= SHAPE_CACHE_BUDGET / 4
            && let Some(mut entry) = ShapeEntry::new(text, font, direction, shaped)
        {
            entry.words = words;
            let bytes = entry.boxed_bytes();
            lock(&self.shapes).insert(hash, Box::new(entry), bytes);
        }
    }

    /// `font` with its scope cleared when the scope has no web fonts, so
    /// the shape and chain caches treat it like any unscoped descriptor.
    fn effective<'a>(&self, font: &'a FontDescriptor) -> Cow<'a, FontDescriptor> {
        if font.scope == FontScope::NONE || lock(&self.web_scopes).contains(&font.scope) {
            Cow::Borrowed(font)
        } else {
            Cow::Owned(FontDescriptor {
                scope: FontScope::NONE,
                ..font.clone()
            })
        }
    }

    /// `scope` got a font: remember to drop it, and shape its text again.
    fn new_web_font(&self, scope: FontScope) {
        {
            let mut scopes = lock(&self.web_scopes);
            if !scopes.contains(&scope) {
                scopes.push(scope);
            }
        }
        self.forget_shapes(scope);
    }

    /// Drops the cached shapes of `scope`.
    fn forget_shapes(&self, scope: FontScope) {
        lock(&self.shapes).retain(|_, entry| entry.scope() != scope);
    }
}

static SHARED: LazyLock<Shared> = LazyLock::new(|| Shared {
    db: LazyLock::new(|| {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        Arc::new(db)
    }),
    fonts: LazyLock::new(|| Mutex::new(FontState::new(Arc::clone(&SHARED.db)))),
    shapes: Mutex::new(ByteLru::new(SHAPE_CACHE_BUDGET)),
    glyphs: Mutex::new(ByteLru::new(GLYPH_CACHE_BUDGET)),
    shape_hits: AtomicU64::new(0),
    shape_misses: AtomicU64::new(0),
    web_scopes: Mutex::new(Vec::new()),
});

/// Guards the one background font scan.
static SCAN: Once = Once::new();

/// The process-wide system font database (metadata of every installed face;
/// no font data). Blocks until the one system-font scan has finished. Hand
/// it to usvg (`Options::fontdb`) so SVG `<text>` uses the same scan.
pub fn system_fonts() -> Arc<fontdb::Database> {
    Arc::clone(&SHARED.db)
}

/// Never fail on a poisoned lock: the guarded data stays consistent because
/// every mutation completes before anything that could panic.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn shape_hash(text: &str, font: &FontDescriptor, direction: Direction) -> u64 {
    let mut hasher = lumen_common::hash::QuickHasher::default();
    text.hash(&mut hasher);
    font.families.hash(&mut hasher);
    font.size.to_bits().hash(&mut hasher);
    font.weight.hash(&mut hasher);
    font.style.hash(&mut hasher);
    font.scope.hash(&mut hasher);
    font.script.hash(&mut hasher);
    font.settings.hash(&mut hasher);
    font.spaced.hash(&mut hasher);
    direction.hash(&mut hasher);
    hasher.finish()
}

/// Process-wide text system (one font database + bounded caches).
///
/// Cheap to clone and to create after the first instance: every instance
/// shares the same state, so [`lumen_common::text::FontKey`]s are valid across
/// instances.
#[derive(Clone)]
pub struct LumenTextSystem {
    shared: &'static Shared,
}

impl LumenTextSystem {
    /// Returns a handle to the shared text system. The first call starts the
    /// system-font scan (metadata only) on a background thread and returns
    /// without waiting for it.
    pub fn new() -> LumenTextSystem {
        let shared = LazyLock::force(&SHARED);
        SCAN.call_once(|| {
            // If the thread cannot be spawned, the first font use scans.
            let _ = std::thread::Builder::new()
                .name("lumen-font-scan".to_owned())
                .spawn(|| drop(SHARED.fonts()));
        });
        LumenTextSystem { shared }
    }

    /// Drop every cached shaping result and give the cache's memory back
    /// (the glyph cache, ≈ 0.2 MB and used by the browser chrome, stays).
    /// For the shell when no live page engine needs the shapes any more
    /// (e.g. after the last web tab closed): the next page re-shapes its
    /// runs (≈ 3,000 shapes for a long Wikipedia article). Any handle
    /// trims the one shared cache.
    pub fn trim_caches(&self) {
        *lock(&self.shared.shapes) = ByteLru::new(SHAPE_CACHE_BUDGET);
    }

    /// Whether an installed font family is named `name` (case-insensitive).
    pub fn has_family(&self, name: &str) -> bool {
        self.shared.fonts().has_family(name)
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
            shape_hits: self.shared.shape_hits.load(Ordering::Relaxed),
            shape_misses: self.shared.shape_misses.load(Ordering::Relaxed),
        }
    }
}

impl Default for LumenTextSystem {
    fn default() -> Self {
        LumenTextSystem::new()
    }
}

impl fmt::Debug for LumenTextSystem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LumenTextSystem")
            .field("cache_usage", &self.cache_usage())
            .finish()
    }
}

impl TextSystem for LumenTextSystem {
    fn font_metrics(&self, font: &FontDescriptor) -> FontMetrics {
        let font = self.shared.effective(font);
        self.shared.fonts().font_metrics(&font)
    }

    fn face_metrics(&self, key: FontKey, size: f32) -> Option<FontMetrics> {
        Some(self.shared.fonts().metrics_of(key, size))
    }

    fn control_char_widths(&self, font: &FontDescriptor) -> ControlCharWidths {
        let effective = self.shared.effective(font);
        let widths = self.shared.fonts().control_char_widths(&effective);
        widths.unwrap_or_else(|| {
            const SAMPLE: &str = "abcdefghijklmnopqrstuvwxyz";
            let avg = self.shape(SAMPLE, font).width / SAMPLE.len() as f32;
            ControlCharWidths { avg, max: avg }
        })
    }

    fn em_ascent(&self, font: &FontDescriptor) -> f32 {
        let font = self.shared.effective(font);
        let found = self.shared.fonts().em_ascent(&font);
        found.unwrap_or(font.size)
    }

    fn shape_with_direction(
        &self,
        text: &str,
        font: &FontDescriptor,
        direction: Direction,
    ) -> ShapedText {
        let font = &*self.shared.effective(font);
        let hash = shape_hash(text, font, direction);
        if let Some(shaped) = self.shared.cached_shape(hash, text, font, direction) {
            return shaped;
        }
        let shaped = self.shared.fonts().shape(text, font, direction);
        self.shared
            .keep_shape(hash, text, font, direction, &shaped, false);
        shaped
    }

    fn shape_words(&self, text: &str, font: &FontDescriptor, direction: Direction) -> ShapedText {
        if !text.contains(' ') {
            return self.shape_with_direction(text, font, direction);
        }
        let font = &*self.shared.effective(font);
        let hash = !shape_hash(text, font, direction);
        if let Some(line) = self.shared.cached_line(hash, text, font, direction, true) {
            return line;
        }
        let line = join_words(text, direction, |word| {
            self.shape_with_direction(word, font, direction)
        });
        self.shared
            .keep_shape(hash, text, font, direction, &line, true);
        line
    }

    fn shape_uncached(
        &self,
        text: &str,
        font: &FontDescriptor,
        direction: Direction,
    ) -> ShapedText {
        let font = &*self.shared.effective(font);
        let hash = shape_hash(text, font, direction);
        if let Some(shaped) = self.shared.cached_shape(hash, text, font, direction) {
            return shaped;
        }
        self.shared.fonts().shape(text, font, direction)
    }

    fn rasterize_glyph(&self, key: &GlyphKey) -> Option<Arc<GlyphImage>> {
        if let Some(hit) = lock(&self.shared.glyphs).get(key) {
            return hit.clone();
        }
        let image = self.shared.fonts().rasterize(key).map(Arc::new);
        let bytes = image
            .as_ref()
            .map_or(0, |img| size_of::<GlyphImage>() + 16 + img.data.capacity());
        lock(&self.shared.glyphs).insert(*key, image.clone(), bytes);
        image
    }

    fn glyph_advance(&self, font: FontKey, glyph_id: u16, size: f32) -> Option<f32> {
        self.shared.fonts().advance(font, glyph_id, size)
    }

    fn math_font(&self, font: FontKey) -> Option<Arc<lumen_common::mathfont::MathFont>> {
        self.shared.fonts().math_font(font)
    }

    fn glyph_outline(
        &self,
        font: FontKey,
        glyph_id: u16,
    ) -> Option<lumen_common::text::GlyphOutline> {
        self.shared.fonts().outline(font, glyph_id)
    }

    fn face_name(&self, font: FontKey) -> Option<(String, bool)> {
        self.shared.fonts().name(font)
    }

    fn face_glyphs(&self, font: FontKey) -> Option<lumen_common::text::FaceGlyphs> {
        self.shared.fonts().glyphs(font)
    }

    fn register_web_font(
        &self,
        scope: FontScope,
        face: &FontFace,
        data: Vec<u8>,
    ) -> lumen_common::Result<()> {
        // (Not under the lock of the fonts: shaping goes on meanwhile.)
        let data = webfont::decode(data).map_err(lumen_common::Error::Other)?;
        self.shared
            .fonts()
            .register_web_font(scope, face, data)
            .map_err(lumen_common::Error::Other)?;
        self.shared.new_web_font(scope);
        Ok(())
    }

    fn register_local_font(&self, scope: FontScope, face: &FontFace, name: &str) -> bool {
        if !self.shared.fonts().register_local_font(scope, face, name) {
            return false;
        }
        self.shared.new_web_font(scope);
        true
    }

    fn drop_font_scope(&self, scope: FontScope) {
        let had = {
            let mut scopes = lock(&self.shared.web_scopes);
            let before = scopes.len();
            scopes.retain(|&s| s != scope);
            scopes.len() != before
        };
        if !had {
            return;
        }
        let gone = self.shared.fonts().drop_scope(scope);
        self.shared.forget_shapes(scope);
        if !gone.is_empty() {
            lock(&self.shared.glyphs).retain(|key, _| !gone.contains(&key.font));
        }
    }
}
