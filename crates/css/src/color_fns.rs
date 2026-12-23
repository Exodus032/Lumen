//! CSS Color 4/5 functions beyond the plain ones in `values.rs`: relative
//! colors (`oklch(from #fff l c h)`), `color-mix()` and `color()`. Origin
//! and mixed colors must be absolute (not `currentcolor` or system colors).

use cssparser::{Parser, Token};
use lumen_common::style::{Color, ColorOrigin, ColorSpace};

use lumen_common::style::ColorScheme;

use crate::values::{BaseColor, ColorSpec, PResult, fail, parse_color};

/// A color space with its CSS channel conventions: `hsl`/`hwb` hue in
/// degrees and the rest 0–100, `lab`/`lch` L 0–100, `oklab`/`oklch` L 0–1,
/// rectangular spaces 0–1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Space {
    Srgb,
    SrgbLinear,
    DisplayP3,
    Hsl,
    Hwb,
    Lab,
    Lch,
    Oklab,
    Oklch,
    XyzD65,
    XyzD50,
}

impl Space {
    fn of(name: &str) -> Option<Space> {
        Some(match name {
            "srgb" | "rgb" | "rgba" => Space::Srgb,
            "srgb-linear" => Space::SrgbLinear,
            "display-p3" => Space::DisplayP3,
            "hsl" | "hsla" => Space::Hsl,
            "hwb" => Space::Hwb,
            "lab" => Space::Lab,
            "lch" => Space::Lch,
            "oklab" => Space::Oklab,
            "oklch" => Space::Oklch,
            "xyz" | "xyz-d65" => Space::XyzD65,
            "xyz-d50" => Space::XyzD50,
            _ => return None,
        })
    }

    /// The computed color space used for CSSOM serialization. `hsl`/`hwb`
    /// serialize as `color(srgb …)` (what Chrome reports).
    fn common(self) -> ColorSpace {
        match self {
            Space::Srgb | Space::Hsl | Space::Hwb => ColorSpace::Srgb,
            Space::SrgbLinear => ColorSpace::SrgbLinear,
            Space::DisplayP3 => ColorSpace::DisplayP3,
            Space::Lab => ColorSpace::Lab,
            Space::Lch => ColorSpace::Lch,
            Space::Oklab => ColorSpace::Oklab,
            Space::Oklch => ColorSpace::Oklch,
            Space::XyzD65 => ColorSpace::XyzD65,
            Space::XyzD50 => ColorSpace::XyzD50,
        }
    }

    /// The computed color origin for channels `v` (already in `self`'s CSS
    /// convention) and `alpha`. Polar/rectangular spaces keep their
    /// channels; `hsl`/`hwb` become sRGB like Chrome.
    fn origin(self, v: [f32; 3], alpha: f32) -> ColorOrigin {
        let (space, channels) = match self {
            Space::Hsl | Space::Hwb => (ColorSpace::Srgb, self.to_srgb(v)),
            other => (other.common(), v),
        };
        ColorOrigin {
            space,
            channels,
            alpha,
        }
    }

    /// Index of the hue channel.
    fn hue(self) -> Option<usize> {
        match self {
            Space::Hsl | Space::Hwb => Some(0),
            Space::Lch | Space::Oklch => Some(2),
            _ => None,
        }
    }

    /// Channel keywords of a relative color in this function's notation.
    fn names(self, function: &str) -> [&'static str; 3] {
        match self {
            Space::Srgb if function != "color" => ["r", "g", "b"],
            Space::Hsl => ["h", "s", "l"],
            Space::Hwb => ["h", "w", "b"],
            Space::Lab | Space::Oklab => ["l", "a", "b"],
            Space::Lch | Space::Oklch => ["l", "c", "h"],
            Space::XyzD65 | Space::XyzD50 => ["x", "y", "z"],
            _ => ["r", "g", "b"],
        }
    }

    /// `100%` of each channel.
    fn percent_ref(self, function: &str) -> [f32; 3] {
        match self {
            Space::Srgb if function != "color" => [255.0; 3],
            Space::Hsl | Space::Hwb => [0.0, 100.0, 100.0],
            Space::Lab => [100.0, 125.0, 125.0],
            Space::Lch => [100.0, 150.0, 0.0],
            Space::Oklab => [1.0, 0.4, 0.4],
            Space::Oklch => [1.0, 0.4, 0.0],
            _ => [1.0; 3],
        }
    }

    /// Channels of sRGB color `c` (0–1, gamma encoded) in this space.
    fn of_srgb(self, c: [f32; 3]) -> [f32; 3] {
        match self {
            Space::Srgb => c,
            Space::SrgbLinear => c.map(to_linear),
            Space::DisplayP3 => {
                mul(&XYZ_TO_P3, mul(&LIN_SRGB_TO_XYZ, c.map(to_linear))).map(from_linear)
            }
            Space::Hsl => rgb_to_hsl(c),
            Space::Hwb => {
                let [h, _, _] = rgb_to_hsl(c);
                let w = c[0].min(c[1]).min(c[2]);
                let v = c[0].max(c[1]).max(c[2]);
                [h, w * 100.0, (1.0 - v) * 100.0]
            }
            Space::XyzD65 => mul(&LIN_SRGB_TO_XYZ, c.map(to_linear)),
            Space::XyzD50 => mul(&D65_TO_D50, mul(&LIN_SRGB_TO_XYZ, c.map(to_linear))),
            Space::Lab => xyz50_to_lab(Space::XyzD50.of_srgb(c)),
            Space::Lch => to_polar(Space::Lab.of_srgb(c)),
            Space::Oklab => lin_to_oklab(c.map(to_linear)),
            Space::Oklch => to_polar(Space::Oklab.of_srgb(c)),
        }
    }

    /// sRGB (gamma encoded, unclamped) of channels `v` in this space.
    fn to_srgb(self, v: [f32; 3]) -> [f32; 3] {
        match self {
            Space::Srgb => v,
            Space::SrgbLinear => v.map(from_linear),
            Space::DisplayP3 => {
                mul(&XYZ_TO_LIN_SRGB, mul(&P3_TO_XYZ, v.map(to_linear))).map(from_linear)
            }
            Space::Hsl => hsl_to_rgb(v),
            Space::Hwb => {
                let (w, b) = (v[1] / 100.0, v[2] / 100.0);
                if w + b >= 1.0 {
                    let g = w / (w + b);
                    return [g; 3];
                }
                hsl_to_rgb([v[0], 100.0, 50.0]).map(|c| c * (1.0 - w - b) + w)
            }
            Space::XyzD65 => mul(&XYZ_TO_LIN_SRGB, v).map(from_linear),
            Space::XyzD50 => mul(&XYZ_TO_LIN_SRGB, mul(&D50_TO_D65, v)).map(from_linear),
            Space::Lab => Space::XyzD50.to_srgb(lab_to_xyz50(v)),
            Space::Lch => Space::Lab.to_srgb(from_polar(v)),
            Space::Oklab => oklab_to_lin(v).map(from_linear),
            Space::Oklch => Space::Oklab.to_srgb(from_polar(v)),
        }
    }
}

type Mat = [[f32; 3]; 3];

const LIN_SRGB_TO_XYZ: Mat = [
    [0.412_390_8, 0.357_584_33, 0.180_480_8],
    [0.212_639, 0.715_168_65, 0.072_192_32],
    [0.019_330_818, 0.119_194_78, 0.950_532_1],
];
const XYZ_TO_LIN_SRGB: Mat = [
    [3.240_97, -1.537_383_2, -0.498_610_76],
    [-0.969_243_6, 1.875_967_5, 0.041_555_06],
    [0.055_630_08, -0.203_976_96, 1.056_971_5],
];
const P3_TO_XYZ: Mat = [
    [0.486_570_95, 0.265_667_7, 0.198_217_29],
    [0.228_974_56, 0.691_738_5, 0.079_286_91],
    [0.0, 0.045_113_38, 1.043_944_4],
];
const XYZ_TO_P3: Mat = [
    [2.493_497, -0.931_383_6, -0.402_710_8],
    [-0.829_489, 1.762_664_1, 0.023_624_687],
    [0.035_845_83, -0.076_172_39, 0.956_884_5],
];
const D65_TO_D50: Mat = [
    [1.047_929_8, 0.022_946_794, -0.050_192_26],
    [0.029_627_816, 0.990_434_5, -0.017_073_8],
    [-0.009_243_06, 0.015_055_192, 0.751_874_6],
];
const D50_TO_D65: Mat = [
    [0.955_473_4, -0.023_098_537, 0.063_259_31],
    [-0.028_369_706, 1.009_995_5, 0.021_041_399],
    [0.012_314_002, -0.020_507_697, 1.330_366],
];

fn mul(m: &Mat, v: [f32; 3]) -> [f32; 3] {
    [0, 1, 2].map(|r| m[r][0] * v[0] + m[r][1] * v[1] + m[r][2] * v[2])
}

fn to_linear(c: f32) -> f32 {
    let a = c.abs();
    let v = if a <= 0.040_45 {
        a / 12.92
    } else {
        ((a + 0.055) / 1.055).powf(2.4)
    };
    v.copysign(c)
}

fn from_linear(c: f32) -> f32 {
    let a = c.abs();
    let v = if a <= 0.003_130_8 {
        12.92 * a
    } else {
        1.055 * a.powf(1.0 / 2.4) - 0.055
    };
    v.copysign(c)
}

fn rgb_to_hsl([r, g, b]: [f32; 3]) -> [f32; 3] {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d.abs() < 1e-6 {
        return [0.0, 0.0, l * 100.0];
    }
    let s = if l == 0.0 || l == 1.0 {
        0.0
    } else {
        (max - l) / l.min(1.0 - l)
    };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    [h * 60.0, s * 100.0, l * 100.0]
}

fn hsl_to_rgb([h, s, l]: [f32; 3]) -> [f32; 3] {
    let h = h.rem_euclid(360.0);
    let (s, l) = ((s / 100.0).clamp(0.0, 1.0), (l / 100.0).clamp(0.0, 1.0));
    let f = |n: f32| {
        let k = (n + h / 30.0).rem_euclid(12.0);
        let a = s * l.min(1.0 - l);
        l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    };
    [f(0.0), f(8.0), f(4.0)]
}

const EPS: f32 = 216.0 / 24389.0;
const KAPPA: f32 = 24389.0 / 27.0;
const WHITE_D50: [f32; 3] = [0.964_22, 1.0, 0.825_21];

fn xyz50_to_lab(v: [f32; 3]) -> [f32; 3] {
    let f = |t: f32| {
        if t > EPS {
            t.cbrt()
        } else {
            (KAPPA * t + 16.0) / 116.0
        }
    };
    let [fx, fy, fz] = [0, 1, 2].map(|k| f(v[k] / WHITE_D50[k]));
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

fn lab_to_xyz50([l, a, b]: [f32; 3]) -> [f32; 3] {
    let fy = (l + 16.0) / 116.0;
    let fx = fy + a / 500.0;
    let fz = fy - b / 200.0;
    let inv = |f: f32| {
        if f.powi(3) > EPS {
            f.powi(3)
        } else {
            (116.0 * f - 16.0) / KAPPA
        }
    };
    let y = if l > KAPPA * EPS {
        fy.powi(3)
    } else {
        l / KAPPA
    };
    [inv(fx) * WHITE_D50[0], y, inv(fz) * WHITE_D50[2]]
}

fn lin_to_oklab([r, g, b]: [f32; 3]) -> [f32; 3] {
    let l = (0.412_221_47 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

fn oklab_to_lin([l, a, b]: [f32; 3]) -> [f32; 3] {
    let l_ = l + 0.396_337_78 * a + 0.215_803_76 * b;
    let m_ = l - 0.105_561_346 * a - 0.063_854_17 * b;
    let s_ = l - 0.089_484_18 * a - 1.291_485_5 * b;
    let (l3, m3, s3) = (l_ * l_ * l_, m_ * m_ * m_, s_ * s_ * s_);
    [
        4.076_741_7 * l3 - 3.307_711_6 * m3 + 0.230_969_94 * s3,
        -1.268_438 * l3 + 2.609_757_4 * m3 - 0.341_319_38 * s3,
        -0.004_196_086_3 * l3 - 0.703_418_6 * m3 + 1.707_614_7 * s3,
    ]
}

fn to_polar([l, a, b]: [f32; 3]) -> [f32; 3] {
    let c = (a * a + b * b).sqrt();
    let h = if c < 1e-4 {
        0.0
    } else {
        b.atan2(a).to_degrees().rem_euclid(360.0)
    };
    [l, c, h]
}

fn from_polar([l, c, h]: [f32; 3]) -> [f32; 3] {
    let h = h.to_radians();
    [l, c * h.cos(), c * h.sin()]
}

fn srgb_of(c: Color) -> ([f32; 3], f32) {
    (
        [c.r, c.g, c.b].map(|v| f32::from(v) / 255.0),
        f32::from(c.a) / 255.0,
    )
}

fn color_of(rgb: [f32; 3], alpha: f32) -> Color {
    let u = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color::rgba(u(rgb[0]), u(rgb[1]), u(rgb[2]), u(alpha))
}

/// The value for the light and the dark color scheme (equal unless an
/// input used `light-dark()` or a system color).
fn spec_of([light, dark]: [Color; 2]) -> ColorSpec {
    if light == dark {
        ColorSpec::Rgba(light)
    } else {
        ColorSpec::LightDark(BaseColor::Rgba(light), BaseColor::Rgba(dark))
    }
}

/// `color-mix()` with `currentcolor` as one input: mixed when the element's
/// color is known (computed value time).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CurrentMix {
    space: Space,
    method: HueMethod,
    /// The other color, per color scheme.
    other: [Color; 2],
    /// `currentcolor` is the first input.
    current_first: bool,
    p1: f32,
    p2: f32,
}

impl CurrentMix {
    pub(crate) fn resolve(&self, current: Color, scheme: ColorScheme) -> Color {
        self.resolve_full(current, scheme).0
    }

    /// The mixed sRGB color and its color-space origin.
    pub(crate) fn resolve_full(
        &self,
        current: Color,
        scheme: ColorScheme,
    ) -> (Color, Option<ColorOrigin>) {
        let other = self.other[usize::from(scheme == ColorScheme::Dark)];
        let (c1, c2) = if self.current_first {
            (current, other)
        } else {
            (other, current)
        };
        let (color, origin) = mix_colors(self.space, self.method, c1, c2, self.p1, self.p2);
        (color, Some(origin))
    }
}

/// A mix input: an absolute color per scheme, or `currentcolor` (`None`).
fn mix_input(input: &mut Parser<'_>) -> PResult<Option<[Color; 2]>> {
    let state = input.state();
    if let Ok(ColorSpec::CurrentColor) = parse_color(input) {
        return Ok(None);
    }
    input.reset(&state);
    absolute(input).map(Some)
}

/// An origin/mix color, per color scheme (not `currentcolor`).
fn absolute(input: &mut Parser<'_>) -> PResult<[Color; 2]> {
    let base = |b: BaseColor, scheme| match b {
        BaseColor::Rgba(c) => Some(c),
        BaseColor::System(s) => Some(s.color(scheme)),
        BaseColor::CurrentColor => None,
    };
    let pair = match parse_color(input)? {
        ColorSpec::Rgba(c) | ColorSpec::Modern(_, c) => Some([c, c]),
        ColorSpec::System(s) => Some([s.color(ColorScheme::Light), s.color(ColorScheme::Dark)]),
        ColorSpec::LightDark(l, d) => base(l, ColorScheme::Light)
            .zip(base(d, ColorScheme::Dark))
            .map(|(l, d)| [l, d]),
        ColorSpec::CurrentColor | ColorSpec::MixCurrent(_) => None,
    };
    pair.map_or_else(fail, Ok)
}

/// Channel values a relative color's expressions may name.
struct Channels {
    names: [&'static str; 3],
    values: [f32; 3],
    alpha: f32,
}

impl Channels {
    fn get(&self, name: &str) -> Option<f32> {
        if name.eq_ignore_ascii_case("alpha") {
            return Some(self.alpha);
        }
        (0..3)
            .find(|&k| name.eq_ignore_ascii_case(self.names[k]))
            .map(|k| self.values[k])
    }
}

/// One relative-color channel: a keyword, number, percentage (of
/// `pct_ref`), angle, `none` or `calc()` over the keywords.
fn rel_channel(input: &mut Parser<'_>, ch: &Channels, pct_ref: f32) -> PResult<f32> {
    match input.next()?.clone() {
        Token::Ident(id) if id.eq_ignore_ascii_case("none") => Ok(0.0),
        Token::Ident(id) => ch.get(&id).map_or_else(fail, Ok),
        Token::Number { value, .. } => Ok(value),
        Token::Percentage { unit_value, .. } => Ok(unit_value * pct_ref),
        Token::Dimension { value, unit, .. } => angle(value, &unit),
        Token::Function(f) if f.eq_ignore_ascii_case("calc") => {
            input.parse_nested_block(|i| calc_sum(i, ch))
        }
        _ => fail(),
    }
}

fn angle(value: f32, unit: &str) -> PResult<f32> {
    match &*unit.to_ascii_lowercase() {
        "deg" => Ok(value),
        "rad" => Ok(value.to_degrees()),
        "grad" => Ok(value * 0.9),
        "turn" => Ok(value * 360.0),
        _ => fail(),
    }
}

fn calc_sum(input: &mut Parser<'_>, ch: &Channels) -> PResult<f32> {
    let mut v = calc_product(input, ch)?;
    loop {
        let op = input.try_parse(|i| match i.next()? {
            Token::Delim('+') => Ok(1.0),
            Token::Delim('-') => Ok(-1.0),
            _ => fail(),
        });
        match op {
            Ok(sign) => v += sign * calc_product(input, ch)?,
            Err(_) => return Ok(v),
        }
    }
}

fn calc_product(input: &mut Parser<'_>, ch: &Channels) -> PResult<f32> {
    let mut v = calc_atom(input, ch)?;
    loop {
        let op = input.try_parse(|i| match i.next()? {
            Token::Delim('*') => Ok(true),
            Token::Delim('/') => Ok(false),
            _ => fail(),
        });
        match op {
            Ok(true) => v *= calc_atom(input, ch)?,
            Ok(false) => {
                let d = calc_atom(input, ch)?;
                v = if d == 0.0 { 0.0 } else { v / d };
            }
            Err(_) => return Ok(v),
        }
    }
}

fn calc_atom(input: &mut Parser<'_>, ch: &Channels) -> PResult<f32> {
    match input.next()?.clone() {
        Token::Number { value, .. } => Ok(value),
        Token::Percentage { unit_value, .. } => Ok(unit_value * 100.0),
        Token::Dimension { value, unit, .. } => angle(value, &unit),
        Token::Ident(id) => ch.get(&id).map_or_else(fail, Ok),
        Token::ParenthesisBlock => input.parse_nested_block(|i| calc_sum(i, ch)),
        Token::Function(f) if f.eq_ignore_ascii_case("calc") => {
            input.parse_nested_block(|i| calc_sum(i, ch))
        }
        _ => fail(),
    }
}

/// `<function>(from <color> c1 c2 c3 [/ alpha])` after `from` (`function`
/// lowercase; for `color()` the space name follows the origin).
pub(crate) fn relative(function: &str, input: &mut Parser<'_>) -> PResult<ColorSpec> {
    let origin = absolute(input)?;
    let space = if function == "color" {
        let name = input.expect_ident()?.to_ascii_lowercase();
        Space::of(&name).filter(|s| {
            matches!(
                s,
                Space::Srgb | Space::SrgbLinear | Space::DisplayP3 | Space::XyzD50 | Space::XyzD65
            )
        })
    } else {
        Space::of(function)
    };
    let Some(space) = space else { return fail() };
    let refs = space.percent_ref(function);
    let channels = input.state();
    let mut out = [Color::TRANSPARENT; 2];
    let mut origins = [None; 2];
    // The channel expressions once per color scheme of the origin.
    for (k, &c) in origin.iter().enumerate() {
        if k == 1 && origin[0] == origin[1] {
            out[1] = out[0];
            origins[1] = origins[0];
            break;
        }
        input.reset(&channels);
        let (rgb, alpha) = srgb_of(c);
        let ch = Channels {
            names: space.names(function),
            values: space.of_srgb(rgb),
            alpha,
        };
        let mut v = [0.0f32; 3];
        for (j, slot) in v.iter_mut().enumerate() {
            *slot = rel_channel(input, &ch, refs[j])?;
        }
        let a = if input.try_parse(|i| i.expect_delim('/')).is_ok() {
            rel_channel(input, &ch, 1.0)?
        } else {
            alpha
        };
        let a = a.clamp(0.0, 1.0);
        out[k] = color_of(space.to_srgb(v), a);
        origins[k] = Some(space.origin(v, a));
    }
    // A light-dark() origin gives per-scheme colors (and loses the origin).
    match origins[0] {
        Some(o) if out[0] == out[1] => Ok(ColorSpec::Modern(o, out[0])),
        _ => Ok(spec_of(out)),
    }
}

/// `color(<space> c1 c2 c3 [/ alpha])` for the rectangular spaces.
pub(crate) fn color_function(input: &mut Parser<'_>) -> PResult<ColorSpec> {
    if input.try_parse(|i| i.expect_ident_matching("from")).is_ok() {
        return relative("color", input);
    }
    let name = input.expect_ident()?.to_ascii_lowercase();
    let space = match Space::of(&name) {
        Some(
            s
            @ (Space::Srgb | Space::SrgbLinear | Space::DisplayP3 | Space::XyzD50 | Space::XyzD65),
        ) => s,
        _ => return fail(),
    };
    let none = Channels {
        names: ["", "", ""],
        values: [0.0; 3],
        alpha: 1.0,
    };
    let mut v = [0.0f32; 3];
    for c in &mut v {
        *c = rel_channel(input, &none, 1.0)?;
    }
    let a = if input.try_parse(|i| i.expect_delim('/')).is_ok() {
        rel_channel(input, &none, 1.0)?
    } else {
        1.0
    };
    let a = a.clamp(0.0, 1.0);
    let origin = ColorOrigin {
        space: space.common(),
        channels: v,
        alpha: a,
    };
    Ok(ColorSpec::Modern(origin, color_of(space.to_srgb(v), a)))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum HueMethod {
    Shorter,
    Longer,
    Increasing,
    Decreasing,
}

/// `in <space> [<method> hue]?`: how a gradient or `color-mix()` mixes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Interpolation {
    space: Space,
    method: HueMethod,
}

impl Interpolation {
    pub(crate) fn parse(input: &mut Parser<'_>) -> PResult<Interpolation> {
        input.expect_ident_matching("in")?;
        let name = input.expect_ident()?.to_ascii_lowercase();
        let space = Space::of(&name).filter(|_| name != "rgb" && name != "rgba" && name != "hsla");
        let Some(space) = space else { return fail() };
        let method = input
            .try_parse(|i| {
                let m = match &*i.expect_ident()?.to_ascii_lowercase() {
                    "shorter" => HueMethod::Shorter,
                    "longer" => HueMethod::Longer,
                    "increasing" => HueMethod::Increasing,
                    "decreasing" => HueMethod::Decreasing,
                    _ => return fail(),
                };
                i.expect_ident_matching("hue")?;
                Ok(m)
            })
            .unwrap_or(HueMethod::Shorter);
        Ok(Interpolation { space, method })
    }

    /// Plain sRGB: what gradients of legacy colors use anyway.
    pub(crate) fn is_default(self) -> bool {
        self.space == Space::Srgb
    }

    /// Canonical text.
    pub(crate) fn text(self) -> String {
        let space = match self.space {
            Space::Srgb => "srgb",
            Space::SrgbLinear => "srgb-linear",
            Space::DisplayP3 => "display-p3",
            Space::Hsl => "hsl",
            Space::Hwb => "hwb",
            Space::Lab => "lab",
            Space::Lch => "lch",
            Space::Oklab => "oklab",
            Space::Oklch => "oklch",
            Space::XyzD65 => "xyz-d65",
            Space::XyzD50 => "xyz-d50",
        };
        match self.method {
            HueMethod::Shorter => format!("in {space}"),
            HueMethod::Longer => format!("in {space} longer hue"),
            HueMethod::Increasing => format!("in {space} increasing hue"),
            HueMethod::Decreasing => format!("in {space} decreasing hue"),
        }
    }

    /// The color at `t` (0..=1) between `a` and `b`.
    pub(crate) fn mix(self, a: Color, b: Color, t: f32) -> Color {
        mix_colors(self.space, self.method, a, b, 1.0 - t, t).0
    }
}

/// `color-mix([in <space> [<hue> hue]?,]? <color> <p>?, <color> <p>?)`.
pub(crate) fn color_mix(input: &mut Parser<'_>) -> PResult<ColorSpec> {
    // The space may be left out: oklab.
    let start = input.state();
    let Interpolation { space, method } = match Interpolation::parse(input) {
        Ok(i) => {
            input.expect_comma()?;
            i
        }
        Err(_) => {
            input.reset(&start);
            Interpolation {
                space: Space::Oklab,
                method: HueMethod::Shorter,
            }
        }
    };
    let (c1, p1) = mix_item(input)?;
    input.expect_comma()?;
    let (c2, p2) = mix_item(input)?;
    let (p1, p2) = match (p1, p2) {
        (None, None) => (0.5, 0.5),
        (Some(a), None) => (a, 1.0 - a),
        (None, Some(b)) => (1.0 - b, b),
        (Some(a), Some(b)) => (a, b),
    };
    let sum = p1 + p2;
    if sum <= 0.0 {
        return fail();
    }
    let (c1, c2) = match (c1, c2) {
        (Some(a), Some(b)) => (a, b),
        (None, None) => return Ok(ColorSpec::CurrentColor),
        (None, Some(other)) | (Some(other), None) => {
            return Ok(ColorSpec::MixCurrent(CurrentMix {
                space,
                method,
                other,
                current_first: c1.is_none(),
                p1,
                p2,
            }));
        }
    };
    let mix = |c1: Color, c2: Color| mix_colors(space, method, c1, c2, p1, p2);
    let (light, origin) = mix(c1[0], c2[0]);
    let (dark, _) = mix(c1[1], c2[1]);
    if light == dark {
        Ok(ColorSpec::Modern(origin, light))
    } else {
        Ok(spec_of([light, dark]))
    }
}

/// `c1` and `c2` mixed by percentages `p1`/`p2` (sum > 0) in `space`, as
/// the sRGB color and the mixing space origin.
fn mix_colors(
    space: Space,
    method: HueMethod,
    c1: Color,
    c2: Color,
    p1: f32,
    p2: f32,
) -> (Color, ColorOrigin) {
    let sum = p1 + p2;
    let (w1, w2) = (p1 / sum, p2 / sum);
    let ((rgb1, a1), (rgb2, a2)) = (srgb_of(c1), srgb_of(c2));
    let (mut v1, mut v2) = (space.of_srgb(rgb1), space.of_srgb(rgb2));
    let hue = space.hue();
    // Achromatic colors have no hue: take the other's (`none`).
    if let Some(h) = hue {
        // Chroma (lch/oklch) and saturation (hsl) are both channel 1.
        if v1[1] < 1e-4 {
            v1[h] = v2[h];
        } else if v2[1] < 1e-4 {
            v2[h] = v1[h];
        }
        let (a, b) = (v1[h], v2[h]);
        let mut d = b - a;
        match method {
            HueMethod::Shorter => {
                if d > 180.0 {
                    d -= 360.0;
                } else if d < -180.0 {
                    d += 360.0;
                }
            }
            HueMethod::Longer => {
                if (0.0..180.0).contains(&d) {
                    d -= 360.0;
                } else if (-180.0..=0.0).contains(&d) {
                    d += 360.0;
                }
            }
            HueMethod::Increasing => {
                if d < 0.0 {
                    d += 360.0;
                }
            }
            HueMethod::Decreasing => {
                if d > 0.0 {
                    d -= 360.0;
                }
            }
        }
        v2[h] = a + d;
    }
    // Premultiplied interpolation (hue is not premultiplied).
    let alpha = a1 * w1 + a2 * w2;
    let mut out = [0.0f32; 3];
    for k in 0..3 {
        out[k] = if Some(k) == hue {
            v1[k] * w1 + v2[k] * w2
        } else if alpha > 0.0 {
            (v1[k] * a1 * w1 + v2[k] * a2 * w2) / alpha
        } else {
            0.0
        };
    }
    // Percentages summing below 100% scale the alpha.
    let alpha = alpha * sum.min(1.0);
    let color = color_of(space.to_srgb(out), alpha);
    (color, space.origin(out, alpha))
}

fn mix_item(input: &mut Parser<'_>) -> PResult<(Option<[Color; 2]>, Option<f32>)> {
    let pct = |i: &mut Parser<'_>| match i.next()? {
        Token::Percentage { unit_value, .. } if (0.0..=1.0).contains(unit_value) => Ok(*unit_value),
        _ => fail(),
    };
    let before = input.try_parse(pct).ok();
    let color = mix_input(input)?;
    let after = if before.is_none() {
        input.try_parse(pct).ok()
    } else {
        None
    };
    Ok((color, before.or(after)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rgba(s: &str) -> Color {
        match Parser::new(s).parse_entirely(parse_color) {
            Ok(ColorSpec::Rgba(c) | ColorSpec::Modern(_, c)) => c,
            other => panic!("{s}: {other:?}"),
        }
    }

    #[test]
    fn relative_colors() {
        assert_eq!(rgba("oklch(from #fff l c h)"), Color::WHITE);
        assert_eq!(
            rgba("rgb(from red r g b / 50%)"),
            Color::rgba(255, 0, 0, 128)
        );
        assert_eq!(
            rgba("rgb(from #102030 b g r)"),
            Color::rgb(0x30, 0x20, 0x10)
        );
        assert_eq!(
            rgba("hsl(from red calc(h + 120) s l)"),
            Color::rgb(0, 255, 0)
        );
        assert_eq!(
            rgba("oklch(from #b48c6e l c h)"),
            Color::rgb(0xb4, 0x8c, 0x6e)
        );
        assert_eq!(
            rgba("lab(from #336699 l a b)"),
            Color::rgb(0x33, 0x66, 0x99)
        );
        assert_eq!(
            rgba("rgb(from rgb(10 20 30) calc(r * 2) g b / alpha)"),
            Color::rgb(20, 20, 30)
        );
    }

    /// `light-dark()` inputs give a per-scheme result.
    #[test]
    fn light_dark_inputs() {
        let spec = |s: &str| Parser::new(s).parse_entirely(parse_color).unwrap();
        assert_eq!(
            spec("color-mix(in srgb, light-dark(#000, #fff) 10%, transparent)"),
            ColorSpec::LightDark(
                BaseColor::Rgba(Color::rgba(0, 0, 0, 26)),
                BaseColor::Rgba(Color::rgba(255, 255, 255, 26))
            )
        );
        assert_eq!(
            spec("rgb(from light-dark(red, blue) r g b / 50%)"),
            ColorSpec::LightDark(
                BaseColor::Rgba(Color::rgba(255, 0, 0, 128)),
                BaseColor::Rgba(Color::rgba(0, 0, 255, 128))
            )
        );
        // `currentcolor` mixes at computed-value time.
        let spec = spec("color-mix(in srgb, currentcolor 50%, transparent)");
        assert!(matches!(spec, ColorSpec::MixCurrent(_)));
        assert_eq!(
            spec.resolve(Color::rgb(0, 0, 255), ColorScheme::Light),
            Color::rgba(0, 0, 255, 128)
        );
    }

    #[test]
    fn color_mix_and_color() {
        assert_eq!(
            rgba("color-mix(in srgb, red, blue)"),
            Color::rgb(128, 0, 128)
        );
        assert_eq!(
            rgba("color-mix(in srgb, red 25%, blue)"),
            Color::rgb(64, 0, 191)
        );
        // Mixing with `transparent` keeps the color, scales the alpha.
        assert_eq!(
            rgba("color-mix(in oklab, #ff0000 50%, transparent)"),
            Color::rgba(255, 0, 0, 128)
        );
        assert_eq!(
            rgba("color-mix(in srgb, white 30%, black 20%)"),
            Color::rgba(153, 153, 153, 128)
        );
        assert_eq!(rgba("color-mix(in oklch, white, white)"), Color::WHITE);
        assert_eq!(rgba("color(srgb 1 0 0)"), Color::rgb(255, 0, 0));
        assert_eq!(
            rgba("color(srgb 0 0.5 1 / 0.5)"),
            Color::rgba(0, 128, 255, 128)
        );
        assert_eq!(rgba("color(display-p3 1 1 1)"), Color::WHITE);
    }
}
