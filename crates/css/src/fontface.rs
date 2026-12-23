//! `@font-face` rules: the descriptors Lumen uses (`font-family`, `src`,
//! `font-weight`, `font-style`, `unicode-range`, `font-display`,
//! `size-adjust`, the metric overrides, `font-variation-settings` and
//! `font-feature-settings`) parsed into [`FontFace`]; the rest
//! (`font-stretch`, …) is ignored.

use std::sync::Arc;

use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, ParseError, Parser, ParserState,
    QualifiedRuleParser, RuleBodyItemParser, RuleBodyParser, Token, UnicodeRange,
};
use lumen_common::Url;
use lumen_common::style::{
    FontDisplay, FontFace, FontFormat, FontMetricOverrides, FontSource, FontStyle, FontWeight,
};

use lumen_common::text::FontSettings;

use crate::values::{PResult, fail, lower};

#[derive(Default)]
struct Descriptors {
    family: Option<Arc<str>>,
    sources: Option<Vec<FontSource>>,
    weight: Option<(FontWeight, FontWeight)>,
    style: Option<FontStyle>,
    unicode_range: Option<Vec<(u32, u32)>>,
    display: Option<FontDisplay>,
    overrides: FontMetricOverrides,
    settings: FontSettings,
}

struct FaceParser<'a> {
    base: &'a Url,
    d: Descriptors,
}

/// Parse an `@font-face` block. `None` when it lacks a family or a usable
/// source.
pub(crate) fn parse_font_face(input: &mut Parser<'_>, base: &Url) -> Option<FontFace> {
    let mut p = FaceParser {
        base,
        d: Descriptors::default(),
    };
    for _ in RuleBodyParser::new(input, &mut p) {}
    let d = p.d;
    let sources = d.sources.filter(|s| !s.is_empty())?;
    Some(FontFace {
        family: d.family?,
        sources: sources.into(),
        weight: d.weight,
        style: d.style.unwrap_or_default(),
        unicode_range: d.unicode_range.unwrap_or_default().into(),
        display: d.display.unwrap_or_default(),
        overrides: d.overrides,
        settings: (d.settings != FontSettings::default()).then(|| Arc::new(d.settings)),
        order: 0,
    })
}

/// `font-family`: one string or a sequence of identifiers.
fn parse_family(input: &mut Parser<'_>) -> PResult<Arc<str>> {
    if let Ok(s) = input.try_parse(|i| i.expect_string_cloned()) {
        return Ok(s.as_ref().into());
    }
    let mut words = Vec::new();
    while let Ok(w) = input.try_parse(|i| i.expect_ident_cloned()) {
        words.push(w.as_ref().to_owned());
    }
    if words.is_empty() {
        return fail();
    }
    Ok(words.join(" ").into())
}

/// The first supported entry of a `format()` list; `Err` when none is.
fn parse_format(input: &mut Parser<'_>) -> PResult<Option<FontFormat>> {
    let mut found = None;
    let mut any = false;
    while let Ok(f) = input.try_parse(|i| -> PResult<String> {
        let t = match i.next()? {
            Token::Ident(s) | Token::QuotedString(s) => lower(s).into_owned(),
            _ => return fail(),
        };
        let _ = i.try_parse(|i| i.expect_comma());
        Ok(t)
    }) {
        any = true;
        let fmt = match f.as_str() {
            "woff2" | "woff2-variations" => Some(FontFormat::Woff2),
            "woff" | "woff-variations" => Some(FontFormat::Woff),
            "truetype" | "opentype" | "truetype-variations" | "opentype-variations" => {
                Some(FontFormat::OpenType)
            }
            "collection" => Some(FontFormat::Collection),
            _ => None,
        };
        if found.is_none() {
            found = fmt;
        }
    }
    if !any || found.is_none() {
        return fail();
    }
    Ok(found)
}

/// `tech()`: every listed technology must be supported.
fn parse_tech(input: &mut Parser<'_>) -> PResult<()> {
    let list = input.parse_comma_separated(|i| Ok(lower(i.expect_ident()?).into_owned()))?;
    let ok = list.iter().all(|t| {
        matches!(
            t.as_str(),
            "variations" | "features-opentype" | "features-aat" | "features-graphite"
        )
    });
    if ok { Ok(()) } else { fail() }
}

/// One `src` entry; `None` for an unsupported `format()`/`tech()`.
fn parse_source(input: &mut Parser<'_>, base: &Url) -> PResult<Option<FontSource>> {
    if input
        .try_parse(|i| i.expect_function_matching("local"))
        .is_ok()
    {
        let name = input.parse_nested_block(parse_family)?;
        return if input.is_exhausted() {
            Ok(Some(FontSource::Local(name)))
        } else {
            fail()
        };
    }
    let url = input.expect_url_or_string()?.as_ref().to_owned();
    let mut format = None;
    let mut usable = true;
    loop {
        if input
            .try_parse(|i| i.expect_function_matching("format"))
            .is_ok()
        {
            match input.parse_nested_block(parse_format) {
                Ok(f) => format = f,
                Err(_) => usable = false,
            }
        } else if input
            .try_parse(|i| i.expect_function_matching("tech"))
            .is_ok()
        {
            usable &= input.parse_nested_block(parse_tech).is_ok();
        } else {
            break;
        }
    }
    if !input.is_exhausted() {
        return fail();
    }
    let Ok(url) = base.join(url.trim()) else {
        return Ok(None);
    };
    Ok(usable.then_some(FontSource::Url { url, format }))
}

fn parse_weight_value(input: &mut Parser<'_>) -> PResult<FontWeight> {
    if let Ok(n) = input.try_parse(|i| i.expect_number()) {
        if !(1.0..=1000.0).contains(&n) {
            return fail();
        }
        return Ok(FontWeight(n.round() as u16));
    }
    match &*lower(input.expect_ident()?) {
        "normal" => Ok(FontWeight::NORMAL),
        "bold" => Ok(FontWeight(700)),
        _ => fail(),
    }
}

/// `font-weight`: `auto` (`None`), one value or a range.
fn parse_weight(input: &mut Parser<'_>) -> PResult<Option<(FontWeight, FontWeight)>> {
    if input.try_parse(|i| i.expect_ident_matching("auto")).is_ok() {
        return Ok(None);
    }
    let a = parse_weight_value(input)?;
    let b = input.try_parse(parse_weight_value).unwrap_or(a);
    Ok(Some(if b.0 < a.0 { (b, a) } else { (a, b) }))
}

/// A percentage of at least 0.
fn parse_percentage(input: &mut Parser<'_>) -> PResult<f32> {
    let p = input.expect_percentage()?;
    if p >= 0.0 && p.is_finite() {
        Ok(p)
    } else {
        fail()
    }
}

/// `ascent-override` and the like: `normal` (`None`) or a percentage.
fn parse_override(input: &mut Parser<'_>) -> PResult<Option<f32>> {
    if input
        .try_parse(|i| i.expect_ident_matching("normal"))
        .is_ok()
    {
        return Ok(None);
    }
    parse_percentage(input).map(Some)
}

fn parse_style(input: &mut Parser<'_>) -> PResult<FontStyle> {
    let s = match &*lower(input.expect_ident()?) {
        "normal" | "auto" => FontStyle::Normal,
        "italic" => FontStyle::Italic,
        "oblique" => {
            // Optional angle range: ignored.
            while input.next().is_ok() {}
            FontStyle::Oblique
        }
        _ => return fail(),
    };
    Ok(s)
}

impl<'i> DeclarationParser<'i> for FaceParser<'_> {
    type Declaration = ();
    type Error = ();

    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _start: &ParserState,
    ) -> Result<(), ParseError<()>> {
        let d = &mut self.d;
        match &*lower(&name) {
            "font-family" => d.family = Some(parse_family(input)?),
            "src" => {
                let base = self.base;
                let list =
                    input.parse_comma_separated(|i| {
                        // An invalid entry drops only itself.
                        Ok(i.parse_until_before(cssparser::Delimiter::Comma, |i| {
                            parse_source(i, base)
                        })
                        .ok()
                        .flatten())
                    })?;
                d.sources = Some(list.into_iter().flatten().collect());
            }
            "font-weight" => d.weight = parse_weight(input)?,
            "font-style" => d.style = Some(parse_style(input)?),
            "unicode-range" => {
                let list = input.parse_comma_separated(|i| {
                    let r = UnicodeRange::parse(i)?;
                    Ok((r.start, r.end))
                })?;
                d.unicode_range = Some(list);
            }
            "font-variation-settings" => {
                d.settings.axes = if input
                    .try_parse(|i| i.expect_ident_matching("normal"))
                    .is_ok()
                {
                    Vec::new()
                } else {
                    input.parse_comma_separated(|i| {
                        let tag = i.expect_string_cloned()?;
                        let value = i.expect_number()?;
                        match tag.as_bytes().try_into() {
                            Ok(tag) => Ok((tag, value.to_bits())),
                            Err(_) => fail(),
                        }
                    })?
                };
            }
            "font-feature-settings" => {
                let start = input.position();
                while input.next().is_ok() {}
                let text = input.slice_from(start).trim();
                match crate::other::find("font-feature-settings") {
                    Some(i) if crate::other::valid(i, text) => {
                        let text = crate::cssom_value::canon("font-feature-settings", text);
                        d.settings.features = crate::font_settings::feature_settings(&text);
                    }
                    _ => return fail(),
                }
            }
            "size-adjust" => d.overrides.size_adjust = parse_percentage(input)?,
            "ascent-override" => d.overrides.ascent = parse_override(input)?,
            "descent-override" => d.overrides.descent = parse_override(input)?,
            "line-gap-override" => d.overrides.line_gap = parse_override(input)?,
            "font-display" => {
                d.display = Some(match &*lower(input.expect_ident()?) {
                    "auto" => FontDisplay::Auto,
                    "block" => FontDisplay::Block,
                    "swap" => FontDisplay::Swap,
                    "fallback" => FontDisplay::Fallback,
                    "optional" => FontDisplay::Optional,
                    _ => return fail(),
                })
            }
            _ => {
                while input.next().is_ok() {}
                return Ok(());
            }
        }
        input.expect_exhausted()?;
        Ok(())
    }
}

impl<'i> AtRuleParser<'i> for FaceParser<'_> {
    type Prelude = ();
    type AtRule = ();
    type Error = ();
}

impl<'i> QualifiedRuleParser<'i> for FaceParser<'_> {
    type Prelude = ();
    type QualifiedRule = ();
    type Error = ();
}

impl<'i> RuleBodyItemParser<'i, (), ()> for FaceParser<'_> {
    fn parse_declarations(&self) -> bool {
        true
    }

    fn parse_qualified(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face(body: &str) -> Option<FontFace> {
        let base = Url::parse("https://example.com/css/site.css").unwrap();
        parse_font_face(&mut Parser::new(body), &base)
    }

    #[test]
    fn descriptors() {
        let f = face(
            "font-family: 'Fira Sans'; font-weight: 300 700; font-style: italic;
             src: local('Fira'), url(a.eot) format('embedded-opentype'),
                  url(\"../f/a.woff2\") format(\"woff2\"), url(a.woff) format(woff),
                  url(a.ttf) format('truetype') tech(color-COLRv1), url(b.ttf);
             unicode-range: U+0000-00FF, U+0131, U+F0??; font-display: swap;
             size-adjust: 107.06%; ascent-override: 90.44%; descent-override: normal;
             line-gap-override: 0%; line-gap-override: -1%;
             font-variation-settings: 'opsz' 30, \"wght\" 500; font-variation-settings: 'x' 1;
             font-feature-settings: 'ss01', 'liga' off; font-feature-settings: ss01",
        )
        .unwrap();
        assert_eq!(
            f.overrides,
            FontMetricOverrides {
                size_adjust: 1.0706,
                ascent: Some(0.9044),
                descent: None,
                line_gap: Some(0.0),
            }
        );
        let settings = f.settings.as_deref().unwrap();
        let axes = [(*b"opsz", 30f32.to_bits()), (*b"wght", 500f32.to_bits())];
        assert_eq!(settings.axes, axes);
        assert_eq!(settings.features, [(*b"ss01", 1), (*b"liga", 0)]);
        assert_eq!(f.sources[0], FontSource::Local("Fira".into()));
        assert_eq!(&*f.family, "Fira Sans");
        assert_eq!(f.weight, Some((FontWeight(300), FontWeight(700))));
        assert_eq!(f.style, FontStyle::Italic);
        assert_eq!(f.display, FontDisplay::Swap);
        let urls: Vec<_> = f
            .sources
            .iter()
            .filter_map(|s| match s {
                FontSource::Url { url, format } => Some((url.as_str(), *format)),
                FontSource::Local(_) => None,
            })
            .collect();
        assert_eq!(
            urls,
            [
                ("https://example.com/f/a.woff2", Some(FontFormat::Woff2)),
                ("https://example.com/css/a.woff", Some(FontFormat::Woff)),
                ("https://example.com/css/b.ttf", None),
            ]
        );
        assert_eq!(
            &*f.unicode_range,
            &[(0, 0xFF), (0x131, 0x131), (0xF000, 0xF0FF)]
        );
        assert!(f.covers('\u{F09E}') && !f.covers('\u{0400}'));
    }

    #[test]
    fn unusable_faces_are_dropped() {
        assert!(face("src: url(a.woff2)").is_none());
        assert!(face("font-family: X; src: local()").is_none());
        assert!(face("font-family: X; src: url(a.svg) format('svg')").is_none());
        let f = face("font-family: Font Awesome; src: url(fa.woff2)").unwrap();
        assert_eq!(&*f.family, "Font Awesome");
        assert_eq!(f.weight, None);
    }
}
