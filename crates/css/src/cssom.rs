//! CSSOM declaration blocks as Chrome models them (`el.style`,
//! `CSSStyleRule.style`): a declaration list is parsed into longhands
//! (shorthands expanded with Chrome's longhand sets, logical longhands kept
//! as written), values canonicalised ([`crate::cssom_value`]), duplicates
//! resolved like Blink's parser (the last declaration wins, `!important`
//! beats normal, important ones serialized last), and serialization folds
//! longhands back into the largest shorthand whose longhands are all
//! present with one priority and whose value is representable.
//!
//! Stored values carry two markers: a longhand set by a shorthand whose
//! value contains `var()` holds `\u{1}<shorthand>\u{1}<text>` (it reads as
//! `''`, the shorthand reads back as `<text>`), and a component a shorthand
//! left out holds `\u{2}<initial>` (it reads as `initial` and is omitted
//! when the shorthand serializes, like Blink's implicit initial values).

use lumen_common::hash::{KeyedMap as HashMap, KeyedSet as HashSet};
use std::borrow::Cow;
use std::sync::LazyLock;

use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, ParseError, Parser, ParserState,
    QualifiedRuleParser, RuleBodyItemParser, RuleBodyParser, Token,
};
use lumen_common::style::CssDecl;

use crate::cssom_value::{canon, canon_generic, is_numeric, is_wide, position, split_top};
use crate::media::declaration_valid;

/// Marker of a longhand set by a shorthand with `var()`.
pub(crate) const PENDING: char = '\u{1}';
/// Marker of a shorthand component left out (implicit initial value).
pub(crate) const IMPLICIT: char = '\u{2}';

/// Initial values a shorthand writes for longhands its syntax cannot set.
pub(crate) const RESET_VALUES: [&str; 3] = ["normal", "none", "auto"];

/// A shorthand and its longhands, in Blink's expansion order.
pub(crate) struct Sh {
    pub name: &'static str,
    pub longhands: &'static [&'static str],
}

macro_rules! sh {
    ($name:literal: $($l:literal)*) => {
        Sh { name: $name, longhands: &[$($l),*] }
    };
}

const FONT_LONGHANDS: [&str; 19] = [
    "font-style",
    "font-variant-ligatures",
    "font-variant-caps",
    "font-variant-numeric",
    "font-variant-east-asian",
    "font-variant-alternates",
    "font-variant-position",
    "font-variant-emoji",
    "font-size-adjust",
    "font-language-override",
    "font-kerning",
    "font-optical-sizing",
    "font-feature-settings",
    "font-variation-settings",
    "font-weight",
    "font-stretch",
    "font-size",
    "line-height",
    "font-family",
];

/// Initial values of the `font` longhands the shorthand only resets.
const FONT_RESET: [(&str, &str); 6] = [
    ("font-size-adjust", "none"),
    ("font-language-override", "normal"),
    ("font-kerning", "auto"),
    ("font-optical-sizing", "auto"),
    ("font-feature-settings", "normal"),
    ("font-variation-settings", "normal"),
];

const SHORTHANDS: &[Sh] = &[
    sh!("margin": "margin-top" "margin-right" "margin-bottom" "margin-left"),
    sh!("padding": "padding-top" "padding-right" "padding-bottom" "padding-left"),
    sh!("inset": "top" "right" "bottom" "left"),
    sh!("scroll-margin": "scroll-margin-top" "scroll-margin-right" "scroll-margin-bottom" "scroll-margin-left"),
    sh!("scroll-padding": "scroll-padding-top" "scroll-padding-right" "scroll-padding-bottom" "scroll-padding-left"),
    sh!("corner-shape": "corner-top-left-shape" "corner-top-right-shape" "corner-bottom-right-shape" "corner-bottom-left-shape"),
    sh!("corner-top-shape": "corner-top-left-shape" "corner-top-right-shape"),
    sh!("corner-right-shape": "corner-top-right-shape" "corner-bottom-right-shape"),
    sh!("corner-bottom-shape": "corner-bottom-left-shape" "corner-bottom-right-shape"),
    sh!("corner-left-shape": "corner-top-left-shape" "corner-bottom-left-shape"),
    sh!("margin-block": "margin-block-start" "margin-block-end"),
    sh!("margin-inline": "margin-inline-start" "margin-inline-end"),
    sh!("padding-block": "padding-block-start" "padding-block-end"),
    sh!("padding-inline": "padding-inline-start" "padding-inline-end"),
    sh!("inset-block": "inset-block-start" "inset-block-end"),
    sh!("inset-inline": "inset-inline-start" "inset-inline-end"),
    sh!("scroll-margin-block": "scroll-margin-block-start" "scroll-margin-block-end"),
    sh!("scroll-margin-inline": "scroll-margin-inline-start" "scroll-margin-inline-end"),
    sh!("scroll-padding-block": "scroll-padding-block-start" "scroll-padding-block-end"),
    sh!("scroll-padding-inline": "scroll-padding-inline-start" "scroll-padding-inline-end"),
    sh!("border": "border-top-width" "border-right-width" "border-bottom-width" "border-left-width"
        "border-top-style" "border-right-style" "border-bottom-style" "border-left-style"
        "border-top-color" "border-right-color" "border-bottom-color" "border-left-color"
        "border-image-source" "border-image-slice" "border-image-width" "border-image-outset" "border-image-repeat"),
    sh!("border-width": "border-top-width" "border-right-width" "border-bottom-width" "border-left-width"),
    sh!("border-style": "border-top-style" "border-right-style" "border-bottom-style" "border-left-style"),
    sh!("border-color": "border-top-color" "border-right-color" "border-bottom-color" "border-left-color"),
    sh!("border-top": "border-top-width" "border-top-style" "border-top-color"),
    sh!("border-right": "border-right-width" "border-right-style" "border-right-color"),
    sh!("border-bottom": "border-bottom-width" "border-bottom-style" "border-bottom-color"),
    sh!("border-left": "border-left-width" "border-left-style" "border-left-color"),
    sh!("border-block": "border-block-start-width" "border-block-start-style" "border-block-start-color"
        "border-block-end-width" "border-block-end-style" "border-block-end-color"),
    sh!("border-inline": "border-inline-start-width" "border-inline-start-style" "border-inline-start-color"
        "border-inline-end-width" "border-inline-end-style" "border-inline-end-color"),
    sh!("border-block-start": "border-block-start-width" "border-block-start-style" "border-block-start-color"),
    sh!("border-block-end": "border-block-end-width" "border-block-end-style" "border-block-end-color"),
    sh!("border-inline-start": "border-inline-start-width" "border-inline-start-style" "border-inline-start-color"),
    sh!("border-inline-end": "border-inline-end-width" "border-inline-end-style" "border-inline-end-color"),
    sh!("border-block-width": "border-block-start-width" "border-block-end-width"),
    sh!("border-block-style": "border-block-start-style" "border-block-end-style"),
    sh!("border-block-color": "border-block-start-color" "border-block-end-color"),
    sh!("border-inline-width": "border-inline-start-width" "border-inline-end-width"),
    sh!("border-inline-style": "border-inline-start-style" "border-inline-end-style"),
    sh!("border-inline-color": "border-inline-start-color" "border-inline-end-color"),
    sh!("border-image": "border-image-source" "border-image-slice" "border-image-width" "border-image-outset" "border-image-repeat"),
    sh!("border-radius": "border-top-left-radius" "border-top-right-radius" "border-bottom-right-radius" "border-bottom-left-radius"),
    sh!("outline": "outline-width" "outline-style" "outline-color"),
    sh!("-webkit-text-stroke": "-webkit-text-stroke-width" "-webkit-text-stroke-color"),
    sh!("column-rule": "column-rule-width" "column-rule-style" "column-rule-color"),
    sh!("row-rule": "row-rule-width" "row-rule-style" "row-rule-color"),
    sh!("columns": "column-width" "column-count" "column-height" "column-wrap"),
    sh!("border-spacing": "-webkit-border-horizontal-spacing" "-webkit-border-vertical-spacing"),
    sh!("background": "background-image" "background-position-x" "background-position-y" "background-size"
        "background-repeat" "background-attachment" "background-origin" "background-clip" "background-color"),
    sh!("background-position": "background-position-x" "background-position-y"),
    sh!("mask": "mask-image" "-webkit-mask-position-x" "-webkit-mask-position-y" "mask-size" "mask-repeat"
        "mask-origin" "mask-clip" "mask-composite" "mask-mode"),
    sh!("mask-position": "-webkit-mask-position-x" "-webkit-mask-position-y"),
    Sh {
        name: "font",
        longhands: &FONT_LONGHANDS,
    },
    sh!("font-variant": "font-variant-ligatures" "font-variant-caps" "font-variant-numeric"
        "font-variant-east-asian" "font-variant-alternates" "font-variant-position" "font-variant-emoji"),
    sh!("font-synthesis": "font-synthesis-weight" "font-synthesis-style" "font-synthesis-small-caps"),
    sh!("flex": "flex-grow" "flex-shrink" "flex-basis"),
    sh!("flex-flow": "flex-direction" "flex-wrap"),
    sh!("gap": "row-gap" "column-gap"),
    sh!("grid-area": "grid-row-start" "grid-column-start" "grid-row-end" "grid-column-end"),
    sh!("grid-row": "grid-row-start" "grid-row-end"),
    sh!("grid-column": "grid-column-start" "grid-column-end"),
    sh!("grid": "grid-template-rows" "grid-template-columns" "grid-template-areas" "grid-auto-flow"
        "grid-auto-rows" "grid-auto-columns"),
    sh!("grid-template": "grid-template-rows" "grid-template-columns" "grid-template-areas"),
    sh!("place-content": "align-content" "justify-content"),
    sh!("place-items": "align-items" "justify-items"),
    sh!("place-self": "align-self" "justify-self"),
    sh!("list-style": "list-style-position" "list-style-image" "list-style-type"),
    sh!("overflow": "overflow-x" "overflow-y"),
    sh!("overscroll-behavior": "overscroll-behavior-x" "overscroll-behavior-y"),
    sh!("text-decoration": "text-decoration-line" "text-decoration-thickness" "text-decoration-style" "text-decoration-color"),
    sh!("transition": "transition-property" "transition-duration" "transition-timing-function"
        "transition-delay" "transition-behavior"),
    sh!("animation": "animation-duration" "animation-timing-function" "animation-delay"
        "animation-iteration-count" "animation-direction" "animation-fill-mode" "animation-play-state"
        "animation-name" "animation-timeline" "animation-range-start" "animation-range-end"),
    sh!("animation-range": "animation-range-start" "animation-range-end"),
    sh!("scroll-timeline": "scroll-timeline-name" "scroll-timeline-axis"),
    sh!("view-timeline": "view-timeline-name" "view-timeline-axis" "view-timeline-inset"),
    sh!("white-space": "white-space-collapse" "text-wrap-mode"),
    sh!("text-wrap": "text-wrap-mode" "text-wrap-style"),
    sh!("container": "container-name" "container-type"),
    sh!("text-emphasis": "text-emphasis-style" "text-emphasis-color"),
    sh!("contain-intrinsic-size": "contain-intrinsic-width" "contain-intrinsic-height"),
    sh!("marker": "marker-start" "marker-mid" "marker-end"),
    sh!("offset": "offset-position" "offset-path" "offset-distance" "offset-rotate" "offset-anchor"),
];

/// The shorthand named `name` (canonical name).
pub(crate) fn shorthand(name: &str) -> Option<&'static Sh> {
    static MAP: LazyLock<HashMap<&'static str, usize>> = LazyLock::new(|| {
        SHORTHANDS
            .iter()
            .enumerate()
            .map(|(i, s)| (s.name, i))
            .collect()
    });
    MAP.get(name).map(|&i| &SHORTHANDS[i])
}

/// The shorthands containing `longhand`, largest first (Blink tries them
/// in this order when serializing).
fn candidates(longhand: &str) -> &'static [usize] {
    static MAP: LazyLock<HashMap<&'static str, Vec<usize>>> = LazyLock::new(|| {
        let mut m: HashMap<&'static str, Vec<usize>> = HashMap::default();
        for (i, s) in SHORTHANDS.iter().enumerate() {
            for l in s.longhands {
                m.entry(l).or_default().push(i);
            }
        }
        for v in m.values_mut() {
            v.sort_by_key(|&i| std::cmp::Reverse(SHORTHANDS[i].longhands.len()));
        }
        m
    });
    MAP.get(longhand).map_or(&[], Vec::as_slice)
}

/// Property aliases Blink resolves at parse time (lowercase input).
pub(crate) fn alias(name: &str) -> &str {
    match name {
        "-webkit-margin-start" => "margin-inline-start",
        "-webkit-margin-end" => "margin-inline-end",
        "-webkit-margin-before" => "margin-block-start",
        "-webkit-margin-after" => "margin-block-end",
        "-webkit-padding-start" => "padding-inline-start",
        "-webkit-padding-end" => "padding-inline-end",
        "-webkit-padding-before" => "padding-block-start",
        "-webkit-padding-after" => "padding-block-end",
        "-webkit-border-start" => "border-inline-start",
        "-webkit-border-start-color" => "border-inline-start-color",
        "-webkit-border-start-style" => "border-inline-start-style",
        "-webkit-border-start-width" => "border-inline-start-width",
        "-webkit-border-end-color" => "border-inline-end-color",
        "-webkit-border-end-style" => "border-inline-end-style",
        "-webkit-border-end-width" => "border-inline-end-width",
        "-webkit-border-before-color" => "border-block-start-color",
        "-webkit-border-before-style" => "border-block-start-style",
        "-webkit-border-before-width" => "border-block-start-width",
        "-webkit-border-after-color" => "border-block-end-color",
        "-webkit-border-after-style" => "border-block-end-style",
        "-webkit-border-after-width" => "border-block-end-width",
        "-webkit-border-end" => "border-inline-end",
        "-webkit-border-before" => "border-block-start",
        "-webkit-border-after" => "border-block-end",
        "-webkit-logical-width" => "inline-size",
        "-webkit-logical-height" => "block-size",
        "-webkit-min-logical-width" => "min-inline-size",
        "-webkit-min-logical-height" => "min-block-size",
        "-webkit-max-logical-width" => "max-inline-size",
        "-webkit-max-logical-height" => "max-block-size",
        "-webkit-box-decoration-break" => "box-decoration-break",
        "-webkit-app-region" => "app-region",
        "corner-start-start-shape" => "corner-top-left-shape",
        "corner-start-end-shape" => "corner-top-right-shape",
        "corner-end-start-shape" => "corner-bottom-left-shape",
        "corner-end-end-shape" => "corner-bottom-right-shape",
        "corner-block-start-shape" => "corner-top-shape",
        "corner-block-end-shape" => "corner-bottom-shape",
        "corner-inline-start-shape" => "corner-left-shape",
        "corner-inline-end-shape" => "corner-right-shape",
        "word-wrap" => "overflow-wrap",
        "grid-gap" => "gap",
        "grid-row-gap" => "row-gap",
        "grid-column-gap" => "column-gap",
        _ => match name.strip_prefix("-webkit-") {
            Some(
                p @ ("align-content"
                | "align-items"
                | "align-self"
                | "animation"
                | "animation-delay"
                | "animation-direction"
                | "animation-duration"
                | "animation-fill-mode"
                | "animation-iteration-count"
                | "animation-name"
                | "animation-play-state"
                | "animation-timing-function"
                | "appearance"
                | "backface-visibility"
                | "background-clip"
                | "background-origin"
                | "background-size"
                | "border-bottom-left-radius"
                | "border-bottom-right-radius"
                | "border-radius"
                | "border-top-left-radius"
                | "border-top-right-radius"
                | "box-shadow"
                | "box-sizing"
                | "clip-path"
                | "column-count"
                | "column-gap"
                | "column-rule"
                | "column-rule-color"
                | "column-rule-style"
                | "column-rule-width"
                | "column-span"
                | "column-width"
                | "columns"
                | "filter"
                | "flex"
                | "flex-basis"
                | "flex-direction"
                | "flex-flow"
                | "flex-grow"
                | "flex-shrink"
                | "flex-wrap"
                | "font-feature-settings"
                | "justify-content"
                | "mask"
                | "mask-clip"
                | "mask-image"
                | "mask-origin"
                | "mask-position"
                | "mask-repeat"
                | "mask-size"
                | "opacity"
                | "order"
                | "perspective"
                | "perspective-origin"
                | "print-color-adjust"
                | "shape-outside"
                | "text-size-adjust"
                | "transform"
                | "transform-origin"
                | "transform-style"
                | "transition"
                | "transition-delay"
                | "transition-duration"
                | "transition-property"
                | "transition-timing-function"
                | "user-select"
                | "text-emphasis"
                | "text-emphasis-color"
                | "text-emphasis-position"
                | "text-emphasis-style"
                | "text-orientation"
                | "writing-mode"),
            ) => p,
            _ => name,
        },
    }
}

/// The canonical name of property `name` (custom properties unchanged).
pub(crate) fn canonical_name(name: &str) -> Cow<'_, str> {
    if name.starts_with("--") {
        return Cow::Borrowed(name);
    }
    let lower = name.to_ascii_lowercase();
    let a = alias(&lower);
    if a.len() == lower.len() {
        Cow::Owned(lower)
    } else {
        Cow::Owned(a.to_owned())
    }
}

// ------------------------------------------------------------------ parsing

struct BlockParser;

type Raw = (String, String, bool);

impl<'i> DeclarationParser<'i> for BlockParser {
    type Declaration = Raw;
    type Error = ();

    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _start: &ParserState,
    ) -> Result<Raw, ParseError<()>> {
        let (text, important, _) = crate::sheet::scan_value(input)?;
        Ok((name.to_string(), text.to_owned(), important))
    }
}

impl<'i> AtRuleParser<'i> for BlockParser {
    type Prelude = ();
    type AtRule = Raw;
    type Error = ();
}

impl<'i> QualifiedRuleParser<'i> for BlockParser {
    type Prelude = ();
    type QualifiedRule = Raw;
    type Error = ();
}

impl<'i> RuleBodyItemParser<'i, Raw, ()> for BlockParser {
    fn parse_declarations(&self) -> bool {
        true
    }

    fn parse_qualified(&self) -> bool {
        false
    }
}

/// Parse a declaration block (`style` attribute, rule body, `cssText`)
/// into its longhand declarations. `quirks`: unitless lengths are pixels;
/// `descriptors`: an at-rule's descriptor block (`@font-face`), kept as
/// written.
pub fn parse_block(text: &str, quirks: bool, descriptors: bool) -> Vec<CssDecl> {
    let mut input = Parser::new(text);
    let mut parser = BlockParser;
    let mut expanded: Vec<CssDecl> = Vec::new();
    for (name, value, important) in RuleBodyParser::new(&mut input, &mut parser).flatten() {
        if let Some(list) = expand(&name, &value, quirks, descriptors) {
            expanded.extend(list.into_iter().map(|(name, value)| CssDecl {
                name,
                value,
                important,
            }));
        }
    }
    // Blink's `FilterProperties`: the last declaration of a property wins,
    // an important one beats any normal one; normal declarations come
    // first, then the important ones, each in source order.
    let mut seen: HashSet<&str> = HashSet::default();
    let mut keep = vec![false; expanded.len()];
    for important in [true, false] {
        for (i, d) in expanded.iter().enumerate().rev() {
            if d.important == important && seen.insert(d.name.as_str()) {
                keep[i] = true;
            }
        }
    }
    let (mut normal, mut imp) = (Vec::new(), Vec::new());
    for (d, k) in expanded.iter().zip(keep) {
        if k {
            if d.important {
                imp.push(d.clone());
            } else {
                normal.push(d.clone());
            }
        }
    }
    normal.extend(imp);
    normal
}

/// The longhand declarations `name: value` sets (canonical names and
/// values), `None` when the value is invalid or the engine does not know the
/// property: pages read back what they set to see whether it works.
pub fn expand(
    name: &str,
    value: &str,
    quirks: bool,
    descriptors: bool,
) -> Option<Vec<(String, String)>> {
    let value = value.trim();
    if name.starts_with("--") {
        return Some(vec![(name.to_owned(), value.to_owned())]);
    }
    let name = canonical_name(name);
    let name = name.as_ref();
    if value.is_empty() {
        return None;
    }
    if descriptors {
        return Some(vec![(name.to_owned(), value.to_owned())]);
    }
    let sh = shorthand(name);
    if name != "all"
        && sh.is_none()
        && crate::properties::lookup(name).is_none()
        && crate::other::find(name).is_none()
    {
        return None;
    }
    let names = || -> Vec<&str> { sh.map_or_else(|| vec![name], |s| s.longhands.to_vec()) };
    let lower = value.to_ascii_lowercase();
    if is_wide(&lower) {
        return Some(
            names()
                .into_iter()
                .map(|n| (n.to_owned(), lower.clone()))
                .collect(),
        );
    }
    if name != "content" && crate::subst::contains(value) != crate::subst::Contains::Nothing
        || lower.contains("var(")
        || lower.contains("env(")
    {
        return Some(match sh {
            Some(s) => s
                .longhands
                .iter()
                .map(|l| {
                    (
                        (*l).to_owned(),
                        format!("{PENDING}{}{PENDING}{value}", s.name),
                    )
                })
                .collect(),
            None => vec![(name.to_owned(), value.to_owned())],
        });
    }
    let mut text = Cow::Borrowed(value);
    if declaration_valid(name, value) == Some(false) {
        let fixed = quirks
            .then(|| crate::sheet::quirky_lengths(name, value))
            .flatten()
            .filter(|f| declaration_valid(name, f) != Some(false));
        match (fixed, sh) {
            (Some(f), _) => text = Cow::Owned(f),
            // A shorthand form the engine's grammar lacks (`grid:
            // auto-flow / 1fr`): valid when every longhand it sets is.
            (None, Some(s)) => {
                let vals = expand_shorthand(s, value)?;
                let ok = s.longhands.iter().zip(&vals).all(|(l, v)| {
                    split_top(v, ',')
                        .into_iter()
                        .all(|p| declaration_valid(l, strip(p).0) == Some(true))
                });
                return ok.then(|| {
                    s.longhands
                        .iter()
                        .zip(vals)
                        .map(|(l, v)| ((*l).to_owned(), v))
                        .collect()
                });
            }
            (None, None) => return None,
        }
    }
    match sh {
        Some(s) => match expand_shorthand(s, &text) {
            Some(vals) => Some(
                s.longhands
                    .iter()
                    .zip(vals)
                    .map(|(l, v)| ((*l).to_owned(), v))
                    .collect(),
            ),
            None => Some(vec![(name.to_owned(), canon_generic(&text))]),
        },
        None => Some(vec![(name.to_owned(), canon(name, &text))]),
    }
}

// ---------------------------------------------------------- serialization

/// What a stored value reads as (`getPropertyValue` of a longhand).
pub(crate) fn shown(v: &str) -> Cow<'_, str> {
    if v.starts_with(PENDING) {
        return Cow::Borrowed("");
    }
    if !v.contains(IMPLICIT) {
        return Cow::Borrowed(v);
    }
    Cow::Owned(
        split_top(v, ',')
            .into_iter()
            .map(|p| {
                if p.starts_with(IMPLICIT) {
                    "initial"
                } else {
                    p
                }
            })
            .collect::<Vec<_>>()
            .join(", "),
    )
}

fn push_decl(out: &mut String, name: &str, value: &str, important: bool) {
    if !out.is_empty() {
        out.push(' ');
    }
    out.push_str(name);
    out.push_str(": ");
    out.push_str(value);
    if important {
        out.push_str(" !important");
    }
    out.push(';');
}

/// `cssText` of a declaration block (Blink's `StylePropertySerializer`).
pub fn serialize(decls: &[CssDecl]) -> String {
    // (Most blocks are faster looked through than hashed.)
    let index: Option<HashMap<&str, usize>> = (decls.len() > 16).then(|| {
        let places = decls.iter().enumerate();
        places.map(|(i, d)| (d.name.as_str(), i)).collect()
    });
    let place = |name: &str| match &index {
        Some(index) => index.get(name).copied(),
        None => decls.iter().rposition(|d| d.name == name),
    };
    let mut done = vec![false; decls.len()];
    let mut out =
        String::with_capacity(decls.iter().map(|d| d.name.len() + d.value.len() + 4).sum());
    for (i, d) in decls.iter().enumerate() {
        if done[i] {
            continue;
        }
        if !d.name.starts_with("--") {
            let mut folded = false;
            for &s in candidates(&d.name) {
                let sh = &SHORTHANDS[s];
                let Some(ix) = sh
                    .longhands
                    .iter()
                    .map(|l| place(l).filter(|&j| !done[j]))
                    .collect::<Option<Vec<usize>>>()
                else {
                    continue;
                };
                if ix.iter().any(|&j| decls[j].important != d.important) {
                    continue;
                }
                let vals: Vec<&str> = ix.iter().map(|&j| decls[j].value.as_str()).collect();
                if let Some(v) = shorthand_value(sh, &vals).filter(|v| !v.is_empty()) {
                    push_decl(&mut out, sh.name, &v, d.important);
                    for j in ix {
                        done[j] = true;
                    }
                    folded = true;
                    break;
                }
            }
            if folded {
                continue;
            }
        }
        done[i] = true;
        push_decl(&mut out, &d.name, &shown(&d.value), d.important);
    }
    out
}

/// `getPropertyValue(name)` and whether the priority is `important`
/// (`("", false)` when unset or a shorthand is not representable).
pub fn value(decls: &[CssDecl], name: &str) -> (String, bool) {
    let name = canonical_name(name);
    let find = |n: &str| decls.iter().find(|d| d.name == n);
    if let Some(d) = find(&name) {
        return (shown(&d.value).into_owned(), d.important);
    }
    let Some(sh) = shorthand(&name) else {
        return (String::new(), false);
    };
    let Some(found) = sh
        .longhands
        .iter()
        .map(|l| find(l))
        .collect::<Option<Vec<&CssDecl>>>()
    else {
        return (String::new(), false);
    };
    let important = found[0].important;
    if found.iter().any(|d| d.important != important) {
        return (String::new(), false);
    }
    let vals: Vec<&str> = found.iter().map(|d| d.value.as_str()).collect();
    match shorthand_value(sh, &vals) {
        Some(v) => (v, important),
        None => (String::new(), false),
    }
}

/// A stored value without its implicit marker, and whether it had one.
fn strip(v: &str) -> (&str, bool) {
    match v.strip_prefix(IMPLICIT) {
        Some(t) => (t, true),
        None => (v, false),
    }
}

/// The value of `sh` from its longhands' stored values, `None` when not
/// representable.
fn shorthand_value(sh: &Sh, vals: &[&str]) -> Option<String> {
    // var(): only the shorthand that set every longhand reads back.
    if vals.iter().any(|v| v.starts_with(PENDING)) {
        let first = vals[0].strip_prefix(PENDING)?;
        let (owner, text) = first.split_once(PENDING)?;
        return (owner == sh.name && vals.iter().all(|v| *v == vals[0])).then(|| text.to_owned());
    }
    let held = |v: &&str| crate::subst::contains(v) == crate::subst::Contains::Anything;
    if vals.iter().any(held) {
        return None;
    }
    // CSS-wide keywords: all longhands the same one.
    let wide = |v: &str| -> Option<String> {
        let (t, implicit) = strip(v);
        if implicit {
            return Some("initial".into());
        }
        is_wide(t).then(|| t.to_owned())
    };
    // Every component left out by another shorthand: implicit `initial`.
    if vals.iter().all(|v| strip(v).1) {
        return Some("initial".into());
    }
    if vals.iter().any(|v| is_wide(v)) {
        let wides: Vec<Option<String>> = vals.iter().map(|v| wide(v)).collect();
        let first = wides[0].as_ref()?;
        return wides
            .iter()
            .all(|w| w.as_ref() == Some(first))
            .then(|| first.clone());
    }
    fold(sh, vals)
}

// ------------------------------------------------------------ components

/// A top-level component of a value: its source text and a canonical
/// form without property knowledge (for classification).
struct Comp<'a> {
    raw: &'a str,
    g: String,
}

fn comps(text: &str) -> Vec<Comp<'_>> {
    let mut p = Parser::new(text);
    let mut out = Vec::new();
    loop {
        let start = p.position();
        let tok = match p.next() {
            Ok(t) => t.clone(),
            Err(_) => break,
        };
        if matches!(
            tok,
            Token::Function(_)
                | Token::ParenthesisBlock
                | Token::SquareBracketBlock
                | Token::CurlyBracketBlock
        ) {
            let _ = p.parse_nested_block(|p| -> Result<(), ParseError<()>> {
                while p.next().is_ok() {}
                Ok(())
            });
        }
        let raw = p.slice_from(start).trim();
        let g = match tok {
            Token::Comma => ",".to_owned(),
            Token::Delim('/') => "/".to_owned(),
            _ => canon_generic(raw),
        };
        out.push(Comp { raw, g });
    }
    out
}

/// The source text covering `c` (components joined by single spaces).
fn join(c: &[Comp<'_>]) -> String {
    let mut s = String::new();
    for x in c {
        if !s.is_empty() && x.g != "," {
            s.push(' ');
        }
        s.push_str(x.raw);
    }
    s
}

/// Components split at top-level `sep` (`,` or `/`).
fn split_comps<'a, 'b>(c: &'b [Comp<'a>], sep: &str) -> Vec<&'b [Comp<'a>]> {
    c.split(|x| x.g == sep).collect()
}

fn is_color(c: &Comp<'_>) -> bool {
    if c.g == "-webkit-focus-ring-color" {
        return true;
    }
    !is_wide(&c.g) && declaration_valid("color", c.raw) == Some(true)
}

fn is_image(g: &str) -> bool {
    [
        "url(",
        "linear-gradient(",
        "radial-gradient(",
        "conic-gradient(",
        "repeating-linear-gradient(",
        "repeating-radial-gradient(",
        "repeating-conic-gradient(",
        "-webkit-linear-gradient(",
        "-webkit-radial-gradient(",
        "-webkit-repeating-linear-gradient(",
        "-webkit-repeating-radial-gradient(",
        "-webkit-gradient(",
        "image-set(",
        "-webkit-image-set(",
        "cross-fade(",
        "-webkit-cross-fade(",
        "image(",
        "element(",
        "paint(",
    ]
    .iter()
    .any(|p| g.starts_with(p))
}

/// A unitless number.
fn is_number(g: &str) -> bool {
    g.parse::<f64>().is_ok()
}

fn is_length(g: &str) -> bool {
    is_numeric(g) && (!is_number(g) || g == "0")
}

fn is_time(g: &str) -> bool {
    (is_numeric(g) && !is_number(g) && (g.ends_with("ms") || g.ends_with('s')))
        || g.starts_with("calc(")
}

fn is_zero_time(g: &str) -> bool {
    g.trim_end_matches("ms")
        .trim_end_matches('s')
        .parse::<f64>()
        .is_ok_and(|v| v == 0.0)
}

const LINE_STYLES: &[&str] = &[
    "none", "hidden", "dotted", "dashed", "solid", "double", "groove", "ridge", "inset", "outset",
];

fn is_border_width(g: &str) -> bool {
    matches!(g, "thin" | "medium" | "thick") || is_length(g)
}

/// A stored value: canonical text of longhand `l`, an explicit initial
/// value, an implicit (omitted) initial value, or finished text.
enum Slot {
    Raw(String),
    Init(&'static str),
    Implicit(&'static str),
    Done(String),
}

fn raw(c: &Comp<'_>) -> Slot {
    Slot::Raw(c.raw.to_owned())
}

fn or_init(v: Option<String>, init: &'static str) -> Slot {
    v.map_or(Slot::Init(init), Slot::Raw)
}

fn or_implicit(v: Option<String>, init: &'static str) -> Slot {
    v.map_or(Slot::Implicit(init), Slot::Raw)
}

pub(crate) fn expand_shorthand(sh: &Sh, text: &str) -> Option<Vec<String>> {
    let c = comps(text);
    let slots = shorthand_slots(sh, &c)?;
    if slots.len() != sh.longhands.len() {
        return None;
    }
    Some(
        sh.longhands
            .iter()
            .zip(slots)
            .map(|(l, s)| match s {
                Slot::Raw(r) => canon(l, &r),
                Slot::Init(t) => t.to_owned(),
                Slot::Implicit(t) => format!("{IMPLICIT}{t}"),
                Slot::Done(s) => s,
            })
            .collect(),
    )
}

fn plain(c: &[Comp<'_>]) -> bool {
    c.iter().all(|x| x.g != "," && x.g != "/")
}

fn box4(c: &[Comp<'_>]) -> Option<Vec<Slot>> {
    if !plain(c) {
        return None;
    }
    let idx: &[usize] = match c.len() {
        1 => &[0, 0, 0, 0],
        2 => &[0, 1, 0, 1],
        3 => &[0, 1, 2, 1],
        4 => &[0, 1, 2, 3],
        _ => return None,
    };
    Some(idx.iter().map(|&i| raw(&c[i])).collect())
}

/// Components merged with a following one when they are one of
/// `prefixes` (`safe center`, `first baseline`, `auto 100px`).
fn grouped(c: &[Comp<'_>], prefixes: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < c.len() {
        if prefixes.contains(&c[i].g.as_str()) && i + 1 < c.len() {
            out.push(format!("{} {}", c[i].raw, c[i + 1].raw));
            i += 2;
        } else {
            out.push(c[i].raw.to_owned());
            i += 1;
        }
    }
    out
}

fn pair(c: &[Comp<'_>], prefixes: &[&str]) -> Option<Vec<Slot>> {
    if !plain(c) {
        return None;
    }
    let g = grouped(c, prefixes);
    match g.len() {
        1 => Some(vec![Slot::Raw(g[0].clone()), Slot::Raw(g[0].clone())]),
        2 => Some(g.into_iter().map(Slot::Raw).collect()),
        _ => None,
    }
}

/// `<line-width> || <line-style> || <color>` (`auto` style for outlines).
fn border_triple(
    c: &[Comp<'_>],
    auto_style: bool,
) -> Option<(Option<String>, Option<String>, Option<String>)> {
    if !plain(c) || c.is_empty() || c.len() > 3 {
        return None;
    }
    let (mut w, mut s, mut col) = (None, None, None);
    for x in c {
        if s.is_none() && (LINE_STYLES.contains(&x.g.as_str()) || auto_style && x.g == "auto") {
            s = Some(x.raw.to_owned());
        } else if w.is_none() && is_border_width(&x.g) {
            w = Some(x.raw.to_owned());
        } else if col.is_none() && is_color(x) {
            col = Some(x.raw.to_owned());
        } else {
            return None;
        }
    }
    Some((w, s, col))
}

fn shorthand_slots(sh: &Sh, c: &[Comp<'_>]) -> Option<Vec<Slot>> {
    let name = sh.name;
    match name {
        "margin" | "padding" | "inset" | "scroll-margin" | "scroll-padding" | "corner-shape"
        | "border-width" | "border-style" | "border-color" => box4(c),
        "margin-block"
        | "margin-inline"
        | "padding-block"
        | "padding-inline"
        | "inset-block"
        | "inset-inline"
        | "corner-top-shape"
        | "corner-right-shape"
        | "corner-bottom-shape"
        | "corner-left-shape"
        | "scroll-margin-block"
        | "scroll-margin-inline"
        | "scroll-padding-block"
        | "scroll-padding-inline"
        | "border-block-width"
        | "border-block-style"
        | "border-block-color"
        | "border-inline-width"
        | "border-inline-style"
        | "border-inline-color"
        | "overflow"
        | "overscroll-behavior"
        | "gap"
        | "border-spacing" => pair(c, &[]),
        // A baseline is no inline alignment: the second value is `start`.
        "place-content"
            if c.last().is_some_and(|x| x.g == "baseline")
                && c.iter()
                    .filter(|x| !matches!(x.g.as_str(), "first" | "last"))
                    .count()
                    == 1 =>
        {
            Some(vec![Slot::Done(join(c)), Slot::Done("start".into())])
        }
        "place-content" | "place-items" | "place-self" => {
            pair(c, &["safe", "unsafe", "first", "last", "legacy"])
        }
        "contain-intrinsic-size" => pair(c, &["auto"]),
        "border-top"
        | "border-right"
        | "border-bottom"
        | "border-left"
        | "border-block-start"
        | "border-block-end"
        | "border-inline-start"
        | "border-inline-end"
        | "column-rule"
        | "row-rule" => {
            let (w, s, col) = border_triple(c, false)?;
            Some(vec![
                or_init(w, "medium"),
                or_init(s, "none"),
                or_init(col, "currentcolor"),
            ])
        }
        "border-block" | "border-inline" => {
            let (w, s, col) = border_triple(c, false)?;
            let side = || {
                [
                    or_init(w.clone(), "medium"),
                    or_init(s.clone(), "none"),
                    or_init(col.clone(), "currentcolor"),
                ]
            };
            Some(side().into_iter().chain(side()).collect())
        }
        "border" => {
            let (w, s, col) = border_triple(c, false)?;
            let mut v = Vec::new();
            v.extend((0..4).map(|_| or_init(w.clone(), "medium")));
            v.extend((0..4).map(|_| or_init(s.clone(), "none")));
            v.extend((0..4).map(|_| or_init(col.clone(), "currentcolor")));
            v.extend(
                ["none", "100%", "1", "0", "stretch"]
                    .into_iter()
                    .map(Slot::Init),
            );
            Some(v)
        }
        "outline" => {
            let (w, s, col) = border_triple(c, true)?;
            Some(vec![
                or_implicit(w, "medium"),
                or_implicit(s, "none"),
                or_implicit(col, "currentcolor"),
            ])
        }
        "-webkit-text-stroke" => {
            let (w, s, col) = border_triple(c, false)?;
            if s.is_some() {
                return None;
            }
            Some(vec![
                or_implicit(w, "0px"),
                or_implicit(col, "currentcolor"),
            ])
        }
        "border-radius" => border_radius(c),
        "border-image" => border_image(c),
        "columns" => {
            if !plain(c) || c.len() > 2 {
                return None;
            }
            let (mut w, mut n) = (None, None);
            for x in c {
                if x.g == "auto" {
                    continue;
                } else if x.g == "0" && w.is_none() {
                    w = Some("0px".to_owned());
                } else if is_number(&x.g) && n.is_none() {
                    n = Some(x.raw.to_owned());
                } else if is_length(&x.g) && w.is_none() {
                    w = Some(x.raw.to_owned());
                } else {
                    return None;
                }
            }
            Some(vec![
                or_init(w, "auto"),
                or_init(n, "auto"),
                Slot::Init("auto"),
                Slot::Init("auto"),
            ])
        }
        "background" | "mask" => layers(c, name == "mask"),
        "background-position" | "mask-position" => {
            let mut xs = Vec::new();
            let mut ys = Vec::new();
            for layer in split_comps(c, ",") {
                let (x, y) = layer_position(layer)?;
                xs.push(x);
                ys.push(y);
            }
            Some(vec![Slot::Done(xs.join(", ")), Slot::Done(ys.join(", "))])
        }
        "font" => font(c),
        "font-variant" => font_variant(c),
        "font-synthesis" => {
            if !plain(c) || c.is_empty() {
                return None;
            }
            let names = ["weight", "style", "small-caps"];
            let given: Vec<&str> = c.iter().map(|x| x.g.as_str()).collect();
            let known = given.iter().all(|g| names.contains(g));
            let twice = (1..given.len()).any(|i| given[..i].contains(&given[i]));
            if given != ["none"] && (!known || twice) {
                return None;
            }
            let of = |name| {
                if given.contains(&name) {
                    "auto"
                } else {
                    "none"
                }
            };
            Some(names.map(|name| Slot::Raw(of(name).into())).into())
        }
        "flex" => flex(c),
        "flex-flow" => {
            if !plain(c) || c.len() > 2 {
                return None;
            }
            let (mut d, mut w) = (None, None);
            for x in c {
                match x.g.as_str() {
                    "row" | "row-reverse" | "column" | "column-reverse" if d.is_none() => {
                        d = Some(x.raw.to_owned())
                    }
                    "nowrap" | "wrap" | "wrap-reverse" | "balance" if w.is_none() => {
                        w = Some(x.raw.to_owned())
                    }
                    _ => return None,
                }
            }
            Some(vec![or_init(d, "row"), or_init(w, "nowrap")])
        }
        "grid-area" | "grid-row" | "grid-column" => grid_lines(sh, c),
        "grid-template" => grid_template(c),
        "grid" => grid(c),
        "list-style" => list_style(c),
        "text-decoration" => text_decoration(c),
        "marker" => plain(c)
            .then_some(())
            .filter(|()| c.len() == 1)
            .map(|()| vec![raw(&c[0]), raw(&c[0]), raw(&c[0])]),
        "transition" => transition(c),
        "animation" => animation(c),
        "animation-range" => animation_range(c),
        "scroll-timeline" | "view-timeline" => named_timelines(c, name == "view-timeline"),
        "white-space" => white_space(c),
        "text-wrap" => {
            if !plain(c) || c.len() > 2 {
                return None;
            }
            let (mut m, mut s) = (None, None);
            for x in c {
                match x.g.as_str() {
                    "wrap" | "nowrap" if m.is_none() => m = Some(x.raw.to_owned()),
                    "auto" | "balance" | "stable" | "pretty" | "avoid-orphans" if s.is_none() => {
                        s = Some(x.raw.to_owned())
                    }
                    _ => return None,
                }
            }
            Some(vec![or_init(m, "wrap"), or_init(s, "auto")])
        }
        "container" => {
            let parts = split_comps(c, "/");
            if parts.len() > 2 || parts[0].is_empty() {
                return None;
            }
            let ty = parts.get(1).map(|p| join(p));
            Some(vec![Slot::Raw(join(parts[0])), or_init(ty, "normal")])
        }
        "offset" => offset(c),
        "text-emphasis" => {
            if !plain(c) {
                return None;
            }
            let (mut style, mut color) = (Vec::new(), None);
            for x in c {
                if color.is_none() && !x.raw.starts_with(['"', '\'']) && is_color(x) {
                    color = Some(x.raw.to_owned());
                } else {
                    style.push(x.raw);
                }
            }
            let style = (!style.is_empty()).then(|| style.join(" "));
            Some(vec![or_init(style, "none"), or_init(color, "currentcolor")])
        }
        _ => None,
    }
}

/// `[<position> | auto | normal]? [<path> [<distance> || <rotate>]?]? [/
/// <anchor>]?`.
fn offset(c: &[Comp<'_>]) -> Option<Vec<Slot>> {
    let parts = split_comps(c, "/");
    if parts.len() > 2 || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    let main = parts[0];
    let mut i = 0;
    while i < main.len()
        && (is_position_comp(&main[i].g) || matches!(main[i].g.as_str(), "auto" | "normal"))
    {
        i += 1;
    }
    let position = (i > 0).then(|| join(&main[..i]));
    let mut path = None;
    let (mut distance, mut rotate) = (None, Vec::new());
    if i < main.len() {
        let g = main[i].g.as_str();
        if g != "none" && !main[i].raw.contains('(') {
            return None;
        }
        path = Some(main[i].raw.to_owned());
        for x in &main[i + 1..] {
            if distance.is_none() && is_length(&x.g) {
                distance = Some(x.raw.to_owned());
            } else if matches!(x.g.as_str(), "auto" | "reverse") || x.g.ends_with("deg") {
                rotate.push(x.raw);
            } else {
                return None;
            }
        }
    }
    let rotate = (!rotate.is_empty()).then(|| rotate.join(" "));
    let anchor = parts.get(1).map(|p| join(p));
    Some(vec![
        or_init(position, "normal"),
        or_init(path, "none"),
        or_init(distance, "0px"),
        or_init(rotate, "auto"),
        or_init(anchor, "auto"),
    ])
}

fn border_radius(c: &[Comp<'_>]) -> Option<Vec<Slot>> {
    let parts = split_comps(c, "/");
    if parts.len() > 2 {
        return None;
    }
    let four = |p: &[Comp<'_>]| -> Option<Vec<String>> {
        let idx: &[usize] = match p.len() {
            1 => &[0, 0, 0, 0],
            2 => &[0, 1, 0, 1],
            3 => &[0, 1, 2, 1],
            4 => &[0, 1, 2, 3],
            _ => return None,
        };
        Some(idx.iter().map(|&i| p[i].raw.to_owned()).collect())
    };
    let h = four(parts[0])?;
    let v = match parts.get(1) {
        Some(p) => Some(four(p)?),
        None => None,
    };
    Some(
        (0..4)
            .map(|i| match &v {
                Some(v) => {
                    let (a, b) = (
                        canon("border-top-left-radius", &h[i]),
                        canon("border-top-left-radius", &v[i]),
                    );
                    Slot::Done(if a == b { a } else { format!("{a} {b}") })
                }
                None => Slot::Raw(h[i].clone()),
            })
            .collect(),
    )
}

fn border_image(c: &[Comp<'_>]) -> Option<Vec<Slot>> {
    let (mut source, mut slice, mut fill) = (None, Vec::new(), false);
    let (mut width, mut outset, mut repeat) = (None, None, Vec::new());
    let mut i = 0;
    let mut slice_done = false;
    while i < c.len() {
        let g = c[i].g.as_str();
        if source.is_none() && (g == "none" || is_image(g)) {
            source = Some(c[i].raw.to_owned());
            if !slice.is_empty() {
                slice_done = true;
            }
            i += 1;
        } else if matches!(g, "stretch" | "repeat" | "round" | "space") {
            repeat.push(c[i].raw);
            if !slice.is_empty() {
                slice_done = true;
            }
            i += 1;
        } else if !slice_done && (g == "fill" || is_numeric(g)) {
            if g == "fill" {
                fill = true;
            } else {
                slice.push(c[i].raw);
            }
            i += 1;
        } else if g == "/" && !slice.is_empty() && !slice_done {
            slice_done = true;
            i += 1;
            let mut w = Vec::new();
            while i < c.len() && (is_numeric(&c[i].g) || c[i].g == "auto") {
                w.push(c[i].raw);
                i += 1;
            }
            if !w.is_empty() {
                width = Some(w.join(" "));
            }
            if i < c.len() && c[i].g == "/" {
                i += 1;
                let mut o = Vec::new();
                while i < c.len() && is_numeric(&c[i].g) {
                    o.push(c[i].raw);
                    i += 1;
                }
                if o.is_empty() {
                    return None;
                }
                outset = Some(o.join(" "));
            } else if w.is_empty() {
                return None;
            }
        } else {
            return None;
        }
    }
    let slice = (!slice.is_empty()).then(|| {
        let mut s = slice.join(" ");
        if fill {
            s.push_str(" fill");
        }
        s
    });
    let repeat = (!repeat.is_empty()).then(|| repeat.join(" "));
    Some(vec![
        or_init(source, "none"),
        or_init(slice, "100%"),
        or_init(width, "1"),
        or_init(outset, "0"),
        or_init(repeat, "stretch"),
    ])
}

/// Position components of a background layer → canonical (x, y).
fn layer_position(c: &[Comp<'_>]) -> Option<(String, String)> {
    let text = canon("background-position-x", &join(c));
    position(&text)
}

fn is_position_comp(g: &str) -> bool {
    matches!(g, "left" | "right" | "top" | "bottom" | "center") || is_numeric(g)
}

const BG_INITIAL: [&str; 9] = [
    "none",
    "0%",
    "0%",
    "auto",
    "repeat",
    "scroll",
    "padding-box",
    "border-box",
    "transparent",
];
const MASK_INITIAL: [&str; 9] = [
    "none",
    "0%",
    "0%",
    "auto",
    "repeat",
    "border-box",
    "border-box",
    "add",
    "match-source",
];

/// `background` / `mask` layers.
fn layers(c: &[Comp<'_>], mask: bool) -> Option<Vec<Slot>> {
    let list = split_comps(c, ",");
    let n = list.len();
    let initial = if mask { &MASK_INITIAL } else { &BG_INITIAL };
    // Per longhand, per layer: the canonical value or None (omitted).
    let mut cols: Vec<Vec<Option<String>>> = vec![Vec::new(); 9];
    let mut color = None;
    for (li, layer) in list.into_iter().enumerate() {
        let last = li + 1 == n;
        let mut v: [Option<String>; 9] = Default::default();
        let mut boxes = Vec::new();
        let mut i = 0;
        while i < layer.len() {
            let x = &layer[i];
            let g = x.g.as_str();
            if v[0].is_none() && (g == "none" || is_image(g)) {
                v[0] = Some(canon(
                    if mask {
                        "mask-image"
                    } else {
                        "background-image"
                    },
                    x.raw,
                ));
                i += 1;
            } else if v[1].is_none() && is_position_comp(g) {
                let start = i;
                while i < layer.len() && i - start < 4 && is_position_comp(&layer[i].g) {
                    i += 1;
                }
                let (px, py) = layer_position(&layer[start..i])?;
                v[1] = Some(px);
                v[2] = Some(py);
                if i < layer.len() && layer[i].g == "/" {
                    i += 1;
                    let start = i;
                    while i < layer.len()
                        && i - start < 2
                        && (is_numeric(&layer[i].g)
                            || matches!(layer[i].g.as_str(), "auto" | "cover" | "contain"))
                    {
                        i += 1;
                    }
                    if i == start {
                        return None;
                    }
                    v[3] = Some(canon("background-size", &join(&layer[start..i])));
                }
            } else if v[4].is_none()
                && matches!(
                    g,
                    "repeat-x" | "repeat-y" | "repeat" | "no-repeat" | "space" | "round"
                )
            {
                let start = i;
                i += 1;
                if !matches!(g, "repeat-x" | "repeat-y")
                    && i < layer.len()
                    && matches!(
                        layer[i].g.as_str(),
                        "repeat" | "no-repeat" | "space" | "round"
                    )
                {
                    i += 1;
                }
                v[4] = Some(canon("background-repeat", &join(&layer[start..i])));
            } else if !mask && v[5].is_none() && matches!(g, "scroll" | "fixed" | "local") {
                v[5] = Some(g.to_owned());
                i += 1;
            } else if matches!(
                g,
                "border-box"
                    | "padding-box"
                    | "content-box"
                    | "text"
                    | "fill-box"
                    | "stroke-box"
                    | "view-box"
                    | "no-clip"
            ) && boxes.len() < 2
            {
                boxes.push(g.to_owned());
                i += 1;
            } else if mask
                && v[7].is_none()
                && matches!(g, "add" | "subtract" | "intersect" | "exclude")
            {
                v[7] = Some(g.to_owned());
                i += 1;
            } else if mask && v[8].is_none() && matches!(g, "alpha" | "luminance" | "match-source")
            {
                v[8] = Some(g.to_owned());
                i += 1;
            } else if !mask && last && color.is_none() && is_color(x) {
                color = Some(canon("background-color", x.raw));
                i += 1;
            } else {
                return None;
            }
        }
        let (o, cl) = if mask { (5, 6) } else { (6, 7) };
        match boxes.len() {
            1 => {
                v[o] = Some(if boxes[0] == "text" {
                    "padding-box".into()
                } else {
                    boxes[0].clone()
                });
                v[cl] = Some(boxes[0].clone());
            }
            2 => {
                v[o] = Some(boxes[0].clone());
                v[cl] = Some(boxes[1].clone());
            }
            _ => {}
        }
        let count = if mask { 9 } else { 8 };
        for (k, val) in v.into_iter().enumerate().take(count) {
            cols[k].push(val);
        }
    }
    let mut out = Vec::new();
    let count = if mask { 9 } else { 8 };
    for (k, col) in cols.into_iter().enumerate().take(count) {
        if col.iter().all(Option::is_none) {
            out.push(Slot::Implicit(initial[k]));
        } else {
            out.push(Slot::Done(
                col.into_iter()
                    .map(|v| v.unwrap_or_else(|| format!("{IMPLICIT}{}", initial[k])))
                    .collect::<Vec<_>>()
                    .join(", "),
            ));
        }
    }
    if !mask {
        out.push(color.map_or(Slot::Implicit("transparent"), Slot::Done));
    }
    Some(out)
}

const SYSTEM_FONTS: &[&str] = &[
    "caption",
    "icon",
    "menu",
    "message-box",
    "small-caption",
    "status-bar",
];

const STRETCH: &[&str] = &[
    "ultra-condensed",
    "extra-condensed",
    "condensed",
    "semi-condensed",
    "semi-expanded",
    "expanded",
    "extra-expanded",
    "ultra-expanded",
];

fn is_font_size(g: &str) -> bool {
    matches!(
        g,
        "xx-small"
            | "x-small"
            | "small"
            | "medium"
            | "large"
            | "x-large"
            | "xx-large"
            | "xxx-large"
            | "larger"
            | "smaller"
            | "math"
    ) || is_length(g)
}

fn font(c: &[Comp<'_>]) -> Option<Vec<Slot>> {
    if c.len() == 1 && SYSTEM_FONTS.contains(&c[0].g.as_str()) {
        return None;
    }
    let (mut style, mut caps, mut weight, mut stretch) = (None, None, None, None);
    let mut i = 0;
    let mut pre = 0;
    while i < c.len() {
        let g = c[i].g.as_str();
        if is_font_size(g) && !(is_number(g) && g != "0") {
            break;
        }
        pre += 1;
        if pre > 4 {
            return None;
        }
        match g {
            "normal" => {}
            "italic" | "oblique" if style.is_none() => {
                let mut s = c[i].raw.to_owned();
                if g == "oblique"
                    && i + 1 < c.len()
                    && is_numeric(&c[i + 1].g)
                    && c[i + 1].g.ends_with("deg")
                {
                    i += 1;
                    s = format!("{s} {}", c[i].raw);
                }
                style = Some(s);
            }
            "small-caps" if caps.is_none() => caps = Some(c[i].raw.to_owned()),
            "bold" | "bolder" | "lighter" if weight.is_none() => weight = Some(c[i].raw.to_owned()),
            _ if weight.is_none() && is_number(g) => weight = Some(c[i].raw.to_owned()),
            _ if stretch.is_none() && STRETCH.contains(&g) => stretch = Some(c[i].raw.to_owned()),
            _ => return None,
        }
        i += 1;
    }
    let size = c.get(i)?.raw.to_owned();
    i += 1;
    let mut lh = None;
    if c.get(i).is_some_and(|x| x.g == "/") {
        lh = Some(c.get(i + 1)?.raw.to_owned());
        i += 2;
    }
    if i >= c.len() {
        return None;
    }
    let family = join(&c[i..]);
    let mut v = vec![
        or_init(style, "normal"),
        Slot::Init("normal"),
        or_init(caps, "normal"),
    ];
    v.extend((0..5).map(|_| Slot::Init("normal")));
    v.extend(FONT_RESET.iter().map(|(_, init)| Slot::Init(init)));
    v.push(or_init(weight, "normal"));
    v.push(or_init(stretch, "normal"));
    v.push(Slot::Raw(size));
    v.push(or_init(lh, "normal"));
    v.push(Slot::Raw(family));
    Some(v)
}

/// The `font-variant` longhand (index into its longhands) a keyword sets.
fn variant_slot(g: &str) -> Option<usize> {
    Some(match g {
        "common-ligatures"
        | "no-common-ligatures"
        | "discretionary-ligatures"
        | "no-discretionary-ligatures"
        | "historical-ligatures"
        | "no-historical-ligatures"
        | "contextual"
        | "no-contextual" => 0,
        _ if g.ends_with(')') => 4,
        "small-caps" | "all-small-caps" | "petite-caps" | "all-petite-caps" | "unicase"
        | "titling-caps" => 1,
        "lining-nums" | "oldstyle-nums" | "proportional-nums" | "tabular-nums"
        | "diagonal-fractions" | "stacked-fractions" | "ordinal" | "slashed-zero" => 2,
        "jis78" | "jis83" | "jis90" | "jis04" | "simplified" | "traditional" | "full-width"
        | "proportional-width" | "ruby" => 3,
        "historical-forms" => 4,
        "sub" | "super" => 5,
        "text" | "emoji" | "unicode" => 6,
        _ => return None,
    })
}

fn font_variant(c: &[Comp<'_>]) -> Option<Vec<Slot>> {
    if !plain(c) {
        return None;
    }
    if c.len() == 1 && matches!(c[0].g.as_str(), "normal" | "none") {
        let mut v = vec![Slot::Raw(c[0].raw.to_owned())];
        v.extend((0..6).map(|_| Slot::Init("normal")));
        return Some(v);
    }
    let mut parts: [Vec<&str>; 7] = Default::default();
    for x in c {
        parts[variant_slot(&x.g)?].push(x.raw);
    }
    Some(
        parts
            .into_iter()
            .map(|p| {
                if p.is_empty() {
                    Slot::Init("normal")
                } else {
                    Slot::Raw(p.join(" "))
                }
            })
            .collect(),
    )
}

fn flex(c: &[Comp<'_>]) -> Option<Vec<Slot>> {
    if !plain(c) || c.is_empty() || c.len() > 3 {
        return None;
    }
    if c.len() == 1 {
        match c[0].g.as_str() {
            "none" => return Some(vec![Slot::Init("0"), Slot::Init("0"), Slot::Init("auto")]),
            "auto" => return Some(vec![Slot::Init("1"), Slot::Init("1"), Slot::Init("auto")]),
            _ => {}
        }
    }
    let (mut grow, mut shrink, mut basis) = (None, None, None);
    let is_number = |g: &str| {
        let mut i = Parser::new(g);
        is_number(g) || (crate::values::parse_number(&mut i).is_ok() && i.is_exhausted())
    };
    for x in c {
        let g = x.g.as_str();
        if is_number(g) && shrink.is_none() && !(grow.is_some() && basis.is_some()) {
            if grow.is_none() {
                grow = Some(x.raw.to_owned());
            } else if basis.is_none() || shrink.is_none() {
                shrink = Some(x.raw.to_owned());
            }
        } else if basis.is_none() {
            // A third unitless zero is a length.
            basis = Some(if is_number(g) {
                "0px".to_owned()
            } else {
                x.raw.to_owned()
            });
        } else {
            return None;
        }
    }
    if grow.is_none() {
        return Some(vec![Slot::Init("1"), Slot::Init("1"), Slot::Raw(basis?)]);
    }
    Some(vec![
        Slot::Raw(grow?),
        or_init(shrink, "1"),
        or_init(basis, "0%"),
    ])
}

/// A grid line's canonical text and whether it is a lone identifier
/// (copied into an omitted end line).
fn implied_end(line: &str) -> String {
    let lone_ident = !line.contains(' ') && line != "auto" && !is_numeric(line);
    if lone_ident {
        line.to_owned()
    } else {
        "auto".to_owned()
    }
}

fn grid_lines(sh: &Sh, c: &[Comp<'_>]) -> Option<Vec<Slot>> {
    let parts = split_comps(c, "/");
    let max = if sh.name == "grid-area" { 4 } else { 2 };
    if parts.len() > max || parts.iter().any(|p| p.is_empty() || p.len() > 3) {
        return None;
    }
    let lines: Vec<String> = parts
        .iter()
        .map(|p| canon("grid-row-start", &join(p)))
        .collect();
    let get = |i: usize| lines.get(i).cloned();
    if sh.name == "grid-area" {
        let rs = lines[0].clone();
        let cs = get(1).unwrap_or_else(|| implied_end(&rs));
        let re = get(2).unwrap_or_else(|| implied_end(&rs));
        let ce = get(3).unwrap_or_else(|| implied_end(&cs));
        Some(vec![
            Slot::Done(rs),
            Slot::Done(cs),
            Slot::Done(re),
            Slot::Done(ce),
        ])
    } else {
        let s = lines[0].clone();
        let e = get(1).unwrap_or_else(|| implied_end(&s));
        Some(vec![Slot::Done(s), Slot::Done(e)])
    }
}

/// `grid-template` (rows, columns, areas).
fn grid_template(c: &[Comp<'_>]) -> Option<Vec<Slot>> {
    if c.len() == 1 && c[0].g == "none" {
        return Some(vec![
            Slot::Init("none"),
            Slot::Init("none"),
            Slot::Init("none"),
        ]);
    }
    let parts = split_comps(c, "/");
    if parts.len() > 2 {
        return None;
    }
    let rows = parts[0];
    let cols = parts.get(1).map(|p| join(p));
    if rows.iter().any(|x| x.raw.starts_with(['"', '\''])) {
        // `[names]? "row" <size>? [names]?` …
        let mut tracks: Vec<String> = Vec::new();
        let mut areas: Vec<String> = Vec::new();
        let mut pending_size = false;
        for x in rows {
            if x.raw.starts_with(['"', '\'']) {
                if pending_size {
                    tracks.push("auto".into());
                }
                areas.push(x.g.clone());
                pending_size = true;
            } else if x.raw.starts_with('[') {
                // A name list right after a row string: its size is auto.
                if pending_size {
                    tracks.push("auto".into());
                    pending_size = false;
                }
                // Adjacent name lists merge.
                if let Some(last) = tracks.last_mut()
                    && last.starts_with('[')
                {
                    let merged = format!(
                        "{} {}",
                        last.trim_end_matches(']'),
                        x.raw.trim_start_matches('[')
                    );
                    *last = merged;
                } else {
                    tracks.push(x.raw.to_owned());
                }
            } else {
                if !pending_size {
                    return None;
                }
                tracks.push(x.raw.to_owned());
                pending_size = false;
            }
        }
        if pending_size {
            tracks.push("auto".into());
        }
        let areas = canon("grid-template-areas", &areas.join(" "));
        return Some(vec![
            Slot::Raw(tracks.join(" ")),
            or_init(cols, "none"),
            Slot::Done(areas),
        ]);
    }
    Some(vec![
        Slot::Raw(join(rows)),
        Slot::Raw(cols?),
        Slot::Init("none"),
    ])
}

fn grid(c: &[Comp<'_>]) -> Option<Vec<Slot>> {
    let parts = split_comps(c, "/");
    let flow_in = |p: &[Comp<'_>]| p.iter().any(|x| x.g == "auto-flow");
    if parts.len() == 2 && (flow_in(parts[0]) || flow_in(parts[1])) {
        let left = flow_in(parts[0]);
        let flow_part = if left { parts[0] } else { parts[1] };
        let other = join(if left { parts[1] } else { parts[0] });
        let dense = flow_part.iter().any(|x| x.g == "dense");
        let sizes: Vec<&Comp<'_>> = flow_part
            .iter()
            .filter(|x| x.g != "dense" && x.g != "auto-flow")
            .collect();
        let auto =
            (!sizes.is_empty()).then(|| sizes.iter().map(|x| x.raw).collect::<Vec<_>>().join(" "));
        return Some(if left {
            vec![
                Slot::Init("none"),
                Slot::Raw(other),
                Slot::Init("none"),
                Slot::Init(if dense { "dense" } else { "row" }),
                or_init(auto, "auto"),
                Slot::Init("auto"),
            ]
        } else {
            vec![
                Slot::Raw(other),
                Slot::Init("none"),
                Slot::Init("none"),
                Slot::Init(if dense { "column dense" } else { "column" }),
                Slot::Init("auto"),
                or_init(auto, "auto"),
            ]
        });
    }
    let mut v = grid_template(c)?;
    v.extend([Slot::Init("row"), Slot::Init("auto"), Slot::Init("auto")]);
    Some(v)
}

fn list_style(c: &[Comp<'_>]) -> Option<Vec<Slot>> {
    if !plain(c) || c.len() > 3 {
        return None;
    }
    let (mut pos, mut img, mut ty) = (None, None, None);
    let mut nones = 0;
    for x in c {
        let g = x.g.as_str();
        if g == "none" {
            nones += 1;
        } else if pos.is_none() && matches!(g, "inside" | "outside") {
            pos = Some(x.raw.to_owned());
        } else if img.is_none() && is_image(g) {
            img = Some(x.raw.to_owned());
        } else if ty.is_none() {
            ty = Some(x.raw.to_owned());
        } else {
            return None;
        }
    }
    for _ in 0..nones {
        if ty.is_none() {
            ty = Some("none".into());
        } else if img.is_none() {
            img = Some("none".into());
        } else {
            return None;
        }
    }
    Some(vec![
        or_implicit(pos, "outside"),
        or_implicit(img, "none"),
        or_implicit(ty, "disc"),
    ])
}

fn text_decoration(c: &[Comp<'_>]) -> Option<Vec<Slot>> {
    if !plain(c) {
        return None;
    }
    let (mut line, mut thick, mut style, mut color) = (Vec::new(), None, None, None);
    for x in c {
        let g = x.g.as_str();
        if matches!(
            g,
            "underline" | "overline" | "line-through" | "blink" | "none"
        ) && !line.contains(&x.raw)
        {
            line.push(x.raw);
        } else if style.is_none() && matches!(g, "solid" | "double" | "dotted" | "dashed" | "wavy")
        {
            style = Some(x.raw.to_owned());
        } else if thick.is_none() && (matches!(g, "auto" | "from-font") || is_numeric(g)) {
            thick = Some(x.raw.to_owned());
        } else if color.is_none() && is_color(x) {
            color = Some(x.raw.to_owned());
        } else {
            return None;
        }
    }
    if line.len() > 1 && line.iter().any(|l| l.eq_ignore_ascii_case("none")) {
        return None;
    }
    let line = (!line.is_empty()).then(|| line.join(" "));
    Some(vec![
        or_implicit(line, "none"),
        or_implicit(thick, "auto"),
        or_implicit(style, "solid"),
        or_implicit(color, "currentcolor"),
    ])
}

const TIMING_KEYWORDS: &[&str] = &[
    "ease",
    "linear",
    "ease-in",
    "ease-out",
    "ease-in-out",
    "step-start",
    "step-end",
];

fn is_timing(g: &str) -> bool {
    TIMING_KEYWORDS.contains(&g)
        || g.starts_with("cubic-bezier(")
        || g.starts_with("steps(")
        || g.starts_with("linear(")
}

/// Per-item longhand lists → slots (canonicalised per item).
fn item_lists(longhands: &[&str], items: Vec<Vec<Option<String>>>, init: &[&str]) -> Vec<Slot> {
    (0..longhands.len())
        .map(|k| {
            Slot::Done(
                items
                    .iter()
                    .map(|it| match &it[k] {
                        Some(r) => canon(longhands[k], r),
                        None => init[k].to_owned(),
                    })
                    .collect::<Vec<_>>()
                    .join(", "),
            )
        })
        .collect()
}

fn transition(c: &[Comp<'_>]) -> Option<Vec<Slot>> {
    let mut items = Vec::new();
    for item in split_comps(c, ",") {
        if item.is_empty() {
            return None;
        }
        let mut v: Vec<Option<String>> = vec![None; 5];
        for x in item {
            let g = x.g.as_str();
            if is_time(g) {
                if v[1].is_none() {
                    v[1] = Some(x.raw.to_owned());
                } else if v[3].is_none() {
                    v[3] = Some(x.raw.to_owned());
                } else {
                    return None;
                }
            } else if v[2].is_none() && is_timing(g) {
                v[2] = Some(x.raw.to_owned());
            } else if v[4].is_none() && matches!(g, "normal" | "allow-discrete") {
                v[4] = Some(x.raw.to_owned());
            } else if v[0].is_none() && !x.raw.contains('(') {
                v[0] = Some(x.raw.to_owned());
            } else {
                return None;
            }
        }
        items.push(v);
    }
    const L: [&str; 5] = [
        "transition-property",
        "transition-duration",
        "transition-timing-function",
        "transition-delay",
        "transition-behavior",
    ];
    Some(item_lists(
        &L,
        items,
        &["all", "0s", "ease", "0s", "normal"],
    ))
}

const RANGE_NAMES: [&str; 6] = [
    "cover",
    "contain",
    "entry",
    "exit",
    "entry-crossing",
    "exit-crossing",
];

/// `[ <start> <end>? ]#`, each `normal | <length-percentage> | <name>
/// <length-percentage>?`.
fn animation_range(c: &[Comp<'_>]) -> Option<Vec<Slot>> {
    let (mut starts, mut ends) = (Vec::new(), Vec::new());
    for item in split_comps(c, ",") {
        let mut edges: Vec<(Option<&str>, Option<&str>)> = Vec::new();
        for x in item {
            let named = RANGE_NAMES.iter().find(|n| **n == x.g);
            match (named, edges.last_mut()) {
                (Some(n), _) => edges.push((Some(n), None)),
                (None, Some((Some(_), at @ None))) if x.g != "normal" => *at = Some(x.raw),
                (None, _) => edges.push((None, Some(x.raw))),
            }
        }
        let text = |(name, at): (Option<&str>, Option<&str>), initial: &str| match (name, at) {
            (Some(n), Some(at)) if at != initial => format!("{n} {at}"),
            (Some(n), _) => n.to_owned(),
            (None, at) => at.unwrap_or("normal").to_owned(),
        };
        let (start, end) = match edges[..] {
            [s] => (s, s.0.map_or((None, None), |n| (Some(n), None))),
            [s, e] => (s, e),
            _ => return None,
        };
        starts.push(text(start, "0%"));
        ends.push(text(end, "100%"));
    }
    Some(vec![
        Slot::Done(starts.join(", ")),
        Slot::Done(ends.join(", ")),
    ])
}

/// `scroll-timeline` (`[ <name> <axis>? ]#`) and `view-timeline` (with an
/// inset).
fn named_timelines(c: &[Comp<'_>], view: bool) -> Option<Vec<Slot>> {
    let mut lists = [Vec::new(), Vec::new(), Vec::new()];
    for item in split_comps(c, ",") {
        let (name, rest) = item.split_first()?;
        let (mut axis, mut inset) = (None, Vec::new());
        for x in rest {
            if axis.is_none() && matches!(x.g.as_str(), "block" | "inline" | "x" | "y") {
                axis = Some(x.g.clone());
            } else if view && inset.len() < 2 {
                inset.push(x.raw);
            } else {
                return None;
            }
        }
        lists[0].push(name.raw.to_owned());
        lists[1].push(axis.unwrap_or_else(|| "block".into()));
        lists[2].push(if inset.is_empty() {
            "auto".into()
        } else {
            inset.join(" ")
        });
    }
    let n = if view { 3 } else { 2 };
    Some(
        lists[..n]
            .iter()
            .map(|l| Slot::Done(l.join(", ")))
            .collect(),
    )
}

fn animation(c: &[Comp<'_>]) -> Option<Vec<Slot>> {
    let mut items = Vec::new();
    for item in split_comps(c, ",") {
        if item.is_empty() {
            return None;
        }
        // duration, timing, delay, iteration, direction, fill, play, name
        let mut v: Vec<Option<String>> = vec![None; 8];
        for x in item {
            let g = x.g.as_str();
            let set = |v: &mut Vec<Option<String>>, k: usize| {
                if v[k].is_none() {
                    v[k] = Some(x.raw.to_owned());
                    true
                } else {
                    false
                }
            };
            let ok = if is_time(g) {
                set(&mut v, 0) || set(&mut v, 2)
            } else if g == "auto" && v[0].is_none() {
                // (A duration, as this shorthand is serialized.)
                set(&mut v, 0)
            } else if is_timing(g) && v[1].is_none() {
                set(&mut v, 1)
            } else if (g == "infinite" || is_number(g)) && v[3].is_none() {
                set(&mut v, 3)
            } else if matches!(g, "normal" | "reverse" | "alternate" | "alternate-reverse")
                && v[4].is_none()
            {
                set(&mut v, 4)
            } else if matches!(g, "none" | "forwards" | "backwards" | "both") && v[5].is_none() {
                // (`none` is the fill mode before it is a name, as this
                // shorthand is serialized.)
                set(&mut v, 5)
            } else if matches!(g, "running" | "paused") && v[6].is_none() {
                set(&mut v, 6)
            } else if !x.raw.contains('(') {
                set(&mut v, 7)
            } else {
                false
            };
            if !ok {
                return None;
            }
        }
        items.push(v);
    }
    const L: [&str; 8] = [
        "animation-duration",
        "animation-timing-function",
        "animation-delay",
        "animation-iteration-count",
        "animation-direction",
        "animation-fill-mode",
        "animation-play-state",
        "animation-name",
    ];
    let mut out = item_lists(
        &L,
        items,
        &[
            "auto", "ease", "0s", "1", "normal", "none", "running", "none",
        ],
    );
    out.extend([
        Slot::Init("auto"),
        Slot::Init("normal"),
        Slot::Init("normal"),
    ]);
    Some(out)
}

fn white_space(c: &[Comp<'_>]) -> Option<Vec<Slot>> {
    if !plain(c) || c.len() > 2 {
        return None;
    }
    if c.len() == 1 {
        let pair = match c[0].g.as_str() {
            "normal" => Some(("collapse", "wrap")),
            "pre" => Some(("preserve", "nowrap")),
            "pre-wrap" => Some(("preserve", "wrap")),
            "pre-line" => Some(("preserve-breaks", "wrap")),
            "nowrap" => Some(("collapse", "nowrap")),
            "break-spaces" => Some(("break-spaces", "wrap")),
            _ => None,
        };
        if let Some((a, b)) = pair {
            return Some(vec![Slot::Init(a), Slot::Init(b)]);
        }
    }
    let (mut collapse, mut mode) = (None, None);
    for x in c {
        match x.g.as_str() {
            "collapse" | "preserve" | "preserve-breaks" | "preserve-spaces" | "break-spaces"
                if collapse.is_none() =>
            {
                collapse = Some(x.raw.to_owned())
            }
            "wrap" | "nowrap" if mode.is_none() => mode = Some(x.raw.to_owned()),
            _ => return None,
        }
    }
    Some(vec![or_init(collapse, "collapse"), or_init(mode, "wrap")])
}

// ------------------------------------------------------------------- folding

/// The shortest of the 1–4 value forms of a box's sides.
fn collapse4(v: [&str; 4]) -> String {
    let [t, r, b, l] = v;
    if r == l {
        if t == b {
            if t == r {
                t.to_owned()
            } else {
                format!("{t} {r}")
            }
        } else {
            format!("{t} {r} {b}")
        }
    } else {
        format!("{t} {r} {b} {l}")
    }
}

fn pair_text(a: &str, b: &str) -> String {
    if a == b {
        a.to_owned()
    } else {
        format!("{a} {b}")
    }
}

/// Border side components without their initial values (`None` when all
/// are initial).
fn side_text(w: &str, s: &str, c: &str) -> Option<String> {
    let parts: Vec<&str> = [(w, "medium"), (s, "none"), (c, "currentcolor")]
        .into_iter()
        .filter(|(v, init)| v != init)
        .map(|(v, _)| v)
        .collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn fold(sh: &Sh, vals: &[&str]) -> Option<String> {
    let t: Vec<&str> = vals.iter().map(|v| strip(v).0).collect();
    let implicit: Vec<bool> = vals.iter().map(|v| strip(v).1).collect();
    match sh.name {
        "margin" | "padding" | "inset" | "scroll-margin" | "scroll-padding" | "corner-shape"
        | "border-width" | "border-style" | "border-color" => {
            Some(collapse4([t[0], t[1], t[2], t[3]]))
        }
        "margin-block"
        | "margin-inline"
        | "padding-block"
        | "padding-inline"
        | "inset-block"
        | "inset-inline"
        | "corner-top-shape"
        | "corner-right-shape"
        | "corner-bottom-shape"
        | "corner-left-shape"
        | "scroll-margin-block"
        | "scroll-margin-inline"
        | "scroll-padding-block"
        | "scroll-padding-inline"
        | "border-block-width"
        | "border-block-style"
        | "border-block-color"
        | "border-inline-width"
        | "border-inline-style"
        | "border-inline-color"
        | "overflow"
        | "overscroll-behavior"
        | "gap"
        | "place-content"
        | "place-items"
        | "place-self"
        | "contain-intrinsic-size"
        | "border-spacing" => Some(pair_text(t[0], t[1])),
        "border-top"
        | "border-right"
        | "border-bottom"
        | "border-left"
        | "border-block-start"
        | "border-block-end"
        | "border-inline-start"
        | "border-inline-end" => side_text(t[0], t[1], t[2]),
        "-webkit-text-stroke" => {
            let set: Vec<&str> = (0..2).filter(|&i| !implicit[i]).map(|i| t[i]).collect();
            (!set.is_empty()).then(|| set.join(" "))
        }
        "border-block" | "border-inline" => (t[0..3] == t[3..6])
            .then(|| side_text(t[0], t[1], t[2]))
            .flatten(),
        "border" => {
            let same = |r: std::ops::Range<usize>| t[r.clone()].iter().all(|v| *v == t[r.start]);
            if !(same(0..4) && same(4..8) && same(8..12)) {
                return None;
            }
            if t[12..17] != ["none", "100%", "1", "0", "stretch"] {
                return None;
            }
            side_text(t[0], t[4], t[8])
        }
        "column-rule" | "row-rule" => {
            Some(side_text(t[0], t[1], t[2]).unwrap_or_else(|| "medium".into()))
        }
        "outline" => {
            let parts: Vec<&str> = (0..3).filter(|&i| !implicit[i]).map(|i| t[i]).collect();
            Some(if parts.is_empty() {
                "none".into()
            } else {
                parts.join(" ")
            })
        }
        "border-radius" => {
            let (mut h, mut v) = (Vec::new(), Vec::new());
            for c in &t[..4] {
                let radii = split_top(c, ' ');
                let a = *radii.first()?;
                h.push(a);
                v.push(radii.get(1).copied().unwrap_or(a));
            }
            let hs = collapse4([h[0], h[1], h[2], h[3]]);
            let vs = collapse4([v[0], v[1], v[2], v[3]]);
            Some(if hs == vs { hs } else { format!("{hs} / {vs}") })
        }
        "border-image" => {
            let [src, slice, width, outset, repeat] = [t[0], t[1], t[2], t[3], t[4]];
            if slice == "100%" && width == "1" && outset == "0" && repeat == "stretch" {
                return Some(src.to_owned());
            }
            let mut s = String::new();
            if src != "none" {
                s.push_str(src);
                s.push(' ');
            }
            s.push_str(&format!("{slice} / {width} / {outset} {repeat}"));
            Some(s)
        }
        "columns" => {
            if t[2] != "auto" || t[3] != "auto" {
                return None;
            }
            let parts: Vec<&str> = t[..2].iter().copied().filter(|v| *v != "auto").collect();
            Some(if parts.is_empty() {
                "auto".into()
            } else {
                parts.join(" ")
            })
        }
        "background" | "mask" => fold_layers(vals, sh.name == "mask"),
        "background-position" | "mask-position" => {
            let xs = split_top(vals[0], ',');
            let ys = split_top(vals[1], ',');
            if xs.len() != ys.len() {
                return None;
            }
            Some(
                xs.iter()
                    .zip(&ys)
                    .map(|(x, y)| format!("{} {}", strip(x).0, strip(y).0))
                    .collect::<Vec<_>>()
                    .join(", "),
            )
        }
        "font" => fold_font(&t),
        "font-variant" => {
            if t.iter().all(|v| *v == "normal") {
                return Some("normal".into());
            }
            if t[0] == "none" {
                return t[1..].iter().all(|v| *v == "normal").then(|| "none".into());
            }
            Some(
                t.iter()
                    .copied()
                    .filter(|v| *v != "normal")
                    .collect::<Vec<_>>()
                    .join(" "),
            )
        }
        "font-synthesis" => {
            let names = ["weight", "style", "small-caps"].into_iter().zip(&t);
            let on: Vec<&str> = names
                .filter(|(_, v)| **v == "auto")
                .map(|(n, _)| n)
                .collect();
            Some(if on.is_empty() {
                "none".into()
            } else {
                on.join(" ")
            })
        }
        "flex" => Some(format!("{} {} {}", t[0], t[1], t[2])),
        "flex-flow" => Some(match (t[0], t[1]) {
            (d, "nowrap") => d.to_owned(),
            ("row", w) => w.to_owned(),
            (d, w) => format!("{d} {w}"),
        }),
        "grid-row" | "grid-column" => Some(if t[1] == implied_end(t[0]) {
            t[0].to_owned()
        } else {
            format!("{} / {}", t[0], t[1])
        }),
        "grid-area" => {
            let (rs, cs, re, ce) = (t[0], t[1], t[2], t[3]);
            Some(if ce == implied_end(cs) {
                if re == implied_end(rs) {
                    if cs == implied_end(rs) {
                        rs.to_owned()
                    } else {
                        format!("{rs} / {cs}")
                    }
                } else {
                    format!("{rs} / {cs} / {re}")
                }
            } else {
                format!("{rs} / {cs} / {re} / {ce}")
            })
        }
        "grid-template" => fold_template(t[0], t[1], t[2]),
        "grid" => {
            let (flow, ar, ac) = (t[3], t[4], t[5]);
            if flow == "row" && ar == "auto" && ac == "auto" {
                return fold_template(t[0], t[1], t[2]);
            }
            if t[2] != "none" {
                return None;
            }
            let dense = flow.contains("dense");
            if flow.starts_with("column") && t[1] == "none" && ar == "auto" {
                let mut s = format!("{} / auto-flow", t[0]);
                if dense {
                    s.push_str(" dense");
                }
                if ac != "auto" {
                    s.push(' ');
                    s.push_str(ac);
                }
                Some(s)
            } else if matches!(flow, "row" | "dense") && t[0] == "none" && ac == "auto" {
                let mut s = "auto-flow".to_owned();
                if dense {
                    s.push_str(" dense");
                }
                if ar != "auto" {
                    s.push(' ');
                    s.push_str(ar);
                }
                Some(format!("{s} / {}", t[1]))
            } else {
                None
            }
        }
        "list-style" => {
            let parts: Vec<&str> = (0..3).filter(|&i| !implicit[i]).map(|i| t[i]).collect();
            Some(if parts.is_empty() {
                "outside".into()
            } else {
                parts.join(" ")
            })
        }
        "text-decoration" => {
            let parts: Vec<&str> = [(0, "none"), (1, "auto"), (2, "solid"), (3, "currentcolor")]
                .into_iter()
                .filter(|&(i, init)| !implicit[i] && t[i] != init)
                .map(|(i, _)| t[i])
                .collect();
            Some(if parts.is_empty() {
                "none".into()
            } else {
                parts.join(" ")
            })
        }
        "transition" => {
            let lists: Vec<Vec<&str>> = t.iter().map(|v| split_top(v, ',')).collect();
            let n = lists[0].len();
            if lists.iter().any(|l| l.len() != n) {
                return None;
            }
            let items: Vec<String> = (0..n)
                .map(|i| {
                    let p = lists[0][i];
                    let mut parts = Vec::new();
                    if p != "all" {
                        parts.push(p);
                    }
                    if !is_zero_time(lists[1][i]) {
                        parts.push(lists[1][i]);
                    }
                    if lists[2][i] != "ease" {
                        parts.push(lists[2][i]);
                    }
                    if !is_zero_time(lists[3][i]) {
                        parts.push(lists[3][i]);
                    }
                    if lists[4][i] != "normal" {
                        parts.push(lists[4][i]);
                    }
                    if parts.is_empty() {
                        "all".to_owned()
                    } else {
                        parts.join(" ")
                    }
                })
                .collect();
            Some(items.join(", "))
        }
        "animation" => {
            if t[8] != "auto" || t[9] != "normal" || t[10] != "normal" {
                return None;
            }
            let lists: Vec<Vec<&str>> = t[..8].iter().map(|v| split_top(v, ',')).collect();
            let n = lists[0].len();
            if lists.iter().any(|l| l.len() != n) {
                return None;
            }
            Some(
                (0..n)
                    .map(|i| lists.iter().map(|l| l[i]).collect::<Vec<_>>().join(" "))
                    .collect::<Vec<_>>()
                    .join(", "),
            )
        }
        "animation-range" => {
            let (starts, ends) = (split_top(t[0], ','), split_top(t[1], ','));
            let one = |(s, e): (&&str, &&str)| match (*s, *e) {
                (s, "normal") => s.to_owned(),
                (s, e) if s == e && !s.contains(['%', ' ']) => s.to_owned(),
                (s, e) => format!("{s} {e}"),
            };
            (starts.len() == ends.len()).then(|| {
                let list: Vec<String> = starts.iter().zip(&ends).map(one).collect();
                list.join(", ")
            })
        }
        "scroll-timeline" | "view-timeline" => {
            let lists: Vec<Vec<&str>> = t.iter().map(|v| split_top(v, ',')).collect();
            let n = lists[0].len();
            if lists.iter().any(|l| l.len() != n) {
                return None;
            }
            let one = |k: usize| {
                let mut out = lists[0][k].to_owned();
                for (l, initial) in lists[1..].iter().zip(["block", "auto"]) {
                    if l[k] != initial {
                        out = format!("{out} {}", l[k]);
                    }
                }
                out
            };
            Some((0..n).map(one).collect::<Vec<_>>().join(", "))
        }
        "marker" => (t[0] == t[1] && t[1] == t[2]).then(|| t[0].to_owned()),
        "white-space" => match (t[0], t[1]) {
            ("collapse", "wrap") => Some("normal".into()),
            ("preserve", "nowrap") => Some("pre".into()),
            ("preserve", "wrap") => Some("pre-wrap".into()),
            ("preserve-breaks", "wrap") => Some("pre-line".into()),
            ("collapse", "nowrap") => Some("nowrap".into()),
            ("break-spaces", "wrap") => Some("break-spaces".into()),
            _ => None,
        },
        "text-wrap" => Some(match (t[0], t[1]) {
            (m, "auto") => m.to_owned(),
            ("wrap", s) => s.to_owned(),
            (m, s) => format!("{m} {s}"),
        }),
        "container" => Some(if t[1] == "normal" {
            t[0].to_owned()
        } else {
            format!("{} / {}", t[0], t[1])
        }),
        "offset" => {
            let mut s: Vec<&str> = Vec::new();
            if t[0] != "normal" {
                s.push(t[0]);
            }
            if t[1] != "none" {
                s.push(t[1]);
                if t[2] != "0px" {
                    s.push(t[2]);
                }
                if t[3] != "auto" {
                    s.push(t[3]);
                }
            }
            let mut out = if s.is_empty() {
                "normal".to_owned()
            } else {
                s.join(" ")
            };
            if t[4] != "auto" {
                out.push_str(" / ");
                out.push_str(t[4]);
            }
            Some(out)
        }
        "text-emphasis" => Some(if t[1] == "currentcolor" {
            t[0].to_owned()
        } else {
            format!("{} {}", t[0], t[1])
        }),
        _ => None,
    }
}

const STRETCH_PERCENT: &[(&str, &str)] = &[
    ("50%", "ultra-condensed"),
    ("62.5%", "extra-condensed"),
    ("75%", "condensed"),
    ("87.5%", "semi-condensed"),
    ("100%", "normal"),
    ("112.5%", "semi-expanded"),
    ("125%", "expanded"),
    ("150%", "extra-expanded"),
    ("200%", "ultra-expanded"),
];

fn fold_font(t: &[&str]) -> Option<String> {
    for (i, (_, init)) in FONT_RESET.iter().enumerate() {
        if t[8 + i] != *init {
            return None;
        }
    }
    if t[1] != "normal" || t[3..8].iter().any(|v| *v != "normal") {
        return None;
    }
    if !matches!(t[2], "normal" | "small-caps") {
        return None;
    }
    let stretch = if t[15].ends_with('%') {
        STRETCH_PERCENT.iter().find(|(p, _)| *p == t[15])?.1
    } else if t[15] == "normal" || STRETCH.contains(&t[15]) {
        t[15]
    } else {
        return None;
    };
    let mut parts: Vec<&str> = Vec::new();
    for v in [t[0], t[2], t[14], stretch] {
        if v != "normal" {
            parts.push(v);
        }
    }
    let mut s = parts.join(" ");
    if !s.is_empty() {
        s.push(' ');
    }
    s.push_str(t[16]);
    if t[17] != "normal" {
        s.push_str(" / ");
        s.push_str(t[17]);
    }
    s.push(' ');
    s.push_str(t[18]);
    Some(s)
}

fn fold_template(rows: &str, cols: &str, areas: &str) -> Option<String> {
    if areas == "none" {
        return Some(if rows == "none" && cols == "none" {
            "none".into()
        } else {
            format!("{rows} / {cols}")
        });
    }
    let strings = split_top(areas, ' ');
    let tracks = split_top(rows, ' ');
    if tracks.iter().any(|t| t.starts_with("repeat(")) {
        return None;
    }
    let sizes = tracks.iter().filter(|t| !t.starts_with('[')).count();
    if sizes != strings.len() {
        return None;
    }
    let mut out: Vec<String> = Vec::new();
    let mut row = 0;
    let mut i = 0;
    while i < tracks.len() {
        let t = tracks[i];
        if t.starts_with('[') {
            out.push(t.to_owned());
        } else {
            out.push(strings[row].to_owned());
            if t != "auto" {
                out.push(t.to_owned());
            }
            row += 1;
        }
        i += 1;
    }
    let mut s = out.join(" ");
    if cols != "none" {
        s.push_str(" / ");
        s.push_str(cols);
    }
    Some(s)
}

/// `background` / `mask` from their layer lists.
fn fold_layers(vals: &[&str], mask: bool) -> Option<String> {
    let lists: Vec<Vec<&str>> = vals.iter().map(|v| split_top(v, ',')).collect();
    let n = lists[0].len().max(1);
    let count = if mask { 9 } else { 8 };
    for l in &lists[..count] {
        // A single implicit value covers every layer.
        if l.len() != n && !(l.len() == 1 && l[0].starts_with(IMPLICIT)) {
            return None;
        }
    }
    let get = |k: usize, i: usize| -> (&str, bool) {
        let l = &lists[k];
        strip(if l.len() == 1 { l[0] } else { l[i] })
    };
    let mut layers_out = Vec::new();
    for i in 0..n {
        let mut parts: Vec<String> = Vec::new();
        let (img, ii) = get(0, i);
        if !ii {
            parts.push(img.to_owned());
        }
        let ((x, xi), (y, yi), (size, si)) = (get(1, i), get(2, i), get(3, i));
        if !xi || !yi || !si {
            let mut p = format!("{x} {y}");
            if !si {
                p.push_str(" / ");
                p.push_str(size);
            }
            parts.push(p);
        }
        for k in 4..count {
            let (v, imp) = get(k, i);
            // One box names both the origin and the clip.
            let clip = if mask { 6 } else { 7 };
            if k == clip && !get(clip - 1, i).1 && get(clip - 1, i).0 == v {
                continue;
            }
            if !imp {
                parts.push(v.to_owned());
            }
        }
        if !mask && i + 1 == n {
            let (c, ci) = strip(vals[8]);
            if !ci && c != "transparent" {
                parts.push(c.to_owned());
            }
        }
        layers_out.push(if parts.is_empty() {
            "none".to_owned()
        } else {
            parts.join(" ")
        });
    }
    Some(layers_out.join(", "))
}
