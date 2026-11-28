//! Specified values shared by many properties: lengths (with `calc()`,
//! `min()`, `max()`, `clamp()`), numbers and colors, plus their parsers.
//!
//! Lengths are kept *specified* (unit + value, or a calc tree) until style
//! computation, because `em`, `rem` and viewport units depend on the element.

use std::borrow::Cow;
use std::sync::Arc;

use cssparser::{ParseError, Parser, Token};
use lumen_common::style::Color;

/// Parse result used throughout the crate (our errors carry no payload).
pub(crate) type PResult<T> = Result<T, ParseError<()>>;

/// A generic parse failure.
pub(crate) fn fail<T>() -> PResult<T> {
    Err(ParseError::unexpected_token())
}

/// ASCII-lowercase without allocating when already lowercase.
pub(crate) fn lower(s: &str) -> Cow<'_, str> {
    if s.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(s.to_ascii_lowercase())
    } else {
        Cow::Borrowed(s)
    }
}

/// Next token must be an identifier; returned lowercase.
pub(crate) fn ident_lower(input: &mut Parser<'_>) -> PResult<String> {
    Ok(input.expect_ident()?.to_ascii_lowercase())
}

/// Length units after conversion of absolute units to px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Unit {
    Px,
    Em,
    Rem,
    Vw,
    Vh,
    Vmin,
    Vmax,
    /// The value is a fraction (`50%` → `0.5`).
    Percent,
}

/// A single-unit length.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Len {
    pub v: f32,
    pub unit: Unit,
}

impl Len {
    pub const ZERO: Len = Len {
        v: 0.0,
        unit: Unit::Px,
    };

    pub const fn px(v: f32) -> Len {
        Len { v, unit: Unit::Px }
    }

    pub const fn em(v: f32) -> Len {
        Len { v, unit: Unit::Em }
    }

    pub const fn pct(fraction: f32) -> Len {
        Len {
            v: fraction,
            unit: Unit::Percent,
        }
    }

    fn resolve(self, ctx: &LenCtx) -> CalcVal {
        let px = match self.unit {
            Unit::Px => self.v,
            Unit::Em => self.v * ctx.em,
            Unit::Rem => self.v * ctx.rem,
            Unit::Vw => self.v * ctx.vw / 100.0,
            Unit::Vh => self.v * ctx.vh / 100.0,
            Unit::Vmin => self.v * ctx.vw.min(ctx.vh) / 100.0,
            Unit::Vmax => self.v * ctx.vw.max(ctx.vh) / 100.0,
            Unit::Percent => {
                return CalcVal::Len {
                    px: 0.0,
                    pct: self.v,
                };
            }
        };
        CalcVal::Len { px, pct: 0.0 }
    }
}

/// Converts a dimension unit to a [`Len`]; `None` for unknown units.
pub(crate) fn len_from_dimension(value: f32, unit: &str) -> Option<Len> {
    let l = |v: f32, unit: Unit| Some(Len { v, unit });
    match &*lower(unit) {
        "px" => l(value, Unit::Px),
        "em" => l(value, Unit::Em),
        "rem" => l(value, Unit::Rem),
        // Approximations: `ex`/`ch` ≈ 0.5em, `lh` ≈ normal line height.
        "ex" | "ch" | "cap" | "ic" => l(value * 0.5, Unit::Em),
        "rex" | "rch" => l(value * 0.5, Unit::Rem),
        "lh" => l(value * 1.2, Unit::Em),
        "rlh" => l(value * 1.2, Unit::Rem),
        "pt" => l(value * 96.0 / 72.0, Unit::Px),
        "pc" => l(value * 16.0, Unit::Px),
        "in" => l(value * 96.0, Unit::Px),
        "cm" => l(value * 96.0 / 2.54, Unit::Px),
        "mm" => l(value * 96.0 / 25.4, Unit::Px),
        "q" => l(value * 96.0 / 101.6, Unit::Px),
        "vw" | "svw" | "lvw" | "dvw" | "cqw" | "cqi" => l(value, Unit::Vw),
        "vh" | "svh" | "lvh" | "dvh" | "cqh" | "cqb" => l(value, Unit::Vh),
        "vmin" | "svmin" | "lvmin" | "dvmin" | "cqmin" => l(value, Unit::Vmin),
        "vmax" | "svmax" | "lvmax" | "dvmax" | "cqmax" => l(value, Unit::Vmax),
        "vi" => l(value, Unit::Vw),
        "vb" => l(value, Unit::Vh),
        _ => None,
    }
}

/// Context needed to turn specified lengths into px.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LenCtx {
    /// px per `em` (the element's font size, or the parent's for `font-size`).
    pub em: f32,
    /// px per `rem` (root element font size).
    pub rem: f32,
    pub vw: f32,
    pub vh: f32,
}

/// Result of evaluating a calc tree.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CalcVal {
    Num(f32),
    /// `px + pct × basis`.
    Len {
        px: f32,
        pct: f32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Num,
    Len,
}

/// A `calc()`-family expression tree (types checked while parsing).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Calc {
    Num(f32),
    Len(Len),
    Add(Box<Calc>, Box<Calc>),
    Mul(Box<Calc>, Box<Calc>),
    Div(Box<Calc>, Box<Calc>),
    Min(Vec<Calc>),
    Max(Vec<Calc>),
    Clamp(Box<[Calc; 3]>),
}

impl Calc {
    /// Evaluate. Mixed px/percent operands of `min()`/`max()`/`clamp()` are
    /// compared by estimating percentages against the viewport width (the
    /// real basis is only known during layout).
    pub fn eval(&self, ctx: &LenCtx) -> CalcVal {
        use CalcVal::{Len as L, Num};
        match self {
            Calc::Num(n) => Num(*n),
            Calc::Len(l) => l.resolve(ctx),
            Calc::Add(a, b) => match (a.eval(ctx), b.eval(ctx)) {
                (Num(x), Num(y)) => Num(x + y),
                (L { px: a, pct: p }, L { px: b, pct: q }) => L {
                    px: a + b,
                    pct: p + q,
                },
                (x, _) => x,
            },
            Calc::Mul(a, b) => match (a.eval(ctx), b.eval(ctx)) {
                (Num(x), Num(y)) => Num(x * y),
                (L { px, pct }, Num(n)) | (Num(n), L { px, pct }) => L {
                    px: px * n,
                    pct: pct * n,
                },
                (x, _) => x,
            },
            Calc::Div(a, b) => {
                let d = match b.eval(ctx) {
                    Num(d) if d != 0.0 => d,
                    _ => return a.eval(ctx),
                };
                match a.eval(ctx) {
                    Num(x) => Num(x / d),
                    L { px, pct } => L {
                        px: px / d,
                        pct: pct / d,
                    },
                }
            }
            Calc::Min(args) => pick(args, ctx, |a, b| a < b),
            Calc::Max(args) => pick(args, ctx, |a, b| a > b),
            Calc::Clamp(args) => {
                let lo = args[0].eval(ctx);
                let val = args[1].eval(ctx);
                let hi = args[2].eval(ctx);
                let v = if estimate(val, ctx) > estimate(hi, ctx) {
                    hi
                } else {
                    val
                };
                if estimate(lo, ctx) > estimate(v, ctx) {
                    lo
                } else {
                    v
                }
            }
        }
    }

    /// True if the value does not depend on the element or viewport.
    fn is_absolute(&self) -> bool {
        match self {
            Calc::Num(_) => true,
            Calc::Len(l) => l.unit == Unit::Px,
            Calc::Add(a, b) | Calc::Mul(a, b) | Calc::Div(a, b) => {
                a.is_absolute() && b.is_absolute()
            }
            Calc::Min(v) | Calc::Max(v) => v.iter().all(Calc::is_absolute),
            Calc::Clamp(v) => v.iter().all(Calc::is_absolute),
        }
    }
}

fn estimate(v: CalcVal, ctx: &LenCtx) -> f32 {
    match v {
        CalcVal::Num(n) => n,
        CalcVal::Len { px, pct } => px + pct * ctx.vw,
    }
}

fn pick(args: &[Calc], ctx: &LenCtx, better: impl Fn(f32, f32) -> bool) -> CalcVal {
    let mut best = args[0].eval(ctx);
    for a in &args[1..] {
        let v = a.eval(ctx);
        if better(estimate(v, ctx), estimate(best, ctx)) {
            best = v;
        }
    }
    best
}

const DUMMY_CTX: LenCtx = LenCtx {
    em: 16.0,
    rem: 16.0,
    vw: 0.0,
    vh: 0.0,
};

fn is_math_fn(name: &str) -> bool {
    matches!(
        &*lower(name),
        "calc" | "-webkit-calc" | "-moz-calc" | "min" | "max" | "clamp"
    )
}

/// Parse the arguments of a math function named `name` (input is inside the
/// function block).
fn parse_math_fn(name: &str, input: &mut Parser<'_>) -> PResult<(Calc, Kind)> {
    match &*lower(name) {
        "calc" | "-webkit-calc" | "-moz-calc" => parse_sum(input),
        "min" | "max" => {
            let args = input.parse_comma_separated(parse_sum)?;
            let kind = args[0].1;
            if args.iter().any(|a| a.1 != kind) {
                return fail();
            }
            let v: Vec<Calc> = args.into_iter().map(|a| a.0).collect();
            Ok((
                if lower(name) == "min" {
                    Calc::Min(v)
                } else {
                    Calc::Max(v)
                },
                kind,
            ))
        }
        "clamp" => {
            let args = input.parse_comma_separated(parse_sum)?;
            let [a, b, c]: [(Calc, Kind); 3] = args
                .try_into()
                .map_err(|_| ParseError::unexpected_token())?;
            if a.1 != b.1 || b.1 != c.1 {
                return fail();
            }
            Ok((Calc::Clamp(Box::new([a.0, b.0, c.0])), a.1))
        }
        _ => fail(),
    }
}

fn parse_sum(input: &mut Parser<'_>) -> PResult<(Calc, Kind)> {
    let (mut acc, kind) = parse_product(input)?;
    loop {
        let state = input.state();
        let negate = match input.next() {
            Ok(Token::Delim('+')) => false,
            Ok(Token::Delim('-')) => true,
            _ => {
                input.reset(&state);
                break;
            }
        };
        let (mut rhs, k) = parse_product(input)?;
        if k != kind {
            return fail();
        }
        if negate {
            rhs = Calc::Mul(Box::new(rhs), Box::new(Calc::Num(-1.0)));
        }
        acc = Calc::Add(Box::new(acc), Box::new(rhs));
    }
    Ok((acc, kind))
}

fn parse_product(input: &mut Parser<'_>) -> PResult<(Calc, Kind)> {
    let (mut acc, mut kind) = parse_calc_value(input)?;
    loop {
        let state = input.state();
        let div = match input.next() {
            Ok(Token::Delim('*')) => false,
            Ok(Token::Delim('/')) => true,
            _ => {
                input.reset(&state);
                break;
            }
        };
        let (rhs, k) = parse_calc_value(input)?;
        if div {
            if k != Kind::Num {
                return fail();
            }
            acc = Calc::Div(Box::new(acc), Box::new(rhs));
        } else {
            if kind == Kind::Len && k == Kind::Len {
                return fail();
            }
            if k == Kind::Len {
                kind = Kind::Len;
            }
            acc = Calc::Mul(Box::new(acc), Box::new(rhs));
        }
    }
    Ok((acc, kind))
}

fn parse_calc_value(input: &mut Parser<'_>) -> PResult<(Calc, Kind)> {
    match input.next()?.clone() {
        Token::Number { value, .. } => Ok((Calc::Num(value), Kind::Num)),
        Token::Percentage { unit_value, .. } => Ok((Calc::Len(Len::pct(unit_value)), Kind::Len)),
        Token::Dimension { value, unit, .. } => match len_from_dimension(value, &unit) {
            Some(l) => Ok((Calc::Len(l), Kind::Len)),
            None => fail(),
        },
        Token::ParenthesisBlock => input.parse_nested_block(parse_sum),
        Token::Function(name) if is_math_fn(&name) => {
            let name = name.to_string();
            input.parse_nested_block(|i| parse_math_fn(&name, i))
        }
        Token::Ident(id) => match &*lower(&id) {
            "pi" => Ok((Calc::Num(std::f32::consts::PI), Kind::Num)),
            "e" => Ok((Calc::Num(std::f32::consts::E), Kind::Num)),
            _ => fail(),
        },
        _ => fail(),
    }
}

/// A specified `<length-percentage> | auto`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum LenSpec {
    Auto,
    Len(Len),
    Calc(Arc<Calc>),
}

impl LenSpec {
    pub const ZERO: LenSpec = LenSpec::Len(Len::ZERO);

    /// `(px, percent fraction)`; `None` for `auto`.
    pub fn eval(&self, ctx: &LenCtx) -> Option<(f32, f32)> {
        let v = match self {
            LenSpec::Auto => return None,
            LenSpec::Len(l) => l.resolve(ctx),
            LenSpec::Calc(c) => c.eval(ctx),
        };
        Some(match v {
            CalcVal::Len { px, pct } => (px, pct),
            CalcVal::Num(n) => (n, 0.0),
        })
    }

    /// Resolved px, with percentages taken against `basis`; `auto` → 0.
    pub fn px(&self, ctx: &LenCtx, basis: f32) -> f32 {
        self.eval(ctx).map_or(0.0, |(px, pct)| px + pct * basis)
    }
}

/// Options for [`parse_length`].
#[derive(Clone, Copy)]
pub(crate) struct LenOpts {
    pub percent: bool,
    pub negative: bool,
}

pub(crate) const LP: LenOpts = LenOpts {
    percent: true,
    negative: true,
};
pub(crate) const LP_NONNEG: LenOpts = LenOpts {
    percent: true,
    negative: false,
};
pub(crate) const L_NONNEG: LenOpts = LenOpts {
    percent: false,
    negative: false,
};

/// Parse a `<length>` / `<length-percentage>` (incl. math functions).
pub(crate) fn parse_length(input: &mut Parser<'_>, opts: LenOpts) -> PResult<LenSpec> {
    let neg_ok = |v: f32| opts.negative || v >= 0.0;
    match input.next()?.clone() {
        Token::Dimension { value, unit, .. } if neg_ok(value) => {
            match len_from_dimension(value, &unit) {
                Some(l) => Ok(LenSpec::Len(l)),
                None => fail(),
            }
        }
        Token::Percentage { unit_value, .. } if opts.percent && neg_ok(unit_value) => {
            Ok(LenSpec::Len(Len::pct(unit_value)))
        }
        Token::Number { value: 0.0, .. } => Ok(LenSpec::ZERO),
        Token::Function(name) if is_math_fn(&name) => {
            let name = name.to_string();
            let (calc, kind) = input.parse_nested_block(|i| parse_math_fn(&name, i))?;
            if kind != Kind::Len {
                return fail();
            }
            if calc.is_absolute()
                && let CalcVal::Len { px, .. } = calc.eval(&DUMMY_CTX)
            {
                let px = if opts.negative { px } else { px.max(0.0) };
                return Ok(LenSpec::Len(Len::px(px)));
            }
            Ok(LenSpec::Calc(Arc::new(calc)))
        }
        _ => fail(),
    }
}

/// Parse a `<number>` (incl. constant math functions).
pub(crate) fn parse_number(input: &mut Parser<'_>) -> PResult<f32> {
    match input.next()?.clone() {
        Token::Number { value, .. } => Ok(value),
        Token::Function(name) if is_math_fn(&name) => {
            let name = name.to_string();
            let (calc, kind) = input.parse_nested_block(|i| parse_math_fn(&name, i))?;
            match (kind, calc.eval(&DUMMY_CTX)) {
                (Kind::Num, CalcVal::Num(n)) => Ok(n),
                _ => fail(),
            }
        }
        _ => fail(),
    }
}

/// Parse an `<integer>`.
pub(crate) fn parse_integer(input: &mut Parser<'_>) -> PResult<i32> {
    let state = input.state();
    if let Ok(Token::Number {
        int_value: Some(i), ..
    }) = input.next()
    {
        return Ok(*i);
    }
    input.reset(&state);
    let n = parse_number(input)?;
    Ok(n.round() as i32)
}

// ---------------------------------------------------------------------------
// Colors
// ---------------------------------------------------------------------------

/// A specified color.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ColorSpec {
    Rgba(Color),
    CurrentColor,
}

impl ColorSpec {
    pub fn resolve(self, current: Color) -> Color {
        match self {
            ColorSpec::Rgba(c) => c,
            ColorSpec::CurrentColor => current,
        }
    }
}

fn unit_to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn rgba_f(r: f32, g: f32, b: f32, a: f32) -> Color {
    Color::rgba(unit_to_u8(r), unit_to_u8(g), unit_to_u8(b), unit_to_u8(a))
}

/// Named colors that cssparser does not know: CSS system colors (light scheme).
fn system_color(name: &str) -> Option<Color> {
    Some(match name {
        "canvas" | "field" | "window" | "buttonhighlight" => Color::WHITE,
        "canvastext" | "fieldtext" | "buttontext" | "windowtext" | "menutext" | "captiontext" => {
            Color::BLACK
        }
        "linktext" => Color::rgb(0, 0, 0xEE),
        "visitedtext" => Color::rgb(0x55, 0x1A, 0x8B),
        "activetext" => Color::rgb(0xEE, 0, 0),
        "buttonface" | "buttonborder" | "threedface" | "menu" => Color::rgb(0xF0, 0xF0, 0xF0),
        "graytext" => Color::rgb(0x6D, 0x6D, 0x6D),
        "highlight" | "selecteditem" | "accentcolor" => Color::rgb(0x00, 0x78, 0xD7),
        "highlighttext" | "selecteditemtext" | "accentcolortext" => Color::WHITE,
        "mark" => Color::rgb(0xFF, 0xFF, 0x00),
        "marktext" => Color::BLACK,
        _ => return None,
    })
}

/// Parse a `<color>`.
pub(crate) fn parse_color(input: &mut Parser<'_>) -> PResult<ColorSpec> {
    match input.next()?.clone() {
        Token::Hash(h) | Token::IDHash(h) => match cssparser::color::parse_hash_color(h.as_bytes())
        {
            Ok((r, g, b, a)) => Ok(ColorSpec::Rgba(Color::rgba(r, g, b, unit_to_u8(a)))),
            Err(()) => fail(),
        },
        Token::Ident(name) => {
            let name = lower(&name);
            match &*name {
                "transparent" => Ok(ColorSpec::Rgba(Color::TRANSPARENT)),
                "currentcolor" => Ok(ColorSpec::CurrentColor),
                n => {
                    if let Ok((r, g, b)) = cssparser::color::parse_named_color(n) {
                        Ok(ColorSpec::Rgba(Color::rgb(r, g, b)))
                    } else if let Some(c) = system_color(n) {
                        Ok(ColorSpec::Rgba(c))
                    } else {
                        fail()
                    }
                }
            }
        }
        Token::Function(name) => {
            let name = lower(&name).into_owned();
            input.parse_nested_block(|i| parse_color_function(&name, i))
        }
        _ => fail(),
    }
}

/// A color-function component: number, percentage (fraction) or `none`.
#[derive(Clone, Copy)]
enum Comp {
    Num(f32),
    Pct(f32),
    None,
}

impl Comp {
    /// Map to a value where `100%` corresponds to `pct_ref`.
    fn val(self, pct_ref: f32) -> f32 {
        match self {
            Comp::Num(n) => n,
            Comp::Pct(p) => p * pct_ref,
            Comp::None => 0.0,
        }
    }
}

fn parse_comp(input: &mut Parser<'_>) -> PResult<Comp> {
    let state = input.state();
    match input.next()?.clone() {
        Token::Number { value, .. } => Ok(Comp::Num(value)),
        Token::Percentage { unit_value, .. } => Ok(Comp::Pct(unit_value)),
        Token::Ident(id) if id.eq_ignore_ascii_case("none") => Ok(Comp::None),
        Token::Function(_) => {
            input.reset(&state);
            Ok(Comp::Num(parse_number(input)?))
        }
        _ => fail(),
    }
}

/// Hue in degrees (number, angle or `none`).
fn parse_hue(input: &mut Parser<'_>) -> PResult<f32> {
    let state = input.state();
    match input.next()?.clone() {
        Token::Number { value, .. } => Ok(value),
        Token::Dimension { value, unit, .. } => match &*lower(&unit) {
            "deg" => Ok(value),
            "rad" => Ok(value.to_degrees()),
            "grad" => Ok(value * 0.9),
            "turn" => Ok(value * 360.0),
            _ => fail(),
        },
        Token::Ident(id) if id.eq_ignore_ascii_case("none") => Ok(0.0),
        Token::Function(_) => {
            input.reset(&state);
            parse_number(input)
        }
        _ => fail(),
    }
}

/// Parse `c1 c2 c3 [/ alpha]` or `c1, c2, c3[, alpha]` with custom first-component parser.
fn parse_components(input: &mut Parser<'_>, hue_first: bool) -> PResult<([Comp; 3], f32)> {
    let first = |i: &mut Parser<'_>| -> PResult<Comp> {
        if hue_first {
            Ok(Comp::Num(parse_hue(i)?))
        } else {
            parse_comp(i)
        }
    };
    let c0 = first(input)?;
    let legacy = input.try_parse(|i| i.expect_comma()).is_ok();
    let c1 = parse_comp(input)?;
    if legacy {
        input.expect_comma()?;
    }
    let c2 = parse_comp(input)?;
    let alpha_sep = if legacy {
        input.try_parse(|i| i.expect_comma()).is_ok()
    } else {
        input.try_parse(|i| i.expect_delim('/')).is_ok()
    };
    let alpha = if alpha_sep {
        match parse_comp(input)? {
            Comp::Num(n) => n,
            Comp::Pct(p) => p,
            Comp::None => 0.0,
        }
    } else {
        1.0
    };
    Ok(([c0, c1, c2], alpha.clamp(0.0, 1.0)))
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (f32, f32, f32) {
    let h = h.rem_euclid(360.0);
    let s = s.clamp(0.0, 1.0);
    let l = l.clamp(0.0, 1.0);
    let f = |n: f32| {
        let k = (n + h / 30.0).rem_euclid(12.0);
        let a = s * l.min(1.0 - l);
        l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    };
    (f(0.0), f(8.0), f(4.0))
}

fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn oklab_to_rgb(l: f32, a: f32, b: f32) -> (f32, f32, f32) {
    let l_ = l + 0.396_337_78 * a + 0.215_803_76 * b;
    let m_ = l - 0.105_561_346 * a - 0.063_854_17 * b;
    let s_ = l - 0.089_484_18 * a - 1.291_485_5 * b;
    let (l3, m3, s3) = (l_ * l_ * l_, m_ * m_ * m_, s_ * s_ * s_);
    let r = 4.076_741_7 * l3 - 3.307_711_6 * m3 + 0.230_969_94 * s3;
    let g = -1.268_438 * l3 + 2.609_757_4 * m3 - 0.341_319_38 * s3;
    let bl = -0.004_196_086_3 * l3 - 0.703_418_6 * m3 + 1.707_614_7 * s3;
    (linear_to_srgb(r), linear_to_srgb(g), linear_to_srgb(bl))
}

fn lab_to_rgb(l: f32, a: f32, b: f32) -> (f32, f32, f32) {
    const EPS: f32 = 216.0 / 24389.0;
    const KAPPA: f32 = 24389.0 / 27.0;
    let fy = (l + 16.0) / 116.0;
    let fx = fy + a / 500.0;
    let fz = fy - b / 200.0;
    let x = if fx.powi(3) > EPS {
        fx.powi(3)
    } else {
        (116.0 * fx - 16.0) / KAPPA
    };
    let y = if l > KAPPA * EPS {
        fy.powi(3)
    } else {
        l / KAPPA
    };
    let z = if fz.powi(3) > EPS {
        fz.powi(3)
    } else {
        (116.0 * fz - 16.0) / KAPPA
    };
    let (x, y, z) = (x * 0.964_22, y, z * 0.825_21);
    // Bradford D50 → D65.
    let x2 = 0.955_473_4 * x - 0.023_098_537 * y + 0.063_259_31 * z;
    let y2 = -0.028_369_706 * x + 1.009_995_5 * y + 0.021_041_399 * z;
    let z2 = 0.012_314_002 * x - 0.020_507_697 * y + 1.330_366 * z;
    let r = 3.240_97 * x2 - 1.537_383_2 * y2 - 0.498_610_76 * z2;
    let g = -0.969_243_6 * x2 + 1.875_967_5 * y2 + 0.041_555_06 * z2;
    let bl = 0.055_630_08 * x2 - 0.203_976_96 * y2 + 1.056_971_5 * z2;
    (linear_to_srgb(r), linear_to_srgb(g), linear_to_srgb(bl))
}

fn parse_color_function(name: &str, input: &mut Parser<'_>) -> PResult<ColorSpec> {
    let rgb = |(r, g, b): (f32, f32, f32), a: f32| Ok(ColorSpec::Rgba(rgba_f(r, g, b, a)));
    match name {
        "rgb" | "rgba" => {
            let ([r, g, b], a) = parse_components(input, false)?;
            let ch = |c: Comp| c.val(255.0) / 255.0;
            rgb((ch(r), ch(g), ch(b)), a)
        }
        "hsl" | "hsla" => {
            let ([h, s, l], a) = parse_components(input, true)?;
            rgb(
                hsl_to_rgb(h.val(0.0), s.val(100.0) / 100.0, l.val(100.0) / 100.0),
                a,
            )
        }
        "hwb" => {
            let ([h, w, bk], a) = parse_components(input, true)?;
            let (mut w, mut bk) = (w.val(100.0) / 100.0, bk.val(100.0) / 100.0);
            if w + bk >= 1.0 {
                let g = w / (w + bk);
                return rgb((g, g, g), a);
            }
            w = w.max(0.0);
            bk = bk.max(0.0);
            let (r, g, b) = hsl_to_rgb(h.val(0.0), 1.0, 0.5);
            let f = |c: f32| c * (1.0 - w - bk) + w;
            rgb((f(r), f(g), f(b)), a)
        }
        "lab" => {
            let ([l, aa, bb], a) = parse_components(input, false)?;
            rgb(lab_to_rgb(l.val(100.0), aa.val(125.0), bb.val(125.0)), a)
        }
        "lch" => {
            let ([l, c, h], a) = parse_components(input, false)?;
            let h = h.val(0.0).to_radians();
            let c = c.val(150.0);
            rgb(lab_to_rgb(l.val(100.0), c * h.cos(), c * h.sin()), a)
        }
        "oklab" => {
            let ([l, aa, bb], a) = parse_components(input, false)?;
            rgb(oklab_to_rgb(l.val(1.0), aa.val(0.4), bb.val(0.4)), a)
        }
        "oklch" => {
            let ([l, c, h], a) = parse_components(input, false)?;
            let h = h.val(0.0).to_radians();
            let c = c.val(0.4);
            rgb(oklab_to_rgb(l.val(1.0), c * h.cos(), c * h.sin()), a)
        }
        // `light-dark(light, dark)`: Lumen always uses the light scheme.
        "light-dark" => {
            let light = parse_color(input)?;
            input.expect_comma()?;
            parse_color(input)?;
            Ok(light)
        }
        _ => fail(),
    }
}

/// Parse a complete string as a color (for presentational attributes, which
/// also accept hex digits without `#`).
pub(crate) fn parse_color_str(s: &str) -> Option<Color> {
    let s = s.trim();
    let parse = |text: &str| {
        let mut p = Parser::new(text);
        p.parse_entirely(parse_color).ok()
    };
    let spec = parse(s).or_else(|| {
        let hex = s.len() == 3 || s.len() == 6;
        (hex && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| parse(&format!("#{s}")))
            .flatten()
    })?;
    match spec {
        ColorSpec::Rgba(c) => Some(c),
        ColorSpec::CurrentColor => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn color(s: &str) -> Option<ColorSpec> {
        Parser::new(s).parse_entirely(parse_color).ok()
    }

    fn rgba(s: &str) -> Color {
        match color(s) {
            Some(ColorSpec::Rgba(c)) => c,
            other => panic!("{s}: {other:?}"),
        }
    }

    #[test]
    fn colors() {
        assert_eq!(rgba("red"), Color::rgb(255, 0, 0));
        assert_eq!(rgba("RebeccaPurple"), Color::rgb(102, 51, 153));
        assert_eq!(rgba("#abc"), Color::rgb(0xAA, 0xBB, 0xCC));
        assert_eq!(rgba("#abcd"), Color::rgba(0xAA, 0xBB, 0xCC, 0xDD));
        assert_eq!(rgba("#a1b2c3"), Color::rgb(0xA1, 0xB2, 0xC3));
        assert_eq!(rgba("#a1b2c380"), Color::rgba(0xA1, 0xB2, 0xC3, 0x80));
        assert_eq!(rgba("rgb(1, 2, 3)"), Color::rgb(1, 2, 3));
        assert_eq!(rgba("rgba(1, 2, 3, 0.5)"), Color::rgba(1, 2, 3, 128));
        assert_eq!(rgba("rgb(1 2 3 / 50%)"), Color::rgba(1, 2, 3, 128));
        assert_eq!(rgba("rgb(100% 0% 0%)"), Color::rgb(255, 0, 0));
        assert_eq!(rgba("hsl(120, 100%, 50%)"), Color::rgb(0, 255, 0));
        assert_eq!(
            rgba("hsl(240deg 100% 50% / 0.25)"),
            Color::rgba(0, 0, 255, 64)
        );
        assert_eq!(rgba("hsla(0, 0%, 100%, 1)"), Color::WHITE);
        assert_eq!(rgba("transparent"), Color::TRANSPARENT);
        assert_eq!(color("currentColor"), Some(ColorSpec::CurrentColor));
        assert_eq!(rgba("oklch(1 0 0)"), Color::WHITE);
        assert_eq!(rgba("lab(0 0 0)"), Color::BLACK);
        assert!(color("rgb(1, 2)").is_none());
        assert!(color("nonsense").is_none());
        assert_eq!(parse_color_str("ff0000"), Some(Color::rgb(255, 0, 0)));
    }

    fn len(s: &str) -> Option<LenSpec> {
        Parser::new(s).parse_entirely(|i| parse_length(i, LP)).ok()
    }

    #[test]
    fn lengths_and_calc() {
        let ctx = LenCtx {
            em: 10.0,
            rem: 16.0,
            vw: 1000.0,
            vh: 500.0,
        };
        let px = |s: &str| len(s).unwrap().eval(&ctx).unwrap();
        assert_eq!(px("12px"), (12.0, 0.0));
        assert_eq!(px("2em"), (20.0, 0.0));
        assert_eq!(px("1rem"), (16.0, 0.0));
        assert_eq!(px("12pt"), (16.0, 0.0));
        assert_eq!(px("1in"), (96.0, 0.0));
        assert_eq!(px("10vw"), (100.0, 0.0));
        assert_eq!(px("10vmin"), (50.0, 0.0));
        assert_eq!(px("50%"), (0.0, 0.5));
        assert_eq!(px("0"), (0.0, 0.0));
        assert_eq!(px("calc(10px + 2em)"), (30.0, 0.0));
        assert_eq!(px("calc(100% - 20px)"), (-20.0, 1.0));
        assert_eq!(px("calc((1em + 2px) * 2)"), (24.0, 0.0));
        assert_eq!(px("calc(10px / 2)"), (5.0, 0.0));
        assert_eq!(px("min(10px, 1em, 30px)"), (10.0, 0.0));
        assert_eq!(px("max(10px, 2em)"), (20.0, 0.0));
        assert_eq!(px("clamp(1rem, 10vw, 40px)"), (40.0, 0.0));
        assert_eq!(len("calc(10px + 2px)"), Some(LenSpec::Len(Len::px(12.0))));
        assert!(len("calc(10px + 2)").is_none());
        assert!(len("calc(10px * 2px)").is_none());
        assert!(len("12").is_none());
        assert!(len("12furlongs").is_none());
        assert!(
            Parser::new("-1px")
                .parse_entirely(|i| parse_length(i, LP_NONNEG))
                .is_err()
        );
        assert_eq!(
            Parser::new("calc(1.5 * 2)")
                .parse_entirely(parse_number)
                .ok(),
            Some(3.0)
        );
    }
}
