//! Properties Lumen accepts without modelling them (`touch-action`,
//! `font-feature-settings`, …): their grammar decides whether a declaration
//! is valid (`CSS.supports`, `el.style`, `@supports`), and their computed
//! value is kept as text for `getComputedStyle()`
//! ([`lumen_common::style::PropertyText`]).
//!
//! Left out on purpose, so that pages take their own fallback: properties
//! whose support switches a page to a rendering path Lumen lacks
//! (`margin-trim`).
//!
//! Grammars are written in the CSS value definition syntax and compiled on
//! first use.

use std::collections::HashMap;
use std::sync::LazyLock;

use cssparser::Parser;

use crate::cssom_value::canon_generic;
use crate::properties::ValueCtx;
use crate::values::{LP, parse_color, parse_length};

/// An unmodelled property.
pub(crate) struct Other {
    pub name: &'static str,
    pub inherited: bool,
    grammar: &'static str,
}

impl Other {
    /// Whether its values have numbers that animations go through.
    pub fn has_numbers(&self) -> bool {
        let discrete = ["animation-", "transition-", "timeline-", "view-transition-"];
        !discrete.iter().any(|p| self.name.starts_with(p))
            && !matches!(
                self.name,
                "will-change" | "font-feature-settings" | "zoom" | "contain-intrinsic-size"
            )
            && ["<length", "<number", "<percentage", "<color", "<integer"]
                .iter()
                .any(|t| self.grammar.contains(t))
    }
}

const fn own(name: &'static str, grammar: &'static str) -> Other {
    Other {
        name,
        inherited: false,
        grammar,
    }
}

const fn inh(name: &'static str, grammar: &'static str) -> Other {
    Other {
        name,
        inherited: true,
        grammar,
    }
}

const RANGE_EDGES: &str = "[ normal | <length-percentage> | \
     [ cover | contain | entry | exit | entry-crossing | exit-crossing ] <length-percentage>? ]#";
const BOXES: &str = "[ border-box | padding-box | content-box ]#";
const MASK_BOXES: &str =
    "[ border-box | padding-box | content-box | fill-box | stroke-box | view-box ]#";
const SCROLL_PADDING: &str = "auto | <length-percentage[0]>";
const INTRINSIC: &str = "none | auto none | auto? <length[0]>";
const ALPHA: &str = "<number> | <percentage>";
const CORNER: &str = "round | scoop | bevel | notch | square | squircle | <superellipse()>";
const RADIUS: &str = "auto | <length-percentage[0]>";

/// Sorted by name.
pub(crate) const OTHERS: &[Other] = &[
    own(
        "-webkit-box-align",
        "stretch | start | end | center | baseline",
    ),
    inh("-webkit-box-direction", "normal | reverse"),
    own("-webkit-box-flex", "<number>"),
    own("-webkit-box-ordinal-group", "<integer[1]>"),
    own("-webkit-box-pack", "start | end | center | justify"),
    inh(
        "-webkit-font-smoothing",
        "auto | none | antialiased | subpixel-antialiased",
    ),
    own(
        "-webkit-mask-composite",
        "[ clear | copy | source-over | source-in | source-out | source-atop | \
         destination-over | destination-in | destination-out | destination-atop | xor | \
         plus-lighter ]#",
    ),
    inh("-webkit-tap-highlight-color", "<color>"),
    inh("-webkit-text-stroke-color", "<color>"),
    inh(
        "-webkit-text-stroke-width",
        "thin | medium | thick | <length[0]>",
    ),
    own("-webkit-user-drag", "auto | none | element"),
    inh(
        "-webkit-user-modify",
        "read-only | read-write | read-write-plaintext-only",
    ),
    own(
        "alignment-baseline",
        "auto | baseline | before-edge | text-before-edge | middle | central | after-edge | \
         text-after-edge | ideographic | alphabetic | hanging | mathematical",
    ),
    own("anchor-scope", "none | all | <dashed-ident>#"),
    own("animation-composition", "[ replace | add | accumulate ]#"),
    own("animation-play-state", "[ running | paused ]#"),
    own("animation-range-end", RANGE_EDGES),
    own("animation-range-start", RANGE_EDGES),
    own(
        "animation-timeline",
        "[ auto | none | <dashed-ident> | <timeline()> ]#",
    ),
    own("app-region", "none | drag | no-drag"),
    own("background-attachment", "[ scroll | fixed | local ]#"),
    own(
        "background-blend-mode",
        "[ normal | multiply | screen | overlay | darken | lighten | color-dodge | color-burn | \
         hard-light | soft-light | difference | exclusion | hue | saturation | color | \
         luminosity ]#",
    ),
    own("background-origin", BOXES),
    own(
        "baseline-shift",
        "baseline | sub | super | <length-percentage>",
    ),
    own("baseline-source", "auto | first | last"),
    own("box-decoration-break", "slice | clone"),
    inh("caret-animation", "auto | manual"),
    inh("caret-shape", "auto | bar | block | underscore"),
    inh("clip-rule", "nonzero | evenodd"),
    inh("color-interpolation", "auto | srgb | linearrgb"),
    inh("color-interpolation-filters", "auto | srgb | linearrgb"),
    own("column-height", "auto | <length[0]>"),
    own("column-wrap", "auto | nowrap | wrap"),
    own("contain-intrinsic-block-size", INTRINSIC),
    own("contain-intrinsic-height", INTRINSIC),
    own("contain-intrinsic-inline-size", INTRINSIC),
    own("contain-intrinsic-width", INTRINSIC),
    own("content-visibility", "visible | auto | hidden"),
    own("corner-bottom-left-shape", CORNER),
    own("corner-bottom-right-shape", CORNER),
    own("corner-top-left-shape", CORNER),
    own("corner-top-right-shape", CORNER),
    own("cx", "<length-percentage>"),
    own("cy", "<length-percentage>"),
    own("d", "none | <path()>"),
    inh(
        "dominant-baseline",
        "auto | alphabetic | middle | central | text-before-edge | text-after-edge | \
         ideographic | hanging | mathematical | use-script | no-change | reset-size",
    ),
    inh("dynamic-range-limit", "standard | no-limit | constrained"),
    inh("empty-cells", "show | hide"),
    own("field-sizing", "fixed | content"),
    inh("fill-opacity", ALPHA),
    inh("fill-rule", "nonzero | evenodd"),
    own("flood-color", "<color>"),
    own("flood-opacity", ALPHA),
    inh(
        "font-feature-settings",
        "normal | [ <string> [ <integer[0]> | on | off ]? ]#",
    ),
    inh("font-kerning", "auto | normal | none"),
    inh("font-language-override", "normal | <string>"),
    inh("font-optical-sizing", "auto | none"),
    inh("font-palette", "normal | light | dark | <dashed-ident>"),
    inh(
        "font-size-adjust",
        "none | [ ex-height | cap-height | ch-width | ic-width | ic-height ]? \
         [ from-font | <number[0]> ]",
    ),
    inh(
        "font-stretch",
        "normal | ultra-condensed | extra-condensed | condensed | semi-condensed | \
         semi-expanded | expanded | extra-expanded | ultra-expanded | <percentage[0]>",
    ),
    inh("font-synthesis-small-caps", "auto | none"),
    inh("font-synthesis-style", "auto | none"),
    inh("font-synthesis-weight", "auto | none"),
    inh(
        "font-variant-alternates",
        "normal | [ historical-forms || <stylistic()> || <styleset()> || <character-variant()> || \
         <swash()> || <ornaments()> || <annotation()> ]",
    ),
    inh(
        "font-variant-caps",
        "normal | small-caps | all-small-caps | petite-caps | all-petite-caps | unicase | \
         titling-caps",
    ),
    inh(
        "font-variant-east-asian",
        "normal | [ [ jis78 | jis83 | jis90 | jis04 | simplified | traditional ] || \
         [ full-width | proportional-width ] || ruby ]",
    ),
    inh("font-variant-emoji", "normal | text | emoji | unicode"),
    inh(
        "font-variant-ligatures",
        "normal | none | [ [ common-ligatures | no-common-ligatures ] || \
         [ discretionary-ligatures | no-discretionary-ligatures ] || \
         [ historical-ligatures | no-historical-ligatures ] || [ contextual | no-contextual ] ]",
    ),
    inh(
        "font-variant-numeric",
        "normal | [ [ lining-nums | oldstyle-nums ] || [ proportional-nums | tabular-nums ] || \
         [ diagonal-fractions | stacked-fractions ] || ordinal || slashed-zero ]",
    ),
    inh("font-variant-position", "normal | sub | super"),
    inh("font-variation-settings", "normal | [ <string> <number> ]#"),
    inh("forced-color-adjust", "auto | none | preserve-parent-color"),
    inh("hyphenate-character", "auto | <string>"),
    inh("hyphenate-limit-chars", "[ auto | <integer[1]> ]{1,3}"),
    inh("hyphens", "none | manual | auto"),
    inh("image-orientation", "from-image | none"),
    inh(
        "image-rendering",
        "auto | pixelated | crisp-edges | -webkit-optimize-contrast",
    ),
    own(
        "initial-letter",
        "normal | [ <number[1]> <integer[1]> ] | [ <number[1]> && [ drop | raise ]? ]",
    ),
    inh("interactivity", "auto | inert"),
    inh("interpolate-size", "numeric-only | allow-keywords"),
    own("lighting-color", "<color>"),
    inh("line-break", "auto | loose | normal | strict | anywhere"),
    inh("list-style-image", "none | <image>"),
    inh("marker-end", "none | <url>"),
    inh("marker-mid", "none | <url>"),
    inh("marker-start", "none | <url>"),
    own(
        "mask-clip",
        "[ border-box | padding-box | content-box | fill-box | stroke-box | view-box | \
         no-clip ]#",
    ),
    own(
        "mask-composite",
        "[ add | subtract | intersect | exclude ]#",
    ),
    own("mask-mode", "[ alpha | luminance | match-source ]#"),
    own("mask-origin", MASK_BOXES),
    own("mask-type", "luminance | alpha"),
    inh("math-depth", "<integer>"),
    inh("math-shift", "normal | compact"),
    inh("math-style", "normal | compact"),
    own("object-view-box", "none | <basic-shape>"),
    own("offset-anchor", "auto | <position>"),
    own("offset-distance", "<length-percentage>"),
    own(
        "offset-path",
        "none | <url> | <ray()> || [ border-box | padding-box | content-box ] | \
         <path()> | <basic-shape>",
    ),
    own("offset-position", "auto | normal | <position>"),
    own("offset-rotate", "[ auto | reverse ] || <angle>"),
    inh("orphans", "<integer[1]>"),
    own("overflow-anchor", "auto | none"),
    own(
        "overflow-clip-margin",
        "[ border-box | padding-box | content-box ] || <length[0]>",
    ),
    own("overlay", "none | auto"),
    own("page", "auto | <custom-ident>"),
    inh("paint-order", "normal | [ fill || stroke || markers ]"),
    own("perspective", "none | <length[0]>"),
    own("perspective-origin", "<position>"),
    own(
        "position-visibility",
        "always | anchors-visible | anchor-visible | no-overflow",
    ),
    inh("quotes", "auto | none | [ <string> <string> ]+"),
    own("r", "<length-percentage[0]>"),
    own(
        "reading-flow",
        "normal | source-order | flex-visual | flex-flow | grid-rows | grid-columns | grid-order",
    ),
    own("reading-order", "<integer>"),
    own(
        "resize",
        "none | both | horizontal | vertical | block | inline",
    ),
    own("row-rule-color", "<color>"),
    own(
        "row-rule-style",
        "none | hidden | dotted | dashed | solid | double | groove | ridge | inset | outset",
    ),
    own("row-rule-width", "thin | medium | thick | <length[0]>"),
    inh(
        "ruby-align",
        "space-around | start | center | space-between",
    ),
    inh("ruby-position", "over | under"),
    own("rx", RADIUS),
    own("ry", RADIUS),
    own("scroll-behavior", "auto | smooth"),
    own("scroll-margin-block-end", "<length>"),
    own("scroll-margin-block-start", "<length>"),
    own("scroll-margin-bottom", "<length>"),
    own("scroll-margin-inline-end", "<length>"),
    own("scroll-margin-inline-start", "<length>"),
    own("scroll-margin-left", "<length>"),
    own("scroll-margin-right", "<length>"),
    own("scroll-margin-top", "<length>"),
    own(
        "scroll-marker-group",
        "none | [ before | after ] || [ links | tabs ]",
    ),
    own("scroll-padding-block-end", SCROLL_PADDING),
    own("scroll-padding-block-start", SCROLL_PADDING),
    own("scroll-padding-bottom", SCROLL_PADDING),
    own("scroll-padding-inline-end", SCROLL_PADDING),
    own("scroll-padding-inline-start", SCROLL_PADDING),
    own("scroll-padding-left", SCROLL_PADDING),
    own("scroll-padding-right", SCROLL_PADDING),
    own("scroll-padding-top", SCROLL_PADDING),
    own("scroll-snap-align", "[ none | start | end | center ]{1,2}"),
    own("scroll-snap-stop", "normal | always"),
    own(
        "scroll-snap-type",
        "none | [ x | y | block | inline | both ] [ mandatory | proximity ]?",
    ),
    own("scroll-timeline-axis", "[ block | inline | x | y ]#"),
    own("scroll-timeline-name", "none | <dashed-ident>#"),
    inh("scrollbar-color", "auto | <color>{2}"),
    own("scrollbar-gutter", "auto | stable && both-edges?"),
    own("shape-image-threshold", ALPHA),
    own("shape-margin", "<length-percentage[0]>"),
    own(
        "shape-outside",
        "none | <image> | \
         <basic-shape> || [ margin-box | border-box | padding-box | content-box ]",
    ),
    inh(
        "shape-rendering",
        "auto | optimizespeed | crispedges | geometricprecision",
    ),
    inh(
        "speak",
        "none | normal | spell-out | digits | literal-punctuation | no-punctuation",
    ),
    own("stop-color", "<color>"),
    own("stop-opacity", ALPHA),
    inh(
        "stroke-dasharray",
        "none | [ [ <length-percentage[0]> | <number[0]> ]+ ]#",
    ),
    inh("stroke-dashoffset", "<length-percentage> | <number>"),
    inh("stroke-linecap", "butt | round | square"),
    inh("stroke-linejoin", "miter | round | bevel"),
    inh("stroke-miterlimit", "<number[0]>"),
    inh("stroke-opacity", ALPHA),
    inh("tab-size", "<number[0]> | <length[0]>"),
    inh(
        "text-align-last",
        "auto | start | end | left | right | center | justify",
    ),
    inh("text-anchor", "start | middle | end"),
    inh("text-autospace", "normal | no-autospace"),
    inh("text-combine-upright", "none | all"),
    own("text-decoration-inset", "auto | <length>{1,2}"),
    inh("text-emphasis-color", "<color>"),
    inh(
        "text-emphasis-position",
        "[ over | under ] && [ right | left ]?",
    ),
    inh(
        "text-emphasis-style",
        "none | <string> | [ filled | open ] || \
         [ dot | circle | double-circle | triangle | sesame ]",
    ),
    inh("text-justify", "auto | none | inter-word | inter-character"),
    inh("text-orientation", "mixed | upright | sideways"),
    inh(
        "text-rendering",
        "auto | optimizespeed | optimizelegibility | geometricprecision",
    ),
    inh("text-size-adjust", "auto | none | <percentage[0]>"),
    inh(
        "text-spacing-trim",
        "normal | trim-start | space-all | space-first",
    ),
    own("timeline-scope", "none | <dashed-ident>#"),
    own(
        "touch-action",
        "auto | none | manipulation | [ [ pan-x | pan-left | pan-right ] || \
         [ pan-y | pan-up | pan-down ] || pinch-zoom ]",
    ),
    own(
        "transform-box",
        "content-box | border-box | fill-box | stroke-box | view-box",
    ),
    own("transform-style", "flat | preserve-3d"),
    own("transition-behavior", "[ normal | allow-discrete ]#"),
    own("vector-effect", "none | non-scaling-stroke"),
    own("view-timeline-axis", "[ block | inline | x | y ]#"),
    own(
        "view-timeline-inset",
        "[ [ auto | <length-percentage> ]{1,2} ]#",
    ),
    own("view-timeline-name", "none | <dashed-ident>#"),
    own("view-transition-class", "none | <custom-ident>+"),
    own(
        "view-transition-group",
        "normal | nearest | contain | <custom-ident>",
    ),
    own(
        "view-transition-name",
        "none | match-element | <custom-ident>",
    ),
    own("view-transition-scope", "none | all"),
    inh("widows", "<integer[1]>"),
    own("x", "<length-percentage>"),
    own("y", "<length-percentage>"),
    own("zoom", "normal | <number[0]> | <percentage[0]>"),
];

/// Index of `name` in [`OTHERS`].
pub(crate) fn find(name: &str) -> Option<u8> {
    OTHERS
        .binary_search_by(|o| o.name.cmp(name))
        .ok()
        .map(|i| i as u8)
}

/// Whether `text` matches the grammar of `OTHERS[i]`.
pub(crate) fn valid(i: u8, text: &str) -> bool {
    static COMPILED: LazyLock<Vec<std::sync::OnceLock<Node>>> =
        LazyLock::new(|| OTHERS.iter().map(|_| Default::default()).collect());
    let i = usize::from(i);
    let node = COMPILED[i].get_or_init(|| compile(OTHERS[i].grammar));
    let parts = split(text);
    !parts.is_empty() && node.ends(&parts, 0).contains(&parts.len())
}

/// The components of a value: tokens and whole functions, `,` and `/`
/// apart.
pub(crate) fn split(text: &str) -> Vec<&str> {
    let mut p = Parser::new(text);
    let mut out = Vec::new();
    loop {
        let start = {
            p.skip_whitespace();
            p.position()
        };
        let Ok(t) = p.next().cloned() else { break };
        if matches!(
            t,
            cssparser::Token::Function(_)
                | cssparser::Token::ParenthesisBlock
                | cssparser::Token::SquareBracketBlock
                | cssparser::Token::CurlyBracketBlock
        ) {
            let _ = p.parse_nested_block(|p| -> crate::values::PResult<()> {
                while p.next().is_ok() {}
                Ok(())
            });
        }
        out.push(p.slice_from(start));
    }
    out
}

/// A compiled value definition.
#[derive(Debug)]
enum Node {
    /// A keyword, `,` or `/`.
    Word(&'static str),
    /// `<type>`, with the lowest accepted number.
    Type(&'static str, Option<f64>),
    Seq(Vec<Node>),
    /// `&&`: all, in any order.
    All(Vec<Node>),
    /// `||`: one or more, in any order.
    Some(Vec<Node>),
    One(Vec<Node>),
    /// `?`, `+`, `*`, `{a,b}`; `#` separates the items by commas.
    Repeat(Box<Node>, usize, usize, bool),
}

/// Combinators, loosest first.
fn compile(src: &'static str) -> Node {
    let words: Vec<&'static str> = src.split_ascii_whitespace().collect();
    let mut at = 0;
    let node = alternatives(&words, &mut at);
    debug_assert_eq!(at, words.len(), "{src}");
    node
}

fn level(
    words: &[&'static str],
    at: &mut usize,
    op: &str,
    next: fn(&[&'static str], &mut usize) -> Node,
    make: fn(Vec<Node>) -> Node,
) -> Node {
    let mut items = vec![next(words, at)];
    while words.get(*at) == Some(&op) {
        *at += 1;
        items.push(next(words, at));
    }
    if items.len() == 1 {
        items.swap_remove(0)
    } else {
        make(items)
    }
}

fn alternatives(words: &[&'static str], at: &mut usize) -> Node {
    level(words, at, "|", any_of, Node::One)
}

fn any_of(words: &[&'static str], at: &mut usize) -> Node {
    level(words, at, "||", all_of, Node::Some)
}

fn all_of(words: &[&'static str], at: &mut usize) -> Node {
    level(words, at, "&&", sequence, Node::All)
}

fn sequence(words: &[&'static str], at: &mut usize) -> Node {
    let mut items = Vec::new();
    while let Some(&w) = words.get(*at) {
        if matches!(w, "|" | "||" | "&&") || w.starts_with(']') {
            break;
        }
        *at += 1;
        if w == "[" {
            let inner = alternatives(words, at);
            let suffix = words[*at].strip_prefix(']').expect("closing bracket");
            *at += 1;
            items.push(repeated(inner, suffix));
        } else if let Some(t) = w.strip_prefix('<') {
            let (name, suffix) = t.split_once('>').expect("closing angle bracket");
            let (name, min) = match name.split_once('[') {
                Some((n, m)) => (n, m.trim_end_matches(']').parse().ok()),
                None => (name, None),
            };
            items.push(repeated(Node::Type(name, min), suffix));
        } else {
            let end = w.find(['?', '+', '*', '#', '{']).unwrap_or(w.len());
            items.push(repeated(Node::Word(&w[..end]), &w[end..]));
        }
    }
    if items.len() == 1 {
        items.swap_remove(0)
    } else {
        Node::Seq(items)
    }
}

fn repeated(node: Node, suffix: &str) -> Node {
    let (lo, hi, commas) = match suffix {
        "" => return node,
        "?" => (0, 1, false),
        "+" => (1, usize::MAX, false),
        "*" => (0, usize::MAX, false),
        "#" => (1, usize::MAX, true),
        s => {
            let range = s.trim_start_matches('{').trim_end_matches('}');
            let (a, b) = range.split_once(',').unwrap_or((range, range));
            (
                a.parse().expect("repeat count"),
                b.parse().expect("repeat count"),
                false,
            )
        }
    };
    Node::Repeat(Box::new(node), lo, hi, commas)
}

impl Node {
    /// Every position a match starting at `at` can end at.
    fn ends(&self, parts: &[&str], at: usize) -> Vec<usize> {
        match self {
            Node::Word(w) => match parts.get(at) {
                Some(p) if p.eq_ignore_ascii_case(w) => vec![at + 1],
                _ => Vec::new(),
            },
            Node::Type(name, min) => type_ends(name, *min, parts, at),
            Node::Seq(items) => {
                let mut ends = vec![at];
                for n in items {
                    let mut next: Vec<usize> =
                        ends.iter().flat_map(|&e| n.ends(parts, e)).collect();
                    next.sort_unstable();
                    next.dedup();
                    ends = next;
                }
                ends
            }
            Node::One(items) => items.iter().flat_map(|n| n.ends(parts, at)).collect(),
            Node::All(items) | Node::Some(items) => {
                let need_all = matches!(self, Node::All(_));
                let mut out = Vec::new();
                any_order(items, need_all, parts, at, 0, &mut out);
                out
            }
            Node::Repeat(n, lo, hi, commas) => {
                let mut out = Vec::new();
                let mut ends = vec![at];
                let mut count = 0;
                loop {
                    if count >= *lo {
                        out.extend_from_slice(&ends);
                    }
                    if count == *hi {
                        break;
                    }
                    let mut next: Vec<usize> = Vec::new();
                    for &e in &ends {
                        let from = if *commas && count > 0 {
                            if parts.get(e) != Some(&",") {
                                continue;
                            }
                            e + 1
                        } else {
                            e
                        };
                        next.extend(n.ends(parts, from).into_iter().filter(|&x| x > e));
                    }
                    if next.is_empty() {
                        break;
                    }
                    next.sort_unstable();
                    next.dedup();
                    ends = next;
                    count += 1;
                }
                out
            }
        }
    }
}

fn any_order(
    items: &[Node],
    need_all: bool,
    parts: &[&str],
    at: usize,
    used: u32,
    out: &mut Vec<usize>,
) {
    let complete = used.count_ones() as usize == items.len();
    if complete || (!need_all && used != 0) {
        out.push(at);
    }
    for (i, n) in items.iter().enumerate() {
        if used & (1 << i) != 0 {
            continue;
        }
        for e in n.ends(parts, at) {
            any_order(items, need_all, parts, e, used | (1 << i), out);
        }
    }
}

/// The curvature in `superellipse(<number> | infinity | -infinity)`, or of
/// a corner shape's name.
pub(crate) fn corner_curvature(part: &str) -> Option<f64> {
    let part = part.to_ascii_lowercase();
    let inner = part
        .strip_prefix("superellipse(")
        .and_then(|p| p.strip_suffix(')'));
    Some(match inner.map(str::trim) {
        Some("infinity") => f64::INFINITY,
        Some("-infinity") => f64::NEG_INFINITY,
        Some(k) => {
            let spec = length_of(k).is_none().then(|| k.parse::<f64>().ok());
            spec.flatten().or_else(|| k.parse().ok())?
        }
        None => match &*part {
            "round" => 1.0,
            "scoop" => -1.0,
            "bevel" => 0.0,
            "notch" => f64::NEG_INFINITY,
            "square" => f64::INFINITY,
            "squircle" => 2.0,
            _ => return None,
        },
    })
}

pub(crate) fn is_ident(p: &str) -> bool {
    let mut i = Parser::new(p);
    i.expect_ident().is_ok() && i.is_exhausted()
}

/// Whether the components `parts` are one value of the `<syntax>` type
/// `name`.
pub(crate) fn is_type(name: &str, parts: &[&str]) -> bool {
    let unit = |known: &[&str]| {
        let [part] = parts else { return false };
        let n = part.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        n.parse::<f64>().is_ok() && known.contains(&part[n.len()..].to_ascii_lowercase().as_str())
    };
    match name {
        "time" => unit(&["s", "ms"]),
        "resolution" => unit(&["dppx", "x", "dpi", "dpcm"]),
        "transform-function" => parts.len() == 1 && is_transform_list(parts[0]),
        "angle" | "color" | "custom-ident" | "dashed-ident" | "image" | "integer" | "length"
        | "length-percentage" | "number" | "percentage" | "string" | "url" | "position" => {
            type_ends(name, None, parts, 0).contains(&parts.len())
        }
        _ => false,
    }
}

/// Whether `text` is a list of transform functions.
pub(crate) fn is_transform_list(text: &str) -> bool {
    !text.eq_ignore_ascii_case("none")
        && crate::media::declaration_valid("transform", text) == Some(true)
}

fn type_ends(name: &str, min: Option<f64>, parts: &[&str], at: usize) -> Vec<usize> {
    let Some(&part) = parts.get(at) else {
        return Vec::new();
    };
    let one = |ok: bool| if ok { vec![at + 1] } else { Vec::new() };
    let math = part.ends_with(')') && crate::cssom_value::is_numeric(&canon_generic(part));
    let number = || {
        part.parse::<f64>()
            .ok()
            .filter(|v| min.is_none_or(|m| *v >= m))
    };
    let length = |percent: bool| {
        let mut i = Parser::new(part);
        let opts = crate::values::LenOpts {
            percent,
            negative: min.is_none(),
        };
        parse_length(&mut i, opts).is_ok() && i.is_exhausted()
    };
    match name {
        "number" => one(number().is_some() || math),
        "integer" => one(number().is_some_and(|v| v.fract() == 0.0 && !part.contains('.')) || math),
        "percentage" => one(part
            .strip_suffix('%')
            .and_then(|n| n.parse::<f64>().ok())
            .is_some_and(|v| min.is_none_or(|m| v >= m))
            || (math && part.contains('%'))),
        "length" => one(length(false)),
        "length-percentage" => one(length(true)),
        "angle" => {
            let mut i = Parser::new(part);
            one(crate::values::parse_angle(&mut i).is_ok() && i.is_exhausted())
        }
        "string" => one(part.starts_with(['"', '\''])),
        "color" => {
            let mut i = Parser::new(part);
            one(parse_color(&mut i).is_ok() && i.is_exhausted())
        }
        "url" => {
            let mut i = Parser::new(part);
            one(i.expect_url().is_ok() && i.is_exhausted())
        }
        "image" => {
            let mut i = Parser::new(part);
            let ctx = ValueCtx { base: None };
            one(!part.eq_ignore_ascii_case("none")
                && crate::layers::background_image(&mut i, &ctx).is_ok()
                && i.is_exhausted())
        }
        "basic-shape" => one(crate::properties::is_basic_shape(part)),
        "timeline()" => one(part.ends_with(')')
            && lumen_common::timeline::Timeline::parse(&part.to_ascii_lowercase()).is_some()),
        "superellipse()" => one(corner_curvature(part).is_some()),
        "path()" => one(crate::properties::is_basic_shape(part)
            && part
                .get(..5)
                .is_some_and(|p| p.eq_ignore_ascii_case("path("))),
        "ray()" => one(part
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case("ray("))),
        "stylistic()"
        | "styleset()"
        | "character-variant()"
        | "swash()"
        | "ornaments()"
        | "annotation()" => {
            let kind = &name[..name.len() - 1];
            let names = part
                .get(..kind.len())
                .filter(|p| p.eq_ignore_ascii_case(kind))
                .and_then(|_| part[kind.len()..].strip_suffix(')'));
            let several = matches!(kind, "styleset(" | "character-variant(");
            one(names.is_some_and(|names| {
                names.split(',').all(|n| is_ident(n.trim())) && (several || !names.contains(','))
            }))
        }
        "dashed-ident" => one(part.len() > 2 && part.starts_with("--") && is_ident(part)),
        "custom-ident" => one(is_ident(part)
            && !matches!(
                part.to_ascii_lowercase().as_str(),
                "auto" | "none" | "default" | "initial" | "inherit" | "unset" | "revert"
            )),
        "position" => (1..=4)
            .filter(|n| at + n <= parts.len())
            .filter(|n| {
                let text = parts[at..at + n].join(" ");
                let mut i = Parser::new(&text);
                crate::layers::position(&mut i).is_ok() && i.is_exhausted()
            })
            .map(|n| at + n)
            .collect(),
        other => unreachable!("grammar type <{other}>"),
    }
}

/// The computed form of canonical `text`: lengths in px, colors as
/// `rgb()`, relative URLs absolute.
pub(crate) fn computed(
    text: &str,
    px: &dyn Fn(&str) -> Option<String>,
    color: &dyn Fn(&str) -> Option<String>,
    ctx: &ValueCtx<'_>,
) -> String {
    let mut out = String::with_capacity(text.len());
    for part in split(text) {
        if !out.is_empty() && part != "," {
            out.push(' ');
        }
        let first = part.as_bytes()[0];
        let numeric = first.is_ascii_digit() || matches!(first, b'-' | b'.' | b'+');
        if is_image_fn(part) {
            out.push_str(&image(part, color, ctx));
            continue;
        }
        let done = if numeric || part.ends_with(')') {
            px(part)
        } else {
            None
        };
        match done.or_else(|| color(part)).or_else(|| url(part, ctx)) {
            Some(t) => out.push_str(&t),
            None => out.push_str(part),
        }
    }
    out
}

fn is_image_fn(part: &str) -> bool {
    let name = part.split('(').next().unwrap_or_default();
    part.ends_with(')')
        && (name.ends_with("-gradient") || matches!(name, "image-set" | "-webkit-image-set"))
}

/// A canonical gradient or `image-set()` with computed colors, absolute
/// URLs and resolutions in `dppx`.
fn image(part: &str, color: &dyn Fn(&str) -> Option<String>, ctx: &ValueCtx<'_>) -> String {
    let Some((name, args)) = part.strip_suffix(')').and_then(|p| p.split_once('(')) else {
        return part.to_owned();
    };
    let word = |w: &str| {
        if is_image_fn(w) {
            return image(w, color, ctx);
        }
        let resolution = w.strip_suffix('x').filter(|n| n.parse::<f64>().is_ok());
        match resolution {
            Some(n) if name.ends_with("image-set") => format!("{n}dppx"),
            _ => color(w)
                .or_else(|| url(w, ctx))
                .unwrap_or_else(|| w.to_owned()),
        }
    };
    let args: Vec<String> = crate::cssom_value::split_top(args, ',')
        .into_iter()
        .map(|a| {
            let words = crate::cssom_value::split_top(a, ' ');
            words.into_iter().map(word).collect::<Vec<_>>().join(" ")
        })
        .collect();
    format!("{name}({})", args.join(", "))
}

/// The computed text of a color that needs no element.
pub(crate) fn fixed_color(part: &str) -> Option<String> {
    use crate::values::ColorSpec;
    let mut i = Parser::new(part);
    match parse_color(&mut i).ok()? {
        ColorSpec::Rgba(c) if i.is_exhausted() => Some(crate::cssom_value::rgb_text(
            f64::from(c.r),
            f64::from(c.g),
            f64::from(c.b),
            f64::from(c.a) / 255.0,
        )),
        _ => None,
    }
}

/// `url(…)` as `getComputedStyle()` prints it: absolute, but a fragment
/// alone stays as written.
pub(crate) fn url(part: &str, ctx: &ValueCtx<'_>) -> Option<String> {
    let mut i = Parser::new(part);
    let u = i.expect_url().ok()?;
    if u.is_empty() {
        return Some("url(\"\")".into());
    }
    if u.starts_with('#') {
        return None;
    }
    Some(format!("url(\"{}\")", ctx.resolve(&u)?))
}

/// [`parse_length`] of a whole component.
pub(crate) fn length_of(part: &str) -> Option<crate::values::LenSpec> {
    let mut i = Parser::new(part);
    let l = parse_length(&mut i, LP).ok()?;
    i.is_exhausted().then_some(l)
}

/// Names of every unmodelled property by shorthand reset: the longhands
/// `shorthand` resets that Lumen does not model.
pub(crate) fn reset_by(shorthand: &str) -> &'static [u8] {
    static MAP: LazyLock<HashMap<&'static str, Vec<u8>>> = LazyLock::new(|| {
        [
            "font",
            "background",
            "mask",
            "animation",
            "transition",
            "list-style",
            "columns",
            "outline",
        ]
        .into_iter()
        .filter_map(|s| {
            let sh = crate::cssom::shorthand(s)?;
            Some((s, sh.longhands.iter().filter_map(|l| find(l)).collect()))
        })
        .collect()
    });
    MAP.get(shorthand).map_or(&[], Vec::as_slice)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(name: &str, text: &str) -> bool {
        valid(find(name).unwrap(), text)
    }

    #[test]
    fn table_is_sorted_and_compiles() {
        assert!(OTHERS.windows(2).all(|w| w[0].name < w[1].name));
        for o in OTHERS {
            compile(o.grammar);
            assert!(
                crate::properties::lookup(o.name).is_none(),
                "{} is modelled",
                o.name
            );
        }
    }

    #[test]
    fn grammars_accept_and_reject() {
        assert!(ok("touch-action", "pan-y pinch-zoom"));
        assert!(ok("touch-action", "PAN-X"));
        assert!(!ok("touch-action", "pan-x pan-left"));
        assert!(ok("scrollbar-gutter", "both-edges stable"));
        assert!(!ok("scrollbar-gutter", "both-edges"));
        assert!(ok("font-feature-settings", "\"liga\" on, \"kern\" 0"));
        assert!(!ok("font-feature-settings", "liga"));
        assert!(!ok("font-feature-settings", "\"liga\","));
        assert!(ok("scrollbar-color", "red rgb(0 0 255)"));
        assert!(!ok("scrollbar-color", "red"));
        assert!(ok("quotes", "\"<\" \">\" \"[\" \"]\""));
        assert!(!ok("quotes", "\"<\""));
        assert!(!ok("orphans", "0"));
        assert!(!ok("tab-size", "-1"));
        assert!(ok("perspective-origin", "right 10px top 5%"));
        assert!(ok("shape-outside", "margin-box circle(50%)"));
        assert!(ok("list-style-image", "conic-gradient(red, blue)"));
        assert!(!ok("list-style-image", "red"));
    }
}
