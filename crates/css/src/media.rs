//! `@media` queries (evaluated per `compute_styles` call against the
//! [`MediaContext`]) and `@supports` conditions (evaluated at parse time).

use cssparser::{Parser, Token};
use lumen_common::style::{ColorScheme, MediaContext};

use crate::properties::{ValueCtx, lookup, parse_value_text};
use crate::selectors::parse_selector_list;
use crate::values::{LenCtx, PResult, fail, ident_lower, len_from_dimension, lower};

/// A media query list; empty matches everything.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct MediaList {
    queries: Vec<MediaQuery>,
}

#[derive(Clone, Debug, PartialEq)]
struct MediaQuery {
    negated: bool,
    /// `None` = `all`.
    media_type: Option<MediaType>,
    cond: Option<Cond>,
}

/// A media type of a query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MediaType {
    Screen,
    /// Matches while the document is laid out for printing.
    Print,
    /// A type Lumen never is (speech, tv, …) or an invalid query.
    Never,
}

#[derive(Clone, Debug, PartialEq)]
enum Cond {
    Not(Box<Cond>),
    And(Vec<Cond>),
    Or(Vec<Cond>),
    Feature(Feature),
    /// Unknown / unparsable: evaluates to false.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    Lt,
    Le,
    Eq,
    Ge,
    Gt,
}

impl Op {
    fn flip(self) -> Op {
        match self {
            Op::Lt => Op::Gt,
            Op::Le => Op::Ge,
            Op::Eq => Op::Eq,
            Op::Ge => Op::Le,
            Op::Gt => Op::Lt,
        }
    }

    fn test(self, a: f32, b: f32) -> bool {
        const EPS: f32 = 1e-4;
        match self {
            Op::Lt => a < b - EPS,
            Op::Le => a <= b + EPS,
            Op::Eq => (a - b).abs() <= EPS,
            Op::Ge => a >= b - EPS,
            Op::Gt => a > b + EPS,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum MValue {
    /// Length (specified), number, ratio or resolution (dppx) as a number.
    Length(crate::values::LenSpec),
    Number(f32),
    Ident(String),
}

#[derive(Clone, Debug, PartialEq)]
struct Feature {
    name: String,
    /// `(name)` boolean context when empty; otherwise `name <op> value` tests.
    tests: Vec<(Op, MValue)>,
}

impl MediaList {
    /// Does the list match `ctx`? An empty list matches.
    pub fn matches(&self, ctx: &MediaContext) -> bool {
        self.queries.is_empty() || self.queries.iter().any(|q| q.matches(ctx))
    }
}

impl MediaQuery {
    fn matches(&self, ctx: &MediaContext) -> bool {
        let type_matches = match self.media_type {
            None => true,
            Some(MediaType::Screen) => !ctx.print,
            Some(MediaType::Print) => ctx.print,
            Some(MediaType::Never) => false,
        };
        if !type_matches {
            return self.negated;
        }
        let r = self.cond.as_ref().map_or(Some(true), |c| c.eval(ctx));
        r.is_some_and(|r| r != self.negated)
    }
}

impl Cond {
    /// `None`: unknown (what is not understood says nothing, nor does its
    /// opposite).
    fn eval(&self, ctx: &MediaContext) -> Option<bool> {
        let any = |v: &[Cond], decisive: bool| {
            let mut out = Some(!decisive);
            for c in v {
                match c.eval(ctx) {
                    Some(b) if b == decisive => return Some(decisive),
                    None => out = None,
                    _ => {}
                }
            }
            out
        };
        match self {
            Cond::Not(c) => c.eval(ctx).map(|b| !b),
            Cond::And(v) => any(v, false),
            Cond::Or(v) => any(v, true),
            Cond::Feature(f) => f.eval(ctx),
            Cond::Unknown => None,
        }
    }
}

impl Feature {
    fn eval(&self, ctx: &MediaContext) -> Option<bool> {
        let lctx = LenCtx::approx(16.0, ctx.viewport.width, ctx.viewport.height);
        let num = |v: &MValue| -> Option<f32> {
            match v {
                MValue::Length(l) => l.eval(&lctx).map(|l| l.resolve(0.0)),
                MValue::Number(n) => Some(*n),
                MValue::Ident(_) => None,
            }
        };
        let (w, h) = (ctx.viewport.width, ctx.viewport.height);
        let numeric = |actual: f32| -> bool {
            if self.tests.is_empty() {
                return actual != 0.0;
            }
            self.tests
                .iter()
                .all(|(op, v)| num(v).is_some_and(|x| op.test(actual, x)))
        };
        let ident = |accepted: &[&str], boolean: bool| -> bool {
            if self.tests.is_empty() {
                return boolean;
            }
            self.tests.iter().all(|(op, v)| {
                *op == Op::Eq && matches!(v, MValue::Ident(i) if accepted.contains(&i.as_str()))
            })
        };
        Some(match self.name.as_str() {
            "width" | "device-width" | "inline-size" => numeric(w),
            "height" | "device-height" | "block-size" => numeric(h),
            "aspect-ratio" | "device-aspect-ratio" => numeric(if h > 0.0 { w / h } else { 0.0 }),
            "resolution" | "-webkit-device-pixel-ratio" | "device-pixel-ratio" => {
                numeric(ctx.device_pixel_ratio)
            }
            "orientation" => ident(
                if h >= w {
                    &["portrait"]
                } else {
                    &["landscape"]
                },
                true,
            ),
            "color" => numeric(8.0),
            "color-index" | "monochrome" | "grid" => numeric(0.0),
            "prefers-color-scheme" => ident(
                match ctx.color_scheme {
                    ColorScheme::Light => &["light"],
                    ColorScheme::Dark => &["dark"],
                },
                true,
            ),
            "prefers-reduced-motion" | "prefers-reduced-transparency" | "prefers-reduced-data" => {
                ident(&["no-preference"], false)
            }
            "prefers-contrast" => ident(&["no-preference"], false),
            "forced-colors" | "inverted-colors" => ident(&["none"], false),
            "hover" | "any-hover" => ident(&["hover"], true),
            "pointer" | "any-pointer" => ident(&["fine"], true),
            "scripting" => {
                if ctx.scripting {
                    ident(&["enabled"], true)
                } else {
                    ident(&["none"], false)
                }
            }
            "update" if ctx.print => ident(&["none"], false),
            "update" => ident(&["fast"], true),
            "display-mode" => ident(&["browser"], true),
            "color-gamut" => ident(&["srgb"], true),
            "dynamic-range" | "video-dynamic-range" => ident(&["standard"], true),
            "overflow-block" if ctx.print => ident(&["paged"], true),
            "overflow-block" => ident(&["scroll"], true),
            "overflow-inline" if ctx.print => ident(&["none"], false),
            "overflow-inline" => ident(&["scroll"], true),
            _ => return None,
        })
    }
}

/// The `sizes` of an image: the length of the first entry whose condition
/// holds, in px.
pub(crate) fn source_size(text: &str, ctx: &MediaContext) -> Option<f32> {
    let lctx = LenCtx::approx(16.0, ctx.viewport.width, ctx.viewport.height);
    let mut found = None;
    let _ = Parser::new(text).parse_comma_separated(|i| -> PResult<()> {
        let entry = i.try_parse(|i| -> PResult<Option<f32>> {
            let length = |i: &mut Parser<'_>| -> PResult<f32> {
                let spec = crate::values::parse_length(i, crate::values::L_NONNEG)?;
                i.expect_exhausted()?;
                match spec.eval(&lctx) {
                    Some(l) => Ok(l.resolve(0.0).max(0.0)),
                    None => fail(),
                }
            };
            if let Ok(px) = i.try_parse(length) {
                return Ok(Some(px));
            }
            let cond = parse_condition(i, true)?;
            let px = length(i)?;
            Ok((cond.eval(ctx) == Some(true)).then_some(px))
        });
        if let Ok(Some(px)) = entry {
            found.get_or_insert(px);
        }
        // (What does not parse is no entry.)
        while i.next().is_ok() {}
        Ok(())
    });
    found
}

/// Parse a media query list from text (`media` attributes, `matchMedia`).
pub(crate) fn parse_media_str(text: &str) -> MediaList {
    parse_media_list(&mut Parser::new(text))
}

/// Parse a media query list (the `@media` prelude). Never fails: invalid
/// queries become `not all`.
pub(crate) fn parse_media_list(input: &mut Parser<'_>) -> MediaList {
    let mut queries = Vec::new();
    if input.is_exhausted() {
        return MediaList { queries };
    }
    let _ = input.parse_comma_separated(|i| -> PResult<()> {
        let q = i.try_parse(parse_query).unwrap_or_else(|_| {
            while i.next().is_ok() {}
            MediaQuery {
                negated: false,
                media_type: Some(MediaType::Never),
                cond: None,
            }
        });
        queries.push(q);
        Ok(())
    });
    MediaList { queries }
}

fn parse_query(input: &mut Parser<'_>) -> PResult<MediaQuery> {
    // `[not|only]? <type> [and <condition-without-or>]?` or `<condition>`.
    let typed = input.try_parse(|i| -> PResult<MediaQuery> {
        let mut negated = false;
        let mut id = ident_lower(i)?;
        if id == "not" || id == "only" {
            negated = id == "not";
            id = ident_lower(i)?;
        }
        let media_type = match id.as_str() {
            "all" => None,
            "screen" => Some(MediaType::Screen),
            "print" => Some(MediaType::Print),
            "and" | "or" | "not" | "only" | "layer" => return fail(),
            _ => Some(MediaType::Never),
        };
        let cond = if i.try_parse(|i| i.expect_ident_matching("and")).is_ok() {
            Some(parse_condition(i, false)?)
        } else {
            None
        };
        i.expect_exhausted()?;
        Ok(MediaQuery {
            negated,
            media_type,
            cond,
        })
    });
    if let Ok(q) = typed {
        return Ok(q);
    }
    let cond = parse_condition(input, true)?;
    input.expect_exhausted()?;
    Ok(MediaQuery {
        negated: false,
        media_type: None,
        cond: Some(cond),
    })
}

fn parse_condition(input: &mut Parser<'_>, allow_or: bool) -> PResult<Cond> {
    if input.try_parse(|i| i.expect_ident_matching("not")).is_ok() {
        return Ok(Cond::Not(Box::new(parse_in_parens(input)?)));
    }
    let first = parse_in_parens(input)?;
    let mut items = vec![first];
    let mut kind: Option<bool> = None; // Some(true) = and, Some(false) = or
    loop {
        let state = input.state();
        let Ok(word) = ident_lower(input) else {
            input.reset(&state);
            break;
        };
        let is_and = match word.as_str() {
            "and" => true,
            "or" if allow_or => false,
            _ => {
                input.reset(&state);
                break;
            }
        };
        if kind.is_some_and(|k| k != is_and) {
            return fail();
        }
        kind = Some(is_and);
        items.push(parse_in_parens(input)?);
    }
    Ok(match kind {
        None => items.pop().expect("one item"),
        Some(true) => Cond::And(items),
        Some(false) => Cond::Or(items),
    })
}

fn parse_in_parens(input: &mut Parser<'_>) -> PResult<Cond> {
    match input.next()?.clone() {
        Token::ParenthesisBlock => input.parse_nested_block(|i| {
            if let Ok(c) = i.try_parse(|i| -> PResult<Cond> {
                let c = parse_condition(i, true)?;
                i.expect_exhausted()?;
                Ok(c)
            }) {
                return Ok(c);
            }
            if let Ok(f) = i.try_parse(|i| -> PResult<Feature> {
                let f = parse_feature(i)?;
                i.expect_exhausted()?;
                Ok(f)
            }) {
                return Ok(Cond::Feature(f));
            }
            while i.next().is_ok() {}
            Ok(Cond::Unknown)
        }),
        Token::Function(_) => input.parse_nested_block(|i| {
            while i.next().is_ok() {}
            Ok(Cond::Unknown)
        }),
        _ => fail(),
    }
}

fn parse_op(input: &mut Parser<'_>) -> PResult<Op> {
    let first = match input.next()? {
        Token::Delim('<') => Op::Lt,
        Token::Delim('>') => Op::Gt,
        Token::Delim('=') => return Ok(Op::Eq),
        _ => return fail(),
    };
    let state = input.state();
    if let Ok(Token::Delim('=')) = input.next_including_whitespace() {
        return Ok(if first == Op::Lt { Op::Le } else { Op::Ge });
    }
    input.reset(&state);
    Ok(first)
}

fn parse_mvalue(input: &mut Parser<'_>) -> PResult<MValue> {
    let state = input.state();
    let tok = input.next()?.clone();
    match &tok {
        Token::Number { value, .. } => {
            // Ratio `a / b`?
            if input.try_parse(|i| i.expect_delim('/')).is_ok() {
                let b = input.expect_number()?;
                return Ok(MValue::Number(if b == 0.0 {
                    f32::INFINITY
                } else {
                    value / b
                }));
            }
            Ok(MValue::Number(*value))
        }
        Token::Dimension { value, unit, .. } => {
            let u = lower(unit);
            let dppx = match &*u {
                "dppx" | "x" => Some(*value),
                "dpi" => Some(value / 96.0),
                "dpcm" => Some(value * 2.54 / 96.0),
                _ => None,
            };
            if let Some(d) = dppx {
                return Ok(MValue::Number(d));
            }
            match len_from_dimension(*value, unit) {
                Some(l) => Ok(MValue::Length(crate::values::LenSpec::Len(l))),
                None => fail(),
            }
        }
        Token::Ident(id) => Ok(MValue::Ident(id.to_ascii_lowercase())),
        Token::Function(_) => {
            input.reset(&state);
            Ok(MValue::Length(crate::values::parse_length(
                input,
                crate::values::LP,
            )?))
        }
        _ => fail(),
    }
}

fn parse_feature(input: &mut Parser<'_>) -> PResult<Feature> {
    // `name`, `name: value`, `name op value`, `value op name [op value]`.
    if let Ok(f) = input.try_parse(|i| -> PResult<Feature> {
        let name = ident_lower(i)?;
        if i.is_exhausted() {
            return Ok(Feature {
                name,
                tests: Vec::new(),
            });
        }
        if i.try_parse(|i| i.expect_colon()).is_ok() {
            let v = parse_mvalue(i)?;
            let n = name.strip_prefix("-webkit-").unwrap_or(&name);
            let (op, n) = if let Some(r) = n.strip_prefix("min-") {
                (Op::Ge, r)
            } else if let Some(r) = n.strip_prefix("max-") {
                (Op::Le, r)
            } else {
                (Op::Eq, n)
            };
            let n = n.strip_prefix("-moz-").unwrap_or(n);
            return Ok(Feature {
                name: n.to_owned(),
                tests: vec![(op, v)],
            });
        }
        let op = parse_op(i)?;
        let v = parse_mvalue(i)?;
        Ok(Feature {
            name,
            tests: vec![(op, v)],
        })
    }) {
        return Ok(f);
    }
    let v1 = parse_mvalue(input)?;
    let op1 = parse_op(input)?;
    let name = ident_lower(input)?;
    let mut tests = vec![(op1.flip(), v1)];
    if let Ok(op2) = input.try_parse(parse_op) {
        tests.push((op2, parse_mvalue(input)?));
    }
    Ok(Feature { name, tests })
}

// ---------------------------------------------------------------------------
// @supports
// ---------------------------------------------------------------------------

/// Evaluate an `@supports` condition. Invalid syntax → `false`.
pub(crate) fn parse_supports(input: &mut Parser<'_>) -> bool {
    let r = input.try_parse(|i| -> PResult<bool> {
        let v = supports_condition(i)?;
        i.expect_exhausted()?;
        Ok(v)
    });
    if r.is_err() {
        while input.next().is_ok() {}
    }
    r.unwrap_or(false)
}

fn supports_condition(input: &mut Parser<'_>) -> PResult<bool> {
    if input.try_parse(|i| i.expect_ident_matching("not")).is_ok() {
        return Ok(!supports_in_parens(input)?);
    }
    let mut acc = supports_in_parens(input)?;
    let mut kind: Option<bool> = None;
    loop {
        let state = input.state();
        let Ok(word) = ident_lower(input) else {
            input.reset(&state);
            break;
        };
        let is_and = match word.as_str() {
            "and" => true,
            "or" => false,
            _ => {
                input.reset(&state);
                break;
            }
        };
        if kind.is_some_and(|k| k != is_and) {
            return fail();
        }
        kind = Some(is_and);
        let rhs = supports_in_parens(input)?;
        acc = if is_and { acc && rhs } else { acc || rhs };
    }
    Ok(acc)
}

fn supports_in_parens(input: &mut Parser<'_>) -> PResult<bool> {
    match input.next()?.clone() {
        Token::ParenthesisBlock => input.parse_nested_block(|i| {
            if let Ok(v) = i.try_parse(|i| -> PResult<bool> {
                let v = supports_condition(i)?;
                i.expect_exhausted()?;
                Ok(v)
            }) {
                return Ok(v);
            }
            if let Ok(v) = i.try_parse(supports_decl) {
                return Ok(v);
            }
            while i.next().is_ok() {}
            Ok(false)
        }),
        Token::Function(name) => {
            let name = lower(&name).into_owned();
            input.parse_nested_block(|i| {
                let v = if name == "selector" {
                    i.try_parse(|i| -> PResult<bool> {
                        let list = parse_selector_list(i)?;
                        Ok(!list.iter().any(|s| s.never_matches()))
                    })
                    .unwrap_or(false)
                } else {
                    false
                };
                while i.next().is_ok() {}
                Ok(v)
            })
        }
        _ => fail(),
    }
}

/// `name: value` → is the declaration supported?
fn supports_decl(input: &mut Parser<'_>) -> PResult<bool> {
    let name = input.expect_ident()?.clone();
    input.expect_colon()?;
    let start = input.position();
    while input.next().is_ok() {}
    let text = input.slice_from(start).trim();
    if name.starts_with("--") {
        return Ok(true);
    }
    Ok(declaration_valid(&name, text).unwrap_or(false))
}

/// `CSS.supports(conditionText)`: an `@supports` condition, or a bare
/// declaration (`display: grid`) as if parenthesized (Chrome).
pub(crate) fn supports_str(text: &str) -> bool {
    parse_supports(&mut Parser::new(text))
        || (!text.trim_start().starts_with('(')
            && parse_supports(&mut Parser::new(&format!("({text})"))))
}

/// Whether `value` parses for property `name` (CSS-wide keywords and
/// `var()` always do); `None` when the engine does not model `name`.
pub(crate) fn declaration_valid(name: &str, value: &str) -> Option<bool> {
    let lname = lower(name);
    let name = crate::cssom::alias(&lname);
    let value = value.trim();
    let lower_value = value.to_ascii_lowercase();
    if matches!(
        lower_value.as_str(),
        "initial" | "inherit" | "unset" | "revert" | "revert-layer"
    ) {
        let known = lookup(name).is_some()
            || name == "all"
            || crate::other::find(name).is_some()
            || crate::cssom::shorthand(name)
                .is_some_and(|s| s.longhands.iter().any(|l| crate::other::find(l).is_some()));
        return known.then_some(true);
    }
    match crate::sheet::substituted(name, value) {
        Ok(true) => {
            let known = lookup(name).is_some()
                || crate::other::find(name).is_some()
                || crate::cssom::shorthand(name).is_some();
            return known.then(|| crate::subst::well_formed(value));
        }
        Ok(false) => {}
        Err(_) => return Some(false),
    }
    if name == "all" {
        return Some(false);
    }
    let Some(prop) = lookup(name) else {
        let known = crate::other::find(name).is_some() || crate::cssom::shorthand(name).is_some();
        return known.then(|| crate::sheet::other_values(name, value).is_some());
    };
    let value = crate::sheet::legacy_value(name, value);
    Some(parse_value_text(prop, &value, &ValueCtx { base: None }).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::geom::Size;

    fn mq(s: &str, w: f32) -> bool {
        let list = parse_media_list(&mut Parser::new(s));
        list.matches(&MediaContext {
            viewport: Size::new(w, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: lumen_common::style::ColorScheme::Light,
            scripting: false,
            print: false,
        })
    }

    #[test]
    fn media_queries() {
        assert!(mq("", 800.0));
        assert!(mq("screen", 800.0));
        assert!(mq("all", 800.0));
        assert!(!mq("print", 800.0));
        assert!(mq("not print", 800.0));
        assert!(mq("print, screen", 800.0));
        assert!(mq("(max-width: 600px)", 500.0));
        assert!(!mq("(max-width: 600px)", 700.0));
        assert!(mq("screen and (min-width: 40em)", 700.0));
        assert!(!mq("screen and (min-width: 50em)", 700.0));
        assert!(mq("(width >= 600px)", 600.0));
        assert!(mq("(400px <= width <= 700px)", 500.0));
        assert!(!mq("(400px < width < 700px)", 700.0));
        assert!(mq("(prefers-color-scheme: light)", 500.0));
        assert!(!mq("(prefers-color-scheme: dark)", 500.0));
        assert!(mq("not (prefers-color-scheme: dark)", 500.0));
        let dark = parse_media_list(&mut Parser::new("(prefers-color-scheme: dark)"));
        assert!(dark.matches(&MediaContext {
            viewport: Size::new(500.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Dark,
            scripting: false,
            print: false,
        }));
        assert!(mq("(scripting: none)", 500.0));
        assert!(!mq("(scripting)", 500.0));
        let scripted = MediaContext {
            viewport: Size::new(500.0, 600.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: true,
            print: false,
        };
        for (q, want) in [
            ("(scripting: enabled)", true),
            ("(scripting)", true),
            ("(scripting: none)", false),
        ] {
            assert_eq!(
                parse_media_list(&mut Parser::new(q)).matches(&scripted),
                want,
                "{q}"
            );
        }
        assert!(mq("(min-width: 100px) and (max-width: 900px)", 500.0));
        assert!(mq("(max-width: 100px) or (orientation: portrait)", 500.0));
        assert!(!mq("(unknown-feature: 3)", 500.0));
        assert!(!mq("garbage!!", 500.0));
        assert!(mq("garbage!!, screen", 500.0));
        assert!(mq("(-webkit-min-device-pixel-ratio: 1)", 500.0));
        assert!(!mq("(min-resolution: 2dppx)", 500.0));
        assert!(mq("only screen and (max-width: 600px)", 500.0));
    }

    #[test]
    fn print_media_type_matches_while_printing() {
        let printing = MediaContext {
            viewport: Size::new(720.0, 1048.0),
            device_pixel_ratio: 1.0,
            color_scheme: ColorScheme::Light,
            scripting: false,
            print: true,
        };
        for (q, want) in [
            ("print", true),
            ("screen", false),
            ("not screen", true),
            ("only print and (min-width: 700px)", true),
            ("print and (min-width: 721px)", false),
            ("all", true),
            ("speech", false),
            ("(overflow-block: paged)", true),
            ("(update)", false),
        ] {
            assert_eq!(
                parse_media_list(&mut Parser::new(q)).matches(&printing),
                want,
                "{q}"
            );
        }
        assert!(!mq("(overflow-block: paged)", 500.0));
    }

    fn sup(s: &str) -> bool {
        parse_supports(&mut Parser::new(s))
    }

    #[test]
    fn supports() {
        assert!(sup("(display: grid)"));
        assert!(!sup("(display: bogus)"));
        assert!(!sup("(bogus-prop: 1)"));
        assert!(sup("not (display: bogus)"));
        assert!(sup("(display: flex) and (color: red)"));
        assert!(sup("(display: bogus) or (color: red)"));
        assert!(sup("(--x: anything)"));
        assert!(sup("selector(a > b)"));
        assert!(sup("selector(a::before)"));
        assert!(sup("selector(a::-webkit-scrollbar)"));
        assert!(!sup("selector(a::-webkit-scrollbar-thumb)"));
        assert!(!sup("font-tech(color-COLRv1)"));
    }
}
