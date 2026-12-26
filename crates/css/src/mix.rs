//! Where an animation is in its keyframes, and specified values between two
//! others.
//!
//! [`MotionProp`]s interpolate as computed values. All other properties mix
//! here, before the cascade computes them: lengths become `calc()`, so units
//! keep their meaning.
//!
//! [`MotionProp`]: crate::motion::MotionProp

use std::sync::Arc;

use lumen_common::style::{Color, ColorScheme, TimingFunction};

use crate::keyframes::Keyframe;
use crate::layers::{PosSpec, SizeSpec};
use crate::motion::{Share, idle_filter, lerp, lerp_filter, mix_colors};
use crate::properties::{
    ClipPathSpec, FilterSpec, LineHeightSpec, PaintSpec, Prop, PropName, RadiusSpec, ShadowSpec,
    Value, ValueCtx, WeightSpec, parse_value_text,
};
use crate::sheet::{DeclBlock, OtherTarget};
use crate::values::{Calc, ColorSpec, Len, LenSpec, Unit};

/// The keyframes of one property around the current one. `None`: the
/// element's own value (there is no keyframe at 0 or 1); else the value and
/// whether it adds to the element's own.
pub(crate) struct Step<'k, V = Value> {
    pub from: Option<(&'k V, bool)>,
    pub to: Option<(&'k V, bool)>,
    /// How far between the two, eased (easings may leave `0..=1`).
    pub t: f32,
}

/// Where `prop` is at `p` of `frames`. In CSS a later keyframe replaces an
/// earlier one at the same offset; script's two are a jump.
pub(crate) fn step<'k>(
    frames: &'k [Keyframe],
    prop: Prop,
    p: f32,
    easing: TimingFunction,
    css: bool,
) -> Option<Step<'k>> {
    let of = |b: &'k DeclBlock| b.decls.iter().rev().find(|d| d.prop == prop);
    step_of(frames, |b| Some(&of(b)?.value), p, easing, css)
}

/// [`step`] of what `get` finds in the keyframes.
pub(crate) fn step_of<'k, V>(
    frames: &'k [Keyframe],
    get: impl Fn(&'k DeclBlock) -> Option<&'k V>,
    p: f32,
    easing: TimingFunction,
    css: bool,
) -> Option<Step<'k, V>> {
    type Stop<'k, V> = (f32, TimingFunction, Option<(&'k V, bool)>);
    let mut stops: Vec<Stop<'k, V>> = frames
        .iter()
        .filter_map(|f| {
            Some((
                f.offset,
                f.easing.unwrap_or(easing),
                Some((get(&f.block)?, f.add)),
            ))
        })
        .collect();
    // (Stable: keyframes of one offset keep their order.)
    stops.sort_by(|a, b| a.0.total_cmp(&b.0));
    if css {
        stops.reverse();
        stops.dedup_by_key(|s| s.0);
        stops.reverse();
    }
    if stops.first()?.0 > 0.0 {
        stops.insert(0, (0.0, easing, None));
    }
    if stops.last()?.0 < 1.0 {
        stops.push((1.0, easing, None));
    }
    let hi = stops
        .iter()
        .position(|s| s.0 > p)
        .unwrap_or(stops.len() - 1)
        .max(1);
    let (from, to) = (stops.get(hi - 1)?, stops.get(hi)?);
    let width = to.0 - from.0;
    let t = if width > 0.0 {
        (p - from.0) / width
    } else if p < from.0 {
        0.0
    } else {
        1.0
    };
    Some(Step {
        from: from.2,
        to: to.2,
        t: if (0.0..=1.0).contains(&t) {
            from.1.eval(t)
        } else {
            t
        },
    })
}

/// The longhands `frames` declare.
pub(crate) fn declared(frames: &[Keyframe]) -> Vec<Prop> {
    let mut props = Vec::new();
    for d in frames.iter().flat_map(|f| &f.block.decls) {
        if !props.contains(&d.prop) {
            props.push(d.prop);
        }
    }
    props
}

/// The unmodelled longhands (indices in `OTHERS`) `frames` declare.
pub(crate) fn declared_others(frames: &[Keyframe]) -> Vec<u8> {
    let others = frames.iter().flat_map(|f| &f.block.others);
    let mut all: Vec<u8> = others
        .filter_map(|d| match d.target {
            OtherTarget::One(i) => Some(i),
            OtherTarget::ResetBy(_) => None,
        })
        .collect();
    all.sort_unstable();
    all.dedup();
    all
}

/// `a` and `b` mixed by `t`; `None` when there is nothing between them. `current` stands for `currentColor`.
pub(crate) fn mix(
    a: &Value,
    b: &Value,
    t: Share,
    current: Color,
    scheme: ColorScheme,
) -> Option<Value> {
    use Value as V;
    let sum = t.from + t.to != 1.0;
    let len = |a: &LenSpec, b: &LenSpec| mix_len(a, b, t);
    let num = |a: f32, b: f32| lerp(a, b, t);
    let pos = |a: &PosSpec, b: &PosSpec| mix_pos(a, b, t);
    let color = |a: &ColorSpec, b: &ColorSpec| {
        let of = |c: &ColorSpec| c.resolve_full(current, None, scheme);
        match mix_colors(of(a), of(b), t) {
            (c, None) => ColorSpec::Rgba(c),
            (c, Some(origin)) => ColorSpec::Modern(origin, c),
        }
    };
    let shadow = |a: &ShadowSpec, b: &ShadowSpec| -> Option<ShadowSpec> {
        let of = |s: &ShadowSpec| s.color.clone().unwrap_or(ColorSpec::CurrentColor);
        (a.inset == b.inset).then_some(())?;
        Some(ShadowSpec {
            inset: a.inset,
            offset_x: len(&a.offset_x, &b.offset_x)?,
            offset_y: len(&a.offset_y, &b.offset_y)?,
            blur: len(&a.blur, &b.blur)?,
            spread: len(&a.spread, &b.spread)?,
            color: Some(color(&of(a), &of(b))),
        })
    };
    let no_shadow = |like: &ShadowSpec| ShadowSpec {
        inset: like.inset,
        offset_x: LenSpec::ZERO,
        offset_y: LenSpec::ZERO,
        blur: LenSpec::ZERO,
        spread: LenSpec::ZERO,
        color: Some(ColorSpec::Rgba(Color::TRANSPARENT)),
    };
    let radius = |a: &RadiusSpec, b: &RadiusSpec| match (a, b) {
        (RadiusSpec::Length(a), RadiusSpec::Length(b)) => Some(RadiusSpec::Length(len(a, b)?)),
        (a, b) => (a == b).then(|| a.clone()),
    };
    let edges = |a: &[LenSpec; 4], b: &[LenSpec; 4]| -> Option<[LenSpec; 4]> {
        let all: Option<Vec<LenSpec>> = a.iter().zip(b).map(|(a, b)| len(a, b)).collect();
        all?.try_into().ok()
    };
    Some(match (a, b) {
        (V::WithText(a, _), b) => return mix(a, b, t, current, scheme),
        (a, V::WithText(b, _)) => return mix(a, b, t, current, scheme),
        (a, b) if a == b && !sum => a.clone(),
        (V::Length(a), V::Length(b)) => V::Length(len(a, b)?),
        (V::Number(a), V::Number(b)) => V::Number(num(*a, *b)),
        (V::Integer(a), V::Integer(b)) => V::Integer(num(*a as f32, *b as f32).round() as i32),
        (V::ZIndex(Some(a)), V::ZIndex(Some(b))) => {
            V::ZIndex(Some(num(*a as f32, *b as f32).round() as i32))
        }
        (V::AspectRatio(Some(a)), V::AspectRatio(Some(b))) if *a > 0.0 && *b > 0.0 => {
            V::AspectRatio(Some(num(a.ln(), b.ln()).exp()))
        }
        (V::Color(a), V::Color(b)) => V::Color(color(a, b)),
        (V::AutoColor(Some(a)), V::AutoColor(Some(b))) => V::AutoColor(Some(color(a, b))),
        (V::Paint(PaintSpec::Color(a)), V::Paint(PaintSpec::Color(b))) => {
            V::Paint(PaintSpec::Color(color(a, b)))
        }
        (V::Radius(a, x), V::Radius(b, y)) => V::Radius(len(a, b)?, len(x, y)?),
        (V::Spacing(a, x), V::Spacing(b, y)) => V::Spacing(len(a, b)?, len(x, y)?),
        (V::Origin(x, y, z), V::Origin(x1, y1, z1)) => {
            V::Origin(len(x, x1)?, len(y, y1)?, len(z, z1)?)
        }
        (V::Thickness(Some(a)), V::Thickness(Some(b))) => V::Thickness(Some(len(a, b)?)),
        (V::Pos(a), V::Pos(b)) => V::Pos(pos(a, b)?),
        (V::ObjectPos(a, x), V::ObjectPos(b, y)) => V::ObjectPos(pos(a, b)?, pos(x, y)?),
        (V::LayerSize(SizeSpec::Explicit(a, x)), V::LayerSize(SizeSpec::Explicit(b, y))) => {
            V::LayerSize(SizeSpec::Explicit(len(a, b)?, len(x, y)?))
        }
        (V::Layers(a), V::Layers(b)) if a.len() == b.len() => V::Layers(
            a.iter()
                .zip(b.iter())
                .map(|(a, b)| mix(a, b, t, current, scheme))
                .collect::<Option<_>>()?,
        ),
        (V::FontWeight(WeightSpec::Abs(a)), V::FontWeight(WeightSpec::Abs(b))) => {
            let weight = num(f32::from(*a), f32::from(*b)).round();
            V::FontWeight(WeightSpec::Abs(weight.clamp(1.0, 1000.0) as u16))
        }
        (V::LineHeight(LineHeightSpec::Number(a)), V::LineHeight(LineHeightSpec::Number(b))) => {
            V::LineHeight(LineHeightSpec::Number(num(*a, *b).max(0.0)))
        }
        (V::LineHeight(LineHeightSpec::Len(a)), V::LineHeight(LineHeightSpec::Len(b))) => {
            V::LineHeight(LineHeightSpec::Len(len(a, b)?))
        }
        (V::Shadows(a), V::Shadows(b)) if sum => {
            V::Shadows(a.iter().chain(b.iter()).cloned().collect())
        }
        (V::Filter(a), V::Filter(b)) if sum => {
            V::Filter(a.iter().chain(b.iter()).cloned().collect())
        }
        (V::AspectRatio(_), V::AspectRatio(_)) if sum => return None,
        (V::Shadows(a), V::Shadows(b)) => V::Shadows(
            (0..a.len().max(b.len()))
                .map(|i| {
                    let x = a.get(i).cloned().or_else(|| b.get(i).map(no_shadow))?;
                    let y = b.get(i).cloned().or_else(|| a.get(i).map(no_shadow))?;
                    shadow(&x, &y)
                })
                .collect::<Option<_>>()?,
        ),
        (V::Filter(a), V::Filter(b)) => {
            let idle = |f: &FilterSpec| {
                Some(match f {
                    FilterSpec::Op(op) => FilterSpec::Op(idle_filter(op)?),
                    FilterSpec::Blur(_) => FilterSpec::Blur(LenSpec::ZERO),
                    FilterSpec::DropShadow(s) => FilterSpec::DropShadow(no_shadow(s)),
                    FilterSpec::Url(_) => return None,
                })
            };
            V::Filter(
                (0..a.len().max(b.len()))
                    .map(|i| {
                        let x = a.get(i).cloned().or_else(|| idle(b.get(i)?))?;
                        let y = b.get(i).cloned().or_else(|| idle(a.get(i)?))?;
                        Some(match (&x, &y) {
                            (FilterSpec::Op(a), FilterSpec::Op(b)) => {
                                FilterSpec::Op(lerp_filter(a, b, t)?)
                            }
                            (FilterSpec::Blur(a), FilterSpec::Blur(b)) => {
                                FilterSpec::Blur(len(a, b)?)
                            }
                            (FilterSpec::DropShadow(a), FilterSpec::DropShadow(b)) => {
                                FilterSpec::DropShadow(shadow(a, b)?)
                            }
                            _ => return None,
                        })
                    })
                    .collect::<Option<_>>()?,
            )
        }
        (V::ClipPath(Some(a)), V::ClipPath(Some(b))) => {
            use ClipPathSpec as C;
            V::ClipPath(Some(Arc::new(match (&**a, &**b) {
                (
                    C::Inset { insets, radii },
                    C::Inset {
                        insets: insets1,
                        radii: radii1,
                    },
                ) => C::Inset {
                    insets: edges(insets, insets1)?,
                    radii: edges(radii, radii1)?,
                },
                (C::Circle(r, x, y), C::Circle(r1, x1, y1)) => {
                    C::Circle(radius(r, r1)?, pos(x, x1)?, pos(y, y1)?)
                }
                (C::Ellipse(a, b, x, y), C::Ellipse(a1, b1, x1, y1)) => {
                    C::Ellipse(radius(a, a1)?, radius(b, b1)?, pos(x, x1)?, pos(y, y1)?)
                }
                (C::Polygon(a), C::Polygon(b)) if a.len() == b.len() => C::Polygon(
                    a.iter()
                        .zip(b)
                        .map(|((x, y), (x1, y1))| Some((len(x, x1)?, len(y, y1)?)))
                        .collect::<Option<_>>()?,
                ),
                _ => return None,
            })))
        }
        _ => return None,
    })
}

/// The initial value of `prop` if something mixes with it.
pub(crate) fn initial(prop: Prop) -> Option<Value> {
    use Prop as P;
    let text = match prop {
        P::BackgroundPositionX | P::BackgroundPositionY => "0%",
        P::FontWeight => "400",
        P::TransformOrigin => "50% 50% 0",
        P::BorderSpacing => "0px",
        P::ColumnRuleColor => "currentcolor",
        P::ColumnRuleWidth => "3px",
        _ => return None,
    };
    let ctx = ValueCtx { base: None };
    let values = parse_value_text(PropName::Long(prop), text, &ctx).ok()?;
    values.into_iter().find(|(p, _)| *p == prop).map(|(_, v)| v)
}

/// `None` next to keywords.
fn mix_len(a: &LenSpec, b: &LenSpec, t: Share) -> Option<LenSpec> {
    if a == b && t.from + t.to == 1.0 {
        return Some(a.clone());
    }
    // (Zero is zero in every unit.)
    let unit = |a: &Len, b: &Len| {
        let zero = |l: &Len| l.v == 0.0 && l.unit != Unit::Percent;
        if a.unit == b.unit || zero(b) {
            Some(a.unit)
        } else {
            zero(a).then_some(b.unit)
        }
    };
    if let (LenSpec::Len(a), LenSpec::Len(b)) = (a, b)
        && let Some(unit) = unit(a, b)
    {
        let v = lerp(a.v, b.v, t);
        return Some(LenSpec::Len(Len { v, unit }));
    }
    let term = |l: &LenSpec, share: f32| {
        let l = match l {
            LenSpec::Len(l) => Calc::Len(*l),
            LenSpec::Calc(c) => (**c).clone(),
            _ => return None,
        };
        Some(Box::new(Calc::Mul(Box::new(l), Box::new(Calc::Num(share)))))
    };
    Some(LenSpec::Calc(Arc::new(Calc::Add(
        term(a, t.from)?,
        term(b, t.to)?,
    ))))
}

fn mix_pos(a: &PosSpec, b: &PosSpec, t: Share) -> Option<PosSpec> {
    (a.from_end == b.from_end).then_some(())?;
    Some(PosSpec {
        from_end: a.from_end,
        len: mix_len(&a.len, &b.len, t)?,
    })
}

/// Computed `texts` of property `name`: numbers with the same unit and
/// colors mix when all the rest is the same (`None`: the initial value).
pub(crate) fn mix_texts(name: &str, a: Option<&str>, b: Option<&str>, t: Share) -> Option<String> {
    let i = crate::other::find(name)?;
    if !crate::other::OTHERS[usize::from(i)].has_numbers() {
        return None;
    }
    let initial = || {
        Some(match name {
            "stroke-dashoffset" => "0px",
            "fill-opacity"
            | "stroke-opacity"
            | "stop-opacity"
            | "flood-opacity"
            | "shape-image-threshold" => "1",
            "offset-distance" => "0px",
            "perspective-origin" => "50% 50%",
            "tab-size" => "8",
            _ if name.starts_with("scroll-margin-") => "0px",
            _ => return None,
        })
    };
    mix_numbers(a.or_else(initial)?, b.or_else(initial)?, t)
}

/// [`mix_texts`] of two computed values.
pub(crate) fn mix_numbers(a: &str, b: &str, t: Share) -> Option<String> {
    let mut out = String::with_capacity(a.len().max(b.len()));
    let (mut x, mut y) = (a, b);
    loop {
        let (p, q) = (literal(x), literal(y));
        if x[..p] != y[..q] {
            return None;
        }
        out.push_str(&x[..p]);
        (x, y) = (&x[p..], &y[q..]);
        if x.is_empty() || y.is_empty() {
            return (x.is_empty() && y.is_empty()).then_some(out);
        }
        let ((v, unit, rest), (w, unit2, rest2)) = (number(x)?, number(y)?);
        // (Zero is zero in every unit.)
        let unit = match () {
            () if unit == unit2 || w == 0.0 && unit2 != "%" => unit,
            () if v == 0.0 && unit != "%" => unit2,
            () => return None,
        };
        let at = v * f64::from(t.from) + w * f64::from(t.to);
        // (The channels of a color are whole.)
        let whole = out.rfind('(').is_some_and(|k| {
            let name = out[..k].rsplit(|c: char| !c.is_ascii_alphabetic()).next();
            let open = !out[k..].contains(')');
            open && matches!(name, Some("rgb" | "rgba")) && out[k..].matches(',').count() < 3
        });
        let at = if whole {
            at.round().clamp(0.0, 255.0)
        } else {
            at
        };
        out.push_str(&crate::cssom_value::num(at));
        out.push_str(unit);
        (x, y) = (rest, rest2);
    }
}

/// How much of `text` comes before its first number.
fn literal(text: &str) -> usize {
    let bytes = text.as_bytes();
    let digit = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_digit);
    let mut i = 0;
    while i < bytes.len() {
        let word = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'-');
        let start = match bytes[i] {
            b'-' | b'+' => digit(i + 1) || bytes.get(i + 1) == Some(&b'.') && digit(i + 2),
            b'.' => digit(i + 1),
            c => c.is_ascii_digit(),
        };
        if start && !word {
            return i;
        }
        i += 1;
    }
    bytes.len()
}

/// The number `text` starts with, its unit and what follows.
fn number(text: &str) -> Option<(f64, &str, &str)> {
    let digits = text
        .char_indices()
        .find(|&(i, c)| !(c.is_ascii_digit() || c == '.' || i == 0 && matches!(c, '-' | '+')))
        .map_or(text.len(), |(i, _)| i);
    let value = text[..digits].parse().ok()?;
    let unit = text[digits..]
        .find(|c: char| !(c.is_ascii_alphabetic() || c == '%'))
        .map_or(text.len(), |i| digits + i);
    Some((value, &text[digits..unit], &text[unit..]))
}
