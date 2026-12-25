//! Specified values shared by many properties: lengths (with `calc()`,
//! `min()`, `max()`, `clamp()`), numbers and colors, plus their parsers.
//!
//! Lengths are kept *specified* (unit + value, or a calc tree) until style
//! computation, because `em`, `rem` and viewport units depend on the element.

use std::borrow::Cow;
use std::sync::Arc;

use cssparser::{ParseError, Parser, Token};
use lumen_common::style::{
    AnchorFn, AnchorLength, AnchorSide, AnchorSize, CalcLength, Color, ColorOrigin, ColorScheme,
    ColorSpace, SizeBasis,
};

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
    /// x-height of the element's first available font.
    Ex,
    /// Advance of "0" in the element's first available font.
    Ch,
    /// Height of its capital letters.
    Cap,
    Vw,
    Vh,
    Vmin,
    Vmax,
    /// Container query units: the nearest query container's size on the
    /// inline/block axis (resolved to px by the style engine), or the
    /// viewport when no eligible container exists.
    Cqw,
    Cqh,
    Cqmin,
    Cqmax,
    /// Line height of the element (`lh`) / of the root element (`rlh`).
    Lh,
    Rlh,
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

    fn resolve(self, ctx: &LenCtx) -> Lin {
        let px = match self.unit {
            Unit::Px => self.v,
            Unit::Em => self.v * ctx.em,
            Unit::Rem => self.v * ctx.rem,
            Unit::Ex => self.v * ctx.ex,
            Unit::Ch => self.v * ctx.ch,
            Unit::Cap => self.v * ctx.cap,
            Unit::Vw => self.v * ctx.vw / 100.0,
            Unit::Vh => self.v * ctx.vh / 100.0,
            Unit::Vmin => self.v * ctx.vw.min(ctx.vh) / 100.0,
            Unit::Vmax => self.v * ctx.vw.max(ctx.vh) / 100.0,
            Unit::Cqw => self.v * ctx.cqw / 100.0,
            Unit::Cqh => self.v * ctx.cqh / 100.0,
            Unit::Cqmin => self.v * ctx.cqw.min(ctx.cqh) / 100.0,
            Unit::Cqmax => self.v * ctx.cqw.max(ctx.cqh) / 100.0,
            Unit::Lh => self.v * ctx.lh,
            Unit::Rlh => self.v * ctx.rlh,
            Unit::Percent => return Lin::linear(0.0, self.v),
        };
        Lin::linear(px, 0.0)
    }
}

/// Whether `unit` (lowercase) is one of a dimension.
pub(crate) fn is_unit(unit: &str) -> bool {
    len_from_dimension(1.0, unit).is_some()
        || degrees(1.0, unit).is_some()
        || seconds(1.0, unit).is_some()
        || matches!(unit, "hz" | "khz" | "dpi" | "dpcm" | "dppx" | "x" | "fr")
}

/// Converts a dimension unit to a [`Len`]; `None` for unknown units.
pub(crate) fn len_from_dimension(value: f32, unit: &str) -> Option<Len> {
    let l = |v: f32, unit: Unit| Some(Len { v, unit });
    match &*lower(unit) {
        "px" => l(value, Unit::Px),
        "em" => l(value, Unit::Em),
        "rem" => l(value, Unit::Rem),
        "ex" => l(value, Unit::Ex),
        "ch" => l(value, Unit::Ch),
        "cap" => l(value, Unit::Cap),
        // Approximations: `ic` ≈ 1em, root-relative `rex`/`rch` ≈ 0.5rem.
        "ic" => l(value, Unit::Em),
        "rex" | "rch" => l(value * 0.5, Unit::Rem),
        "lh" => l(value, Unit::Lh),
        "rlh" => l(value, Unit::Rlh),
        "pt" => l(value * 96.0 / 72.0, Unit::Px),
        "pc" => l(value * 16.0, Unit::Px),
        "in" => l(value * 96.0, Unit::Px),
        "cm" => l(value * 96.0 / 2.54, Unit::Px),
        "mm" => l(value * 96.0 / 25.4, Unit::Px),
        "q" => l(value * 96.0 / 101.6, Unit::Px),
        "vw" | "svw" | "lvw" | "dvw" => l(value, Unit::Vw),
        "vh" | "svh" | "lvh" | "dvh" => l(value, Unit::Vh),
        "vmin" | "svmin" | "lvmin" | "dvmin" => l(value, Unit::Vmin),
        "vmax" | "svmax" | "lvmax" | "dvmax" => l(value, Unit::Vmax),
        // Container query units (CSS Contain 3 §6). Writing mode is
        // horizontal, so `cqi`/`cqb` are the inline/block axes.
        "cqw" | "cqi" => l(value, Unit::Cqw),
        "cqh" | "cqb" => l(value, Unit::Cqh),
        "cqmin" => l(value, Unit::Cqmin),
        "cqmax" => l(value, Unit::Cqmax),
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
    /// px per `ex`; only meaningful when the value [`LenSpec::needs_metrics`].
    pub ex: f32,
    /// px per `ch`; only meaningful when the value [`LenSpec::needs_metrics`].
    pub ch: f32,
    /// px per `cap`; only meaningful when the value [`LenSpec::needs_metrics`].
    pub cap: f32,
    pub vw: f32,
    pub vh: f32,
    /// px reference for `cqw`/`cqi`: the nearest inline-axis query
    /// container, else the viewport.
    pub cqw: f32,
    /// px reference for `cqh`/`cqb`: the nearest block-axis query
    /// container, else the viewport.
    pub cqh: f32,
    /// px per `lh`: the element's used line height.
    pub lh: f32,
    /// px per `rlh`: the root element's used line height.
    pub rlh: f32,
}

impl LenCtx {
    /// Context with `ex`/`ch` approximated as `0.5em` (media queries) and
    /// the container-query units falling back to the viewport.
    pub fn approx(em: f32, vw: f32, vh: f32) -> LenCtx {
        LenCtx {
            em,
            rem: em,
            ex: em * 0.5,
            ch: em * 0.5,
            cap: em * 0.7,
            vw,
            vh,
            cqw: vw,
            cqh: vh,
            lh: em * 1.2,
            rlh: em * 1.2,
        }
    }
}

/// A linear length clamped to a range: `clamp(min, px + pct × basis, max)`,
/// or an envelope (`min` is NaN then): [`lumen_common::style::CalcLength`],
/// also without a percentage.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Lin {
    pub px: f32,
    /// Fraction of the basis.
    pub pct: f32,
    pub min: f32,
    pub max: f32,
}

impl PartialEq for Lin {
    fn eq(&self, o: &Lin) -> bool {
        self.calc() == o.calc()
    }
}

impl From<CalcLength> for Lin {
    fn from(c: CalcLength) -> Lin {
        Lin {
            px: c.px,
            pct: c.percent,
            min: c.min_px,
            max: c.max_px,
        }
    }
}

impl Lin {
    pub const fn linear(px: f32, pct: f32) -> Lin {
        Lin {
            px,
            pct,
            min: f32::NEG_INFINITY,
            max: f32::INFINITY,
        }
    }

    pub const fn calc(self) -> CalcLength {
        CalcLength {
            px: self.px,
            percent: self.pct,
            min_px: self.min,
            max_px: self.max,
        }
    }

    pub fn is_clamped(&self) -> bool {
        self.calc().is_clamped()
    }

    /// Resolved against `basis` (the percentage basis).
    pub fn resolve(self, basis: f32) -> f32 {
        self.calc().resolve(basis)
    }

    /// Its value when it has no percentage part.
    fn constant(&self) -> Option<f32> {
        (self.pct == 0.0 && !self.min.is_nan()).then(|| self.resolve(0.0))
    }

    pub(crate) fn scale(self, n: f32) -> Lin {
        self.calc().scale(n, n).into()
    }

    pub(crate) fn add(self, o: Lin) -> Lin {
        if let Some(k) = o.constant() {
            return self.calc().shift(k).into();
        }
        if let Some(k) = self.constant() {
            return o.calc().shift(k).into();
        }
        self.calc().plus(o.calc()).into()
    }
}

/// Result of evaluating a calc tree.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum CalcVal {
    Num(f32),
    Len(Lin),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Num,
    Len,
    /// As a number of degrees.
    Angle,
    /// As a number of seconds.
    Time,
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
    /// The other CSS Values 4 math functions (`round()`, `mod()`, `abs()`,
    /// trigonometry, …). Lengths in them must resolve to px.
    Func(MathOp, Vec<Calc>),
    /// `anchor()` / `anchor-size()` (only where [`AnchorFns`] allows them).
    Anchor(Box<AnchorFnSpec>),
}

/// Which anchor functions a length may contain (CSS Anchor Positioning):
/// insets take `anchor()` and `anchor-size()`, sizes and margins
/// `anchor-size()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AnchorFns {
    None,
    Inset,
    Size,
    /// None, but `size` (in `calc-size()`, where percentages are not of
    /// it).
    OfSize,
}

/// A specified `anchor()` / `anchor-size()`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AnchorFnSpec {
    pub name: Option<Arc<str>>,
    pub func: AnchorFn,
    pub fallback: Option<Calc>,
}

/// A math function beyond `calc()`/`min()`/`max()`/`clamp()`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum MathOp {
    Round(RoundMode),
    Mod,
    Rem,
    Abs,
    Sign,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Atan2,
    Pow,
    Sqrt,
    Hypot,
    Progress,
    Log,
    Exp,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum RoundMode {
    Nearest,
    Up,
    Down,
    ToZero,
}

impl MathOp {
    /// Apply to scalar arguments (lengths in px; angles in radians).
    fn apply(self, a: &[f32]) -> f32 {
        let x = a.first().copied().unwrap_or(0.0);
        let y = a.get(1).copied();
        match self {
            MathOp::Round(mode) => {
                let step = y.unwrap_or(1.0).abs();
                if step == 0.0 {
                    return f32::NAN;
                }
                let q = x / step;
                let r = match mode {
                    RoundMode::Nearest => (q + 0.5).floor(),
                    RoundMode::Up => q.ceil(),
                    RoundMode::Down => q.floor(),
                    RoundMode::ToZero => q.trunc(),
                };
                r * step
            }
            MathOp::Mod => {
                let b = y.unwrap_or(1.0);
                x - b * (x / b).floor()
            }
            MathOp::Rem => x % y.unwrap_or(1.0),
            MathOp::Abs => x.abs(),
            MathOp::Sign => {
                if x == 0.0 {
                    0.0
                } else {
                    x.signum()
                }
            }
            MathOp::Sin => x.sin(),
            MathOp::Cos => x.cos(),
            MathOp::Tan => x.tan(),
            MathOp::Asin => x.asin(),
            MathOp::Acos => x.acos(),
            MathOp::Atan => x.atan(),
            MathOp::Atan2 => x.atan2(y.unwrap_or(1.0)),
            MathOp::Pow => x.powf(y.unwrap_or(1.0)),
            MathOp::Sqrt => x.sqrt(),
            MathOp::Progress => {
                let (from, to) = (a[1], a[2]);
                if from == to {
                    0.0
                } else {
                    ((x - from) / (to - from)).clamp(0.0, 1.0)
                }
            }
            MathOp::Hypot => a.iter().map(|v| v * v).sum::<f32>().sqrt(),
            MathOp::Log => match y {
                Some(b) => x.ln() / b.ln(),
                None => x.ln(),
            },
            MathOp::Exp => x.exp(),
        }
    }

    /// The result has the arguments' type (else it is a number).
    fn keeps_kind(self) -> bool {
        matches!(
            self,
            MathOp::Round(_) | MathOp::Mod | MathOp::Rem | MathOp::Abs | MathOp::Hypot
        )
    }
}

impl Calc {
    /// Evaluate to a number or a length.
    pub fn eval(&self, ctx: &LenCtx) -> CalcVal {
        use CalcVal::{Len as L, Num};
        match self {
            Calc::Num(n) => Num(*n),
            Calc::Len(l) => L(l.resolve(ctx)),
            Calc::Add(a, b) => match (a.eval(ctx), b.eval(ctx)) {
                (Num(x), Num(y)) => Num(x + y),
                (L(x), L(y)) => L(x.add(y)),
                (x, _) => x,
            },
            Calc::Mul(a, b) => match (a.eval(ctx), b.eval(ctx)) {
                (Num(x), Num(y)) => Num(x * y),
                (L(l), Num(n)) | (Num(n), L(l)) => L(l.scale(n)),
                (x, _) => x,
            },
            Calc::Div(a, b) => {
                let d = match b.eval(ctx) {
                    Num(d) if d != 0.0 => d,
                    // length / length: both must resolve to px.
                    L(d) => {
                        return match (a.eval(ctx), d.constant()) {
                            (L(n), Some(d)) if d != 0.0 => {
                                n.constant().map_or(Num(0.0), |n| Num(n / d))
                            }
                            _ => Num(0.0),
                        };
                    }
                    _ => return a.eval(ctx),
                };
                match a.eval(ctx) {
                    Num(x) => Num(x / d),
                    L(l) => L(l.scale(1.0 / d)),
                }
            }
            Calc::Min(args) => extremum(args.iter().map(|a| a.eval(ctx)), true),
            Calc::Max(args) => extremum(args.iter().map(|a| a.eval(ctx)), false),
            Calc::Clamp(args) => {
                // clamp(lo, v, hi) = max(lo, min(v, hi)).
                let upper = extremum([args[1].eval(ctx), args[2].eval(ctx)].into_iter(), true);
                extremum([args[0].eval(ctx), upper].into_iter(), false)
            }
            Calc::Func(op, args) => {
                let vals: Vec<CalcVal> = args.iter().map(|a| a.eval(ctx)).collect();
                let scalars: Option<Vec<f32>> = vals
                    .iter()
                    .map(|v| match v {
                        Num(n) => Some(*n),
                        L(l) => l.constant(),
                    })
                    .collect();
                // Percentages of an unknown basis: keep the first argument.
                let Some(scalars) = scalars else {
                    return vals[0];
                };
                let r = op.apply(&scalars);
                let r = if r.is_finite() { r } else { 0.0 };
                match vals[0] {
                    L(_) if op.keeps_kind() => L(Lin::linear(r, 0.0)),
                    _ => Num(r),
                }
            }
            // Where anchors do not apply: the fallback.
            Calc::Anchor(f) => f
                .fallback
                .as_ref()
                .map_or(L(Lin::linear(0.0, 0.0)), |c| c.eval(ctx)),
        }
    }

    /// Whether the expression contains `anchor()` / `anchor-size()`.
    pub fn has_anchor(&self) -> bool {
        match self {
            Calc::Num(_) | Calc::Len(_) => false,
            Calc::Anchor(_) => true,
            Calc::Add(a, b) | Calc::Mul(a, b) | Calc::Div(a, b) => a.has_anchor() || b.has_anchor(),
            Calc::Min(v) | Calc::Max(v) | Calc::Func(_, v) => v.iter().any(Calc::has_anchor),
            Calc::Clamp(v) => v.iter().any(Calc::has_anchor),
        }
    }

    /// Anchor functions appear only where the value stays a sum of scaled
    /// references (no products of two of them, no divisors, no other math
    /// functions around them).
    fn anchors_linear(&self) -> bool {
        match self {
            Calc::Num(_) | Calc::Len(_) => true,
            Calc::Anchor(f) => f.fallback.as_ref().is_none_or(Calc::anchors_linear),
            Calc::Add(a, b) => a.anchors_linear() && b.anchors_linear(),
            Calc::Mul(a, b) => {
                a.anchors_linear() && b.anchors_linear() && !(a.has_anchor() && b.has_anchor())
            }
            Calc::Div(a, b) => a.anchors_linear() && !b.has_anchor(),
            Calc::Min(v) | Calc::Max(v) => v.iter().all(Calc::anchors_linear),
            Calc::Clamp(v) => v.iter().all(Calc::anchors_linear),
            Calc::Func(_, v) => !v.iter().any(Calc::has_anchor),
        }
    }

    /// The computed anchor-dependent length (lengths without anchors
    /// resolved to px and percentages).
    pub fn anchor_length(&self, ctx: &LenCtx) -> AnchorLength {
        let num = |c: &Calc| match c.eval(ctx) {
            CalcVal::Num(n) => n,
            CalcVal::Len(l) => l.resolve(0.0),
        };
        if !self.has_anchor() {
            let l = match self.eval(ctx) {
                CalcVal::Len(l) => l,
                CalcVal::Num(n) => Lin::linear(n, 0.0),
            };
            return AnchorLength::Value(l.calc());
        }
        let boxed = |c: &Calc| Box::new(c.anchor_length(ctx));
        match self {
            Calc::Anchor(f) => AnchorLength::Ref {
                name: f.name.clone(),
                func: f.func,
                fallback: f.fallback.as_ref().map(boxed),
            },
            Calc::Add(a, b) => AnchorLength::Sum(boxed(a), boxed(b)),
            Calc::Mul(a, b) if a.has_anchor() => AnchorLength::Scale(boxed(a), num(b)),
            Calc::Mul(a, b) => AnchorLength::Scale(boxed(b), num(a)),
            Calc::Div(a, b) => AnchorLength::Scale(boxed(a), 1.0 / num(b)),
            Calc::Min(v) => AnchorLength::Min(v.iter().map(|c| c.anchor_length(ctx)).collect()),
            Calc::Max(v) => AnchorLength::Max(v.iter().map(|c| c.anchor_length(ctx)).collect()),
            Calc::Clamp(v) => AnchorLength::Max(vec![
                v[0].anchor_length(ctx),
                AnchorLength::Min(vec![v[1].anchor_length(ctx), v[2].anchor_length(ctx)]),
            ]),
            // Rejected by `anchors_linear`; no anchor in the others.
            Calc::Num(_) | Calc::Len(_) | Calc::Func(..) => {
                AnchorLength::Value(CalcLength::linear(num(self), 0.0))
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
            Calc::Min(v) | Calc::Max(v) | Calc::Func(_, v) => v.iter().all(Calc::is_absolute),
            Calc::Clamp(v) => v.iter().all(Calc::is_absolute),
            Calc::Anchor(_) => false,
        }
    }

    fn is_percentage(&self) -> bool {
        match self {
            Calc::Num(_) => true,
            Calc::Len(l) => l.unit == Unit::Percent || l.v == 0.0,
            Calc::Add(a, b) | Calc::Mul(a, b) | Calc::Div(a, b) => {
                a.is_percentage() && b.is_percentage()
            }
            Calc::Min(v) | Calc::Max(v) | Calc::Func(_, v) => v.iter().all(Calc::is_percentage),
            Calc::Clamp(v) => v.iter().all(Calc::is_percentage),
            Calc::Anchor(_) => false,
        }
    }

    fn needs_metrics(&self) -> bool {
        match self {
            Calc::Num(_) => false,
            Calc::Len(l) => needs_metrics(l.unit),
            Calc::Add(a, b) | Calc::Mul(a, b) | Calc::Div(a, b) => {
                a.needs_metrics() || b.needs_metrics()
            }
            Calc::Min(v) | Calc::Max(v) | Calc::Func(_, v) => v.iter().any(Calc::needs_metrics),
            Calc::Clamp(v) => v.iter().any(Calc::needs_metrics),
            Calc::Anchor(f) => f.fallback.as_ref().is_some_and(Calc::needs_metrics),
        }
    }

    /// Whether the expression uses `lh`/`rlh`.
    fn uses_lh_units(&self) -> bool {
        match self {
            Calc::Num(_) => false,
            Calc::Len(l) => matches!(l.unit, Unit::Lh | Unit::Rlh),
            Calc::Add(a, b) | Calc::Mul(a, b) | Calc::Div(a, b) => {
                a.uses_lh_units() || b.uses_lh_units()
            }
            Calc::Min(v) | Calc::Max(v) | Calc::Func(_, v) => v.iter().any(Calc::uses_lh_units),
            Calc::Clamp(v) => v.iter().any(Calc::uses_lh_units),
            Calc::Anchor(f) => f.fallback.as_ref().is_some_and(Calc::uses_lh_units),
        }
    }

    /// Whether the expression uses any container query unit.
    fn uses_cq_units(&self) -> bool {
        match self {
            Calc::Num(_) => false,
            Calc::Len(l) => is_cq_unit(l.unit),
            Calc::Add(a, b) | Calc::Mul(a, b) | Calc::Div(a, b) => {
                a.uses_cq_units() || b.uses_cq_units()
            }
            Calc::Min(v) | Calc::Max(v) | Calc::Func(_, v) => v.iter().any(Calc::uses_cq_units),
            Calc::Clamp(v) => v.iter().any(Calc::uses_cq_units),
            Calc::Anchor(f) => f.fallback.as_ref().is_some_and(Calc::uses_cq_units),
        }
    }
}

/// Whether `unit` is measured on a font.
fn needs_metrics(unit: Unit) -> bool {
    matches!(unit, Unit::Ex | Unit::Ch | Unit::Cap | Unit::Lh | Unit::Rlh)
}

/// Whether `unit` is a container query length unit.
fn is_cq_unit(unit: Unit) -> bool {
    matches!(unit, Unit::Cqw | Unit::Cqh | Unit::Cqmin | Unit::Cqmax)
}

/// `min()` (`is_min`) or `max()` of evaluated arguments (all of one kind).
fn extremum(args: impl Iterator<Item = CalcVal>, is_min: bool) -> CalcVal {
    let pick = |a: f32, b: f32| if is_min { a.min(b) } else { a.max(b) };
    let mut num: Option<f32> = None;
    let mut constant: Option<f32> = None;
    let mut variable: Option<Lin> = None;
    for v in args {
        match v {
            CalcVal::Num(n) => num = Some(num.map_or(n, |m| pick(m, n))),
            CalcVal::Len(l) => match l.constant() {
                Some(c) => constant = Some(constant.map_or(c, |m| pick(m, c))),
                None => {
                    variable =
                        Some(variable.map_or(l, |v| v.calc().extremum(l.calc(), is_min).into()));
                }
            },
        }
    }
    if let Some(n) = num {
        return CalcVal::Num(n);
    }
    match (variable, constant) {
        (Some(l), Some(c)) if l.min.is_nan() => {
            CalcVal::Len(l.calc().extremum(CalcLength::linear(c, 0.0), is_min).into())
        }
        (Some(mut l), Some(c)) => {
            if is_min {
                l.max = l.max.min(c);
                l.min = l.min.min(c);
            } else {
                l.min = l.min.max(c);
                l.max = l.max.max(c);
            }
            CalcVal::Len(l)
        }
        (Some(l), None) => CalcVal::Len(l),
        (None, c) => CalcVal::Len(Lin::linear(c.unwrap_or(0.0), 0.0)),
    }
}

/// `infinity` in `calc()`: finite, so that products with zero stay zero;
/// lengths are cut to [`MAX_LENGTH`] and integers to their type's range.
const INFINITY: f32 = 1e30;

/// Blink's largest length (`LayoutUnit`), what `calc(infinity * 1px)`
/// (Tailwind's `rounded-full`) computes to.
const MAX_LENGTH: f32 = 33_554_400.0;

const DUMMY_CTX: LenCtx = LenCtx {
    em: 16.0,
    rem: 16.0,
    ex: 8.0,
    ch: 8.0,
    cap: 11.2,
    vw: 0.0,
    vh: 0.0,
    cqw: 0.0,
    cqh: 0.0,
    lh: 19.2,
    rlh: 19.2,
};

fn is_math_fn(name: &str) -> bool {
    let name = lower(name);
    matches!(
        &*name,
        "calc" | "-webkit-calc" | "-moz-calc" | "min" | "max" | "clamp"
    ) || math_op(&name).is_some()
}

/// The function's operation and its argument count range.
fn math_op(name: &str) -> Option<(MathOp, usize, usize)> {
    Some(match name {
        "round" => (MathOp::Round(RoundMode::Nearest), 1, 2),
        "mod" => (MathOp::Mod, 2, 2),
        "rem" => (MathOp::Rem, 2, 2),
        "abs" => (MathOp::Abs, 1, 1),
        "sign" => (MathOp::Sign, 1, 1),
        "sin" => (MathOp::Sin, 1, 1),
        "cos" => (MathOp::Cos, 1, 1),
        "tan" => (MathOp::Tan, 1, 1),
        "asin" => (MathOp::Asin, 1, 1),
        "acos" => (MathOp::Acos, 1, 1),
        "atan" => (MathOp::Atan, 1, 1),
        "atan2" => (MathOp::Atan2, 2, 2),
        "pow" => (MathOp::Pow, 2, 2),
        "sqrt" => (MathOp::Sqrt, 1, 1),
        "hypot" => (MathOp::Hypot, 1, usize::MAX),
        "progress" => (MathOp::Progress, 3, 3),
        "log" => (MathOp::Log, 1, 2),
        "exp" => (MathOp::Exp, 1, 1),
        _ => return None,
    })
}

/// Parse the arguments of a math function named `name` (input is inside the
/// function block).
fn parse_math_fn(name: &str, input: &mut Parser<'_>, fns: AnchorFns) -> PResult<(Calc, Kind)> {
    let sum = |i: &mut Parser<'_>| parse_sum(i, fns);
    match &*lower(name) {
        "calc" | "-webkit-calc" | "-moz-calc" => parse_sum(input, fns),
        "min" | "max" => {
            let args = input.parse_comma_separated(sum)?;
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
            let args = input.parse_comma_separated(sum)?;
            let [a, b, c]: [(Calc, Kind); 3] = args
                .try_into()
                .map_err(|_| ParseError::unexpected_token())?;
            if a.1 != b.1 || b.1 != c.1 {
                return fail();
            }
            Ok((Calc::Clamp(Box::new([a.0, b.0, c.0])), a.1))
        }
        n => {
            let Some((mut op, min_args, max_args)) = math_op(n) else {
                return fail();
            };
            if let MathOp::Round(_) = op {
                let mode = input.try_parse(|i| {
                    let m = match &*lower(i.expect_ident()?) {
                        "nearest" => RoundMode::Nearest,
                        "up" => RoundMode::Up,
                        "down" => RoundMode::Down,
                        "to-zero" => RoundMode::ToZero,
                        _ => return fail(),
                    };
                    i.expect_comma()?;
                    Ok(m)
                });
                op = MathOp::Round(mode.unwrap_or(RoundMode::Nearest));
            }
            let args = input.parse_comma_separated(sum)?;
            if args.len() < min_args || args.len() > max_args {
                return fail();
            }
            let kind = args[0].1;
            if op.keeps_kind() && args.iter().any(|a| a.1 != kind) {
                return fail();
            }
            let times = |c: Calc, k: f32| Calc::Mul(Box::new(c), Box::new(Calc::Num(k)));
            let mut args: Vec<Calc> = args.into_iter().map(|a| a.0).collect();
            Ok(match op {
                op if op.keeps_kind() => (Calc::Func(op, args), kind),
                MathOp::Sin | MathOp::Cos | MathOp::Tan if kind == Kind::Angle => {
                    args = args
                        .into_iter()
                        .map(|a| times(a, 1f32.to_radians()))
                        .collect();
                    (Calc::Func(op, args), Kind::Num)
                }
                MathOp::Asin | MathOp::Acos | MathOp::Atan | MathOp::Atan2 => {
                    (times(Calc::Func(op, args), 1f32.to_degrees()), Kind::Angle)
                }
                op => (Calc::Func(op, args), Kind::Num),
            })
        }
    }
}

fn parse_sum(input: &mut Parser<'_>, fns: AnchorFns) -> PResult<(Calc, Kind)> {
    let (mut acc, kind) = parse_product(input, fns)?;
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
        let (mut rhs, k) = parse_product(input, fns)?;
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

/// A product of factors. Typed arithmetic (CSS Values 4): lengths may
/// multiply and divide each other as long as the product is a number or a
/// length (anthropic.com's fluid type scale computes
/// `2px * (100vw - 390px) / (1920px - 390px)`). The tree is built so that
/// every intermediate value is a number or a length: each length divisor
/// is paired with a length dividend first.
fn parse_product(input: &mut Parser<'_>, fns: AnchorFns) -> PResult<(Calc, Kind)> {
    let first = parse_calc_value(input, fns)?;
    let mut factors: Vec<(Calc, Kind, bool)> = vec![(first.0, first.1, false)];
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
        let (rhs, k) = parse_calc_value(input, fns)?;
        factors.push((rhs, k, div));
    }
    if factors.len() == 1 {
        let (c, k, _) = factors.pop().expect("one factor");
        return Ok((c, k));
    }
    // Angles and times are plain numbers in their unit: only the type of
    // the product needs a look.
    let mut unit = Kind::Num;
    let mut power = 0;
    for (_, k, div) in &factors {
        if matches!(k, Kind::Angle | Kind::Time) {
            if unit != Kind::Num && unit != *k {
                return fail();
            }
            unit = *k;
            power += if *div { -1 } else { 1 };
        }
    }
    if !matches!(power, 0 | 1) {
        return fail();
    }
    let mut lens_up: Vec<Calc> = Vec::new();
    let mut lens_down: Vec<Calc> = Vec::new();
    let mut acc: Option<Calc> = None;
    for (c, k, div) in factors {
        match (k, div) {
            (Kind::Len, false) => lens_up.push(c),
            (Kind::Len, true) => lens_down.push(c),
            (_, div) => {
                acc = Some(match acc {
                    None if div => Calc::Div(Box::new(Calc::Num(1.0)), Box::new(c)),
                    None => c,
                    Some(a) if div => Calc::Div(Box::new(a), Box::new(c)),
                    Some(a) => Calc::Mul(Box::new(a), Box::new(c)),
                });
            }
        }
    }
    let kind = match lens_up.len().checked_sub(lens_down.len()) {
        Some(0) if power == 1 => unit,
        Some(0) => Kind::Num,
        Some(1) if power == 0 => Kind::Len,
        _ => return fail(),
    };
    let mut ups = lens_up.into_iter();
    let mul = |a: Option<Calc>, b: Calc| match a {
        None => b,
        Some(a) => Calc::Mul(Box::new(a), Box::new(b)),
    };
    for d in lens_down {
        let u = ups.next().expect("as many dividends as divisors");
        acc = Some(mul(acc, Calc::Div(Box::new(u), Box::new(d))));
    }
    if let Some(u) = ups.next() {
        acc = Some(match acc {
            None => u,
            Some(a) => Calc::Mul(Box::new(u), Box::new(a)),
        });
    }
    Ok((acc.expect("at least one factor"), kind))
}

fn parse_calc_value(input: &mut Parser<'_>, fns: AnchorFns) -> PResult<(Calc, Kind)> {
    match input.next()?.clone() {
        Token::Number { value, .. } => Ok((Calc::Num(value), Kind::Num)),
        // (Next to `size` there is no room for another basis.)
        Token::Percentage { .. } if fns == AnchorFns::OfSize => fail(),
        Token::Percentage { unit_value, .. } => Ok((Calc::Len(Len::pct(unit_value)), Kind::Len)),
        Token::Dimension { value, unit, .. } => match len_from_dimension(value, &unit) {
            Some(l) => Ok((Calc::Len(l), Kind::Len)),
            None => match (degrees(value, &unit), seconds(value, &unit)) {
                (Some(v), _) => Ok((Calc::Num(v), Kind::Angle)),
                (_, Some(v)) => Ok((Calc::Num(v), Kind::Time)),
                _ => fail(),
            },
        },
        Token::ParenthesisBlock => input.parse_nested_block(|i| parse_sum(i, fns)),
        Token::Function(name) if is_math_fn(&name) => {
            let name = name.to_string();
            input.parse_nested_block(|i| parse_math_fn(&name, i, fns))
        }
        Token::Function(name) if anchor_fn_allowed(&name, fns) => {
            let size = lower(&name) == "anchor-size";
            let f = input.parse_nested_block(|i| parse_anchor_fn(i, size, fns))?;
            Ok((Calc::Anchor(Box::new(f)), Kind::Len))
        }
        Token::Ident(id) => match &*lower(&id) {
            "pi" => Ok((Calc::Num(std::f32::consts::PI), Kind::Num)),
            "e" => Ok((Calc::Num(std::f32::consts::E), Kind::Num)),
            "infinity" => Ok((Calc::Num(INFINITY), Kind::Num)),
            "-infinity" => Ok((Calc::Num(-INFINITY), Kind::Num)),
            "nan" => Ok((Calc::Num(0.0), Kind::Num)),
            "size" if fns == AnchorFns::OfSize => Ok((Calc::Len(Len::pct(1.0)), Kind::Len)),
            _ => fail(),
        },
        _ => fail(),
    }
}

fn anchor_fn_allowed(name: &str, fns: AnchorFns) -> bool {
    match &*lower(name) {
        "anchor" => fns == AnchorFns::Inset,
        "anchor-size" => matches!(fns, AnchorFns::Inset | AnchorFns::Size),
        _ => false,
    }
}

/// The arguments of `anchor()` (`size` false: `<anchor-name>? &&
/// <anchor-side>, <length-percentage>?`) or `anchor-size()` (`[
/// <anchor-name> || <anchor-size> ]?, <length-percentage>?`).
fn parse_anchor_fn(input: &mut Parser<'_>, size: bool, fns: AnchorFns) -> PResult<AnchorFnSpec> {
    let mut name: Option<Arc<str>> = None;
    let mut func: Option<AnchorFn> = None;
    for _ in 0..2 {
        if name.is_none()
            && let Ok(n) = input.try_parse(|i| {
                let id = i.expect_ident()?;
                if id.starts_with("--") && id.len() > 2 {
                    Ok(Arc::<str>::from(&**id))
                } else {
                    fail()
                }
            })
        {
            name = Some(n);
            continue;
        }
        if func.is_none()
            && let Ok(f) = input.try_parse(|i| anchor_fn_kind(i, size))
        {
            func = Some(f);
            continue;
        }
        break;
    }
    let func = match func {
        Some(f) => f,
        None if size => AnchorFn::Size(None),
        None => return fail(),
    };
    let fallback = if input.try_parse(|i| i.expect_comma()).is_ok() {
        let (c, kind) = parse_sum(input, fns)?;
        if kind != Kind::Len {
            return fail();
        }
        Some(c)
    } else {
        None
    };
    Ok(AnchorFnSpec {
        name,
        func,
        fallback,
    })
}

/// An `<anchor-side>` (or `<anchor-size>` when `size`).
fn anchor_fn_kind(input: &mut Parser<'_>, size: bool) -> PResult<AnchorFn> {
    if !size && let Ok(p) = input.try_parse(|i| i.expect_percentage()) {
        return Ok(AnchorFn::Side(AnchorSide::Percent(p)));
    }
    let id = ident_lower(input)?;
    Ok(if size {
        AnchorFn::Size(Some(match id.as_str() {
            "width" => AnchorSize::Width,
            "height" => AnchorSize::Height,
            "block" => AnchorSize::Block,
            "inline" => AnchorSize::Inline,
            "self-block" => AnchorSize::SelfBlock,
            "self-inline" => AnchorSize::SelfInline,
            _ => return fail(),
        }))
    } else {
        AnchorFn::Side(match id.as_str() {
            "top" => AnchorSide::Top,
            "right" => AnchorSide::Right,
            "bottom" => AnchorSide::Bottom,
            "left" => AnchorSide::Left,
            "start" => AnchorSide::Start,
            "end" => AnchorSide::End,
            "self-start" => AnchorSide::SelfStart,
            "self-end" => AnchorSide::SelfEnd,
            "inside" => AnchorSide::Inside,
            "outside" => AnchorSide::Outside,
            "center" => AnchorSide::Center,
            _ => return fail(),
        })
    })
}

/// A `<length-percentage>` that uses anchor functions (`anchor()`,
/// `anchor-size()`, or math functions containing them), as allowed by
/// `fns`. Lengths without anchor functions fail here (they parse as plain
/// lengths). Layout clamps negative sizes to 0.
pub(crate) fn parse_anchored(input: &mut Parser<'_>, fns: AnchorFns) -> PResult<Calc> {
    let calc = match input.next()?.clone() {
        Token::Function(name) if anchor_fn_allowed(&name, fns) => {
            let size = lower(&name) == "anchor-size";
            Calc::Anchor(Box::new(
                input.parse_nested_block(|i| parse_anchor_fn(i, size, fns))?,
            ))
        }
        Token::Function(name) if is_math_fn(&name) => {
            let name = name.to_string();
            let (calc, kind) = input.parse_nested_block(|i| parse_math_fn(&name, i, fns))?;
            if kind != Kind::Len {
                return fail();
            }
            calc
        }
        _ => return fail(),
    };
    if !calc.has_anchor() || !calc.anchors_linear() {
        return fail();
    }
    Ok(calc)
}

/// A specified `<length-percentage> | auto`, plus the intrinsic sizing
/// keywords (`width`, `height`, `min-*`, `max-*`; not valid elsewhere).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum LenSpec {
    Auto,
    Len(Len),
    Calc(Arc<Calc>),
    MinContent,
    MaxContent,
    FitContent,
    /// `stretch`: the containing block's size less the box's margins.
    Stretch,
    /// `calc-size()`: the calculation, with the size as its percentage.
    OfSize(Box<(SizeBasis, Arc<Calc>)>),
}

impl LenSpec {
    pub const ZERO: LenSpec = LenSpec::Len(Len::ZERO);

    /// A percentage without any length.
    pub fn is_percentage(&self) -> bool {
        match self {
            LenSpec::Len(l) => l.unit == Unit::Percent,
            LenSpec::Calc(c) => c.is_percentage(),
            _ => false,
        }
    }

    /// A multiple of a font's size (as `font-size` value: `calc()` is not
    /// looked into).
    pub fn is_font_relative(&self) -> bool {
        use Unit::{Cap, Ch, Em, Ex, Lh, Percent, Rem, Rlh};
        matches!(self, LenSpec::Len(l) if matches!(l.unit, Em | Rem | Ex | Ch | Cap | Lh | Rlh | Percent))
    }

    /// The clamped linear value; `None` for `auto` and intrinsic keywords.
    pub fn eval(&self, ctx: &LenCtx) -> Option<Lin> {
        Some(match self {
            LenSpec::Auto
            | LenSpec::MinContent
            | LenSpec::MaxContent
            | LenSpec::FitContent
            | LenSpec::OfSize(_)
            | LenSpec::Stretch => {
                return None;
            }
            LenSpec::Len(l) => l.resolve(ctx),
            LenSpec::Calc(c) => match c.eval(ctx) {
                CalcVal::Len(l) => Lin {
                    px: l.px.clamp(-MAX_LENGTH, MAX_LENGTH),
                    ..l
                },
                CalcVal::Num(n) => Lin::linear(n, 0.0),
            },
        })
    }

    /// Resolved px, with percentages taken against `basis`; `auto` and
    /// intrinsic keywords → 0.
    pub fn px(&self, ctx: &LenCtx, basis: f32) -> f32 {
        self.eval(ctx).map_or(0.0, |l| l.resolve(basis))
    }

    /// Whether evaluation needs `ex`/`ch` (font metrics) in the context.
    pub fn needs_metrics(&self) -> bool {
        match self {
            LenSpec::Auto
            | LenSpec::MinContent
            | LenSpec::MaxContent
            | LenSpec::FitContent
            | LenSpec::Stretch => false,
            LenSpec::Len(l) => needs_metrics(l.unit),
            LenSpec::Calc(c) => c.needs_metrics(),
            LenSpec::OfSize(s) => s.1.needs_metrics(),
        }
    }

    /// Whether evaluation uses `lh`/`rlh` (line-height relative).
    pub fn uses_lh_units(&self) -> bool {
        match self {
            LenSpec::Auto
            | LenSpec::MinContent
            | LenSpec::MaxContent
            | LenSpec::FitContent
            | LenSpec::Stretch => false,
            LenSpec::Len(l) => matches!(l.unit, Unit::Lh | Unit::Rlh),
            LenSpec::Calc(c) => c.uses_lh_units(),
            LenSpec::OfSize(s) => s.1.uses_lh_units(),
        }
    }

    /// Whether evaluation uses container query units (whose reference size
    /// depends on layout).
    pub fn uses_cq_units(&self) -> bool {
        match self {
            LenSpec::Auto
            | LenSpec::MinContent
            | LenSpec::MaxContent
            | LenSpec::FitContent
            | LenSpec::Stretch => false,
            LenSpec::Len(l) => is_cq_unit(l.unit),
            LenSpec::Calc(c) => c.uses_cq_units(),
            LenSpec::OfSize(s) => s.1.uses_cq_units(),
        }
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
pub(crate) const L: LenOpts = LenOpts {
    percent: false,
    negative: true,
};
pub(crate) const L_NONNEG: LenOpts = LenOpts {
    percent: false,
    negative: false,
};

/// `calc-size(<basis>, <calculation>)`.
pub(crate) fn parse_calc_size(input: &mut Parser<'_>) -> PResult<LenSpec> {
    calc_size(input, false)
}

/// [`parse_calc_size`]; `flex`: of `flex-basis`, whose basis may be
/// `content`.
pub(crate) fn calc_size(input: &mut Parser<'_>, flex: bool) -> PResult<LenSpec> {
    input.expect_function_matching("calc-size")?;
    input.parse_nested_block(|i| {
        let basis = i.try_parse(|i| -> PResult<Option<SizeBasis>> {
            Ok(match &*lower(&i.expect_ident()?.clone()) {
                "auto" => Some(SizeBasis::Auto),
                "content" if flex => Some(SizeBasis::MaxContent),
                "min-content" => Some(SizeBasis::MinContent),
                "max-content" => Some(SizeBasis::MaxContent),
                "fit-content" => Some(SizeBasis::FitContent),
                "any" => None,
                _ => return fail(),
            })
        });
        let fixed = match basis {
            Ok(_) => None,
            // A size of its own: put in for `size`.
            Err(_) => Some(match parse_sum(i, AnchorFns::None)? {
                (c, Kind::Len) => c,
                _ => return fail(),
            }),
        };
        i.expect_comma()?;
        let sized = !matches!(basis, Ok(None));
        let fns = if sized {
            AnchorFns::OfSize
        } else {
            AnchorFns::None
        };
        let (calc, Kind::Len) = parse_sum(i, fns)? else {
            return fail();
        };
        i.expect_exhausted()?;
        let calc = Arc::new(Calc::Max(vec![calc, Calc::Len(Len::ZERO)]));
        Ok(match (basis, fixed) {
            (Ok(Some(basis)), _) => LenSpec::OfSize(Box::new((basis, calc))),
            (_, Some(fixed)) => {
                let mut calc = (*calc).clone();
                calc.put(&fixed);
                LenSpec::Calc(Arc::new(calc))
            }
            _ => LenSpec::Calc(calc),
        })
    })
}

impl Calc {
    /// `size` (kept as 100%) becomes `v`.
    fn put(&mut self, v: &Calc) {
        match self {
            Calc::Len(l) if *l == Len::pct(1.0) => *self = v.clone(),
            Calc::Num(_) | Calc::Len(_) | Calc::Anchor(_) => {}
            Calc::Add(a, b) | Calc::Mul(a, b) | Calc::Div(a, b) => {
                a.put(v);
                b.put(v);
            }
            Calc::Min(l) | Calc::Max(l) | Calc::Func(_, l) => l.iter_mut().for_each(|c| c.put(v)),
            Calc::Clamp(l) => l.iter_mut().for_each(|c| c.put(v)),
        }
    }
}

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
            let (calc, kind) =
                input.parse_nested_block(|i| parse_math_fn(&name, i, AnchorFns::None))?;
            if kind != Kind::Len {
                return fail();
            }
            if calc.is_absolute()
                && let CalcVal::Len(l) = calc.eval(&DUMMY_CTX)
            {
                let lowest = if opts.negative { -MAX_LENGTH } else { 0.0 };
                let px = l.resolve(0.0).clamp(lowest, MAX_LENGTH);
                return Ok(LenSpec::Len(Len::px(px)));
            }
            // Values out of range are clamped at computed-value time.
            let calc = if opts.negative {
                calc
            } else {
                Calc::Max(vec![calc, Calc::Len(Len::ZERO)])
            };
            Ok(LenSpec::Calc(Arc::new(calc)))
        }
        _ => fail(),
    }
}

/// A constant math function of type `kind`.
fn constant_fn(input: &mut Parser<'_>, name: &str, kind: Kind) -> PResult<f32> {
    if !is_math_fn(name) {
        return fail();
    }
    let (calc, k) = input.parse_nested_block(|i| parse_math_fn(name, i, AnchorFns::None))?;
    match calc.eval(&DUMMY_CTX) {
        CalcVal::Num(n) if k == kind => Ok(n),
        _ => fail(),
    }
}

/// Parse a `<number>` (incl. constant math functions).
pub(crate) fn parse_number(input: &mut Parser<'_>) -> PResult<f32> {
    match input.next()?.clone() {
        Token::Number { value, .. } => Ok(value),
        Token::Function(name) => constant_fn(input, &name, Kind::Num),
        _ => fail(),
    }
}

/// Parse a `<percentage>` as a fraction.
fn parse_percentage(input: &mut Parser<'_>) -> PResult<f32> {
    let spec = parse_length(input, LP)?;
    if !spec.is_percentage() {
        return fail();
    }
    spec.eval(&DUMMY_CTX).map_or_else(fail, |l| Ok(l.pct))
}

/// Degrees of an angle's dimension.
pub(crate) fn degrees(value: f32, unit: &str) -> Option<f32> {
    Some(match &*lower(unit) {
        "deg" => value,
        "rad" => value.to_degrees(),
        "grad" => value * 0.9,
        "turn" => value * 360.0,
        _ => return None,
    })
}

/// Seconds of a time's dimension.
fn seconds(value: f32, unit: &str) -> Option<f32> {
    Some(match &*lower(unit) {
        "s" => value,
        "ms" => value / 1000.0,
        _ => return None,
    })
}

/// Parse an `<angle>` in degrees (a unitless `0` too).
pub(crate) fn parse_angle(input: &mut Parser<'_>) -> PResult<f32> {
    match input.next()?.clone() {
        Token::Dimension { value, unit, .. } => degrees(value, &unit).map_or_else(fail, Ok),
        Token::Number { value: 0.0, .. } => Ok(0.0),
        Token::Function(name) => constant_fn(input, &name, Kind::Angle),
        _ => fail(),
    }
}

/// Parse a `<time>` in seconds.
pub(crate) fn parse_time(input: &mut Parser<'_>) -> PResult<f32> {
    match input.next()?.clone() {
        Token::Dimension { value, unit, .. } => seconds(value, &unit).map_or_else(fail, Ok),
        Token::Function(name) => constant_fn(input, &name, Kind::Time),
        _ => fail(),
    }
}

/// Parse an `<integer>`.
pub(crate) fn parse_integer(input: &mut Parser<'_>) -> PResult<i32> {
    let state = input.state();
    match input.next() {
        Ok(Token::Number {
            int_value: Some(i), ..
        }) => return Ok(*i),
        // `1.5` is no `<integer>` (`z-index: 1.5` is invalid); `calc()`
        // results round.
        Ok(Token::Number { .. }) => return fail(),
        _ => {}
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
    /// A color specified in a non-legacy space (`color()`, `lab()`, a
    /// relative color, `color-mix()`): the sRGB color for rendering plus
    /// the origin space for CSSOM serialization.
    Modern(lumen_common::style::ColorOrigin, Color),
    CurrentColor,
    System(SystemColor),
    /// `light-dark(light, dark)`.
    LightDark(BaseColor, BaseColor),
    /// `color-mix()` over `currentcolor`.
    MixCurrent(crate::color_fns::CurrentMix),
}

/// A `light-dark()` argument.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum BaseColor {
    Rgba(Color),
    CurrentColor,
    System(SystemColor),
}

impl BaseColor {
    fn resolve(self, current: Color, scheme: ColorScheme) -> Color {
        match self {
            BaseColor::Rgba(c) => c,
            BaseColor::CurrentColor => current,
            BaseColor::System(s) => s.color(scheme),
        }
    }
}

impl ColorSpec {
    /// Computed color for an element whose `currentColor` is `current` and
    /// whose used color scheme is `scheme`.
    pub fn resolve(self, current: Color, scheme: ColorScheme) -> Color {
        match self {
            ColorSpec::Rgba(c) | ColorSpec::Modern(_, c) => c,
            ColorSpec::CurrentColor => current,
            ColorSpec::System(s) => s.color(scheme),
            ColorSpec::LightDark(light, dark) => match scheme {
                ColorScheme::Light => light.resolve(current, scheme),
                ColorScheme::Dark => dark.resolve(current, scheme),
            },
            ColorSpec::MixCurrent(m) => m.resolve(current, scheme),
        }
    }

    /// The sRGB color for rendering plus (for non-legacy color spaces) the
    /// origin used by `getComputedStyle()`. `current_origin` is the origin
    /// of the element's `color` (used by `currentcolor`).
    pub fn resolve_full(
        self,
        current: Color,
        current_origin: Option<lumen_common::style::ColorOrigin>,
        scheme: ColorScheme,
    ) -> (Color, Option<lumen_common::style::ColorOrigin>) {
        match self {
            ColorSpec::Rgba(c) => (c, None),
            ColorSpec::Modern(o, c) => (c, Some(o)),
            ColorSpec::CurrentColor => (current, current_origin),
            ColorSpec::System(s) => (s.color(scheme), None),
            ColorSpec::LightDark(light, dark) => {
                let c = match scheme {
                    ColorScheme::Light => light.resolve(current, scheme),
                    ColorScheme::Dark => dark.resolve(current, scheme),
                };
                (c, None)
            }
            ColorSpec::MixCurrent(m) => m.resolve_full(current, scheme),
        }
    }

    fn base(self) -> Option<BaseColor> {
        Some(match self {
            ColorSpec::Rgba(c) | ColorSpec::Modern(_, c) => BaseColor::Rgba(c),
            ColorSpec::CurrentColor => BaseColor::CurrentColor,
            ColorSpec::System(s) => BaseColor::System(s),
            ColorSpec::LightDark(..) | ColorSpec::MixCurrent(_) => return None,
        })
    }
}

fn unit_to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn rgba_f(r: f32, g: f32, b: f32, a: f32) -> Color {
    Color::rgba(unit_to_u8(r), unit_to_u8(g), unit_to_u8(b), unit_to_u8(a))
}

/// A `lab()`/`lch()`/`oklab()`/`oklch()` color: its sRGB rendering value
/// plus the channels in its own space (for CSSOM serialization).
fn modern(
    space: ColorSpace,
    channels: [f32; 3],
    alpha: f32,
    rgb: (f32, f32, f32),
) -> PResult<ColorSpec> {
    let alpha = alpha.clamp(0.0, 1.0);
    Ok(ColorSpec::Modern(
        ColorOrigin {
            space,
            channels,
            alpha,
        },
        rgba_f(rgb.0, rgb.1, rgb.2, alpha),
    ))
}

/// CSS system colors (CSS Color 4 §6.2), resolved per used color scheme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SystemColor {
    Canvas,
    CanvasText,
    LinkText,
    /// `-webkit-link`: what links are drawn in.
    Link,
    VisitedText,
    ActiveText,
    ButtonFace,
    ButtonText,
    ButtonBorder,
    Field,
    FieldText,
    Highlight,
    HighlightText,
    SelectedItem,
    SelectedItemText,
    Mark,
    MarkText,
    GrayText,
    AccentColor,
    AccentColorText,
}

impl SystemColor {
    fn from_name(name: &str) -> Option<SystemColor> {
        use SystemColor as S;
        Some(match name {
            "canvas" | "window" | "background" | "appworkspace" => S::Canvas,
            "canvastext" | "windowtext" | "menutext" | "captiontext" | "infotext" => S::CanvasText,
            "linktext" => S::LinkText,
            "-webkit-link" => S::Link,
            "visitedtext" => S::VisitedText,
            "activetext" | "-webkit-activelink" => S::ActiveText,
            "buttonface" | "buttonhighlight" | "buttonshadow" | "threedface"
            | "threedhighlight" | "threedlightshadow" | "threeddarkshadow" | "threedshadow"
            | "menu" | "infobackground" | "activecaption" | "inactivecaption" | "scrollbar" => {
                S::ButtonFace
            }
            "buttontext" => S::ButtonText,
            "buttonborder" | "activeborder" | "inactiveborder" | "windowframe" => S::ButtonBorder,
            "field" => S::Field,
            "fieldtext" => S::FieldText,
            "highlight" => S::Highlight,
            "highlighttext" => S::HighlightText,
            "selecteditem" => S::SelectedItem,
            "selecteditemtext" => S::SelectedItemText,
            "mark" => S::Mark,
            "marktext" => S::MarkText,
            "graytext" | "inactivecaptiontext" => S::GrayText,
            "accentcolor" => S::AccentColor,
            "accentcolortext" => S::AccentColorText,
            _ => return None,
        })
    }

    /// The color in `scheme` (light values follow the HTML/Chromium
    /// defaults, dark ones Chromium's dark palette).
    pub fn color(self, scheme: ColorScheme) -> Color {
        use SystemColor as S;
        let rgb = Color::rgb;
        match scheme {
            ColorScheme::Light => match self {
                S::Canvas
                | S::Field
                | S::HighlightText
                | S::SelectedItemText
                | S::AccentColorText => Color::WHITE,
                S::CanvasText | S::ButtonText | S::FieldText | S::MarkText => Color::BLACK,
                S::LinkText => rgb(0, 0x66, 0xCC),
                S::Link => rgb(0, 0, 0xEE),
                S::VisitedText => rgb(0x55, 0x1A, 0x8B),
                S::ActiveText => rgb(0xFF, 0, 0),
                S::ButtonFace => rgb(0xF0, 0xF0, 0xF0),
                S::ButtonBorder => rgb(0x76, 0x76, 0x76),
                S::AccentColor => rgb(0, 0x75, 0xFF),
                S::Highlight | S::SelectedItem => rgb(0x00, 0x78, 0xD7),
                S::Mark => rgb(0xFF, 0xFF, 0x00),
                S::GrayText => rgb(0x6D, 0x6D, 0x6D),
            },
            ColorScheme::Dark => match self {
                S::Canvas => rgb(0x12, 0x12, 0x12),
                S::CanvasText | S::ButtonText | S::FieldText | S::MarkText => Color::WHITE,
                S::LinkText | S::Link => rgb(0x9E, 0x9E, 0xFF),
                S::VisitedText => rgb(0xD0, 0xAD, 0xF0),
                S::ActiveText => rgb(0xFF, 0x9E, 0x9E),
                S::ButtonFace => rgb(0x6B, 0x6B, 0x6B),
                S::ButtonBorder => rgb(0x6B, 0x6B, 0x6B),
                S::Field => rgb(0x3B, 0x3B, 0x3B),
                S::Highlight | S::SelectedItem | S::AccentColor => rgb(0x99, 0xC8, 0xFF),
                S::HighlightText | S::SelectedItemText | S::AccentColorText => Color::BLACK,
                S::Mark => rgb(0x66, 0x4C, 0x00),
                S::GrayText => rgb(0x8E, 0x8E, 0x8E),
            },
        }
    }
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
                    } else if let Some(c) = SystemColor::from_name(n) {
                        Ok(ColorSpec::System(c))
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
            input
                .try_parse(parse_number)
                .map(Comp::Num)
                .or_else(|_| input.try_parse(parse_percentage).map(Comp::Pct))
                .or_else(|_| parse_angle(input).map(Comp::Num))
        }
        _ => fail(),
    }
}

/// Hue in degrees (number, angle or `none`).
fn parse_hue(input: &mut Parser<'_>) -> PResult<f32> {
    let state = input.state();
    match input.next()?.clone() {
        Token::Number { value, .. } => Ok(value),
        Token::Dimension { value, unit, .. } => degrees(value, &unit).map_or_else(fail, Ok),
        Token::Ident(id) if id.eq_ignore_ascii_case("none") => Ok(0.0),
        Token::Function(_) => {
            input.reset(&state);
            input
                .try_parse(parse_number)
                .or_else(|_| parse_angle(input))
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
    if matches!(
        name,
        "rgb" | "rgba" | "hsl" | "hsla" | "hwb" | "lab" | "lch" | "oklab" | "oklch"
    ) && input.try_parse(|i| i.expect_ident_matching("from")).is_ok()
    {
        return crate::color_fns::relative(name, input);
    }
    match name {
        "color-mix" => crate::color_fns::color_mix(input),
        "color" => crate::color_fns::color_function(input),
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
            let channels = [l.val(100.0), aa.val(125.0), bb.val(125.0)];
            modern(
                ColorSpace::Lab,
                channels,
                a,
                lab_to_rgb(channels[0], channels[1], channels[2]),
            )
        }
        "lch" => {
            let ([l, c, h], a) = parse_components(input, false)?;
            let channels = [l.val(100.0), c.val(150.0), h.val(0.0)];
            let h = channels[2].to_radians();
            let c = channels[1];
            modern(
                ColorSpace::Lch,
                channels,
                a,
                lab_to_rgb(channels[0], c * h.cos(), c * h.sin()),
            )
        }
        "oklab" => {
            let ([l, aa, bb], a) = parse_components(input, false)?;
            let channels = [l.val(1.0), aa.val(0.4), bb.val(0.4)];
            modern(
                ColorSpace::Oklab,
                channels,
                a,
                oklab_to_rgb(channels[0], channels[1], channels[2]),
            )
        }
        "oklch" => {
            let ([l, c, h], a) = parse_components(input, false)?;
            let channels = [l.val(1.0), c.val(0.4), h.val(0.0)];
            let h = channels[2].to_radians();
            let c = channels[1];
            modern(
                ColorSpace::Oklch,
                channels,
                a,
                oklab_to_rgb(channels[0], c * h.cos(), c * h.sin()),
            )
        }
        // The one of black and white that differs most.
        "contrast-color" => {
            let c = parse_color(input)?;
            input.expect_exhausted()?;
            let c = match c {
                ColorSpec::Rgba(c) | ColorSpec::Modern(_, c) => c,
                ColorSpec::System(s) => s.color(ColorScheme::Light),
                _ => return fail(),
            };
            let linear = |v: u8| {
                let v = f32::from(v) / 255.0;
                if v <= 0.040_45 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            let y = 0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b);
            let white = 1.05 / (y + 0.05) > (y + 0.05) / 0.05;
            Ok(ColorSpec::Rgba(if white {
                Color::WHITE
            } else {
                Color::BLACK
            }))
        }
        // `color(from <color> srgb r g b / <alpha>)`.
        "alpha" => {
            input.expect_ident_matching("from")?;
            let start = input.position();
            while input.next().is_ok() {}
            let text = input.slice_from(start);
            let (color, alpha) = text.rsplit_once('/').map_or_else(fail, Ok)?;
            let text = format!("color(from {color} srgb r g b / {alpha})");
            let mut p = Parser::new(&text);
            p.parse_entirely(parse_color).map_or_else(|_| fail(), Ok)
        }
        "light-dark" => {
            let light = parse_color(input)?.base().map_or_else(fail, Ok)?;
            input.expect_comma()?;
            let dark = parse_color(input)?.base().map_or_else(fail, Ok)?;
            Ok(ColorSpec::LightDark(light, dark))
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
        ColorSpec::Rgba(c) | ColorSpec::Modern(_, c) => Some(c),
        ColorSpec::System(s) => Some(s.color(ColorScheme::Light)),
        ColorSpec::CurrentColor | ColorSpec::LightDark(..) | ColorSpec::MixCurrent(_) => None,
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
            Some(ColorSpec::Rgba(c) | ColorSpec::Modern(_, c)) => c,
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
        assert_eq!(
            color("Canvas").map(|c| c.resolve(Color::BLACK, ColorScheme::Dark)),
            Some(Color::rgb(0x12, 0x12, 0x12))
        );
        let ld = color("light-dark(red, CanvasText)").unwrap();
        assert_eq!(
            ld.resolve(Color::BLACK, ColorScheme::Light),
            Color::rgb(255, 0, 0)
        );
        assert_eq!(ld.resolve(Color::BLACK, ColorScheme::Dark), Color::WHITE);
        assert!(color("light-dark(red, light-dark(red, blue))").is_none());
    }

    fn len(s: &str) -> Option<LenSpec> {
        Parser::new(s).parse_entirely(|i| parse_length(i, LP)).ok()
    }

    #[test]
    fn lengths_and_calc() {
        let ctx = LenCtx {
            em: 10.0,
            rem: 16.0,
            ex: 4.0,
            ch: 6.0,
            cap: 7.0,
            vw: 1000.0,
            vh: 500.0,
            // A 400×300 query container, distinct from the viewport.
            cqw: 400.0,
            cqh: 300.0,
            lh: 24.0,
            rlh: 19.2,
        };
        let lin = |s: &str| len(s).unwrap().eval(&ctx).unwrap();
        let px = |s: &str| {
            let l = lin(s);
            assert!(!l.is_clamped(), "{s}");
            (l.px, l.pct)
        };
        assert_eq!(px("12px"), (12.0, 0.0));
        assert_eq!(px("2em"), (20.0, 0.0));
        assert_eq!(px("1rem"), (16.0, 0.0));
        assert_eq!(px("2ex"), (8.0, 0.0));
        assert_eq!(px("2ch"), (12.0, 0.0));
        assert_eq!(px("2lh"), (48.0, 0.0));
        assert_eq!(px("2rlh"), (38.4, 0.0));
        assert_eq!(px("calc(1lh + 10px)"), (34.0, 0.0));
        assert_eq!(px("12pt"), (16.0, 0.0));
        assert_eq!(px("1in"), (96.0, 0.0));
        assert_eq!(px("10vw"), (100.0, 0.0));
        assert_eq!(px("10vmin"), (50.0, 0.0));
        // Container query units resolve against the query-container size.
        assert_eq!(px("50cqw"), (200.0, 0.0));
        assert_eq!(px("50cqi"), (200.0, 0.0));
        assert_eq!(px("50cqh"), (150.0, 0.0));
        assert_eq!(px("50cqb"), (150.0, 0.0));
        assert_eq!(px("10cqmin"), (30.0, 0.0));
        assert_eq!(px("10cqmax"), (40.0, 0.0));
        assert_eq!(px("calc(50cqw - 10px)"), (190.0, 0.0));
        assert_eq!(lin("clamp(10px, 25cqw, 1000px)").resolve(0.0), 100.0);
        assert_eq!(lin("min(50cqh, 200px)").resolve(0.0), 150.0);
        assert_eq!(lin("max(50cqw, 1cqh)").resolve(0.0), 200.0);
        assert!(len("1cqw").unwrap().uses_cq_units());
        assert!(len("calc(10px + 1cqh)").unwrap().uses_cq_units());
        assert!(!len("calc(10px + 1vw)").unwrap().uses_cq_units());
        assert_eq!(px("50%"), (0.0, 0.5));
        assert_eq!(px("0"), (0.0, 0.0));
        assert_eq!(px("calc(10px + 2em)"), (30.0, 0.0));
        assert_eq!(px("calc(100% - 20px)"), (-20.0, 1.0));
        assert_eq!(px("calc((1em + 2px) * 2)"), (24.0, 0.0));
        assert_eq!(px("calc(10px / 2)"), (5.0, 0.0));
        assert_eq!(lin("min(10px, 1em, 30px)").resolve(0.0), 10.0);
        assert_eq!(lin("max(10px, 2em)").resolve(0.0), 20.0);
        assert_eq!(lin("clamp(1rem, 10vw, 40px)").resolve(0.0), 40.0);
        let m = lin("min(100%, 600px)");
        assert_eq!((m.px, m.pct, m.max), (0.0, 1.0, 600.0));
        assert_eq!(m.resolve(1000.0), 600.0);
        assert_eq!(m.resolve(500.0), 500.0);
        let m = lin("max(50% - 20px, 0px)");
        assert_eq!(
            (m.px, m.pct, m.min, m.max),
            (-20.0, 0.5, 0.0, f32::INFINITY)
        );
        let c = lin("clamp(100px, 50%, 300px)");
        assert_eq!((c.min, c.max), (100.0, 300.0));
        assert_eq!(c.resolve(100.0), 100.0);
        assert_eq!(c.resolve(400.0), 200.0);
        let s = lin("calc(min(100%, 600px) - 2 * 10px)");
        assert_eq!((s.px, s.pct, s.max), (-20.0, 1.0, 580.0));
        let n = lin("calc(-1 * min(100%, 50px))");
        assert_eq!((n.pct, n.min), (-1.0, -50.0));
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
