//! `linear-gradient()` / `radial-gradient()` and their `repeating-` and
//! legacy `-webkit-`/`-moz-` forms: specified values (computed by the
//! cascade into [`lumen_common::style::Gradient`]). `conic-gradient()` is
//! not supported (the declaration is dropped, so an earlier fallback wins).

use cssparser::{Parser, Token};
use lumen_common::style::{LinearDirection, RadialShape, RadialSize};

use crate::layers::{self, PosSpec};
use crate::values::{
    ColorSpec, LP, LP_NONNEG, LenSpec, PResult, fail, lower, parse_color, parse_length,
};

/// Specified ending-shape size of a radial gradient.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RadialSizeSpec {
    /// A keyword (never [`RadialSize::Explicit`]).
    Keyword(RadialSize),
    /// Horizontal and vertical radius.
    Explicit(LenSpec, LenSpec),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum KindSpec {
    Linear(LinearDirection),
    Radial {
        shape: RadialShape,
        size: RadialSizeSpec,
        x: PosSpec,
        y: PosSpec,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StopSpec {
    pub color: ColorSpec,
    pub position: Option<LenSpec>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GradientSpec {
    pub kind: KindSpec,
    /// At least two.
    pub stops: Vec<StopSpec>,
    pub repeating: bool,
}

/// Whether `name` (lowercase function name) is a gradient Lumen renders.
pub(crate) fn is_gradient_fn(name: &str) -> bool {
    let base = strip_prefixes(name).1;
    matches!(base, "linear-gradient" | "radial-gradient")
}

/// `(legacy, base name, repeating)`.
fn strip_prefixes(name: &str) -> (bool, &str, bool) {
    let (legacy, rest) = match name
        .strip_prefix("-webkit-")
        .or_else(|| name.strip_prefix("-moz-"))
        .or_else(|| name.strip_prefix("-o-"))
    {
        Some(r) => (true, r),
        None => (false, name),
    };
    match rest.strip_prefix("repeating-") {
        Some(r) => (legacy, r, true),
        None => (legacy, rest, false),
    }
}

/// Parse the arguments of gradient function `name` (lowercase).
pub(crate) fn parse_gradient(name: &str, input: &mut Parser<'_>) -> PResult<GradientSpec> {
    let (legacy, base, repeating) = strip_prefixes(name);
    let kind = match base {
        "linear-gradient" => KindSpec::Linear(parse_linear_head(input, legacy)),
        "radial-gradient" => parse_radial_head(input, legacy),
        _ => return fail(),
    };
    let stops = parse_stops(input)?;
    Ok(GradientSpec {
        kind,
        stops,
        repeating,
    })
}

/// `<angle>` in degrees (a unitless `0` too).
pub(crate) fn parse_angle(input: &mut Parser<'_>) -> PResult<f32> {
    match input.next()? {
        Token::Dimension { value, unit, .. } => {
            let v = *value;
            Ok(match &*lower(unit) {
                "deg" => v,
                "grad" => v * 0.9,
                "rad" => v.to_degrees(),
                "turn" => v * 360.0,
                _ => return fail(),
            })
        }
        Token::Number { value, .. } if *value == 0.0 => Ok(0.0),
        _ => fail(),
    }
}

/// `<side-or-corner>`: 1–2 of `left|right` and `top|bottom`. `legacy`: the
/// keywords name the start (the gradient runs away from them).
fn parse_side_or_corner(input: &mut Parser<'_>, legacy: bool) -> PResult<LinearDirection> {
    let (mut h, mut v): (Option<bool>, Option<bool>) = (None, None);
    while let Ok(word) = input
        .try_parse(|i| Ok::<_, cssparser::ParseError<()>>(lower(i.expect_ident()?).into_owned()))
    {
        match word.as_str() {
            "left" if h.is_none() => h = Some(false),
            "right" if h.is_none() => h = Some(true),
            "top" if v.is_none() => v = Some(false),
            "bottom" if v.is_none() => v = Some(true),
            _ => return fail(),
        }
    }
    if legacy {
        h = h.map(|r| !r);
        v = v.map(|b| !b);
    }
    Ok(match (h, v) {
        (Some(right), Some(bottom)) => LinearDirection::Corner { right, bottom },
        (Some(true), None) => LinearDirection::Angle(90.0),
        (Some(false), None) => LinearDirection::Angle(270.0),
        (None, Some(false)) => LinearDirection::Angle(0.0),
        (None, Some(true)) => LinearDirection::Angle(180.0),
        (None, None) => return fail(),
    })
}

/// The optional direction and its comma; default `to bottom`.
fn parse_linear_head(input: &mut Parser<'_>, legacy: bool) -> LinearDirection {
    input
        .try_parse(|i| -> PResult<LinearDirection> {
            let d = if let Ok(a) = i.try_parse(parse_angle) {
                // Legacy angles: 0deg points right, counter-clockwise.
                LinearDirection::Angle(if legacy { 90.0 - a } else { a })
            } else {
                if !legacy {
                    i.expect_ident_matching("to")?;
                }
                parse_side_or_corner(i, legacy)?
            };
            i.expect_comma()?;
            Ok(d)
        })
        .unwrap_or(LinearDirection::Angle(180.0))
}

fn parse_size_keyword(input: &mut Parser<'_>) -> PResult<RadialSize> {
    Ok(match &*lower(input.expect_ident()?) {
        "closest-side" | "contain" => RadialSize::ClosestSide,
        "closest-corner" => RadialSize::ClosestCorner,
        "farthest-side" => RadialSize::FarthestSide,
        "farthest-corner" | "cover" => RadialSize::FarthestCorner,
        _ => return fail(),
    })
}

fn parse_shape(input: &mut Parser<'_>) -> PResult<RadialShape> {
    Ok(match &*lower(input.expect_ident()?) {
        "circle" => RadialShape::Circle,
        "ellipse" => RadialShape::Ellipse,
        _ => return fail(),
    })
}

/// `[<shape> || <size>]` (any order).
fn parse_shape_size(
    input: &mut Parser<'_>,
) -> (
    Option<RadialShape>,
    Option<RadialSizeSpec>,
    bool, /* one length */
) {
    let (mut shape, mut size, mut single) = (None, None, false);
    loop {
        if shape.is_none()
            && let Ok(s) = input.try_parse(parse_shape)
        {
            shape = Some(s);
            continue;
        }
        if size.is_none() {
            if let Ok(k) = input.try_parse(parse_size_keyword) {
                size = Some(RadialSizeSpec::Keyword(k));
                continue;
            }
            if let Ok(a) = input.try_parse(|i| parse_length(i, LP_NONNEG)) {
                let b = input.try_parse(|i| parse_length(i, LP_NONNEG)).ok();
                single = b.is_none();
                let b = b.unwrap_or_else(|| a.clone());
                size = Some(RadialSizeSpec::Explicit(a, b));
                continue;
            }
        }
        break;
    }
    (shape, size, single)
}

/// The optional `[<shape> || <size>]? [at <position>]?` and its comma
/// (legacy: `<position>?, <shape> <size>?,`).
fn parse_radial_head(input: &mut Parser<'_>, legacy: bool) -> KindSpec {
    let mut pos = (PosSpec::CENTER, PosSpec::CENTER);
    let (mut shape, mut size, mut single) = (None, None, false);
    if legacy {
        if let Ok(p) = input.try_parse(|i| -> PResult<_> {
            let p = layers::position(i)?;
            i.expect_comma()?;
            Ok(p)
        }) {
            pos = p;
        }
        let _ = input.try_parse(|i| -> PResult<()> {
            let (s, z, one) = parse_shape_size(i);
            if s.is_none() && z.is_none() {
                return fail();
            }
            i.expect_comma()?;
            (shape, size, single) = (s, z, one);
            Ok(())
        });
    } else {
        let _ = input.try_parse(|i| -> PResult<()> {
            let (s, z, one) = parse_shape_size(i);
            let mut p = None;
            if i.try_parse(|i| i.expect_ident_matching("at")).is_ok() {
                p = Some(layers::position(i)?);
            }
            if s.is_none() && z.is_none() && p.is_none() {
                return fail();
            }
            i.expect_comma()?;
            (shape, size, single) = (s, z, one);
            if let Some(p) = p {
                pos = p;
            }
            Ok(())
        });
    }
    let shape = shape.unwrap_or(if single {
        RadialShape::Circle
    } else {
        RadialShape::Ellipse
    });
    let size = match size {
        // A circle takes one length; an ellipse two.
        Some(RadialSizeSpec::Explicit(a, _)) if shape == RadialShape::Circle => {
            RadialSizeSpec::Explicit(a.clone(), a)
        }
        Some(s) => s,
        None => RadialSizeSpec::Keyword(RadialSize::FarthestCorner),
    };
    KindSpec::Radial {
        shape,
        size,
        x: pos.0,
        y: pos.1,
    }
}

/// `<color-stop-list>`: color stops with up to two positions each; color
/// hints (a lone position) are dropped. At least two stops.
fn parse_stops(input: &mut Parser<'_>) -> PResult<Vec<StopSpec>> {
    let items = input.parse_comma_separated(|i| {
        let mut color = None;
        let mut pos: Vec<LenSpec> = Vec::new();
        loop {
            if color.is_none()
                && let Ok(c) = i.try_parse(parse_color)
            {
                color = Some(c);
                continue;
            }
            if pos.len() < 2
                && let Ok(l) = i.try_parse(|i| parse_length(i, LP))
            {
                pos.push(l);
                continue;
            }
            break;
        }
        if color.is_none() && pos.len() != 1 {
            return fail();
        }
        Ok((color, pos))
    })?;
    let mut stops = Vec::with_capacity(items.len() + 1);
    for (color, pos) in items {
        let Some(color) = color else { continue };
        if pos.is_empty() {
            stops.push(StopSpec {
                color,
                position: None,
            });
        }
        for p in pos {
            stops.push(StopSpec {
                color,
                position: Some(p),
            });
        }
    }
    if stops.len() < 2 {
        // A single stop is a solid color (CSS Images 4).
        match stops.first().cloned() {
            Some(s) => stops.push(s),
            None => return fail(),
        }
    }
    Ok(stops)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(name: &str, args: &str) -> Option<GradientSpec> {
        Parser::new(args)
            .parse_entirely(|i| parse_gradient(name, i))
            .ok()
    }

    #[test]
    fn linear_directions() {
        let dir = |name: &str, args: &str| match parse(name, args).unwrap().kind {
            KindSpec::Linear(d) => d,
            k => panic!("{k:?}"),
        };
        assert_eq!(
            dir("linear-gradient", "red, blue"),
            LinearDirection::Angle(180.0)
        );
        assert_eq!(
            dir("linear-gradient", "to right, red, blue"),
            LinearDirection::Angle(90.0)
        );
        assert_eq!(
            dir("linear-gradient", "0.25turn, red, blue"),
            LinearDirection::Angle(90.0)
        );
        assert_eq!(
            dir("linear-gradient", "to top left, red, blue"),
            LinearDirection::Corner {
                right: false,
                bottom: false
            }
        );
        // Legacy: the keyword is the start; angles counter-clockwise from right.
        assert_eq!(
            dir("-webkit-linear-gradient", "top, red, blue"),
            LinearDirection::Angle(180.0)
        );
        assert_eq!(
            dir("-webkit-linear-gradient", "0deg, red, blue"),
            LinearDirection::Angle(90.0)
        );
    }

    #[test]
    fn stops_and_radial() {
        let g = parse(
            "repeating-radial-gradient",
            "circle 10px at right 5px top, #fc0 0 20%, 40%, #c30",
        )
        .unwrap();
        assert!(g.repeating);
        assert_eq!(g.stops.len(), 3, "hint dropped, double position split");
        let KindSpec::Radial { shape, size, x, .. } = g.kind else {
            panic!()
        };
        assert_eq!(shape, RadialShape::Circle);
        assert!(matches!(size, RadialSizeSpec::Explicit(..)));
        assert!(x.from_end);
        let e = parse("radial-gradient", "red, blue").unwrap();
        assert!(matches!(
            e.kind,
            KindSpec::Radial {
                shape: RadialShape::Ellipse,
                size: RadialSizeSpec::Keyword(RadialSize::FarthestCorner),
                ..
            }
        ));
        assert!(parse("linear-gradient", "to nowhere, red, blue").is_none());
        assert!(parse("linear-gradient", "").is_none());
    }
}
