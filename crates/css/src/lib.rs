//! # lumen-css (WP3) — style
//!
//! Implements [`lumen_common::style::StyleEngine`] on top of `cssparser`
//! (tokenizer and rule/declaration iterators only; selectors, cascade and
//! computed values are our own):
//!
//! * **Parsing** ([`StyleEngine::parse_stylesheet`]): style rules with
//!   selector lists, `@media`, `@supports` (evaluated at parse time),
//!   `@import` (reported via [`Stylesheet::import_urls`]), `@layer` (contents
//!   treated as unlayered); other at-rules, pseudo-element selectors, CSS
//!   nesting and invalid declarations are dropped per CSS error recovery.
//!   Shorthands are expanded to longhands at parse time unless they contain
//!   `var()`.
//! * **Cascade** ([`StyleEngine::compute_styles`]): UA sheet (embedded,
//!   parsed once per engine and shared by all tabs) → presentational hints →
//!   author sheets → `style=""`, ordered by origin, importance, specificity
//!   and source order; `inherit`/`initial`/`unset`/`revert`; custom
//!   properties with `var()` fallbacks and cycle detection; `@media`
//!   evaluated against the [`MediaContext`].
//! * **Computed values** exactly as documented on
//!   [`lumen_common::style::ComputedStyle`]. Approximations: `calc()` mixing
//!   px and % becomes a percentage using the viewport width as basis;
//!   percentage `border-radius` resolves against a px `width`/`height` when
//!   known.
//! * **Style sharing**: elements with the same parent style, matched rules
//!   and `style` attribute share one `Arc<ComputedStyle>`.
//!
//! RAM: a parsed sheet keeps only selectors and typed declaration values
//! (no source text); the sharing cache lives only during one
//! `compute_styles` call.

#![forbid(unsafe_code)]

mod cascade;
mod hints;
mod media;
mod properties;
mod selectors;
mod sheet;
mod values;

use std::sync::Arc;

use lumen_common::Url;
use lumen_common::style::{StyleEngine, StyleInput, StyleMap, StyleOrigin, Stylesheet};

use crate::sheet::{Sheet, parse_sheet};

/// The UA stylesheet source (HTML rendering section subset).
const UA_CSS: &str = include_str!("ua.css");

/// The style engine. Owns the parsed UA stylesheet, shared by all tabs.
#[derive(Debug)]
pub struct CssEngine {
    ua: Arc<Sheet>,
}

impl CssEngine {
    /// Create the engine and parse the built-in UA stylesheet.
    pub fn new() -> CssEngine {
        let base = Url::parse("about:blank").expect("static URL");
        CssEngine {
            ua: Arc::new(parse_sheet(UA_CSS, &base, StyleOrigin::UserAgent)),
        }
    }
}

impl Default for CssEngine {
    fn default() -> Self {
        CssEngine::new()
    }
}

impl StyleEngine for CssEngine {
    /// `media` conditions are not evaluated yet (P2-Style).
    fn parse_stylesheet(&self, css: &str, base_url: &Url, _media: &[&str]) -> Arc<dyn Stylesheet> {
        Arc::new(parse_sheet(css, base_url, StyleOrigin::Author))
    }

    /// Sheets not created by a `CssEngine` are ignored.
    fn compute_styles(&self, input: &StyleInput<'_>) -> StyleMap {
        let mut sheets: Vec<&Sheet> = Vec::with_capacity(input.author_sheets.len() + 1);
        sheets.push(&self.ua);
        sheets.extend(
            input
                .author_sheets
                .iter()
                .filter_map(|s| s.as_any().downcast_ref::<Sheet>()),
        );
        cascade::compute_styles(input.document, &sheets, input.media)
    }
}
