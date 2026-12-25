//! `font-kerning`, `font-variant-*`, `font-feature-settings`, … as the
//! OpenType features the text system applies (mapped as Blink's
//! `FontFeatures`), and `@font-feature-values`.

use std::sync::Arc;

use cssparser::{Parser, Token};
use lumen_common::style::{ComputedStyle, FontFamily};
use lumen_common::text::{FontCaps, FontSettings, TagValue};

use crate::sheet::MediaChain;
use crate::values::{PResult, fail, lower};

/// One `@font-feature-values` rule.
#[derive(Debug)]
pub(crate) struct FeatureValuesRule {
    /// Lowercase.
    pub families: Vec<Box<str>>,
    pub media: Option<Arc<MediaChain>>,
    /// Block (`styleset`, …), name and its numbers.
    pub values: Vec<(Box<str>, Box<str>, Vec<u32>)>,
}

/// The families of the prelude: strings, or words up to a comma.
pub(crate) fn parse_families(input: &mut Parser<'_>) -> PResult<Vec<Box<str>>> {
    input.parse_comma_separated(|i| {
        let mut words: Vec<String> = Vec::new();
        while let Ok(word) = i.try_parse(|i| i.expect_ident_or_string().cloned()) {
            words.push(word.to_lowercase());
        }
        match words.is_empty() {
            true => fail(),
            false => Ok(words.join(" ").into()),
        }
    })
}

/// The blocks of a rule: `@styleset { nice: 3 5; }`.
pub(crate) fn parse_values(input: &mut Parser<'_>) -> Vec<(Box<str>, Box<str>, Vec<u32>)> {
    let mut out = Vec::new();
    while let Ok(token) = input.next().cloned() {
        let Token::AtKeyword(kind) = token else {
            continue;
        };
        let kind = lower(&kind).into_owned();
        if input.expect_curly_bracket_block().is_err() {
            continue;
        }
        let _ = input.parse_nested_block(|i| -> PResult<()> {
            while !i.is_exhausted() {
                let entry = i.parse_until_after(cssparser::Delimiter::Semicolon, |i| {
                    let name = i.expect_ident_cloned()?;
                    i.expect_colon()?;
                    let mut numbers = Vec::new();
                    while !i.is_exhausted() {
                        match u32::try_from(i.expect_integer()?) {
                            Ok(n) => numbers.push(n),
                            Err(_) => return fail(),
                        }
                    }
                    Ok((name, numbers))
                });
                if let Ok((name, numbers)) = entry
                    && !numbers.is_empty()
                {
                    out.push((kind.as_str().into(), (&*name).into(), numbers));
                }
            }
            Ok(())
        });
    }
    out
}

/// `"liga", "cv03" 2, "calt" off`.
pub(crate) fn feature_settings(text: &str) -> Vec<TagValue> {
    FontSettings::tagged(text, |value| match value {
        "" | "on" => Some(1),
        "off" => Some(0),
        n => n.parse().ok(),
    })
}

/// What the unmodelled font properties of `style` ask for. `lang`: the
/// element's own; `rules`: the document's `@font-feature-values`.
pub(crate) fn resolve(
    style: &ComputedStyle,
    parent: &ComputedStyle,
    lang: Option<&str>,
    rules: &[&FeatureValuesRule],
) -> Option<Arc<FontSettings>> {
    let inherited = parent.font_settings.as_ref();
    let mut out = FontSettings {
        language: match lang {
            Some(lang) => language(lang),
            None => inherited.and_then(|s| s.language.clone()),
        },
        ..FontSettings::default()
    };
    for t in style.texts.as_deref().unwrap_or_default() {
        let text = &*t.text;
        match t.name {
            "font-variation-settings" => {
                out.axes = FontSettings::tagged(text, |v| v.parse::<f32>().ok().map(f32::to_bits));
            }
            "font-optical-sizing" => out.no_optical_sizing = text == "none",
            "font-feature-settings" => out.features = feature_settings(text),
            "font-synthesis-weight" => out.no_fake_bold = text == "none",
            "font-synthesis-style" => out.no_fake_italic = text == "none",
            "font-synthesis-small-caps" => out.no_fake_caps = text == "none",
            "font-variant-caps" => {
                out.caps = match text {
                    "small-caps" => FontCaps::Small,
                    "all-small-caps" => FontCaps::AllSmall,
                    "petite-caps" => FontCaps::Petite,
                    "all-petite-caps" => FontCaps::AllPetite,
                    "unicase" => FontCaps::Unicase,
                    "titling-caps" => FontCaps::Titling,
                    _ => FontCaps::Normal,
                }
            }
            "font-variant-alternates" => alternates(text, &style.font_family, rules, &mut out),
            "font-kerning" if text == "none" => out.variants.push((*b"kern", 0)),
            "font-stretch" if text != "100%" => {
                let percent = text.strip_suffix('%').and_then(|n| n.parse::<f32>().ok());
                out.stretch = percent.map_or(0, |p| (p * 10.0).round() as u16);
            }
            "font-variant-ligatures"
            | "font-variant-numeric"
            | "font-variant-east-asian"
            | "font-variant-position" => {
                let words = text.split(' ');
                let features = words.flat_map(|w| keyword_features(w).iter());
                out.variants.extend(features.copied());
            }
            "text-rendering" if text.eq_ignore_ascii_case("optimizespeed") => {
                out.variants.extend(keyword_features("none"));
            }
            _ => {}
        }
    }
    // Replaces the content language.
    if let Some(tag) = style.property_text("font-language-override")
        && let Some(tag) = tag.strip_prefix('"').and_then(|t| t.strip_suffix('"'))
        && (1..=4).contains(&tag.len())
        && tag.is_ascii()
    {
        let hex: String = format!("{tag:<4}")
            .bytes()
            .map(|b| format!("{b:02x}"))
            .collect();
        out.language = Some(format!("x-hbot-{hex}").into());
    }
    if out == FontSettings::default() {
        return None;
    }
    match inherited {
        Some(same) if **same == out => Some(same.clone()),
        _ => Some(Arc::new(out)),
    }
}

/// The language system of a `lang`; none for English, the default.
fn language(lang: &str) -> Option<Box<str>> {
    let primary = lang.split(['-', '_']).next().unwrap_or_default();
    let known = !primary.is_empty() && !primary.eq_ignore_ascii_case("en");
    (known && lang.is_ascii()).then(|| lang.into())
}

/// The features of one `font-variant-*` keyword (those a font applies by
/// itself are only turned off).
fn keyword_features(word: &str) -> &'static [TagValue] {
    match word {
        "none" => const { &[(*b"liga", 0), (*b"clig", 0), (*b"calt", 0)] },
        "no-common-ligatures" => const { &[(*b"liga", 0), (*b"clig", 0)] },
        "discretionary-ligatures" => const { &[(*b"dlig", 1)] },
        "historical-ligatures" => const { &[(*b"hlig", 1)] },
        "no-contextual" => const { &[(*b"calt", 0)] },
        "lining-nums" => const { &[(*b"lnum", 1)] },
        "oldstyle-nums" => const { &[(*b"onum", 1)] },
        "proportional-nums" => const { &[(*b"pnum", 1)] },
        "tabular-nums" => const { &[(*b"tnum", 1)] },
        "diagonal-fractions" => const { &[(*b"frac", 1)] },
        "stacked-fractions" => const { &[(*b"afrc", 1)] },
        "ordinal" => const { &[(*b"ordn", 1)] },
        "slashed-zero" => const { &[(*b"zero", 1)] },
        "jis78" => const { &[(*b"jp78", 1)] },
        "jis83" => const { &[(*b"jp83", 1)] },
        "jis90" => const { &[(*b"jp90", 1)] },
        "jis04" => const { &[(*b"jp04", 1)] },
        "simplified" => const { &[(*b"smpl", 1)] },
        "traditional" => const { &[(*b"trad", 1)] },
        "full-width" => const { &[(*b"fwid", 1)] },
        "proportional-width" => const { &[(*b"pwid", 1)] },
        "ruby" => const { &[(*b"ruby", 1)] },
        "sub" => const { &[(*b"subs", 1)] },
        "super" => const { &[(*b"sups", 1)] },
        _ => const { &[] },
    }
}

/// `font-variant-alternates`: `historical-forms` and functions of names that
/// the rules of a family give numbers.
fn alternates(
    text: &str,
    families: &[FontFamily],
    rules: &[&FeatureValuesRule],
    out: &mut FontSettings,
) {
    let parts = crate::cssom_value::split_top(text, ' ');
    if parts.contains(&"historical-forms") {
        out.variants.push((*b"hist", 1));
    }
    for family in families {
        let FontFamily::Named(family) = family else {
            continue;
        };
        let family = family.to_lowercase();
        let of_family = |kind: &str, name: &str| {
            let mut rules = rules.iter().rev();
            rules.find_map(|r| {
                let mut values = r.values.iter().rev();
                r.families
                    .iter()
                    .any(|f| **f == *family)
                    .then(|| values.find(|(k, n, _)| **k == *kind && **n == *name))?
                    .map(|(.., numbers)| numbers.as_slice())
            })
        };
        let mut features = Vec::new();
        for part in &parts {
            let Some((kind, names)) = part.strip_suffix(')').and_then(|p| p.split_once('(')) else {
                continue;
            };
            for name in names.split(',') {
                let Some(numbers) = of_family(kind, name.trim()) else {
                    continue;
                };
                let first = numbers[0];
                // `ss01`, `cv27`
                let numbered = |set: [u8; 2], n: u32, value: u32| {
                    let digit = |d: u32| b'0' + (d % 10) as u8;
                    let tag = [set[0], set[1], digit(n / 10), digit(n)];
                    (1..=99).contains(&n).then_some((tag, value))
                };
                match kind {
                    "stylistic" => features.push((*b"salt", first)),
                    "styleset" => {
                        features.extend(numbers.iter().filter_map(|&n| numbered(*b"ss", n, 1)));
                    }
                    "character-variant" => {
                        let value = numbers.get(1).copied().unwrap_or(1);
                        features.extend(numbered(*b"cv", first, value));
                    }
                    "swash" => features.extend([(*b"swsh", first), (*b"cswh", first)]),
                    "ornaments" => features.push((*b"ornm", first)),
                    "annotation" => features.push((*b"nalt", first)),
                    _ => {}
                }
            }
        }
        if !features.is_empty() {
            out.alternates.push((family.into(), features));
        }
    }
}
