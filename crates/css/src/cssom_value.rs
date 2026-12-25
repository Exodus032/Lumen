//! CSSOM value canonicalisation: the specified-value text Chrome gives a
//! declaration in `el.style.cssText`, `rule.cssText` and
//! `getPropertyValue()`. Keywords are lowercased (custom identifiers keep
//! their case), numbers use Blink's six significant digits, unitless zero
//! lengths become `0px`, colors serialize as `rgb()`/`rgba()` (or their own
//! space's canonical form), `url()`s and strings are double-quoted,
//! `calc()` trees are simplified, and some properties get Chrome's normal
//! forms (positions, shadows, `display` pairs, font families, …).

use std::fmt::Write;

use cssparser::{Parser, Token};

/// Six significant digits like C's `%.6g` (Blink's number serialization):
/// fixed notation for decimal exponents −4..=5, scientific otherwise
/// (`1.23457e+06`, `1e-07`); trailing zeros trimmed, no negative zero.
pub(crate) fn num(v: f64) -> String {
    if !v.is_finite() {
        return if v.is_nan() {
            "NaN".into()
        } else if v > 0.0 {
            "infinity".into()
        } else {
            "-infinity".into()
        };
    }
    if v == 0.0 {
        return "0".into();
    }
    let sci = format!("{v:.5e}");
    let (mantissa, e) = sci.split_once('e').expect("scientific");
    let e: i32 = e.parse().expect("exponent");
    if (-4..6).contains(&e) {
        let decimals = (5 - e).max(0) as usize;
        let s = format!("{v:.decimals$}");
        let s = trim_zeros(&s);
        return if s == "-0" { "0".into() } else { s };
    }
    format!("{}e{e:+03}", trim_zeros(mantissa))
}

fn trim_zeros(s: &str) -> String {
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    } else {
        s.to_owned()
    }
}

/// A CSS string as Chrome serializes it: double quotes, `"` and `\`
/// escaped, control characters as hex escapes.
pub(crate) fn quote(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => {
                let _ = write!(o, "\\{:x} ", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// The text of a quoted string produced by [`quote`] (escapes undone).
pub(crate) fn unquote(s: &str) -> Option<String> {
    let inner = s.strip_prefix('"')?.strip_suffix('"')?;
    let mut p = Parser::new(s);
    let text = match p.next() {
        Ok(Token::QuotedString(v)) => v.to_string(),
        _ => return Some(inner.to_owned()),
    };
    Some(if p.is_exhausted() {
        text
    } else {
        inner.to_owned()
    })
}

/// Whether `s` serializes as a bare CSS identifier.
pub(crate) fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let start_ok = |c: char| c.is_ascii_alphabetic() || c == '_' || !c.is_ascii();
    let rest_ok = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-' || !c.is_ascii();
    if first == '-' {
        match chars.next() {
            Some(c) if start_ok(c) || c == '-' => {}
            _ => return false,
        }
    } else if !start_ok(first) {
        return false;
    }
    chars.all(rest_ok)
}

/// CSS-wide keywords (lowercase).
pub(crate) fn is_wide(s: &str) -> bool {
    matches!(
        s,
        "inherit" | "initial" | "unset" | "revert" | "revert-layer"
    )
}

/// Split canonical text at top-level occurrences of `sep` (outside
/// strings and brackets); pieces trimmed.
pub(crate) fn split_top(s: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut quote, mut start) = (0i32, None::<char>, 0usize);
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        if let Some(q) = quote {
            if c == '\\' {
                chars.next();
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            c if c == sep && depth == 0 => {
                out.push(s[start..i].trim());
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(s[start..].trim());
    out.retain(|p| !p.is_empty());
    out
}

/// What a unitless zero means in a value context.
#[derive(Clone, Copy, PartialEq)]
enum Zero {
    Keep,
    Px,
    Deg,
}

#[derive(Clone, Copy)]
struct Ctx<'a> {
    prop: &'a str,
    zero: Zero,
    keep_case: bool,
}

/// Properties whose bare `0` is a length (`0px`).
fn zero_is_length(prop: &str) -> bool {
    const PREFIX: &[&str] = &[
        "margin",
        "padding",
        "inset",
        "scroll-margin",
        "scroll-padding",
        "contain-intrinsic-",
        "background-position",
        "mask-position",
        "-webkit-mask-position",
    ];
    if PREFIX.iter().any(|p| prop.starts_with(p)) {
        return true;
    }
    if prop.starts_with("border-") && (prop.ends_with("-width") || prop.ends_with("radius")) {
        return prop != "border-image-width";
    }
    matches!(
        prop,
        "top"
            | "right"
            | "bottom"
            | "left"
            | "width"
            | "height"
            | "min-width"
            | "min-height"
            | "max-width"
            | "max-height"
            | "inline-size"
            | "block-size"
            | "min-inline-size"
            | "min-block-size"
            | "max-inline-size"
            | "max-block-size"
            | "outline-width"
            | "outline-offset"
            | "column-gap"
            | "row-gap"
            | "column-width"
            | "column-rule-width"
            | "letter-spacing"
            | "word-spacing"
            | "text-indent"
            | "background-size"
            | "mask-size"
            | "text-emphasis-position"
            | "offset-position"
            | "offset-anchor"
            | "object-position"
            | "transform-origin"
            | "perspective-origin"
            | "perspective"
            | "box-shadow"
            | "text-shadow"
            | "vertical-align"
            | "flex-basis"
            | "font-size"
            | "translate"
            | "border-spacing"
            | "text-underline-offset"
            | "text-decoration-thickness"
            | "shape-margin"
            | "offset-distance"
            | "grid-template-columns"
            | "grid-template-rows"
            | "grid-auto-columns"
            | "grid-auto-rows"
            | "-webkit-text-stroke-width"
            | "-webkit-border-horizontal-spacing"
            | "-webkit-border-vertical-spacing"
            | "clip"
    )
}

/// Properties whose identifiers are author-chosen names (case kept).
fn keeps_case(prop: &str) -> bool {
    matches!(
        prop,
        "animation-name"
            | "will-change"
            | "counter-reset"
            | "counter-increment"
            | "counter-set"
            | "grid-row-start"
            | "grid-row-end"
            | "grid-column-start"
            | "grid-column-end"
            | "container-name"
            | "view-transition-name"
            | "view-transition-class"
            | "anchor-name"
            | "position-anchor"
            | "anchor-scope"
            | "font-family"
            | "font-palette"
            | "page"
            | "timeline-scope"
            | "scroll-timeline-name"
            | "view-timeline-name"
            | "position-try-fallbacks"
    )
}

/// Keywords lowercased even where identifiers keep their case.
fn reserved(lower: &str) -> bool {
    matches!(lower, "none" | "auto" | "span" | "normal") || is_wide(lower)
}

fn fn_zero(name: &str, outer: Zero) -> Zero {
    match name {
        "translate"
        | "translatex"
        | "translatey"
        | "translatez"
        | "translate3d"
        | "perspective"
        | "polygon"
        | "shape"
        | "inset"
        | "circle"
        | "ellipse"
        | "xywh"
        | "rect"
        | "blur"
        | "drop-shadow"
        | "minmax"
        | "fit-content"
        | "repeat"
        | "linear-gradient"
        | "radial-gradient"
        | "repeating-linear-gradient"
        | "repeating-radial-gradient" => Zero::Px,
        "rotate"
        | "rotatex"
        | "rotatey"
        | "rotatez"
        | "skew"
        | "skewx"
        | "skewy"
        | "hue-rotate"
        | "conic-gradient"
        | "repeating-conic-gradient" => Zero::Deg,
        "matrix" | "matrix3d" | "scale" | "scalex" | "scaley" | "scalez" | "scale3d"
        | "cubic-bezier" | "steps" | "linear" | "counter" | "counters" | "rotate3d"
        | "brightness" | "contrast" | "grayscale" | "invert" | "opacity" | "saturate" | "sepia" => {
            Zero::Keep
        }
        _ => outer,
    }
}

const MATH_FNS: &[&str] = &[
    "calc", "min", "max", "clamp", "round", "mod", "rem", "abs", "sign", "hypot", "pow", "sqrt",
    "exp", "log", "sin", "cos", "tan", "asin", "acos", "atan", "atan2",
];

/// The canonical specified value of longhand (or unmodelled property)
/// `prop` for the valid value text `text`.
pub(crate) fn canon(prop: &str, text: &str) -> String {
    let ctx = Ctx {
        prop,
        zero: if zero_is_length(prop) {
            Zero::Px
        } else if prop == "rotate" {
            Zero::Deg
        } else {
            Zero::Keep
        },
        keep_case: keeps_case(prop),
    };
    let mut out = String::with_capacity(text.len());
    let mut p = Parser::new(text);
    walk(&mut p, ctx, &mut out);
    post(prop, out)
}

/// `text` with whitespace collapsed and token spacing normalized, idents
/// lowercased: the canonical form of values without property knowledge.
pub(crate) fn canon_generic(text: &str) -> String {
    canon("", text)
}

fn sep(out: &mut String, need: &mut bool) {
    if *need {
        out.push(' ');
    }
    *need = true;
}

fn walk(p: &mut Parser<'_>, ctx: Ctx<'_>, out: &mut String) {
    let mut need = false;
    while let Ok(tok) = p.next_including_whitespace() {
        match tok.clone() {
            Token::WhiteSpace(_) | Token::Comment(_) | Token::CDO | Token::CDC => {}
            Token::Comma => {
                out.push_str(", ");
                need = false;
            }
            Token::Delim('/') => {
                if need {
                    out.push(' ');
                }
                out.push('/');
                need = true;
            }
            Token::Ident(s) => {
                sep(out, &mut need);
                if ctx.keep_case && !reserved(&s.to_ascii_lowercase()) {
                    out.push_str(&s);
                } else {
                    out.push_str(&s.to_ascii_lowercase());
                }
            }
            Token::Number {
                value, int_value, ..
            } => {
                sep(out, &mut need);
                if matches!(ctx.prop, "z-index" | "order")
                    && let Some(i) = int_value
                {
                    let _ = write!(out, "{i}");
                    continue;
                }
                if value == 0.0 && ctx.zero != Zero::Keep {
                    out.push_str(if ctx.zero == Zero::Px { "0px" } else { "0deg" });
                } else {
                    out.push_str(&num(value as f64));
                }
            }
            Token::Percentage { unit_value, .. } => {
                sep(out, &mut need);
                out.push_str(&num(unit_value as f64 * 100.0));
                out.push('%');
            }
            Token::Dimension { value, unit, .. } => {
                sep(out, &mut need);
                out.push_str(&num(value as f64));
                out.push_str(&unit.to_ascii_lowercase());
            }
            Token::QuotedString(s) => {
                sep(out, &mut need);
                out.push_str(&quote(&s));
            }
            Token::UnquotedUrl(s) => {
                sep(out, &mut need);
                out.push_str("url(");
                out.push_str(&quote(&s));
                out.push(')');
            }
            Token::Hash(s) | Token::IDHash(s) => {
                sep(out, &mut need);
                match hex_color(&s) {
                    Some(c) => out.push_str(&c),
                    None => {
                        out.push('#');
                        out.push_str(&s);
                    }
                }
            }
            Token::Function(name) => {
                sep(out, &mut need);
                let lname = name.to_ascii_lowercase();
                function(p, &lname, ctx, out);
            }
            Token::ParenthesisBlock => {
                sep(out, &mut need);
                out.push('(');
                nested(p, ctx, out);
                out.push(')');
            }
            Token::SquareBracketBlock => {
                sep(out, &mut need);
                out.push('[');
                nested(
                    p,
                    Ctx {
                        keep_case: true,
                        ..ctx
                    },
                    out,
                );
                out.push(']');
            }
            Token::CurlyBracketBlock => {
                sep(out, &mut need);
                out.push('{');
                nested(p, ctx, out);
                out.push('}');
            }
            Token::Delim(c) => {
                sep(out, &mut need);
                out.push(c);
            }
            Token::Colon => {
                sep(out, &mut need);
                out.push(':');
            }
            Token::Semicolon => {
                sep(out, &mut need);
                out.push(';');
            }
            Token::AtKeyword(s) => {
                sep(out, &mut need);
                out.push('@');
                out.push_str(&s);
            }
            Token::BadUrl(s) | Token::BadString(s) => {
                sep(out, &mut need);
                out.push_str(&s);
            }
            other => {
                sep(out, &mut need);
                let _ = write!(out, "{}", token_text(&other));
            }
        }
    }
}

fn token_text(t: &Token<'_>) -> &'static str {
    match t {
        Token::IncludeMatch => "~=",
        Token::DashMatch => "|=",
        Token::PrefixMatch => "^=",
        Token::SuffixMatch => "$=",
        Token::SubstringMatch => "*=",
        Token::CloseParenthesis => ")",
        Token::CloseSquareBracket => "]",
        Token::CloseCurlyBracket => "}",
        _ => "",
    }
}

fn nested(p: &mut Parser<'_>, ctx: Ctx<'_>, out: &mut String) {
    let _ = p.parse_nested_block(|p| -> Result<(), cssparser::ParseError<()>> {
        walk(p, ctx, out);
        Ok(())
    });
}

/// The raw text inside the current function or block.
fn raw_block<'i>(p: &mut Parser<'i>) -> String {
    p.parse_nested_block(|p| -> Result<String, cssparser::ParseError<()>> {
        let start = p.position();
        while p.next_including_whitespace_and_comments().is_ok() {}
        Ok(p.slice_from(start).trim().to_owned())
    })
    .unwrap_or_default()
}

fn function(p: &mut Parser<'_>, name: &str, ctx: Ctx<'_>, out: &mut String) {
    match name {
        "url" => {
            let inner = p
                .parse_nested_block(|p| -> Result<String, cssparser::ParseError<()>> {
                    let start = p.position();
                    match p.next() {
                        Ok(Token::QuotedString(s)) => Ok(s.to_string()),
                        _ => {
                            while p.next_including_whitespace().is_ok() {}
                            Ok(p.slice_from(start).trim().to_owned())
                        }
                    }
                })
                .unwrap_or_default();
            out.push_str("url(");
            out.push_str(&quote(&inner));
            out.push(')');
        }
        "var" | "env" | "attr" | "if" | "random" | "sibling-index" | "sibling-count" => {
            out.push_str(name);
            out.push('(');
            out.push_str(&raw_block(p));
            out.push(')');
        }
        _ if MATH_FNS.contains(&name) => {
            let state = p.state();
            let parsed = p.parse_nested_block(|p| -> Result<Node, cssparser::ParseError<()>> {
                let n = if name == "calc" {
                    parse_sum(p)?
                } else {
                    Node::F(name.to_owned(), parse_args(p, name)?)
                };
                p.expect_exhausted()?;
                Ok(n)
            });
            match parsed {
                Ok(n) => out.push_str(&ser_top(&simplify(n))),
                Err(_) => {
                    p.reset(&state);
                    generic_fn(p, name, ctx, out);
                }
            }
        }
        "rgb" | "rgba" | "hsl" | "hsla" | "hwb" | "lab" | "lch" | "oklab" | "oklch" => {
            let state = p.state();
            match p.parse_nested_block(|p| -> Result<String, cssparser::ParseError<()>> {
                color_fn(name, p).ok_or_else(|| p.new_error_for_next_token())
            }) {
                Ok(s) => out.push_str(&s),
                Err(_) => {
                    p.reset(&state);
                    generic_fn(p, name, ctx, out);
                }
            }
        }
        _ => generic_fn(p, name, ctx, out),
    }
}

fn generic_fn(p: &mut Parser<'_>, name: &str, ctx: Ctx<'_>, out: &mut String) {
    let mut inner = String::new();
    let c = Ctx {
        zero: fn_zero(name, ctx.zero),
        keep_case: ctx.keep_case && name != "rgb",
        ..ctx
    };
    nested(p, c, &mut inner);
    let inner = fn_post(name, ctx.prop, inner);
    out.push_str(fn_name(name));
    out.push('(');
    out.push_str(&inner);
    out.push(')');
}

/// The canonical spelling of a (lowercased) function name: transform
/// functions keep their camel case (`translateX`).
fn fn_name(name: &str) -> &str {
    match name {
        "translatex" => "translateX",
        "translatey" => "translateY",
        "translatez" => "translateZ",
        "rotatex" => "rotateX",
        "rotatey" => "rotateY",
        "rotatez" => "rotateZ",
        "scalex" => "scaleX",
        "scaley" => "scaleY",
        "scalez" => "scaleZ",
        "skewx" => "skewX",
        "skewy" => "skewY",
        _ => name,
    }
}

/// Function-specific normal forms of canonical arguments.
fn fn_post(name: &str, prop: &str, inner: String) -> String {
    match name {
        "linear-gradient"
        | "repeating-linear-gradient"
        | "radial-gradient"
        | "repeating-radial-gradient"
        | "conic-gradient"
        | "repeating-conic-gradient" => gradient_args(&inner),
        "color-mix" => color_mix_args(&inner),
        // Scale factors are numbers; these filters end at 1.
        "path" => path_args(&inner),
        "ray" => {
            let words: Vec<&str> = split_top(&inner, ' ')
                .into_iter()
                .filter(|w| *w != "closest-side")
                .collect();
            words.join(" ")
        }
        "inset" => {
            let (edges, round) = inner
                .split_once(" round ")
                .map_or((&*inner, None), |(e, r)| (e, Some(r)));
            let edges = collapse_sides(edges);
            match round {
                Some(r) => {
                    let r: Vec<String> = r.split(" / ").map(collapse_sides).collect();
                    match &r[..] {
                        [a] if a == "0px" => edges,
                        [a, b] if a == b => format!("{edges} round {a}"),
                        _ => format!("{edges} round {}", r.join(" / ")),
                    }
                }
                None => edges,
            }
        }
        "scale" | "scalex" | "scaley" | "scalez" | "scale3d" => {
            let factor = |a: &str| match a.strip_suffix('%').map(str::parse::<f64>) {
                Some(Ok(v)) => num(v / 100.0),
                _ => a.to_owned(),
            };
            per_layer(&inner, factor)
        }
        "grayscale" | "invert" | "opacity" | "sepia" => {
            let (n, unit) = inner.strip_suffix('%').map_or((&*inner, ""), |n| (n, "%"));
            let top = if unit.is_empty() { 1.0 } else { 100.0 };
            match n.parse::<f64>() {
                Ok(v) if v > top => format!("{top}{unit}"),
                _ => inner,
            }
        }
        "image-set" | "-webkit-image-set" => split_top(&inner, ',')
            .iter()
            .map(|a| {
                if a.starts_with('"') {
                    let (s, rest) = split_string(a);
                    format!("url({s}){rest}")
                } else {
                    (*a).to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join(", "),
        "drop-shadow" => shadow(&inner),
        "steps" => {
            let args = split_top(&inner, ',');
            if args.len() == 2 && matches!(args[1], "end" | "jump-end") {
                return args[0].to_owned();
            }
            inner
        }
        "linear" => linear_easing(&inner),
        "rect" if prop == "clip" => split_top(&inner, ' ')
            .into_iter()
            .map(|a| a.trim_end_matches(','))
            .filter(|a| !a.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        "circle" | "ellipse" => match inner.split_once(" at ") {
            Some((shape, at)) => {
                let pos = position(at).map_or_else(|| at.to_owned(), |(x, y)| format!("{x} {y}"));
                if name == "circle" && shape == "closest-side" {
                    format!("at {pos}")
                } else {
                    format!("{shape} at {pos}")
                }
            }
            None if inner.starts_with("at ") => {
                let at = &inner[3..];
                let pos = position(at).map_or_else(|| at.to_owned(), |(x, y)| format!("{x} {y}"));
                format!("at {pos}")
            }
            None => inner,
        },
        _ => inner,
    }
}

/// Canonical gradient arguments: defaults dropped, positions and sides
/// horizontal first, a stop with two positions written as two stops.
fn gradient_args(inner: &str) -> String {
    let args = split_top(inner, ',');
    let mut out: Vec<String> = Vec::with_capacity(args.len() + 1);
    let mut stops = args.as_slice();
    if let Some((first, rest)) = args.split_first() {
        let word = first.split(' ').next().unwrap_or("");
        let config = is_numeric(word)
            || word.starts_with("closest-")
            || word.starts_with("farthest-")
            || matches!(word, "to" | "from" | "at" | "in" | "circle" | "ellipse");
        if config && !rest.is_empty() {
            stops = rest;
            let config = gradient_config(first);
            if !config.is_empty() {
                out.push(config);
            }
        }
    }
    for stop in stops {
        match split_top(stop, ' ')[..] {
            [color, a, b] if is_numeric(a) && is_numeric(b) => {
                out.push(format!("{color} {a}"));
                out.push(format!("{color} {b}"));
            }
            _ => out.push((*stop).to_owned()),
        }
    }
    out.join(", ")
}

/// The part of a gradient before its stops, without its default values.
fn gradient_config(s: &str) -> String {
    let words = split_top(s, ' ');
    let end = |from: usize, stop: &[&str]| {
        (from..words.len())
            .find(|&i| stop.contains(&words[i]))
            .unwrap_or(words.len())
    };
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        match words[i] {
            "to" => {
                let e = end(i + 1, &["in"]);
                let mut sides = words[i + 1..e].to_vec();
                sides.sort_by_key(|w| V_KEYWORDS.contains(w));
                if sides != ["bottom"] {
                    out.push(format!("to {}", sides.join(" ")));
                }
                i = e;
            }
            "at" => {
                let e = end(i + 1, &["in"]);
                // Zero is a length here, also inside a conic gradient.
                let at: Vec<&str> = words[i + 1..e]
                    .iter()
                    .map(|w| if *w == "0deg" { "0px" } else { w })
                    .collect();
                let at = at.join(" ");
                let (x, y) = position(&at).unwrap_or((at, String::new()));
                let centered = |v: &str| matches!(v, "center" | "50%");
                if !(centered(&x) && centered(&y)) {
                    out.push(format!("at {x} {y}").trim_end().to_owned());
                }
                i = e;
            }
            "from" => {
                let angle = words.get(i + 1).copied().unwrap_or("");
                if angle != "0deg" {
                    out.push(format!("from {angle}"));
                }
                i += 2;
            }
            "in" => {
                out.push(words[i..].join(" "));
                break;
            }
            "ellipse" | "farthest-corner" | "180deg" => i += 1,
            "circle" => {
                out.insert(0, "circle".into());
                i += 1;
            }
            w => {
                out.push(w.to_owned());
                i += 1;
            }
        }
    }
    out.join(" ")
}

/// Canonical `color-mix()` arguments: the default space (oklab) left out,
/// even shares too, a single share completed to 100%.
fn color_mix_args(inner: &str) -> String {
    let args = split_top(inner, ',');
    let [space, a, b] = args[..] else {
        return inner.to_owned();
    };
    // The color and its percentage, on either side of it.
    let share = |s: &str| -> Option<(String, Option<f64>)> {
        let parts = split_top(s, ' ');
        let pct = |p: &str| p.strip_suffix('%')?.parse::<f64>().ok();
        match parts[..] {
            [c] => Some((c.to_owned(), None)),
            [c, p] | [p, c] if pct(p).is_some() => Some((c.to_owned(), pct(p))),
            _ => None,
        }
    };
    let mut out: Vec<String> = Vec::with_capacity(3);
    if space != "in oklab" {
        out.push(space.to_owned());
    }
    match (share(a), share(b)) {
        (Some((ca, pa)), Some((cb, pb))) => {
            let (pa, pb) = match (pa, pb) {
                (None, None) => (50.0, 50.0),
                (Some(p), None) => (p, 100.0 - p),
                (None, Some(p)) => (100.0 - p, p),
                (Some(p), Some(q)) => (p, q),
            };
            if pa == 50.0 && pb == 50.0 {
                out.extend([ca, cb]);
            } else {
                out.push(format!("{ca} {}%", num(pa)));
                out.push(format!("{cb} {}%", num(pb)));
            }
        }
        _ => out.extend([a.to_owned(), b.to_owned()]),
    }
    out.join(", ")
}

/// A leading quoted string of `s` and what follows it.
fn split_string(s: &str) -> (&str, &str) {
    let mut esc = false;
    for (i, c) in s.char_indices().skip(1) {
        if esc {
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if c == '"' {
            return (&s[..=i], &s[i + 1..]);
        }
    }
    (s, "")
}

/// `linear(0, 1)` → `linear(0 0%, 1 100%)` (stops without positions are
/// spread evenly, as Chrome serializes them).
fn linear_easing(inner: &str) -> String {
    // (output, position in %) of every point; an item with two positions
    // is two points.
    let mut points: Vec<(&str, Option<f64>)> = Vec::new();
    for item in split_top(inner, ',') {
        let parts = split_top(item, ' ');
        let pct = |p: &str| p.strip_suffix('%').and_then(|v| v.parse::<f64>().ok());
        let Some(&value) = parts.iter().find(|p| pct(p).is_none()) else {
            return inner.to_owned();
        };
        let at: Vec<f64> = parts.iter().filter_map(|p| pct(p)).collect();
        if at.is_empty() {
            points.push((value, None));
        }
        points.extend(at.into_iter().map(|p| (value, Some(p))));
    }
    let n = points.len();
    if n < 2 {
        return inner.to_owned();
    }
    points[0].1.get_or_insert(0.0);
    let last = points[n - 1].1.unwrap_or(100.0);
    points[n - 1].1 = Some(last);
    // Positions never go back; points without one are spread evenly.
    let mut from = 0;
    for i in 1..n {
        let Some(at) = points[i].1 else { continue };
        let start = points[from].1.unwrap_or(0.0);
        let at = at.max(start);
        points[i].1 = Some(at);
        for (k, p) in points[from..i].iter_mut().enumerate().skip(1) {
            let t = k as f64 / (i - from) as f64;
            p.1 = Some(start + (at - start) * t);
        }
        from = i;
    }
    points
        .iter()
        .map(|(v, p)| format!("{v} {}%", num(p.unwrap_or(0.0))))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Up to four sides in their shortest form.
fn collapse_sides(s: &str) -> String {
    let c = split_top(s, ' ');
    let at = |i: usize| c.get(i).copied();
    let Some(top) = at(0) else {
        return s.to_owned();
    };
    let right = at(1).unwrap_or(top);
    let bottom = at(2).unwrap_or(top);
    let left = at(3).unwrap_or(right);
    if left != right {
        format!("{top} {right} {bottom} {left}")
    } else if bottom != top {
        format!("{top} {right} {bottom}")
    } else if right != top {
        format!("{top} {right}")
    } else {
        top.to_owned()
    }
}

/// The arguments of `path()` with its data one command per letter, spaced
/// (`M0 0L5 5` → `M 0 0 L 5 5`).
fn path_args(inner: &str) -> String {
    let (rule, data) = match inner.find('"') {
        Some(i) => inner.split_at(i),
        None => return inner.to_owned(),
    };
    let Some(d) = unquote(data) else {
        return inner.to_owned();
    };
    let rule = rule.trim_start_matches("nonzero, ");
    let mut out: Vec<String> = Vec::new();
    for s in svgtypes::PathParser::from(d.as_str()) {
        use svgtypes::PathSegment as S;
        let Ok(s) = s else { break };
        let (c, abs, args): (char, bool, Vec<f64>) = match s {
            S::MoveTo { abs, x, y } => ('m', abs, vec![x, y]),
            S::LineTo { abs, x, y } => ('l', abs, vec![x, y]),
            S::HorizontalLineTo { abs, x } => ('h', abs, vec![x]),
            S::VerticalLineTo { abs, y } => ('v', abs, vec![y]),
            S::CurveTo {
                abs,
                x1,
                y1,
                x2,
                y2,
                x,
                y,
            } => ('c', abs, vec![x1, y1, x2, y2, x, y]),
            S::SmoothCurveTo { abs, x2, y2, x, y } => ('s', abs, vec![x2, y2, x, y]),
            S::Quadratic { abs, x1, y1, x, y } => ('q', abs, vec![x1, y1, x, y]),
            S::SmoothQuadratic { abs, x, y } => ('t', abs, vec![x, y]),
            S::EllipticalArc {
                abs,
                rx,
                ry,
                x_axis_rotation,
                large_arc,
                sweep,
                x,
                y,
            } => (
                'a',
                abs,
                vec![
                    rx,
                    ry,
                    x_axis_rotation,
                    f64::from(large_arc),
                    f64::from(sweep),
                    x,
                    y,
                ],
            ),
            S::ClosePath { abs } => ('z', abs, Vec::new()),
        };
        // `Z` and `z` are the same command.
        let c = if abs || c == 'z' {
            c.to_ascii_uppercase()
        } else {
            c
        };
        out.push(c.to_string());
        out.extend(args.into_iter().map(num));
    }
    format!("{rule}{}", quote(&out.join(" ")))
}

// ---------------------------------------------------------------- colors

fn hex_color(h: &str) -> Option<String> {
    if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let d: Vec<u8> = match h.len() {
        3 | 4 => h
            .chars()
            .map(|c| u8::from_str_radix(&format!("{c}{c}"), 16).unwrap_or(0))
            .collect(),
        6 | 8 => (0..h.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap_or(0))
            .collect(),
        _ => return None,
    };
    let a = d.get(3).map_or(1.0, |&a| a as f64 / 255.0);
    Some(rgb_text(d[0] as f64, d[1] as f64, d[2] as f64, a))
}

/// Chrome's legacy alpha: two decimals when they name the same byte,
/// else three.
fn alpha_text(a: f64) -> String {
    let b = (a.clamp(0.0, 1.0) * 255.0).round();
    let two = (b / 2.55).round() / 100.0;
    if (two * 255.0).round() == b {
        num(two)
    } else {
        num((b / 0.255).round() / 1000.0)
    }
}

pub(crate) fn rgb_text(r: f64, g: f64, b: f64, a: f64) -> String {
    let c = |v: f64| v.clamp(0.0, 255.0).round() as u8;
    if a >= 1.0 {
        format!("rgb({}, {}, {})", c(r), c(g), c(b))
    } else {
        format!("rgba({}, {}, {}, {})", c(r), c(g), c(b), alpha_text(a))
    }
}

#[derive(Clone, Copy)]
enum Arg {
    N(f64),
    /// Percentage (0–100).
    P(f64),
    /// Angle in degrees.
    A(f64),
    None,
}

fn color_args(p: &mut Parser<'_>) -> Option<(Vec<Arg>, Option<Arg>)> {
    let mut args = Vec::new();
    let mut alpha = None;
    let mut slash = false;
    let mut commas = false;
    while let Ok(t) = p.next() {
        let a = match t.clone() {
            Token::Number { value, .. } => Arg::N(value as f64),
            Token::Percentage { unit_value, .. } => Arg::P(unit_value as f64 * 100.0),
            Token::Dimension { value, unit, .. } => {
                let v = value as f64;
                Arg::A(match &*unit.to_ascii_lowercase() {
                    "deg" => v,
                    "grad" => v * 0.9,
                    "rad" => v.to_degrees(),
                    "turn" => v * 360.0,
                    _ => return None,
                })
            }
            Token::Ident(s) if s.eq_ignore_ascii_case("none") => Arg::None,
            Token::Comma => {
                commas = true;
                continue;
            }
            Token::Delim('/') => {
                slash = true;
                continue;
            }
            _ => return None,
        };
        if slash {
            alpha = Some(a);
        } else {
            args.push(a);
        }
    }
    if commas && args.len() == 4 {
        alpha = args.pop();
    }
    (args.len() == 3).then_some((args, alpha))
}

fn alpha_of(a: Option<Arg>) -> Option<f64> {
    Some(match a {
        None => 1.0,
        Some(Arg::N(v)) => v,
        Some(Arg::P(v)) => v / 100.0,
        Some(Arg::None) => 0.0,
        Some(Arg::A(_)) => return None,
    })
    .map(|v| v.clamp(0.0, 1.0))
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> (f64, f64, f64) {
    let h = h.rem_euclid(360.0);
    let (s, l) = (s.clamp(0.0, 1.0), l.clamp(0.0, 1.0));
    let k = |n: f64| (n + h / 30.0) % 12.0;
    let q = s * l.min(1.0 - l);
    let f = |n: f64| 255.0 * (l - q * (k(n) - 3.0).min(9.0 - k(n)).clamp(-1.0, 1.0));
    (f(0.0), f(8.0), f(4.0))
}

/// The canonical text of a color function's arguments, `None` for forms
/// kept generic (relative colors, `calc()`, …).
fn color_fn(name: &str, p: &mut Parser<'_>) -> Option<String> {
    let (args, alpha) = color_args(p)?;
    let a = alpha_of(alpha)?;
    let pct_or_num = |x: Arg, scale: f64| match x {
        Arg::N(v) => Some(v),
        Arg::P(v) => Some(v * scale),
        Arg::None => Some(0.0),
        Arg::A(_) => None,
    };
    let hue = |x: Arg| match x {
        Arg::N(v) | Arg::A(v) => Some(v),
        Arg::None => Some(0.0),
        Arg::P(_) => None,
    };
    match name {
        "rgb" | "rgba" => {
            let c = |x: Arg| match x {
                Arg::P(v) => Some(v * 255.0 / 100.0),
                other => pct_or_num(other, 1.0),
            };
            Some(rgb_text(c(args[0])?, c(args[1])?, c(args[2])?, a))
        }
        "hsl" | "hsla" => {
            let h = hue(args[0])?;
            let s = pct_or_num(args[1], 1.0)? / 100.0;
            let l = pct_or_num(args[2], 1.0)? / 100.0;
            let (r, g, b) = hsl_to_rgb(h, s, l);
            Some(rgb_text(r, g, b, a))
        }
        "hwb" => {
            let h = hue(args[0])?;
            let (mut w, mut bl) = (
                pct_or_num(args[1], 1.0)? / 100.0,
                pct_or_num(args[2], 1.0)? / 100.0,
            );
            if w + bl >= 1.0 {
                let gray = w / (w + bl) * 255.0;
                return Some(rgb_text(gray, gray, gray, a));
            }
            w = w.clamp(0.0, 1.0);
            bl = bl.clamp(0.0, 1.0);
            let (r, g, b) = hsl_to_rgb(h, 1.0, 0.5);
            let f = |c: f64| c * (1.0 - w - bl) + w * 255.0;
            Some(rgb_text(f(r), f(g), f(b), a))
        }
        _ => {
            let (l_scale, c_scale) = match name {
                "lab" => (1.0, 1.25),
                "lch" => (1.0, 1.5),
                "oklab" | "oklch" => (0.01, 0.004),
                _ => return None,
            };
            let comp = |x: Arg, scale: f64| match x {
                Arg::None => Some("none".to_owned()),
                other => pct_or_num(other, scale).map(num),
            };
            let l = match args[0] {
                Arg::None => "none".to_owned(),
                x => num(pct_or_num(x, l_scale)?.max(0.0)),
            };
            let second = comp(args[1], c_scale)?;
            let third = if name.ends_with("ch") {
                match args[2] {
                    Arg::None => "none".to_owned(),
                    x => num(hue(x)?),
                }
            } else {
                comp(args[2], c_scale)?
            };
            let mut s = format!("{name}({l} {second} {third}");
            if a < 1.0 {
                let _ = write!(s, " / {}", num(a));
            }
            s.push(')');
            Some(s)
        }
    }
}

// ------------------------------------------------------------- calc trees

#[derive(Clone, Debug)]
enum Node {
    /// A value with its (lowercase) unit: `""` number, `"%"` percentage.
    V(f64, String),
    Sum(Vec<Node>),
    Prod(Vec<Node>),
    Inv(Box<Node>),
    F(String, Vec<Node>),
    Raw(String),
}

type PResult<T> = Result<T, cssparser::ParseError<()>>;

fn parse_sum<'i>(p: &mut Parser<'i>) -> PResult<Node> {
    let mut terms = vec![parse_prod(p)?];
    loop {
        let state = p.state();
        match p.next() {
            Ok(Token::Delim('+')) => terms.push(parse_prod(p)?),
            Ok(Token::Delim('-')) => terms.push(negate(parse_prod(p)?)),
            Ok(_) => {
                p.reset(&state);
                break;
            }
            Err(_) => break,
        }
    }
    Ok(if terms.len() == 1 {
        terms.pop().expect("one term")
    } else {
        Node::Sum(terms)
    })
}

fn parse_prod<'i>(p: &mut Parser<'i>) -> PResult<Node> {
    let mut factors = vec![parse_value(p)?];
    loop {
        let state = p.state();
        match p.next() {
            Ok(Token::Delim('*')) => factors.push(parse_value(p)?),
            Ok(Token::Delim('/')) => factors.push(Node::Inv(Box::new(parse_value(p)?))),
            Ok(_) => {
                p.reset(&state);
                break;
            }
            Err(_) => break,
        }
    }
    Ok(if factors.len() == 1 {
        factors.pop().expect("one factor")
    } else {
        Node::Prod(factors)
    })
}

fn parse_value<'i>(p: &mut Parser<'i>) -> PResult<Node> {
    let start = p.position();
    let t = p.next()?.clone();
    Ok(match t {
        Token::Number { value, .. } => Node::V(value as f64, String::new()),
        Token::Percentage { unit_value, .. } => Node::V(unit_value as f64 * 100.0, "%".into()),
        Token::Dimension { value, unit, .. } => Node::V(value as f64, unit.to_ascii_lowercase()),
        Token::ParenthesisBlock => p.parse_nested_block(parse_sum)?,
        Token::Ident(s) => match &*s.to_ascii_lowercase() {
            "pi" => Node::V(std::f64::consts::PI, String::new()),
            "e" => Node::V(std::f64::consts::E, String::new()),
            "infinity" => Node::V(f64::INFINITY, String::new()),
            "-infinity" => Node::V(f64::NEG_INFINITY, String::new()),
            "nan" => Node::V(f64::NAN, String::new()),
            other => Node::Raw(other.to_owned()),
        },
        Token::Function(name) => {
            let lname = name.to_ascii_lowercase();
            if lname == "calc" {
                p.parse_nested_block(parse_sum)?
            } else if MATH_FNS.contains(&lname.as_str()) {
                let args = p.parse_nested_block(|p| parse_args(p, &lname))?;
                Node::F(lname, args)
            } else {
                p.parse_nested_block(|p| -> PResult<()> {
                    while p.next_including_whitespace().is_ok() {}
                    Ok(())
                })?;
                Node::Raw(p.slice_from(start).to_owned())
            }
        }
        _ => return Err(p.new_error_for_next_token()),
    })
}

fn parse_args<'i>(p: &mut Parser<'i>, name: &str) -> PResult<Vec<Node>> {
    let mut args = Vec::new();
    loop {
        let arg = if name == "round" && args.is_empty() {
            let state = p.state();
            match p.next() {
                Ok(Token::Ident(s))
                    if matches!(
                        &*s.to_ascii_lowercase(),
                        "nearest" | "up" | "down" | "to-zero"
                    ) =>
                {
                    Node::Raw(s.to_ascii_lowercase())
                }
                _ => {
                    p.reset(&state);
                    parse_sum(p)?
                }
            }
        } else {
            parse_sum(p)?
        };
        args.push(arg);
        if p.is_exhausted() {
            return Ok(args);
        }
        p.expect_comma()?;
    }
}

fn negate(n: Node) -> Node {
    match n {
        Node::V(v, u) => Node::V(-v, u),
        Node::Sum(t) => Node::Sum(t.into_iter().map(negate).collect()),
        other => Node::Prod(vec![Node::V(-1.0, String::new()), other]),
    }
}

/// Canonical unit and factor of compatible units (absolute lengths → px,
/// times → s, angles → deg, frequencies → hz, resolutions → dppx).
fn canonical_unit(u: &str) -> Option<(&'static str, f64)> {
    Some(match u {
        "px" => ("px", 1.0),
        "in" => ("px", 96.0),
        "cm" => ("px", 96.0 / 2.54),
        "mm" => ("px", 96.0 / 25.4),
        "q" => ("px", 96.0 / 101.6),
        "pt" => ("px", 4.0 / 3.0),
        "pc" => ("px", 16.0),
        "s" => ("s", 1.0),
        "ms" => ("s", 0.001),
        "deg" => ("deg", 1.0),
        "grad" => ("deg", 0.9),
        "rad" => ("deg", 180.0 / std::f64::consts::PI),
        "turn" => ("deg", 360.0),
        "hz" => ("hz", 1.0),
        "khz" => ("hz", 1000.0),
        "dppx" | "x" => ("dppx", 1.0),
        "dpi" => ("dppx", 1.0 / 96.0),
        "dpcm" => ("dppx", 2.54 / 96.0),
        _ => return None,
    })
}

/// Two values in one unit when comparable.
fn same_unit(a: &Node, b: &Node) -> Option<(f64, f64, String)> {
    let (Node::V(x, u), Node::V(y, w)) = (a, b) else {
        return None;
    };
    if u == w {
        return Some((*x, *y, u.clone()));
    }
    let ((cu, fx), (cw, fy)) = (canonical_unit(u)?, canonical_unit(w)?);
    (cu == cw).then(|| (x * fx, y * fy, cu.to_owned()))
}

fn simplify(n: Node) -> Node {
    match n {
        Node::Sum(terms) => {
            let mut flat = Vec::new();
            for t in terms.into_iter().map(simplify) {
                match t {
                    Node::Sum(inner) => flat.extend(inner),
                    other => flat.push(other),
                }
            }
            // Mixed compatible units convert to their canonical unit.
            let mut families: Vec<(&'static str, String)> = Vec::new();
            for t in &flat {
                if let Node::V(_, u) = t
                    && let Some((c, _)) = canonical_unit(u)
                    && !families.iter().any(|(f, x)| *f == c && x == u)
                {
                    families.push((c, u.clone()));
                }
            }
            for t in &mut flat {
                if let Node::V(v, u) = t
                    && let Some((c, f)) = canonical_unit(u)
                    && families.iter().filter(|(x, _)| *x == c).count() > 1
                {
                    *v *= f;
                    *u = c.to_owned();
                }
            }
            let mut out: Vec<Node> = Vec::new();
            for t in flat {
                if let Node::V(v, u) = &t
                    && let Some(Node::V(acc, _)) = out
                        .iter_mut()
                        .find(|o| matches!(o, Node::V(_, w) if w == u))
                {
                    *acc += v;
                    continue;
                }
                out.push(t);
            }
            if out.len() == 1 {
                out.pop().expect("one term")
            } else {
                Node::Sum(out)
            }
        }
        Node::Prod(factors) => {
            let mut k = 1.0;
            let mut rest: Vec<Node> = Vec::new();
            for f in factors.into_iter().map(simplify) {
                match f {
                    Node::V(v, u) if u.is_empty() => k *= v,
                    Node::Inv(inner) => match *inner {
                        Node::V(v, u) if u.is_empty() => k /= v,
                        other => rest.push(Node::Inv(Box::new(other))),
                    },
                    Node::Prod(inner) => rest.extend(inner),
                    other => rest.push(other),
                }
            }
            // `a / b` with the same unit → a number.
            if rest.len() == 2
                && let (Node::V(..), Node::Inv(b)) = (&rest[0], &rest[1])
                && let Some((x, y, _)) = same_unit(&rest[0], b)
            {
                return Node::V(k * x / y, String::new());
            }
            match rest.len() {
                0 => Node::V(k, String::new()),
                1 => scale(rest.pop().expect("one factor"), k),
                _ => {
                    if k != 1.0 {
                        rest.insert(0, Node::V(k, String::new()));
                    }
                    Node::Prod(rest)
                }
            }
        }
        Node::Inv(inner) => match simplify(*inner) {
            Node::V(v, u) if u.is_empty() => Node::V(1.0 / v, u),
            other => Node::Inv(Box::new(other)),
        },
        Node::F(name, args) => {
            let args: Vec<Node> = args.into_iter().map(simplify).collect();
            resolve_fn(&name, &args).unwrap_or(Node::F(name, args))
        }
        other => other,
    }
}

fn scale(n: Node, k: f64) -> Node {
    if k == 1.0 {
        return n;
    }
    match n {
        Node::V(v, u) => Node::V(v * k, u),
        Node::Sum(t) => simplify(Node::Sum(t.into_iter().map(|x| scale(x, k)).collect())),
        other => Node::Prod(vec![Node::V(k, String::new()), other]),
    }
}

/// A math function of comparable values, computed.
fn resolve_fn(name: &str, args: &[Node]) -> Option<Node> {
    // Every argument a value in one unit (compatible units converted).
    let all_same = |args: &[Node]| -> Option<(Vec<f64>, String)> {
        let mut vals = Vec::new();
        let mut units = Vec::new();
        for a in args {
            let Node::V(x, u) = a else { return None };
            vals.push(*x);
            units.push(u.as_str());
        }
        let first = *units.first()?;
        if units.iter().all(|u| *u == first) {
            return Some((vals, first.to_owned()));
        }
        let (family, _) = canonical_unit(first)?;
        for (v, u) in vals.iter_mut().zip(&units) {
            let (f, k) = canonical_unit(u)?;
            if f != family {
                return None;
            }
            *v *= k;
        }
        Some((vals, family.to_owned()))
    };
    let v = |x: f64, u: &str| Some(Node::V(x, u.to_owned()));
    match name {
        "min" | "max" => {
            let (vals, unit) = all_same(args)?;
            let r = if name == "min" {
                vals.iter().copied().fold(f64::INFINITY, f64::min)
            } else {
                vals.iter().copied().fold(f64::NEG_INFINITY, f64::max)
            };
            v(r, &unit)
        }
        "clamp" => {
            let (vals, unit) = all_same(args)?;
            let [lo, x, hi] = vals[..] else { return None };
            v(lo.max(x.min(hi)), &unit)
        }
        "round" => {
            let (mode, rest) = match args.first() {
                Some(Node::Raw(m)) => (m.as_str(), &args[1..]),
                _ => ("nearest", args),
            };
            let (vals, unit) = all_same(rest)?;
            let [x, step] = vals[..] else { return None };
            if step == 0.0 {
                return None;
            }
            let q = x / step;
            let r = match mode {
                "up" => q.ceil(),
                "down" => q.floor(),
                "to-zero" => q.trunc(),
                _ => (q + 0.5).floor(),
            };
            v(r * step, &unit)
        }
        "mod" | "rem" => {
            let (vals, unit) = all_same(args)?;
            let [a, b] = vals[..] else { return None };
            if b == 0.0 {
                return None;
            }
            let r = if name == "mod" {
                a - b * (a / b).floor()
            } else {
                a % b
            };
            v(r, &unit)
        }
        "abs" => match args {
            [Node::V(x, u)] => v(x.abs(), u),
            _ => None,
        },
        "sign" => match args {
            [Node::V(x, _)] => v(
                if *x > 0.0 {
                    1.0
                } else if *x < 0.0 {
                    -1.0
                } else {
                    0.0
                },
                "",
            ),
            _ => None,
        },
        _ => None,
    }
}

fn ser_top(n: &Node) -> String {
    match n {
        Node::F(..) => ser(n),
        _ => format!("calc({})", ser(n)),
    }
}

fn sum_key(n: &Node) -> (u8, String) {
    match n {
        Node::V(_, u) if u.is_empty() => (0, String::new()),
        Node::V(_, u) if u == "%" => (1, String::new()),
        Node::V(_, u) => (2, u.clone()),
        _ => (3, String::new()),
    }
}

fn is_negative(n: &Node) -> bool {
    match n {
        Node::V(v, _) => *v < 0.0,
        Node::Prod(f) => matches!(f.first(), Some(Node::V(v, u)) if u.is_empty() && *v < 0.0),
        _ => false,
    }
}

fn ser(n: &Node) -> String {
    match n {
        Node::V(v, u) if !v.is_finite() && !u.is_empty() => format!("{} * 1{u}", num(*v)),
        Node::V(v, u) => format!("{}{u}", num(*v)),
        Node::Sum(terms) => {
            let mut sorted: Vec<&Node> = terms.iter().collect();
            sorted.sort_by_key(|t| sum_key(t));
            let mut s = String::new();
            for (i, t) in sorted.into_iter().enumerate() {
                if i == 0 {
                    s.push_str(&ser(t));
                } else if is_negative(t) {
                    s.push_str(" - ");
                    s.push_str(&ser(&negate(t.clone())));
                } else {
                    s.push_str(" + ");
                    s.push_str(&ser(t));
                }
            }
            s
        }
        Node::Prod(factors) => {
            let mut s = String::new();
            for (i, f) in factors.iter().enumerate() {
                match f {
                    Node::Inv(inner) => {
                        s.push_str(" / ");
                        s.push_str(&ser_factor(inner));
                    }
                    other => {
                        if i > 0 {
                            s.push_str(" * ");
                        }
                        s.push_str(&ser_factor(other));
                    }
                }
            }
            s
        }
        Node::Inv(inner) => format!("1 / {}", ser_factor(inner)),
        Node::F(name, args) => format!(
            "{name}({})",
            args.iter().map(ser).collect::<Vec<_>>().join(", ")
        ),
        Node::Raw(s) => s.clone(),
    }
}

fn ser_factor(n: &Node) -> String {
    match n {
        Node::Sum(_) => format!("({})", ser(n)),
        other => ser(other),
    }
}

// ------------------------------------------------------ property normal forms

const H_KEYWORDS: &[&str] = &["left", "right"];
const V_KEYWORDS: &[&str] = &["top", "bottom"];

/// A canonical position (`center`, `left 10px top`, `10px 20px`, …) as
/// Chrome's horizontal and vertical parts (`center` → `center center`,
/// `top` → `center top`, `top left` → `left top`).
pub(crate) fn position(s: &str) -> Option<(String, String)> {
    let c: Vec<&str> = s.split(' ').filter(|x| !x.is_empty()).collect();
    let is_v = |x: &str| V_KEYWORDS.contains(&x);
    let is_h = |x: &str| H_KEYWORDS.contains(&x);
    let is_kw = |x: &str| is_v(x) || is_h(x) || x == "center";
    match c.len() {
        1 => Some(if is_v(c[0]) {
            ("center".into(), c[0].into())
        } else {
            (c[0].into(), "center".into())
        }),
        // Only keywords may come vertical first (`top 10px` is invalid).
        2 if is_v(c[0]) || is_h(c[1]) => {
            (is_kw(c[0]) && is_kw(c[1])).then(|| (c[1].into(), c[0].into()))
        }
        2 => Some((c[0].into(), c[1].into())),
        3 => {
            let (a, b) = if is_kw(c[1]) {
                (c[0].to_owned(), format!("{} {}", c[1], c[2]))
            } else {
                (format!("{} {}", c[0], c[1]), c[2].to_owned())
            };
            let first = |s: &str, is: &dyn Fn(&str) -> bool| s.split(' ').next().is_some_and(is);
            Some(if first(&a, &is_v) || first(&b, &is_h) {
                (b, a)
            } else {
                (a, b)
            })
        }
        4 => {
            let (a, b) = (format!("{} {}", c[0], c[1]), format!("{} {}", c[2], c[3]));
            Some(if is_v(c[0]) { (b, a) } else { (a, b) })
        }
        _ => None,
    }
}

fn positions(s: &str) -> String {
    split_top(s, ',')
        .into_iter()
        .map(|layer| position(layer).map_or_else(|| layer.to_owned(), |(x, y)| format!("{x} {y}")))
        .collect::<Vec<_>>()
        .join(", ")
}

/// One `background-size` layer.
pub(crate) fn size_layer(s: &str) -> String {
    let c: Vec<&str> = s.split(' ').collect();
    match c[..] {
        [one] if one != "cover" && one != "contain" && one != "auto" => format!("{one} auto"),
        ["auto", "auto"] => "auto".into(),
        _ => s.to_owned(),
    }
}

/// One `background-repeat` layer.
pub(crate) fn repeat_layer(s: &str) -> String {
    match s.split_once(' ') {
        Some(("repeat", "no-repeat")) => "repeat-x".into(),
        Some(("no-repeat", "repeat")) => "repeat-y".into(),
        Some((a, b)) if a == b => a.to_owned(),
        _ => s.to_owned(),
    }
}

fn per_layer(s: &str, f: impl Fn(&str) -> String) -> String {
    split_top(s, ',')
        .into_iter()
        .map(f)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether a canonical component is a length-like value (number,
/// dimension, percentage or math function).
pub(crate) fn is_numeric(c: &str) -> bool {
    let b = c.as_bytes();
    match b.first() {
        Some(b'0'..=b'9' | b'.') => true,
        Some(b'-' | b'+') => b.get(1).is_some_and(|d| d.is_ascii_digit() || *d == b'.'),
        _ => MATH_FNS
            .iter()
            .any(|f| c.starts_with(f) && c[f.len()..].starts_with('(')),
    }
}

/// One shadow: color first, `inset` last.
fn shadow_one(s: &str) -> String {
    let comps = split_top(s, ' ');
    let mut color = None;
    let mut lens = Vec::new();
    let mut inset = false;
    for c in comps {
        if c == "inset" {
            inset = true;
        } else if is_numeric(c) {
            lens.push(c);
        } else {
            color = Some(c);
        }
    }
    let mut out: Vec<&str> = color.into_iter().collect();
    out.extend(lens);
    if inset {
        out.push("inset");
    }
    out.join(" ")
}

fn shadow(s: &str) -> String {
    if s == "none" {
        return s.into();
    }
    per_layer(s, shadow_one)
}

const GENERIC_FAMILIES: &[&str] = &[
    "serif",
    "sans-serif",
    "cursive",
    "fantasy",
    "monospace",
    "system-ui",
    "math",
    "emoji",
    "fangsong",
    "ui-serif",
    "ui-sans-serif",
    "ui-monospace",
    "ui-rounded",
    "-webkit-body",
    "-webkit-pictograph",
];

fn family(f: &str) -> String {
    if f.starts_with('"') {
        if let Some(name) = unquote(f)
            && is_ident(&name)
            && !GENERIC_FAMILIES.contains(&name.to_ascii_lowercase().as_str())
            && !is_wide(&name.to_ascii_lowercase())
            && !name.eq_ignore_ascii_case("default")
        {
            return name;
        }
        return f.to_owned();
    }
    let words: Vec<&str> = f.split(' ').filter(|w| !w.is_empty()).collect();
    match words[..] {
        [one] => {
            let lower = one.to_ascii_lowercase();
            if GENERIC_FAMILIES.contains(&lower.as_str()) {
                lower
            } else {
                one.to_owned()
            }
        }
        _ => quote(&words.join(" ")),
    }
}

/// Per-property normal forms of a canonical value.
fn post(prop: &str, s: String) -> String {
    match prop {
        "display" => match s.as_str() {
            "inline flex" => "inline-flex".into(),
            "inline grid" => "inline-grid".into(),
            "inline table" => "inline-table".into(),
            "inline flow-root" => "inline-block".into(),
            "inline flow" => "inline".into(),
            "block flow" | "flow" => "block".into(),
            "block flex" => "flex".into(),
            "block grid" => "grid".into(),
            "block table" => "table".into(),
            "block flow-root" => "flow-root".into(),
            "block list-item"
            | "list-item block"
            | "list-item flow"
            | "flow list-item"
            | "block flow list-item" => "list-item".into(),
            _ => display_words(&s),
        },
        "opacity"
        | "fill-opacity"
        | "stroke-opacity"
        | "flood-opacity"
        | "stop-opacity"
        | "shape-image-threshold" => match s.strip_suffix('%') {
            Some(v) if !v.contains(['(', ' ']) => {
                v.parse::<f64>().map_or(s.clone(), |x| num(x / 100.0))
            }
            _ => s,
        },
        "background-position"
        | "mask-position"
        | "-webkit-mask-position"
        | "object-position"
        | "perspective-origin"
        | "offset-anchor"
        | "offset-position"
            if !matches!(s.as_str(), "auto" | "normal") =>
        {
            positions(&s)
        }
        "transform-origin" => {
            let c: Vec<&str> = s.split(' ').collect();
            if c.len() == 3 && !V_KEYWORDS.contains(&c[1]) && !H_KEYWORDS.contains(&c[1]) {
                let (x, y) = position(&c[..2].join(" ")).unwrap_or_default();
                format!("{x} {y} {}", c[2])
            } else if c.len() <= 2 {
                position(&s).map_or(s.clone(), |(x, y)| format!("{x} {y}"))
            } else {
                s
            }
        }
        "background-size" | "mask-size" | "-webkit-mask-size" => per_layer(&s, size_layer),
        "background-repeat" | "mask-repeat" | "-webkit-mask-repeat" => per_layer(&s, repeat_layer),
        "align-content" | "align-items" | "align-self" | "justify-items" | "justify-self"
            if s == "first baseline" =>
        {
            "baseline".into()
        }
        // Percentages are numbers; a z rotation is a plain angle.
        "scale" => s
            .split(' ')
            .map(|c| match c.strip_suffix('%').map(str::parse::<f64>) {
                Some(Ok(v)) => num(v / 100.0),
                _ => c.to_owned(),
            })
            .collect::<Vec<_>>()
            .join(" "),
        "rotate" => {
            let c: Vec<&str> = s.split(' ').collect();
            match c.as_slice() {
                ["z", a] | [a, "z"] => (*a).to_owned(),
                [a, axis @ ("x" | "y")] => format!("{axis} {a}"),
                [x, y, z, a] | [a, x, y, z]
                    if a.ends_with(|c: char| c.is_ascii_alphabetic())
                        && [x, y, z]
                            .iter()
                            .all(|v| v.trim_end_matches("deg").parse::<f64>().is_ok()) =>
                {
                    // A bare 0 among the axis numbers was read as an angle.
                    let n = |v: &str| v.trim_end_matches("deg").to_owned();
                    match (n(x).as_str(), n(y).as_str(), n(z).as_str()) {
                        ("0", "0", "1") => (*a).to_owned(),
                        ("1", "0", "0") => format!("x {a}"),
                        ("0", "1", "0") => format!("y {a}"),
                        (x, y, z) => format!("{x} {y} {z} {a}"),
                    }
                }
                _ => s,
            }
        }
        "text-decoration-line" => {
            let order = ["underline", "overline", "line-through", "blink"];
            in_order(&s, &order)
        }
        "scroll-snap-type" => s.trim_end_matches(" proximity").to_owned(),
        // The box a shape is drawn in by default.
        "clip-path" => s
            .strip_suffix(" border-box")
            .filter(|t| t.ends_with(')'))
            .map(str::to_owned)
            .unwrap_or(s),
        "border-image-slice" if s.starts_with("fill ") => format!("{} fill", &s[5..]),
        "border-image-repeat" => match s.split_once(' ') {
            Some((a, b)) if a == b => a.to_owned(),
            _ => s,
        },
        "paint-order" if s != "normal" => {
            const ORDER: [&str; 3] = ["fill", "stroke", "markers"];
            let given = split_top(&s, ' ');
            // The fewest leading words that still imply this order.
            let complete = |n: usize| -> Vec<&str> {
                let mut v = given[..n].to_vec();
                v.extend(ORDER.iter().filter(|w| !given[..n].contains(w)));
                v
            };
            let all = complete(given.len());
            let n = (1..=given.len())
                .find(|&n| complete(n) == all)
                .unwrap_or(given.len());
            given[..n].join(" ")
        }
        "font-size-adjust" => s.trim_start_matches("ex-height ").to_owned(),
        "font-style" if s == "oblique 0deg" => "normal".into(),
        "font-variant-alternates" => {
            let mut words = split_top(&s, ' ');
            let order = [
                "stylistic",
                "historical-forms",
                "styleset",
                "character-variant",
                "swash",
            ];
            let place = |w: &&str| order.iter().position(|o| w.split('(').next() == Some(*o));
            words.sort_by_key(|w| place(w).unwrap_or(order.len()));
            words.join(" ")
        }
        "text-underline-position" => in_order(&s, &["from-font", "under", "left", "right"]),
        "text-indent" => {
            let mut words = split_top(&s, ' ');
            words.sort_by_key(|w| match *w {
                "hanging" => 1,
                "each-line" => 2,
                _ => 0,
            });
            words.join(" ")
        }
        "position-area" => crate::properties::position_area_text(&s).unwrap_or(s),
        "position-visibility" if s == "anchors-visible" => "anchor-visible".into(),
        "text-box-edge" if s == "text text" => "text".into(),
        "text-box" if s != "normal" => {
            let (mut trim, mut edge) = ("trim-both", Vec::new());
            for w in s.split(' ') {
                if w == "none" || w.starts_with("trim-") {
                    trim = w;
                } else if w != "auto" {
                    edge.push(w);
                }
            }
            if edge == ["text", "text"] {
                edge.pop();
            }
            let edge = edge.join(" ");
            match (trim, edge.is_empty()) {
                ("none", true) => "normal".into(),
                (trim, true) => trim.into(),
                ("trim-both", false) => edge,
                (trim, false) => format!("{trim} {edge}"),
            }
        }
        _ if prop.starts_with("border-") && prop.ends_with("-radius") => {
            match split_top(&s, ' ')[..] {
                [a, b] if a == b => a.to_owned(),
                _ => s,
            }
        }
        "contain" => {
            let order = ["size", "inline-size", "layout", "style", "paint"];
            in_order(&s, &order)
        }
        "box-shadow" | "text-shadow" => shadow(&s),
        "font-family" => split_top(&s, ',')
            .into_iter()
            .map(family)
            .collect::<Vec<_>>()
            .join(", "),
        "counter-reset" | "counter-set" | "counter-increment" if s != "none" => {
            let default = if prop == "counter-increment" {
                "1"
            } else {
                "0"
            };
            let comps = split_top(&s, ' ');
            let mut out: Vec<String> = Vec::new();
            let mut i = 0;
            while i < comps.len() {
                let name = comps[i];
                let n = comps
                    .get(i + 1)
                    .filter(|c| is_numeric(c))
                    .map(|c| (*c).to_owned());
                i += if n.is_some() { 2 } else { 1 };
                out.push(format!(
                    "{name} {}",
                    n.unwrap_or_else(|| default.to_owned())
                ));
            }
            out.join(" ")
        }
        "aspect-ratio" => {
            let auto = s.split(' ').any(|w| w == "auto");
            let ratio = s
                .split(' ')
                .filter(|w| *w != "auto")
                .collect::<Vec<_>>()
                .join(" ");
            let ratio = if ratio.is_empty() {
                return s;
            } else if ratio.contains('/') {
                ratio
            } else {
                format!("{ratio} / 1")
            };
            if auto { format!("auto {ratio}") } else { ratio }
        }
        "color-scheme" if s.split(' ').any(|w| w == "only") => {
            let rest = s
                .split(' ')
                .filter(|w| *w != "only")
                .collect::<Vec<_>>()
                .join(" ");
            format!("{rest} only")
        }
        "grid-row-start" | "grid-row-end" | "grid-column-start" | "grid-column-end" => {
            grid_line(&s)
        }
        "grid-template-areas" if s != "none" => split_top(&s, ' ')
            .into_iter()
            .map(|row| {
                unquote(row).map_or_else(
                    || row.to_owned(),
                    |r| quote(&r.split_whitespace().collect::<Vec<_>>().join(" ")),
                )
            })
            .collect::<Vec<_>>()
            .join(" "),
        "grid-auto-flow" => match s.as_str() {
            "row dense" | "dense row" => "dense".into(),
            "dense column" => "column dense".into(),
            _ => s,
        },
        "animation-name" => per_layer(&s, |n| match unquote(n) {
            Some(name)
                if n.starts_with('"')
                    && is_ident(&name)
                    && !reserved(&name.to_ascii_lowercase()) =>
            {
                name
            }
            _ => n.to_owned(),
        }),
        "font-feature-settings" if s != "normal" => per_layer(&s, |f| match f.rsplit_once(' ') {
            Some((tag, "1" | "on")) => tag.to_owned(),
            Some((tag, "off")) => format!("{tag} 0"),
            _ => f.to_owned(),
        }),
        "stroke-dasharray" if !s.contains(',') => s.split(' ').collect::<Vec<_>>().join(", "),
        _ => s,
    }
}

/// The keywords of `s` in the property's canonical `order`.
fn in_order(s: &str, order: &[&str]) -> String {
    let found: Vec<&str> = order
        .iter()
        .copied()
        .filter(|o| s.split(' ').any(|w| w == *o))
        .collect();
    if found.is_empty() {
        s.to_owned()
    } else {
        found.join(" ")
    }
}

/// Multi-keyword `display` values in canonical order, defaults dropped.
fn display_words(s: &str) -> String {
    let has = |w: &str| s.split(' ').any(|x| x == w);
    let inside = ["flow-root", "flex", "grid", "table", "ruby", "math"]
        .into_iter()
        .find(|w| has(w));
    if !s.contains(' ') {
        return s.to_owned();
    }
    if has("list-item") {
        let mut out = String::new();
        if has("inline") {
            out.push_str("inline ");
        }
        if has("flow-root") {
            out.push_str("flow-root ");
        }
        out.push_str("list-item");
        return out;
    }
    match (inside, has("inline")) {
        (None, true) => "inline".into(),
        (None, false) => "block".into(),
        (Some("flow-root"), true) => "inline-block".into(),
        (Some(i @ ("ruby" | "math")), true) => i.to_owned(),
        (Some(i @ ("ruby" | "math")), false) => format!("block {i}"),
        (Some(i), true) => format!("inline-{i}"),
        (Some(i), false) => i.to_owned(),
    }
}

/// `span Foo 2` → `span 2 Foo` (Chrome's component order).
pub(crate) fn grid_line(s: &str) -> String {
    let comps: Vec<&str> = s.split(' ').collect();
    if comps.len() < 2 {
        return s.to_owned();
    }
    let span = comps.contains(&"span");
    let int = comps.iter().find(|c| is_numeric(c));
    let ident = comps.iter().find(|c| **c != "span" && !is_numeric(c));
    let mut out = Vec::new();
    if span {
        out.push("span");
    }
    out.extend(int.copied());
    out.extend(ident.copied());
    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_have_six_significant_digits() {
        for (v, want) in [
            (100.0, "100"),
            (1.234567, "1.23457"),
            (1234567.0, "1.23457e+06"),
            (0.0000001, "1e-07"),
            (33.33333333, "33.3333"),
            (-0.0, "0"),
            (0.5, "0.5"),
        ] {
            assert_eq!(num(v), want, "{v}");
        }
    }

    #[test]
    fn values_canonicalise_like_chrome() {
        for (prop, v, want) in [
            ("width", "0", "0px"),
            ("width", "10.50Px", "10.5px"),
            ("width", ".5em", "0.5em"),
            ("width", "calc(1px + 2px)", "calc(3px)"),
            ("width", "calc(10px*2 + 1em)", "calc(1em + 20px)"),
            ("width", "calc(2 * (5px + 5%))", "calc(10% + 10px)"),
            ("width", "calc(100%/3)", "calc(33.3333%)"),
            ("width", "calc(-10px + 100%)", "calc(100% - 10px)"),
            (
                "width",
                "calc(50% - (10px + 1em))",
                "calc(50% - 1em - 10px)",
            ),
            ("width", "calc(1in + 1px)", "calc(97px)"),
            ("width", "max(1px,2px)", "calc(2px)"),
            ("width", "min(10px, 5vw)", "min(10px, 5vw)"),
            ("width", "round(10.5px, 1px)", "calc(11px)"),
            ("opacity", "50%", "0.5"),
            ("z-index", "010", "10"),
            ("color", "#12345678", "rgba(18, 52, 86, 0.47)"),
            ("color", "hsl(120 50% 50% / .5)", "rgba(64, 191, 64, 0.5)"),
            ("color", "oklch(70% 0.1 200)", "oklch(0.7 0.1 200)"),
            ("color", "lab(50% 40 59)", "lab(50 40 59)"),
            ("color", "currentColor", "currentcolor"),
            ("color", "hwb(0 0% 0%)", "rgb(255, 0, 0)"),
            ("background-image", "url('a b.png')", "url(\"a b.png\")"),
            (
                "transform",
                "translate(10px,20px) rotate(0)",
                "translate(10px, 20px) rotate(0deg)",
            ),
            ("display", "inline flex", "inline-flex"),
            (
                "box-shadow",
                "inset 0 1px 2px rgba(0,0,0,.1)",
                "rgba(0, 0, 0, 0.1) 0px 1px 2px inset",
            ),
            (
                "font-family",
                "'Times New Roman', Arial Black, \"Arial\", SERIF, \"serif\"",
                "\"Times New Roman\", \"Arial Black\", Arial, serif, \"serif\"",
            ),
            ("transform-origin", "top", "center top"),
            ("background-position", "top left", "left top"),
            ("background-repeat", "repeat no-repeat", "repeat-x"),
            ("background-size", "10px", "10px auto"),
            ("aspect-ratio", "16/9", "16 / 9"),
            ("counter-reset", "a 0 b", "a 0 b 0"),
            ("grid-row-start", "span Foo 2", "span 2 Foo"),
            ("animation-name", "Spin", "Spin"),
            ("will-change", "Transform", "Transform"),
            ("color-scheme", "only light", "light only"),
            (
                "transition-timing-function",
                "steps(4, end), linear(0, 1)",
                "steps(4), linear(0 0%, 1 100%)",
            ),
            ("clip", "rect(0 0 0 0)", "rect(0px, 0px, 0px, 0px)"),
            (
                "clip-path",
                "circle(10px at 0 0)",
                "circle(10px at 0px 0px)",
            ),
            (
                "background-image",
                "linear-gradient(to bottom, red, blue)",
                "linear-gradient(red, blue)",
            ),
            ("content", "'a\"b'", "\"a\\\"b\""),
        ] {
            assert_eq!(canon(prop, v), want, "{prop}: {v}");
        }
    }
}
