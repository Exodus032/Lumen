//! # lumen-css (WP3, P2-Style) — style
//!
//! Implements [`lumen_common::style::StyleEngine`] on top of `cssparser`
//! (tokenizer and rule/declaration iterators only; selectors, cascade and
//! computed values are our own):
//!
//! * **Parsing** ([`StyleEngine::parse_stylesheet`]): style rules with
//!   selector lists and CSS nesting (`&`, nested style and conditional
//!   rules), `@media`, `@supports` (evaluated at parse time), `@import`
//!   (reported with its media via [`Stylesheet::imports`]; `supports()`
//!   evaluated), `@layer` (document-wide author layer order: unlayered rules
//!   beat any layer for normal declarations, earlier-declared layers beat
//!   later ones, `!important` reverses it; `@import … layer(x)` nests the
//!   imported sheet), sheet-level media
//!   lists; other at-rules and invalid declarations are dropped per CSS
//!   error recovery. Shorthands are expanded to longhands at parse time
//!   unless they contain `var()`.
//! * **Selectors**: the usual simple selectors and combinators, structural
//!   pseudo-classes, `:is/:where/:not/:has/:nth-*(of S)/:lang/:dir`, the
//!   state pseudo-classes `:hover :active :focus :focus-within
//!   :focus-visible :target` from [`lumen_common::dom::ElementState`],
//!   `:link`/`:visited` (only colors apply from `:visited`), and the
//!   pseudo-elements `::before ::after ::marker ::first-line
//!   ::first-letter`.
//! * **Cascade** ([`StyleEngine::compute_styles`]): UA sheet (embedded,
//!   parsed once per engine and shared by all tabs) → presentational hints
//!   → author sheets → `style=""`, ordered by origin, importance,
//!   specificity and source order; `inherit`/`initial`/`unset`/`revert`;
//!   custom properties with `var()` fallbacks and cycle detection; media
//!   evaluated against the [`MediaContext`]; pseudo-element styles stored
//!   sparsely in the `StyleMap`.
//! * **Incremental restyle** ([`StyleEngine::restyle`]): per-sheet
//!   invalidation maps (class and id dependencies keyed by name, matched
//!   against the names a `class`/`id` change added or removed) turn the DOM
//!   change log into dirty elements/subtrees; the map is updated in place
//!   and the [`StyleDamage`] classified. Changes affecting descendants or
//!   siblings mark only possible selector subjects (bucketed by a necessary
//!   id/class/tag/attribute; for `class`/`id` changes checked with the
//!   selector minus the changed name), inserted subtrees come from
//!   `DomChange::Inserted`, other children of a changed parent only as far
//!   as structural selectors need, `:has()` anchors only when they can be
//!   subjects. The walk skips subtrees without dirty elements. The rule
//!   index of the sheet set, the custom properties / grid line names of
//!   elements declaring their own, and which elements use `var()` are kept
//!   in the `StyleMap` ([`StyleMap::engine_data`]) and reused while media
//!   and quirks mode stay the same, so a restyle costs what it recomputes;
//!   descendants are forced only when what they inherit (and use) changed.
//! * **Sheet-set changes** ([`StyleEngine::restyle_sheets`]): added and
//!   removed sheets are diffed against the cached set; only elements a rule
//!   of those sheets matches (plus the change log's invalidations, with the
//!   removed sheets' maps) are recomputed and the rule index is rebuilt.
//!   Other media, quirks mode or reordered common sheets recompute all.
//! * **Computed values** exactly as documented on
//!   [`lumen_common::style::ComputedStyle`]: mixed `calc()`/`min()`/`max()`/
//!   `clamp()` as `CalcLength`, `ex`/`ch` from the text system, elliptical
//!   radii, used color scheme with `light-dark()` and system colors, named
//!   grid lines/areas resolved to numbers, `transform` as one axis-aligned
//!   scale + translation (`translate*()`/`scale*()` only: a list with
//!   `rotate*`, `skew*`, `matrix*`, 3D functions or a negative scale
//!   computes to `none`) and `transform-origin`.
//! * **Style sharing**: elements with the same parent style, matched rules
//!   and `style` attribute share one `Arc<ComputedStyle>`.
//!
//! RAM: a parsed sheet keeps only selectors, typed declaration values and
//! its invalidation map (no source text); sharing caches live only during
//! one call; per document, the rule index (bucket vectors keyed by name
//! hashes, no strings), one fingerprint plus shared (`Arc`) custom
//! property map per element declaring custom properties, and one bit per
//! node (`var()` users) stay with its `StyleMap`; the selector-query cache
//! holds ≤ 2048 entries (≤ 2 MiB, estimated from above).

#![forbid(unsafe_code)]

mod cascade;
mod color_fns;
pub mod cssom;
mod cssom_value;
mod customs;
mod deps;
mod font_settings;
mod fontface;
mod gradient;
mod grid;
mod hints;
mod index;
mod keyframes;
mod known;
mod layers;
mod media;
mod mix;
mod motion;
mod other;
mod properties;
mod selectors;
mod sheet;
mod source;
mod subst;
mod values;

use lumen_common::hash::KeyedMap as HashMap;
use std::sync::{Arc, Mutex};

use cssparser::Parser;
use lumen_common::dom::{ChangeLog, Document, NodeId};
use lumen_common::inspect::{SheetSource, SourceDecl};
use lumen_common::style::DrivenAnimation;
use lumen_common::style::{
    Color, ColorOrigin, ColorScheme, ComputedStyle, CssDecl, FontFace, MediaContext, MotionControl,
    MotionTarget, PageStyle, PseudoElement, ScriptAnimation, StyleDamage, StyleEngine, StyleInput,
    StyleMap, StyleOrigin, Stylesheet,
};
use lumen_common::{Error, Result, Url};

use crate::selectors::{MatchCtx, Selector, parse_script_selector_list};
use crate::sheet::{Sheet, parse_sheet};

/// The UA stylesheet source (HTML rendering section subset).
const UA_CSS: &str = include_str!("ua.css");
/// Additions for quirks-mode documents.
const QUIRKS_CSS: &str = include_str!("quirks.css");

/// Most entries of the parsed-selector cache. A page whose event handlers and
/// widgets ask 500 different ones over and over must fit: one entry too few and
/// every question parses again.
const SELECTOR_CACHE_ENTRIES: usize = 2048;
/// Byte budget of the parsed-selector cache (estimated, see [`entry_bytes`]).
const SELECTOR_CACHE_BYTES: usize = 2 * 1024 * 1024;

/// Conservative size estimate of a cached entry: the key plus the parsed
/// form (≤ one ~24-byte simple selector per source byte) and map overhead.
fn entry_bytes(text: &str) -> usize {
    text.len() * 25 + 96
}

/// LRU cache of parsed selector lists for `select`/`matches`.
#[derive(Debug, Default)]
struct SelectorCache {
    entries: HashMap<Box<str>, (Arc<[Selector]>, u64)>,
    bytes: usize,
    tick: u64,
}

impl SelectorCache {
    fn get_or_parse(&mut self, text: &str) -> Result<Arc<[Selector]>> {
        self.tick += 1;
        if let Some((list, used)) = self.entries.get_mut(text) {
            *used = self.tick;
            return Ok(list.clone());
        }
        let list: Arc<[Selector]> = Parser::new(text)
            .parse_entirely(parse_script_selector_list)
            .map_err(|_| Error::Syntax(format!("'{text}' is not a valid selector")))?
            .into();
        let size = entry_bytes(text);
        if size <= SELECTOR_CACHE_BYTES / 16 {
            while self.entries.len() >= SELECTOR_CACHE_ENTRIES
                || self.bytes + size > SELECTOR_CACHE_BYTES
            {
                self.shrink();
            }
            self.bytes += size;
            self.entries.insert(text.into(), (list.clone(), self.tick));
        }
        Ok(list)
    }

    /// Let go of the half used longest ago (in one go: looking for the oldest
    /// one at every new entry would cost more than parsing it).
    fn shrink(&mut self) {
        let mut ticks: Vec<u64> = self.entries.values().map(|(_, used)| *used).collect();
        let middle = ticks.len() / 2;
        let limit = *ticks.select_nth_unstable(middle).1;
        self.entries.retain(|_, (_, used)| *used > limit);
        self.bytes = self.entries.keys().map(|text| entry_bytes(text)).sum();
    }
}

/// The style engine. Owns the parsed UA stylesheet, shared by all tabs.
#[derive(Debug)]
pub struct CssEngine {
    ua: Arc<Sheet>,
    quirks: Arc<Sheet>,
    selectors: Mutex<SelectorCache>,
}

impl CssEngine {
    /// Create the engine and parse the built-in UA stylesheet.
    pub fn new() -> CssEngine {
        let base = Url::parse("about:blank").expect("static URL");
        CssEngine {
            ua: Arc::new(parse_sheet(
                UA_CSS,
                &base,
                StyleOrigin::UserAgent,
                &[],
                false,
            )),
            quirks: Arc::new(parse_sheet(
                QUIRKS_CSS,
                &base,
                StyleOrigin::UserAgent,
                &[],
                false,
            )),
            selectors: Mutex::new(SelectorCache::default()),
        }
    }

    fn sheets<'s>(&'s self, input: &'s StyleInput<'_>) -> Vec<&'s Sheet> {
        let mut sheets: Vec<&Sheet> = Vec::with_capacity(input.author_sheets.len() + 2);
        sheets.push(&self.ua);
        if input.document.quirks_mode == lumen_common::dom::QuirksMode::Quirks {
            sheets.push(&self.quirks);
        }
        sheets.extend(
            input
                .author_sheets
                .iter()
                .filter_map(|s| s.as_any().downcast_ref::<Sheet>()),
        );
        sheets
    }

    fn parsed(&self, selectors: &str) -> Result<Arc<[Selector]>> {
        self.selectors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_parse(selectors.trim())
    }
}

impl Default for CssEngine {
    fn default() -> Self {
        CssEngine::new()
    }
}

fn match_ctx(doc: &Document, scope: Option<NodeId>) -> MatchCtx<'_> {
    let quirks = doc.quirks_mode == lumen_common::dom::QuirksMode::Quirks;
    let mut m = MatchCtx::new(doc, quirks);
    m.scope = scope;
    m
}

fn matches_list(m: &MatchCtx<'_>, list: &[Selector], el: NodeId) -> bool {
    list.iter()
        .any(|s| s.pseudo.is_none() && s.shadow.is_none() && m.matches(s, el))
}

impl StyleEngine for CssEngine {
    fn parse_stylesheet(&self, css: &str, base_url: &Url, media: &[&str]) -> Arc<dyn Stylesheet> {
        Arc::new(parse_sheet(
            css,
            base_url,
            StyleOrigin::Author,
            media,
            false,
        ))
    }

    fn parse_stylesheet_quirks(
        &self,
        css: &str,
        base_url: &Url,
        media: &[&str],
        quirks: bool,
    ) -> Arc<dyn Stylesheet> {
        Arc::new(parse_sheet(
            css,
            base_url,
            StyleOrigin::Author,
            media,
            quirks,
        ))
    }

    fn parse_ua_stylesheet(&self, css: &str, base_url: &Url) -> Arc<dyn Stylesheet> {
        Arc::new(parse_sheet(
            css,
            base_url,
            StyleOrigin::UserAgent,
            &[],
            false,
        ))
    }

    /// Sheets not created by a `CssEngine` are ignored.
    fn compute_styles(&self, input: &StyleInput<'_>) -> StyleMap {
        let sheets = self.sheets(input);
        let mut map = StyleMap::new(input.document.len());
        cascade::run(&sheets, input, &mut map, cascade::Mode::Compute);
        map
    }

    fn recompute_styles(&self, input: &StyleInput<'_>, mut old: StyleMap) -> StyleMap {
        let running = old.engine_data().take();
        // (One generation of styles at a time.)
        drop(old);
        let sheets = self.sheets(input);
        let mut map = StyleMap::new(input.document.len());
        *map.engine_data() = running;
        cascade::run(&sheets, input, &mut map, cascade::Mode::Compute);
        map
    }

    fn set_animation(&self, styles: &mut StyleMap, base: &Url, animation: ScriptAnimation) {
        cascade::set_animation(styles, base, animation);
    }

    fn remove_animation(
        &self,
        styles: &mut StyleMap,
        node: NodeId,
        pseudo: Option<PseudoElement>,
        id: u32,
    ) {
        cascade::remove_animation(styles, node, pseudo, id);
    }

    fn control_motion(
        &self,
        styles: &mut StyleMap,
        node: NodeId,
        pseudo: Option<PseudoElement>,
        name: &str,
        transition: bool,
        control: MotionControl,
    ) {
        cascade::control_motion(styles, (node, pseudo), name, transition, control);
    }

    fn restyle(
        &self,
        input: &StyleInput<'_>,
        styles: &mut StyleMap,
        changes: &ChangeLog,
    ) -> StyleDamage {
        // Even without DOM changes: container sizes may have changed.
        let sheets = self.sheets(input);
        cascade::run(&sheets, input, styles, cascade::Mode::Restyle(changes))
    }

    /// Diffs the sheet sets: only elements that a rule of an added or
    /// removed sheet matches (plus what `changes` invalidates) are
    /// recomputed; the rule index is rebuilt. Other media, quirks mode, or
    /// sheets kept in a different order recompute everything.
    fn restyle_sheets(
        &self,
        input: &StyleInput<'_>,
        styles: &mut StyleMap,
        changes: &ChangeLog,
    ) -> StyleDamage {
        let sheets = self.sheets(input);
        cascade::run(&sheets, input, styles, cascade::Mode::Sheets(changes))
    }

    fn undisplayed_style(
        &self,
        input: &StyleInput<'_>,
        styles: &mut StyleMap,
        element: NodeId,
    ) -> Option<Arc<ComputedStyle>> {
        if let Some(style) = cascade::probed(input, styles, element) {
            return Some(style);
        }
        let sheets = self.sheets(input);
        let out = std::cell::Cell::new(None);
        cascade::run(&sheets, input, styles, cascade::Mode::Probe(element, &out));
        out.into_inner()
    }

    fn motion_targets(&self, styles: &StyleMap) -> Vec<MotionTarget> {
        cascade::motion_targets(styles)
    }

    fn driven_animations(&self, styles: &StyleMap) -> Vec<DrivenAnimation> {
        cascade::driven_animations(styles)
    }

    fn set_animation_positions(
        &self,
        styles: &mut StyleMap,
        animations: &[DrivenAnimation],
        positions: &[Option<f32>],
    ) -> Vec<NodeId> {
        cascade::set_animation_positions(styles, animations, positions)
    }

    fn tick_motion(
        &self,
        input: &StyleInput<'_>,
        styles: &mut StyleMap,
        nodes: Option<&[NodeId]>,
    ) -> StyleDamage {
        let sheets = self.sheets(input);
        cascade::run(&sheets, input, styles, cascade::Mode::Tick(nodes))
    }

    fn select(
        &self,
        doc: &Document,
        scope: NodeId,
        selectors: &str,
        first_only: bool,
    ) -> Result<Vec<NodeId>> {
        let list = self.parsed(selectors)?;
        let m = match_ctx(doc, Some(scope));
        let mut keys = Vec::with_capacity(list.len());
        if !(list.iter()).all(|s| selectors::subject_keys(&s.compounds[0], &mut keys)) {
            keys.clear();
        }
        let mut out = Vec::new();
        doc.find_elements(scope, &keys, |id, _| {
            if matches_list(&m, &list, id) {
                out.push(id);
            }
            !(first_only && !out.is_empty())
        });
        Ok(out)
    }

    fn matches(&self, doc: &Document, element: NodeId, selectors: &str) -> Result<bool> {
        let list = self.parsed(selectors)?;
        if !doc.node(element).is_element() {
            return Ok(false);
        }
        let m = match_ctx(doc, Some(element));
        Ok(matches_list(&m, &list, element))
    }

    fn custom_property(
        &self,
        doc: &Document,
        styles: &StyleMap,
        element: NodeId,
        name: &str,
    ) -> Option<String> {
        cascade::custom_property(doc, styles, element, name)
    }

    fn media_matches(&self, query: &str, media: &MediaContext) -> Result<bool> {
        Ok(media::parse_media_str(query).matches(media))
    }

    fn source_size(&self, sizes: &str, media: &MediaContext) -> Option<f32> {
        media::source_size(sizes, media)
    }

    fn supports(&self, condition: &str) -> Option<bool> {
        Some(media::supports_str(condition))
    }

    fn declaration_valid(&self, name: &str, value: &str) -> Option<bool> {
        media::declaration_valid(name, value)
    }

    fn parse_color(&self, text: &str, current: Color) -> Option<(Color, Option<ColorOrigin>)> {
        let spec = Parser::new(text).parse_entirely(values::parse_color).ok()?;
        // (It is for properties of elements only.)
        if spec.is_light_dark() {
            return None;
        }
        Some(spec.resolve_full(current, None, ColorScheme::Light))
    }

    fn source(&self, css: Option<&str>, quirks: bool) -> Option<Arc<dyn SheetSource>> {
        Some(Arc::new(source::Source::parse(
            css.unwrap_or(UA_CSS),
            quirks,
        )))
    }

    fn source_block(&self, css: &str, quirks: bool) -> Vec<SourceDecl> {
        source::block(css, quirks)
    }

    fn cssom_parse(&self, text: &str, quirks: bool, descriptors: bool) -> Vec<CssDecl> {
        cssom::parse_block(text, quirks, descriptors)
    }

    fn cssom_expand(
        &self,
        name: &str,
        value: &str,
        quirks: bool,
        descriptors: bool,
    ) -> Option<Vec<(String, String)>> {
        cssom::expand(name, value, quirks, descriptors)
    }

    fn cssom_serialize(&self, decls: &[CssDecl]) -> String {
        cssom::serialize(decls)
    }

    fn cssom_value(&self, decls: &[CssDecl], name: &str) -> (String, bool) {
        cssom::value(decls, name)
    }

    fn parse_font_face(&self, body: &str, base: &Url) -> Option<FontFace> {
        fontface::parse_font_face(&mut Parser::new(body), base)
    }

    fn page_style(
        &self,
        sheets: &[Arc<dyn Stylesheet>],
        media: &MediaContext,
        paper_width: f32,
    ) -> PageStyle {
        let mut out = PageStyle::default();
        let rules = sheets
            .iter()
            .filter_map(|s| s.as_any().downcast_ref::<Sheet>())
            .filter(|s| s.applies(media))
            .flat_map(|s| s.pages.iter())
            .filter(|r| r.media.as_ref().is_none_or(|m| m.matches(media)));
        for rule in rules {
            if let Some((w, h)) = rule.size {
                out.size = Some(lumen_common::geom::Size::new(w, h));
                out.landscape = None;
            } else if rule.landscape.is_some() {
                out.size = None;
                out.landscape = rule.landscape;
            }
            let px = |l: sheet::PageLen| match l {
                sheet::PageLen::Px(v) => v,
                sheet::PageLen::Percent(p) => p / 100.0 * paper_width,
            };
            let [t, r, b, l] = rule.margins.map(|m| m.map(px));
            let m = &mut out.margins;
            m.top = t.or(m.top);
            m.right = r.or(m.right);
            m.bottom = b.or(m.bottom);
            m.left = l.or(m.left);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selector_cache_is_bounded() {
        let mut c = SelectorCache::default();
        // A page that asks 600 selectors in turn parses each once.
        for _ in 0..2 {
            for i in 0..600 {
                c.get_or_parse(&format!(".c{i}")).unwrap();
            }
            assert_eq!(c.entries.len(), 600);
        }
        for i in 600..SELECTOR_CACHE_ENTRIES + 50 {
            c.get_or_parse(&format!(".c{i}")).unwrap();
        }
        let kept = c.entries.len();
        assert!(kept <= SELECTOR_CACHE_ENTRIES);
        let last = format!(".c{}", SELECTOR_CACHE_ENTRIES + 49);
        assert!(c.entries.contains_key(last.as_str()), "most recent kept");
        assert!(
            !c.entries.contains_key(".c0"),
            "least recently used evicted"
        );
        assert!(matches!(c.get_or_parse("a >"), Err(Error::Syntax(_))));
        c.get_or_parse(&"a ".repeat(4000)).unwrap();
        assert_eq!(c.entries.len(), kept, "long selectors not cached");
        assert!(c.bytes <= SELECTOR_CACHE_BYTES);
        for i in 0..400 {
            c.get_or_parse(&format!("{} .d{i}", "x ".repeat(200)))
                .unwrap();
        }
        assert!(c.bytes <= SELECTOR_CACHE_BYTES, "byte budget respected");
    }
}
