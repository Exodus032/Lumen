//! Color functions (CSS Color 4 and 5): `rgb()` to `color()`, relative
//! colors (`oklch(from #fff l c h)`), `color-mix()`, `light-dark()`,
//! `contrast-color()` and `alpha()`. What depends on the element
//! (`currentcolor`, the color scheme) is kept as an expression until its
//! style is computed.

use std::sync::Arc;

use cssparser::{Parser, Token};
use lumen_common::style::{Color, ColorOrigin, ColorScheme, ColorSpace};

use crate::values::{
    ColorSpec, PResult, SystemColor, begin_math, degrees, fail, lower, operand, parse_angle,
    parse_color, parse_number, parse_percentage,
};

/// A color space with its CSS channel conventions: `hsl`/`hwb` hue in
/// degrees and the rest 0–100, `lab`/`lch` L 0–100, `oklab`/`oklch` L 0–1,
/// rectangular spaces 0–1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Space {
    Srgb,
    SrgbLinear,
    DisplayP3,
    DisplayP3Linear,
    A98Rgb,
    ProphotoRgb,
    Rec2020,
    Hsl,
    Hwb,
    Lab,
    Lch,
    Oklab,
    Oklch,
    XyzD65,
    XyzD50,
}

type V3 = [f64; 3];
type Mat = [V3; 3];

impl Space {
    /// A space `color()` and an interpolation method may name.
    fn rectangular(name: &str) -> Option<Space> {
        Some(match name {
            "srgb" => Space::Srgb,
            "srgb-linear" => Space::SrgbLinear,
            "display-p3" => Space::DisplayP3,
            "display-p3-linear" => Space::DisplayP3Linear,
            "a98-rgb" => Space::A98Rgb,
            "prophoto-rgb" => Space::ProphotoRgb,
            "rec2020" => Space::Rec2020,
            "xyz" | "xyz-d65" => Space::XyzD65,
            "xyz-d50" => Space::XyzD50,
            _ => return None,
        })
    }

    fn of(name: &str) -> Option<Space> {
        Some(match name {
            "hsl" => Space::Hsl,
            "hwb" => Space::Hwb,
            "lab" => Space::Lab,
            "lch" => Space::Lch,
            "oklab" => Space::Oklab,
            "oklch" => Space::Oklch,
            _ => return Space::rectangular(name),
        })
    }

    fn name(self) -> &'static str {
        match self {
            Space::Srgb => "srgb",
            Space::SrgbLinear => "srgb-linear",
            Space::DisplayP3 => "display-p3",
            Space::DisplayP3Linear => "display-p3-linear",
            Space::A98Rgb => "a98-rgb",
            Space::ProphotoRgb => "prophoto-rgb",
            Space::Rec2020 => "rec2020",
            Space::Hsl => "hsl",
            Space::Hwb => "hwb",
            Space::Lab => "lab",
            Space::Lch => "lch",
            Space::Oklab => "oklab",
            Space::Oklch => "oklch",
            Space::XyzD65 => "xyz-d65",
            Space::XyzD50 => "xyz-d50",
        }
    }

    /// The space a computed color says it is in.
    fn common(self) -> ColorSpace {
        match self {
            Space::Srgb => ColorSpace::Srgb,
            Space::SrgbLinear => ColorSpace::SrgbLinear,
            Space::DisplayP3 => ColorSpace::DisplayP3,
            Space::DisplayP3Linear => ColorSpace::DisplayP3Linear,
            Space::A98Rgb => ColorSpace::A98Rgb,
            Space::ProphotoRgb => ColorSpace::ProphotoRgb,
            Space::Rec2020 => ColorSpace::Rec2020,
            Space::Hsl => ColorSpace::Hsl,
            Space::Hwb => ColorSpace::Hwb,
            Space::Lab => ColorSpace::Lab,
            Space::Lch => ColorSpace::Lch,
            Space::Oklab => ColorSpace::Oklab,
            Space::Oklch => ColorSpace::Oklch,
            Space::XyzD65 => ColorSpace::XyzD65,
            Space::XyzD50 => ColorSpace::XyzD50,
        }
    }

    fn of_common(space: ColorSpace) -> Space {
        match space {
            ColorSpace::Srgb => Space::Srgb,
            ColorSpace::SrgbLinear => Space::SrgbLinear,
            ColorSpace::DisplayP3 => Space::DisplayP3,
            ColorSpace::DisplayP3Linear => Space::DisplayP3Linear,
            ColorSpace::A98Rgb => Space::A98Rgb,
            ColorSpace::ProphotoRgb => Space::ProphotoRgb,
            ColorSpace::Rec2020 => Space::Rec2020,
            ColorSpace::Hsl => Space::Hsl,
            ColorSpace::Hwb => Space::Hwb,
            ColorSpace::Lab => Space::Lab,
            ColorSpace::Lch => Space::Lch,
            ColorSpace::Oklab => Space::Oklab,
            ColorSpace::Oklch => Space::Oklch,
            ColorSpace::XyzD65 => Space::XyzD65,
            ColorSpace::XyzD50 => Space::XyzD50,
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

    /// What each channel says; conversions keep a missing one missing in the
    /// channel that says the same.
    fn roles(self) -> [Role; 3] {
        use Role as R;
        match self {
            Space::Hsl => [R::Hue, R::Colorfulness, R::Lightness],
            Space::Hwb => [R::Hue, R::Whiteness, R::Blackness],
            Space::Lab | Space::Oklab => [R::Lightness, R::OpponentA, R::OpponentB],
            Space::Lch | Space::Oklch => [R::Lightness, R::Colorfulness, R::Hue],
            _ => [R::Red, R::Green, R::Blue],
        }
    }

    /// Whether a color with these channels has no hue to speak of.
    fn achromatic(self, v: V3) -> bool {
        match self {
            Space::Hsl => v[1].abs() < 1e-3,
            Space::Hwb => v[1] + v[2] >= 100.0 - 1e-3,
            Space::Lch => v[1] < 1.5e-2,
            Space::Oklch => v[1] < 4e-5,
            _ => false,
        }
    }

    /// CIE XYZ (D65) of channels `v`.
    fn to_xyz(self, v: V3) -> V3 {
        match self {
            Space::Srgb => mul(&SRGB_TO_XYZ, v.map(srgb_to_linear)),
            Space::SrgbLinear => mul(&SRGB_TO_XYZ, v),
            Space::DisplayP3 => mul(&P3_TO_XYZ, v.map(srgb_to_linear)),
            Space::DisplayP3Linear => mul(&P3_TO_XYZ, v),
            Space::A98Rgb => mul(&A98_TO_XYZ, v.map(|c| power(c, 563.0 / 256.0))),
            Space::ProphotoRgb => {
                let linear = v.map(|c| {
                    if c.abs() <= 16.0 / 512.0 {
                        c / 16.0
                    } else {
                        power(c, 1.8)
                    }
                });
                mul(&D50_TO_D65, mul(&PROPHOTO_TO_XYZ50, linear))
            }
            Space::Rec2020 => mul(&REC2020_TO_XYZ, v.map(rec2020_to_linear)),
            Space::Hsl => Space::Srgb.to_xyz(hsl_to_rgb(v)),
            Space::Hwb => Space::Srgb.to_xyz(hwb_to_rgb(v)),
            Space::Lab => mul(&D50_TO_D65, lab_to_xyz50(v)),
            Space::Lch => Space::Lab.to_xyz(from_polar(v)),
            Space::Oklab => {
                let lms = mul(&OKLAB_TO_LMS, v).map(|c| c * c * c);
                mul(&LMS_TO_XYZ, lms)
            }
            Space::Oklch => Space::Oklab.to_xyz(from_polar(v)),
            Space::XyzD65 => v,
            Space::XyzD50 => mul(&D50_TO_D65, v),
        }
    }

    /// Channels in this space of CIE XYZ (D65) `v`.
    fn of_xyz(self, v: V3) -> V3 {
        match self {
            Space::Srgb => mul(&XYZ_TO_SRGB, v).map(srgb_of_linear),
            Space::SrgbLinear => mul(&XYZ_TO_SRGB, v),
            Space::DisplayP3 => mul(&XYZ_TO_P3, v).map(srgb_of_linear),
            Space::DisplayP3Linear => mul(&XYZ_TO_P3, v),
            Space::A98Rgb => mul(&XYZ_TO_A98, v).map(|c| power(c, 256.0 / 563.0)),
            Space::ProphotoRgb => mul(&XYZ50_TO_PROPHOTO, mul(&D65_TO_D50, v)).map(|c| {
                if c.abs() >= 1.0 / 512.0 {
                    power(c, 1.0 / 1.8)
                } else {
                    c * 16.0
                }
            }),
            Space::Rec2020 => mul(&XYZ_TO_REC2020, v).map(rec2020_of_linear),
            Space::Hsl => rgb_to_hsl(Space::Srgb.of_xyz(v)),
            Space::Hwb => rgb_to_hwb(Space::Srgb.of_xyz(v)),
            Space::Lab => xyz50_to_lab(mul(&D65_TO_D50, v)),
            Space::Lch => to_polar(Space::Lab.of_xyz(v)),
            Space::Oklab => mul(&LMS_TO_OKLAB, mul(&XYZ_TO_LMS, v).map(f64::cbrt)),
            Space::Oklch => to_polar(Space::Oklab.of_xyz(v)),
            Space::XyzD65 => v,
            Space::XyzD50 => mul(&D65_TO_D50, v),
        }
    }

    /// Channels `v` of this space in space `to`.
    fn convert(self, v: V3, to: Space) -> V3 {
        match (self, to) {
            _ if self == to => v,
            // (Without the way through XYZ and its rounding.)
            (Space::Hsl, Space::Srgb) => hsl_to_rgb(v),
            (Space::Hwb, Space::Srgb) => hwb_to_rgb(v),
            (Space::Srgb, Space::Hsl) => rgb_to_hsl(v),
            (Space::Srgb, Space::Hwb) => rgb_to_hwb(v),
            (Space::Hsl, Space::Hwb) => rgb_to_hwb(hsl_to_rgb(v)),
            (Space::Hwb, Space::Hsl) => rgb_to_hsl(hwb_to_rgb(v)),
            (Space::Lab, Space::Lch) | (Space::Oklab, Space::Oklch) => to_polar(v),
            (Space::Lch, Space::Lab) | (Space::Oklch, Space::Oklab) => from_polar(v),
            _ => to.of_xyz(self.to_xyz(v)),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Role {
    Red,
    Green,
    Blue,
    Lightness,
    Colorfulness,
    Hue,
    OpponentA,
    OpponentB,
    Whiteness,
    Blackness,
}

const SRGB_TO_XYZ: Mat = [
    [506752.0 / 1228815.0, 87881.0 / 245763.0, 12673.0 / 70218.0],
    [87098.0 / 409605.0, 175762.0 / 245763.0, 12673.0 / 175545.0],
    [7918.0 / 409605.0, 87881.0 / 737289.0, 1001167.0 / 1053270.0],
];
const XYZ_TO_SRGB: Mat = [
    [12831.0 / 3959.0, -329.0 / 214.0, -1974.0 / 3959.0],
    [
        -851781.0 / 878810.0,
        1648619.0 / 878810.0,
        36519.0 / 878810.0,
    ],
    [705.0 / 12673.0, -2585.0 / 12673.0, 705.0 / 667.0],
];
const P3_TO_XYZ: Mat = [
    [
        608311.0 / 1250200.0,
        189793.0 / 714400.0,
        198249.0 / 1000160.0,
    ],
    [
        35783.0 / 156275.0,
        247089.0 / 357200.0,
        198249.0 / 2500400.0,
    ],
    [0.0, 32229.0 / 714400.0, 5220557.0 / 5000800.0],
];
const XYZ_TO_P3: Mat = [
    [
        446124.0 / 178915.0,
        -333277.0 / 357830.0,
        -72051.0 / 178915.0,
    ],
    [-14852.0 / 17905.0, 63121.0 / 35810.0, 423.0 / 17905.0],
    [11844.0 / 330415.0, -50337.0 / 660830.0, 316169.0 / 330415.0],
];
const A98_TO_XYZ: Mat = [
    [
        573536.0 / 994567.0,
        263643.0 / 1420810.0,
        187206.0 / 994567.0,
    ],
    [
        591459.0 / 1989134.0,
        6239551.0 / 9945670.0,
        374412.0 / 4972835.0,
    ],
    [
        53769.0 / 1989134.0,
        351524.0 / 4972835.0,
        4929758.0 / 4972835.0,
    ],
];
const XYZ_TO_A98: Mat = [
    [
        1829569.0 / 896150.0,
        -506331.0 / 896150.0,
        -308931.0 / 896150.0,
    ],
    [
        -851781.0 / 878810.0,
        1648619.0 / 878810.0,
        36519.0 / 878810.0,
    ],
    [
        16779.0 / 1248040.0,
        -147721.0 / 1248040.0,
        1266979.0 / 1248040.0,
    ],
];
const REC2020_TO_XYZ: Mat = [
    [
        63426534.0 / 99577255.0,
        20160776.0 / 139408157.0,
        47086771.0 / 278816314.0,
    ],
    [
        26158966.0 / 99577255.0,
        472592308.0 / 697040785.0,
        8267143.0 / 139408157.0,
    ],
    [0.0, 19567812.0 / 697040785.0, 295819943.0 / 278816314.0],
];
const XYZ_TO_REC2020: Mat = [
    [
        30757411.0 / 17917100.0,
        -6372589.0 / 17917100.0,
        -4539589.0 / 17917100.0,
    ],
    [
        -19765991.0 / 29648200.0,
        47925759.0 / 29648200.0,
        467509.0 / 29648200.0,
    ],
    [
        792561.0 / 44930125.0,
        -1921689.0 / 44930125.0,
        42328811.0 / 44930125.0,
    ],
];
const PROPHOTO_TO_XYZ50: Mat = [
    [0.7977666449006423, 0.13518129740053308, 0.0313477341283922],
    [0.2880748288194013, 0.711835234241873, 0.00008993693872564],
    [0.0, 0.0, 0.8251046025104602],
];
const XYZ50_TO_PROPHOTO: Mat = [
    [
        1.3457868816471583,
        -0.25557208737979464,
        -0.05110186497554526,
    ],
    [-0.5446307051249019, 1.5082477428451468, 0.02052744743642139],
    [0.0, 0.0, 1.2119675456389452],
];
const D65_TO_D50: Mat = [
    [
        1.0479297925449969,
        0.022946870601609652,
        -0.05019226628920524,
    ],
    [
        0.02962780877005599,
        0.9904344267538799,
        -0.017073799063418826,
    ],
    [
        -0.009243040646204504,
        0.015055191490298152,
        0.7518742814281371,
    ],
];
const D50_TO_D65: Mat = [
    [0.955473421488075, -0.02309845494876471, 0.06325924320057072],
    [
        -0.0283697093338637,
        1.0099953980813041,
        0.021041441191917323,
    ],
    [
        0.012314014864481998,
        -0.020507649298898964,
        1.330365926242124,
    ],
];
const XYZ_TO_LMS: Mat = [
    [0.819022437996703, 0.3619062600528904, -0.1288737815209879],
    [0.0329836539323885, 0.9292868615863434, 0.0361446663506424],
    [0.0481771893596242, 0.2642395317527308, 0.6335478284694309],
];
const LMS_TO_XYZ: Mat = [
    [1.2268798758459243, -0.5578149944602171, 0.2813910456659647],
    [-0.0405757452148008, 1.112286803280317, -0.0717110580655164],
    [-0.0763729366746601, -0.4214933324022432, 1.5869240198367816],
];
const LMS_TO_OKLAB: Mat = [
    [0.210454268309314, 0.7936177747023054, -0.0040720430116193],
    [1.9779985324311684, -2.42859224204858, 0.450593709617411],
    [0.0259040424655478, 0.7827717124575296, -0.8086757549230774],
];
const OKLAB_TO_LMS: Mat = [
    [1.0, 0.3963377773761749, 0.2158037573099136],
    [1.0, -0.1055613458156586, -0.0638541728258133],
    [1.0, -0.0894841775298119, -1.2914855480194092],
];

fn mul(m: &Mat, v: V3) -> V3 {
    [0, 1, 2].map(|r| m[r][0] * v[0] + m[r][1] * v[1] + m[r][2] * v[2])
}

fn power(c: f64, e: f64) -> f64 {
    c.abs().powf(e).copysign(c)
}

fn srgb_to_linear(c: f64) -> f64 {
    if c.abs() <= 0.04045 {
        c / 12.92
    } else {
        (((c.abs() + 0.055) / 1.055).powf(2.4)).copysign(c)
    }
}

fn srgb_of_linear(c: f64) -> f64 {
    if c.abs() <= 0.0031308 {
        c * 12.92
    } else {
        (1.055 * c.abs().powf(1.0 / 2.4) - 0.055).copysign(c)
    }
}

const REC2020_ALPHA: f64 = 1.09929682680944;
const REC2020_BETA: f64 = 0.018053968510807;

fn rec2020_to_linear(c: f64) -> f64 {
    if c.abs() < REC2020_BETA * 4.5 {
        c / 4.5
    } else {
        (((c.abs() + REC2020_ALPHA - 1.0) / REC2020_ALPHA).powf(1.0 / 0.45)).copysign(c)
    }
}

fn rec2020_of_linear(c: f64) -> f64 {
    if c.abs() > REC2020_BETA {
        (REC2020_ALPHA * c.abs().powf(0.45) - (REC2020_ALPHA - 1.0)).copysign(c)
    } else {
        4.5 * c
    }
}

/// (0 for a gray.)
fn hue_of([r, g, b]: V3) -> f64 {
    let max = r.max(g).max(b);
    let d = max - r.min(g).min(b);
    if d.abs() < 1e-9 {
        return 0.0;
    }
    let sixth = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    sixth * 60.0
}

fn rgb_to_hsl([r, g, b]: V3) -> V3 {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d.abs() < 1e-9 {
        return [0.0, 0.0, l * 100.0];
    }
    let mut s = if l == 0.0 || l == 1.0 {
        0.0
    } else {
        (max - l) / l.min(1.0 - l)
    };
    let mut h = hue_of([r, g, b]);
    // (Far outside of sRGB.)
    if s < 0.0 {
        h += 180.0;
        s = s.abs();
    }
    [h.rem_euclid(360.0), s * 100.0, l * 100.0]
}

fn hsl_to_rgb([h, s, l]: V3) -> V3 {
    let h = h.rem_euclid(360.0);
    let (s, l) = (s / 100.0, l / 100.0);
    let a = s * l.min(1.0 - l);
    [0.0, 8.0, 4.0].map(|n: f64| {
        let k = (n + h / 30.0).rem_euclid(12.0);
        l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    })
}

fn rgb_to_hwb(c: V3) -> V3 {
    let white = c[0].min(c[1]).min(c[2]);
    let black = 1.0 - c[0].max(c[1]).max(c[2]);
    let h = hue_of(c);
    [h, white * 100.0, black * 100.0]
}

fn hwb_to_rgb([h, w, b]: V3) -> V3 {
    let (w, b) = (w / 100.0, b / 100.0);
    if w + b >= 1.0 {
        return [w / (w + b); 3];
    }
    hsl_to_rgb([h, 100.0, 50.0]).map(|c| c * (1.0 - w - b) + w)
}

const EPS: f64 = 216.0 / 24389.0;
const KAPPA: f64 = 24389.0 / 27.0;
const WHITE_D50: V3 = [0.3457 / 0.3585, 1.0, (1.0 - 0.3457 - 0.3585) / 0.3585];

fn xyz50_to_lab(v: V3) -> V3 {
    let [fx, fy, fz] = [0, 1, 2].map(|k| {
        let t: f64 = v[k] / WHITE_D50[k];
        if t > EPS {
            t.cbrt()
        } else {
            (KAPPA * t + 16.0) / 116.0
        }
    });
    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

fn lab_to_xyz50([l, a, b]: V3) -> V3 {
    let fy = (l + 16.0) / 116.0;
    let inv = |f: f64| {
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
    [
        inv(fy + a / 500.0) * WHITE_D50[0],
        y,
        inv(fy - b / 200.0) * WHITE_D50[2],
    ]
}

fn to_polar([l, a, b]: V3) -> V3 {
    [l, a.hypot(b), b.atan2(a).to_degrees().rem_euclid(360.0)]
}

fn from_polar([l, c, h]: V3) -> V3 {
    let h = h.to_radians();
    [l, c * h.cos(), c * h.sin()]
}

/// A color while it is computed with; a missing channel (`none`) is NaN.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Val {
    space: Space,
    v: V3,
    a: f64,
    /// Of the old syntaxes, which show as `rgb()`.
    legacy: bool,
}

/// `none` counts as 0.
fn or_zero(v: f64) -> f64 {
    if v.is_nan() { 0.0 } else { v }
}

impl Val {
    fn legacy(c: Color) -> Val {
        Val {
            space: Space::Srgb,
            v: [c.r, c.g, c.b].map(|v| f64::from(v) / 255.0),
            a: f64::from(c.a) / 255.0,
            legacy: true,
        }
    }

    fn of(c: Color, origin: Option<ColorOrigin>) -> Val {
        origin.map_or(Val::legacy(c), |o| Val {
            space: Space::of_common(o.space),
            v: o.channels.map(f64::from),
            a: f64::from(o.alpha),
            legacy: false,
        })
    }

    /// In space `to`: what is missing stays so where `to` has it too, and a
    /// gray loses its hue.
    fn into_space(self, to: Space) -> Val {
        if self.space == to {
            return self;
        }
        let mut v = self.space.convert(self.v.map(or_zero), to);
        if let Some(h) = to.hue().filter(|_| to.achromatic(v)) {
            v[h] = f64::NAN;
            if h == 2 {
                v[1] = 0.0;
            }
        }
        let missing = self.v.map(f64::is_nan);
        if missing == [true; 3] {
            v = [f64::NAN; 3];
        }
        // What says how colorful it is, or all but the hue.
        let split = |s: Space| match s {
            Space::Lab | Space::Oklab => Some([1, 2]),
            Space::Lch | Space::Oklch => Some([1, 2]),
            _ => None,
        };
        if let (Some(a), Some(b)) = (split(self.space), split(to))
            && a.iter().all(|&k| missing[k])
        {
            for k in b {
                v[k] = f64::NAN;
            }
        }
        let rest = |s: Space| match s.hue() {
            Some(0) => Some([1, 2]),
            Some(_) => Some([0, 1]),
            None => None,
        };
        if let (Some(a), Some(b)) = (rest(self.space), rest(to))
            && a.iter().all(|&k| missing[k])
        {
            for k in b {
                v[k] = f64::NAN;
            }
        }
        for (role, value) in self.space.roles().into_iter().zip(self.v) {
            if value.is_nan()
                && let Some(k) = to.roles().into_iter().position(|r| r == role)
            {
                v[k] = f64::NAN;
            }
        }
        Val {
            space: to,
            v,
            a: self.a,
            legacy: self.legacy && to == Space::Srgb,
        }
    }

    /// The color to paint, and what it was unless that is `rgb()`.
    fn finish(self) -> (Color, Option<ColorOrigin>) {
        let rgb = self.space.convert(self.v.map(or_zero), Space::Srgb);
        // (In f32: what should be a half is one there.)
        let byte = |v: f64| (v.clamp(0.0, 1.0) as f32 * 255.0).round() as u8;
        let alpha = or_zero(self.a);
        let color = Color::rgba(byte(rgb[0]), byte(rgb[1]), byte(rgb[2]), byte(alpha));
        let missing = self.a.is_nan() || self.v.iter().any(|v| v.is_nan());
        if self.legacy && !missing {
            return (color, None);
        }
        let (space, v) = match self.space {
            Space::Hsl | Space::Hwb if !missing => (Space::Srgb, rgb),
            space => (space, self.v),
        };
        let origin = ColorOrigin {
            space: space.common(),
            channels: v.map(|v| v as f32),
            alpha: self.a as f32,
        };
        (color, Some(origin))
    }
}

/// What is left to compute of a color that depends on the element.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Expr {
    Known(ColorSpec),
    /// (Not rounded to what is painted.)
    Value(Val),
    LightDark(Box<Expr>, Box<Expr>),
    Mix {
        with: Interpolation,
        colors: Box<[Expr; 2]>,
        shares: [f32; 2],
    },
    Relative {
        function: Function,
        origin: Box<Expr>,
        /// Three channels, the alpha.
        channels: Box<[Channel; 4]>,
    },
    /// `alpha(from …)`.
    Alpha(Box<Expr>, Channel),
    Contrast(Box<Expr>),
}

impl ColorSpec {
    pub(crate) fn is_light_dark(&self) -> bool {
        matches!(self, ColorSpec::Deferred(e) if matches!(**e, Expr::LightDark(..)))
    }
}

/// What an expression is computed for.
struct Element {
    color: Val,
    scheme: ColorScheme,
}

impl Expr {
    pub(crate) fn resolve(
        &self,
        color: Color,
        origin: Option<ColorOrigin>,
        scheme: ColorScheme,
    ) -> (Color, Option<ColorOrigin>) {
        self.eval(&Element {
            color: Val::of(color, origin),
            scheme,
        })
        .finish()
    }

    fn known(&self) -> bool {
        match self {
            Expr::Known(c) => matches!(c, ColorSpec::Rgba(_) | ColorSpec::Modern(..)),
            Expr::Value(_) => true,
            Expr::LightDark(..) => false,
            Expr::Mix { colors, .. } => colors.iter().all(Expr::known),
            Expr::Relative { origin, .. } | Expr::Alpha(origin, _) => origin.known(),
            Expr::Contrast(c) => c.known(),
        }
    }

    /// As a value: computed if nothing of it depends on the element.
    fn spec(self) -> ColorSpec {
        match self {
            Expr::Known(c) => c,
            e if e.known() => match e.resolve(Color::BLACK, None, ColorScheme::Light) {
                (c, None) => ColorSpec::Rgba(c),
                (c, Some(o)) => ColorSpec::Modern(o, c),
            },
            e => ColorSpec::Deferred(Arc::new(e)),
        }
    }

    fn eval(&self, el: &Element) -> Val {
        match self {
            Expr::Known(c) => match c {
                ColorSpec::Rgba(c) => Val::legacy(*c),
                ColorSpec::Modern(o, c) => Val::of(*c, Some(*o)),
                ColorSpec::CurrentColor => el.color,
                ColorSpec::System(s) => Val::legacy(SystemColor::color(*s, el.scheme)),
                ColorSpec::Deferred(e) => e.eval(el),
            },
            Expr::Value(v) => *v,
            Expr::LightDark(light, dark) => match el.scheme {
                ColorScheme::Light => light.eval(el),
                ColorScheme::Dark => dark.eval(el),
            },
            Expr::Mix {
                with,
                colors,
                shares: [p, q],
            } => with.mix_values(
                colors[0].eval(el),
                colors[1].eval(el),
                f64::from(*p),
                f64::from(*q),
            ),
            Expr::Relative {
                function,
                origin,
                channels,
            } => {
                let from = origin.eval(el).into_space(function.space);
                let scale = function.scale();
                let keys = [
                    from.v[0] * scale[0],
                    from.v[1] * scale[1],
                    from.v[2] * scale[2],
                    from.a,
                ];
                let [x, y, z, a] = &**channels;
                let v = [x, y, z].map(|c| c.eval(&keys));
                function.color(v, a.eval(&keys), false)
            }
            Expr::Alpha(origin, alpha) => {
                let from = origin.eval(el);
                let keys = [f64::NAN, f64::NAN, f64::NAN, from.a];
                Val {
                    a: alpha.eval(&keys).clamp(0.0, 1.0),
                    legacy: false,
                    ..from
                }
            }
            Expr::Contrast(c) => {
                let rgb = c.eval(el).into_space(Space::SrgbLinear).v.map(or_zero);
                let y = 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
                // The one of black and white that differs most.
                let white = 1.05 / (y + 0.05) > (y + 0.05) / 0.05;
                Val::legacy(if white { Color::WHITE } else { Color::BLACK })
            }
        }
    }
}

/// One of `rgb()` … `oklch()`, or `color()` with a space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Function {
    space: Space,
    /// `color()`: channels are 0–1.
    plain: bool,
}

impl Function {
    fn named(name: &str) -> Option<Function> {
        let space = match name {
            "rgb" | "rgba" => Space::Srgb,
            "hsl" | "hsla" => Space::Hsl,
            "hwb" => Space::Hwb,
            "lab" => Space::Lab,
            "lch" => Space::Lch,
            "oklab" => Space::Oklab,
            "oklch" => Space::Oklch,
            _ => return None,
        };
        Some(Function {
            space,
            plain: false,
        })
    }

    /// Channels as they are written, of those 0–1.
    fn scale(self) -> V3 {
        [if self.space == Space::Srgb && !self.plain {
            255.0
        } else {
            1.0
        }; 3]
    }

    fn keywords(self) -> [&'static str; 3] {
        match self.space {
            Space::Hsl => ["h", "s", "l"],
            Space::Hwb => ["h", "w", "b"],
            Space::Lab | Space::Oklab => ["l", "a", "b"],
            Space::Lch | Space::Oklch => ["l", "c", "h"],
            Space::XyzD65 | Space::XyzD50 => ["x", "y", "z"],
            _ => ["r", "g", "b"],
        }
    }

    /// `100%` of each channel.
    fn whole(self) -> V3 {
        match self.space {
            Space::Srgb if !self.plain => [255.0; 3],
            Space::Hsl | Space::Hwb => [0.0, 100.0, 100.0],
            Space::Lab => [100.0, 125.0, 125.0],
            Space::Lch => [100.0, 150.0, 0.0],
            Space::Oklab => [1.0, 0.4, 0.4],
            Space::Oklch => [1.0, 0.4, 0.0],
            _ => [1.0; 3],
        }
    }

    /// The color of the channels as written. `own`: not a relative color, so
    /// the old functions give an old color.
    fn color(self, v: V3, a: f64, own: bool) -> Val {
        let scale = self.scale();
        let mut v = [v[0] / scale[0], v[1] / scale[1], v[2] / scale[2]];
        // (`clamp` and `max` keep a NaN only on the left.)
        let clamp = |v: f64, max: f64| if v.is_nan() { v } else { v.clamp(0.0, max) };
        let legacy =
            own && !self.plain && matches!(self.space, Space::Srgb | Space::Hsl | Space::Hwb);
        match self.space {
            Space::Lab | Space::Lch => v[0] = clamp(v[0], 100.0),
            Space::Oklab | Space::Oklch => v[0] = clamp(v[0], 1.0),
            Space::Hsl if own && !v.iter().any(|v| v.is_nan()) => {
                v[1] = v[1].clamp(0.0, 100.0);
                v[2] = v[2].clamp(0.0, 100.0);
            }
            Space::Hsl => v[1] = clamp(v[1], f64::INFINITY),
            Space::Hwb if own => {
                v[1] = clamp(v[1], f64::INFINITY);
                v[2] = clamp(v[2], f64::INFINITY);
            }
            _ => {}
        }
        if matches!(self.space, Space::Lch | Space::Oklch) {
            v[1] = clamp(v[1], f64::INFINITY);
        }
        if let Some(h) = self.space.hue().filter(|&h| !v[h].is_nan()) {
            v[h] = if v[h].is_finite() {
                v[h].rem_euclid(360.0)
            } else {
                0.0
            };
        }
        Val {
            space: self.space,
            v,
            a: clamp(a, 1.0),
            legacy,
        }
    }
}

/// One channel of a color function.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Channel {
    None,
    Calc(Node),
}

impl Channel {
    fn eval(&self, keys: &[f64; 4]) -> f64 {
        match self {
            Channel::None => f64::NAN,
            // (A keyword alone passes `none` on.)
            Channel::Calc(Node::Key(k)) => keys[usize::from(*k)],
            Channel::Calc(n) => {
                let v = n.eval(keys);
                if v.is_nan() { 0.0 } else { v }
            }
        }
    }
}

/// An expression over the channels of the origin color.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Node {
    Number(f64),
    /// A channel (0–2) or the alpha (3).
    Key(u8),
    Sum(Box<[Node; 2]>),
    Difference(Box<[Node; 2]>),
    Product(Box<[Node; 2]>),
    Quotient(Box<[Node; 2]>),
    Math(Math, Box<[Node]>),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Math {
    Min,
    Max,
    Clamp,
    Abs,
    Sign,
    Pow,
    Sqrt,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
}

impl Node {
    fn eval(&self, keys: &[f64; 4]) -> f64 {
        let pair = |p: &[Node; 2]| (p[0].eval(keys), p[1].eval(keys));
        match self {
            Node::Number(v) => *v,
            Node::Key(k) => or_zero(keys[usize::from(*k)]),
            Node::Sum(p) => {
                let (a, b) = pair(p);
                a + b
            }
            Node::Difference(p) => {
                let (a, b) = pair(p);
                a - b
            }
            Node::Product(p) => {
                let (a, b) = pair(p);
                a * b
            }
            Node::Quotient(p) => {
                let (a, b) = pair(p);
                a / b
            }
            Node::Math(f, args) => {
                let v: Vec<f64> = args.iter().map(|a| a.eval(keys)).collect();
                match (f, &v[..]) {
                    (Math::Min, v) => v.iter().copied().fold(f64::INFINITY, f64::min),
                    (Math::Max, v) => v.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                    (Math::Clamp, &[low, v, high]) => v.min(high).max(low),
                    (Math::Abs, &[v]) => v.abs(),
                    (Math::Sign, &[v]) if v == 0.0 => v,
                    (Math::Sign, &[v]) => v.signum(),
                    (Math::Pow, &[a, b]) => a.powf(b),
                    (Math::Sqrt, &[v]) => v.sqrt(),
                    (Math::Sin, &[v]) => v.sin(),
                    (Math::Cos, &[v]) => v.cos(),
                    (Math::Tan, &[v]) => v.tan(),
                    (Math::Asin, &[v]) => v.asin().to_degrees(),
                    (Math::Acos, &[v]) => v.acos().to_degrees(),
                    (Math::Atan, &[v]) => v.atan().to_degrees(),
                    _ => 0.0,
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Unit {
    Number,
    /// Already a part of the channel's `100%`.
    Percent,
    Angle,
}

/// What a channel may be made of.
struct Names<'a> {
    keywords: Option<&'a [&'static str; 3]>,
    /// (`alpha()` has only that one.)
    alpha: bool,
    /// What `100%` is; `None` for a hue, which takes angles instead.
    whole: Option<f64>,
}

impl Names<'_> {
    fn key(&self, name: &str) -> Option<Node> {
        if self.alpha && name.eq_ignore_ascii_case("alpha") {
            return Some(Node::Key(3));
        }
        let k = self
            .keywords?
            .iter()
            .position(|k| name.eq_ignore_ascii_case(k))?;
        Some(Node::Key(k as u8))
    }

    fn atom(&self, token: &Token<'_>) -> Option<(Node, Unit)> {
        Some(match token {
            Token::Number { value, .. } => (Node::Number(f64::from(*value)), Unit::Number),
            Token::Percentage { unit_value, .. } => {
                let v = f64::from(*unit_value) * self.whole?;
                (Node::Number(v), Unit::Percent)
            }
            Token::Dimension { value, unit, .. } if self.whole.is_none() => {
                let v = f64::from(degrees(*value, unit)?);
                (Node::Number(v), Unit::Angle)
            }
            Token::Ident(id) => match &*id.to_ascii_lowercase() {
                "pi" => (Node::Number(std::f64::consts::PI), Unit::Number),
                "e" => (Node::Number(std::f64::consts::E), Unit::Number),
                "infinity" => (Node::Number(f64::INFINITY), Unit::Number),
                "-infinity" => (Node::Number(f64::NEG_INFINITY), Unit::Number),
                "nan" => (Node::Number(f64::NAN), Unit::Number),
                name => (self.key(name)?, Unit::Number),
            },
            _ => return None,
        })
    }

    fn sum(&self, input: &mut Parser<'_>) -> PResult<(Node, Unit)> {
        let (mut node, unit) = self.product(input)?;
        loop {
            let op = input.try_parse(|i| match i.next()? {
                Token::Delim('+') => Ok(true),
                Token::Delim('-') => Ok(false),
                _ => fail(),
            });
            let Ok(plus) = op else {
                return Ok((node, unit));
            };
            let (other, u) = self.product(input)?;
            if u != unit {
                return fail();
            }
            let both = Box::new([node, other]);
            node = if plus {
                Node::Sum(both)
            } else {
                Node::Difference(both)
            };
        }
    }

    fn product(&self, input: &mut Parser<'_>) -> PResult<(Node, Unit)> {
        let (mut node, mut unit) = self.factor(input)?;
        loop {
            let op = input.try_parse(|i| match i.next()? {
                Token::Delim('*') => Ok(true),
                Token::Delim('/') => Ok(false),
                _ => fail(),
            });
            let Ok(times) = op else {
                return Ok((node, unit));
            };
            let (other, u) = self.factor(input)?;
            match (unit, u) {
                (_, Unit::Number) => {}
                (Unit::Number, _) if times => unit = u,
                _ => return fail(),
            }
            let both = Box::new([node, other]);
            node = if times {
                Node::Product(both)
            } else {
                Node::Quotient(both)
            };
        }
    }

    fn factor(&self, input: &mut Parser<'_>) -> PResult<(Node, Unit)> {
        operand()?;
        match input.next()?.clone() {
            Token::ParenthesisBlock => input.parse_nested_block(|i| self.sum(i)),
            Token::Function(name) => self.function(&name, input),
            token => self.atom(&token).map_or_else(fail, Ok),
        }
    }

    /// The function `name`, whose arguments come next.
    fn function(&self, name: &str, input: &mut Parser<'_>) -> PResult<(Node, Unit)> {
        let (f, count) = match &*name.to_ascii_lowercase() {
            "calc" => return input.parse_nested_block(|i| self.sum(i)),
            "min" => (Math::Min, 0),
            "max" => (Math::Max, 0),
            "clamp" => (Math::Clamp, 3),
            "abs" => (Math::Abs, 1),
            "sign" => (Math::Sign, 1),
            "pow" => (Math::Pow, 2),
            "sqrt" => (Math::Sqrt, 1),
            "sin" => (Math::Sin, 1),
            "cos" => (Math::Cos, 1),
            "tan" => (Math::Tan, 1),
            "asin" => (Math::Asin, 1),
            "acos" => (Math::Acos, 1),
            "atan" => (Math::Atan, 1),
            _ => return fail(),
        };
        let args = input.parse_nested_block(|i| i.parse_comma_separated(|i| self.sum(i)))?;
        let unit = args[0].1;
        if (count > 0 && args.len() != count) || args.iter().any(|(_, u)| *u != unit) {
            return fail();
        }
        let round = matches!(f, Math::Sin | Math::Cos | Math::Tan);
        let back = matches!(f, Math::Asin | Math::Acos | Math::Atan);
        let numbers = back || matches!(f, Math::Pow | Math::Sqrt);
        if numbers && unit != Unit::Number || round && unit == Unit::Percent {
            return fail();
        }
        let radians = |n: Node| match unit {
            Unit::Angle if round => {
                let turn = Node::Number(std::f64::consts::PI / 180.0);
                Node::Product(Box::new([n, turn]))
            }
            _ => n,
        };
        let args: Vec<Node> = args.into_iter().map(|(n, _)| radians(n)).collect();
        let unit = match () {
            () if back => Unit::Angle,
            () if round || f == Math::Sign => Unit::Number,
            () => unit,
        };
        Ok((Node::Math(f, args.into()), unit))
    }

    /// One channel; `percent`: whether it is written as a percentage.
    fn channel(&self, input: &mut Parser<'_>) -> PResult<(Channel, Unit)> {
        begin_math();
        let state = input.state();
        let token = input.next()?.clone();
        if let Token::Ident(id) = &token {
            if id.eq_ignore_ascii_case("none") {
                return Ok((Channel::None, Unit::Number));
            }
            let key = self.key(id).map_or_else(fail, Ok)?;
            return Ok((Channel::Calc(key), Unit::Number));
        }
        let Token::Function(name) = &token else {
            let (node, unit) = self.atom(&token).map_or_else(fail, Ok)?;
            return Ok((Channel::Calc(node), unit));
        };
        if let Ok((node, unit)) = self.function(name, input)
            && (unit != Unit::Angle || self.whole.is_none())
        {
            return Ok((Channel::Calc(node), unit));
        }
        // (The functions that only know constants.)
        input.reset(&state);
        let (v, unit) = match input.try_parse(parse_number) {
            Ok(v) => (f64::from(v), Unit::Number),
            Err(_) => match self.whole {
                Some(whole) => (f64::from(parse_percentage(input)?) * whole, Unit::Percent),
                None => (f64::from(parse_angle(input)?), Unit::Angle),
            },
        };
        Ok((Channel::Calc(Node::Number(v)), unit))
    }
}

/// The arguments of the color function `name` (lowercase).
pub(crate) fn parse(name: &str, input: &mut Parser<'_>) -> PResult<ColorSpec> {
    Ok(expression(name, input)?.spec())
}

fn expression(name: &str, input: &mut Parser<'_>) -> PResult<Expr> {
    let expr = match name {
        "color-mix" => color_mix(input)?,
        "light-dark" => {
            let light = nested(input)?;
            input.expect_comma()?;
            Expr::LightDark(Box::new(light), Box::new(nested(input)?))
        }
        "contrast-color" => Expr::Contrast(Box::new(nested(input)?)),
        "alpha" => {
            input.expect_ident_matching("from")?;
            let origin = Box::new(nested(input)?);
            let names = Names {
                keywords: None,
                alpha: true,
                whole: Some(1.0),
            };
            input.expect_delim('/')?;
            Expr::Alpha(origin, names.channel(input)?.0)
        }
        _ => return function(name, input),
    };
    input.expect_exhausted()?;
    Ok(expr)
}

/// The canonical text of the function `name` with constant arguments;
/// `None` for a relative color and for one that keeps its `calc()`.
pub(crate) fn text(name: &str, input: &mut Parser<'_>) -> Option<String> {
    let start = input.state();
    let mut math = false;
    while let Ok(token) = input.next() {
        match token {
            Token::Function(_) => math = true,
            Token::Ident(id) if id.eq_ignore_ascii_case("from") => return None,
            _ => {}
        }
    }
    input.reset(&start);
    match function(name, input).ok()?.spec() {
        ColorSpec::Rgba(c) => Some(crate::cssom_value::rgb_text(
            f64::from(c.r),
            f64::from(c.g),
            f64::from(c.b),
            f64::from(c.a) / 255.0,
        )),
        ColorSpec::Modern(o, _) if !math => Some(o.css_text()),
        _ => None,
    }
}

fn nested(input: &mut Parser<'_>) -> PResult<Expr> {
    let start = input.state();
    if let Token::Function(name) = input.next()?.clone() {
        return input.parse_nested_block(|i| expression(&lower(&name), i));
    }
    input.reset(&start);
    Ok(Expr::Known(parse_color(input)?))
}

/// `rgb()` … `oklch()` and `color()`, relative or not.
fn function(name: &str, input: &mut Parser<'_>) -> PResult<Expr> {
    let origin = match input.try_parse(|i| i.expect_ident_matching("from")) {
        Ok(()) => Some(nested(input)?),
        Err(_) => None,
    };
    let function = if name == "color" {
        let space = Space::rectangular(&input.expect_ident()?.to_ascii_lowercase());
        space.map(|space| Function { space, plain: true })
    } else {
        Function::named(name)
    };
    let Some(function) = function else {
        return fail();
    };
    let keywords = function.keywords();
    let whole = function.whole();
    let hue = function.space.hue();
    let names = |k: usize| Names {
        keywords: origin.is_some().then_some(&keywords),
        alpha: origin.is_some(),
        whole: match k {
            3 => Some(1.0),
            k if Some(k) == hue => None,
            k => Some(whole[k]),
        },
    };
    let (first, u0) = names(0).channel(input)?;
    // The old syntax: commas, all numbers or all percentages, nothing missing.
    let old_function = !function.plain && matches!(function.space, Space::Srgb | Space::Hsl);
    let commas = old_function && origin.is_none() && input.try_parse(|i| i.expect_comma()).is_ok();
    let (second, u1) = names(1).channel(input)?;
    if commas {
        input.expect_comma()?;
    }
    let (third, u2) = names(2).channel(input)?;
    let alpha = if commas {
        let same = match function.space {
            Space::Hsl => u1 == Unit::Percent && u2 == Unit::Percent,
            _ => u0 == u1 && u1 == u2,
        };
        if !same || [&first, &second, &third].contains(&&Channel::None) {
            return fail();
        }
        match input.try_parse(|i| i.expect_comma()) {
            Ok(()) => Some(names(3).channel(input)?.0),
            Err(_) => None,
        }
    } else {
        match input.try_parse(|i| i.expect_delim('/')) {
            Ok(()) => Some(names(3).channel(input)?.0),
            Err(_) => None,
        }
    };
    if commas && alpha == Some(Channel::None) {
        return fail();
    }
    input.expect_exhausted()?;
    match origin {
        Some(origin) => {
            let alpha = alpha.unwrap_or(Channel::Calc(Node::Key(3)));
            Ok(Expr::Relative {
                function,
                origin: Box::new(origin),
                channels: Box::new([first, second, third, alpha]),
            })
        }
        None => {
            let keys = [0.0; 4];
            let v = [first, second, third].map(|c| c.eval(&keys));
            let a = alpha.map_or(1.0, |a| a.eval(&keys));
            Ok(Expr::Value(function.color(v, a, true)))
        }
    }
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
        let Some(space) = Space::of(&name) else {
            return fail();
        };
        let mut method = HueMethod::Shorter;
        if space.hue().is_some() {
            method = input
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
        }
        Ok(Interpolation { space, method })
    }

    /// What colors mix in unless told otherwise.
    pub(crate) const OKLAB: Interpolation = Interpolation {
        space: Space::Oklab,
        method: HueMethod::Shorter,
    };

    /// Plain sRGB: what gradients of legacy colors use anyway.
    pub(crate) fn is_srgb(self) -> bool {
        self.space == Space::Srgb
    }

    /// Canonical text.
    pub(crate) fn text(self) -> String {
        let space = self.space.name();
        match self.method {
            HueMethod::Shorter => format!("in {space}"),
            HueMethod::Longer => format!("in {space} longer hue"),
            HueMethod::Increasing => format!("in {space} increasing hue"),
            HueMethod::Decreasing => format!("in {space} decreasing hue"),
        }
    }

    /// The color at `t` (0..=1) between `a` and `b`.
    pub(crate) fn mix(
        self,
        a: (Color, Option<ColorOrigin>),
        b: (Color, Option<ColorOrigin>),
        t: f32,
    ) -> Color {
        let t = f64::from(t);
        let [a, b] = [a, b].map(|(c, o)| Val::of(c, o));
        self.mix_values(a, b, 1.0 - t, t).finish().0
    }

    /// `p` parts of `a` and `q` of `b`.
    fn mix_values(self, a: Val, b: Val, p: f64, q: f64) -> Val {
        let (a, b) = (a.into_space(self.space), b.into_space(self.space));
        let sum = p + q;
        let (p, q) = if sum > 0.0 {
            (p / sum, q / sum)
        } else {
            (0.5, 0.5)
        };
        // What one is missing it has from the other.
        let fill = |x: f64, y: f64| {
            (
                if x.is_nan() { y } else { x },
                if y.is_nan() { x } else { y },
            )
        };
        let hue = self.space.hue();
        let (a0, a1) = fill(a.a, b.a);
        let alpha = a0 * p + a1 * q;
        let (w0, w1) = (or_one(a0), or_one(a1));
        let whole = or_one(alpha);
        let v = [0, 1, 2].map(|k| {
            let (x, y) = fill(a.v[k], b.v[k]);
            if x.is_nan() {
                f64::NAN
            } else if Some(k) == hue {
                // (A hue has no share of the alpha.)
                (x * p + self.toward(x, y) * q).rem_euclid(360.0)
            } else if whole > 0.0 {
                (x * w0 * p + y * w1 * q) / whole
            } else {
                0.0
            }
        });
        // Shares that make less than 100% leave the rest transparent.
        let scale = if sum < 1.0 - 1e-6 { sum } else { 1.0 };
        Val {
            space: self.space,
            v,
            a: alpha * scale,
            legacy: false,
        }
    }

    /// The hue `b` as it is reached from `a`.
    fn toward(self, a: f64, b: f64) -> f64 {
        let d = b - a;
        let turn = match self.method {
            HueMethod::Shorter if d > 180.0 => -360.0,
            HueMethod::Shorter if d < -180.0 => 360.0,
            HueMethod::Longer if 0.0 < d && d < 180.0 => -360.0,
            HueMethod::Longer if -180.0 < d && d <= 0.0 => 360.0,
            HueMethod::Increasing if d < 0.0 => 360.0,
            HueMethod::Decreasing if d > 0.0 => -360.0,
            _ => 0.0,
        };
        b + turn
    }
}

/// `p` parts of `a` and `q` of `b`, in oklab (animations; `p` and `q` may
/// be more than all of it).
pub(crate) fn mix_oklab(
    a: (Color, Option<ColorOrigin>),
    b: (Color, Option<ColorOrigin>),
    p: f32,
    q: f32,
) -> (Color, Option<ColorOrigin>) {
    let [a, b] = [a, b].map(|(c, o)| Val::of(c, o).into_space(Space::Oklab));
    let (p, q) = (f64::from(p), f64::from(q));
    let (wa, wb) = (or_one(a.a) * p, or_one(b.a) * q);
    let alpha = (wa + wb).clamp(0.0, 1.0);
    let mut v = [0, 1, 2].map(|k| {
        if alpha > 0.0 {
            (or_zero(a.v[k]) * wa + or_zero(b.v[k]) * wb) / alpha
        } else {
            0.0
        }
    });
    v[0] = v[0].clamp(0.0, 1.0);
    Val {
        space: Space::Oklab,
        v,
        a: alpha,
        legacy: false,
    }
    .finish()
}

fn or_one(v: f64) -> f64 {
    if v.is_nan() { 1.0 } else { v }
}

/// `color-mix([in <space> [<hue> hue]?,]? <color> <p>?, <color> <p>?)`.
fn color_mix(input: &mut Parser<'_>) -> PResult<Expr> {
    // The space may be left out: oklab.
    let start = input.state();
    let with = match Interpolation::parse(input) {
        Ok(i) => {
            input.expect_comma()?;
            i
        }
        Err(_) => {
            input.reset(&start);
            Interpolation::OKLAB
        }
    };
    let (first, p) = mix_item(input)?;
    input.expect_comma()?;
    let (second, q) = mix_item(input)?;
    let shares = match (p, q) {
        (None, None) => [0.5, 0.5],
        (Some(p), None) => [p, 1.0 - p],
        (None, Some(q)) => [1.0 - q, q],
        (Some(p), Some(q)) => [p, q],
    };
    Ok(Expr::Mix {
        with,
        colors: Box::new([first, second]),
        shares,
    })
}

fn mix_item(input: &mut Parser<'_>) -> PResult<(Expr, Option<f32>)> {
    let share = |i: &mut Parser<'_>| {
        let start = i.state();
        let calc = matches!(i.next()?, Token::Function(_));
        i.reset(&start);
        let p = parse_percentage(i)?;
        // (What `calc()` gives is brought into the range.)
        if calc {
            Ok(p.clamp(0.0, 1.0))
        } else if (0.0..=1.0).contains(&p) {
            Ok(p)
        } else {
            fail()
        }
    };
    let before = input.try_parse(share).ok();
    let color = nested(input)?;
    let after = if before.is_none() {
        input.try_parse(share).ok()
    } else {
        None
    };
    Ok((color, before.or(after)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(s: &str) -> ColorSpec {
        Parser::new(s).parse_entirely(parse_color).expect(s)
    }

    fn rgba(s: &str) -> Color {
        match spec(s) {
            ColorSpec::Rgba(c) | ColorSpec::Modern(_, c) => c,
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
            rgba("rgb(from rgb(10 20 30) calc(r * 2) g 40 / alpha)"),
            Color::rgb(20, 20, 40)
        );
        assert!(
            Parser::new("rgb(from red 10deg g b)")
                .parse_entirely(parse_color)
                .is_err()
        );
    }

    /// What depends on the element is computed for it.
    #[test]
    fn colors_of_the_element() {
        let of = |s: &str, scheme| spec(s).resolve(Color::rgb(0, 0, 255), scheme);
        let mix = "color-mix(in srgb, light-dark(#000, #fff) 10%, transparent)";
        assert_eq!(of(mix, ColorScheme::Light), Color::rgba(0, 0, 0, 26));
        assert_eq!(of(mix, ColorScheme::Dark), Color::rgba(255, 255, 255, 26));
        let relative = "rgb(from light-dark(red, currentcolor) r g b / 50%)";
        assert_eq!(
            of(relative, ColorScheme::Light),
            Color::rgba(255, 0, 0, 128)
        );
        assert_eq!(of(relative, ColorScheme::Dark), Color::rgba(0, 0, 255, 128));
        assert_eq!(
            of("contrast-color(currentcolor)", ColorScheme::Light),
            Color::WHITE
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
        for white in ["display-p3", "rec2020", "a98-rgb", "prophoto-rgb"] {
            assert_eq!(rgba(&format!("color({white} 1 1 1)")), Color::WHITE);
        }
        // A missing channel comes from the other color.
        assert_eq!(
            rgba("color-mix(in hsl, hsl(none none none), hsl(30deg 40% 80%))"),
            rgba("hsl(30deg 40% 80%)")
        );
    }
}
