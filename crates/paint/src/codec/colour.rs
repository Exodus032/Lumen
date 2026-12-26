//! What the samples mean: code points (`nclx`, the AV1 sequence header) and
//! ICC profiles, and the way from there to sRGB.

use std::sync::LazyLock;

/// Code points of ISO/IEC 23091-2.
#[derive(Clone, Copy, Debug)]
pub struct Cicp {
    pub primaries: u16,
    pub transfer: u16,
    pub matrix: u16,
    pub full_range: bool,
}

/// What an image item states.
#[derive(Default)]
pub struct Colours {
    pub cicp: Option<Cicp>,
    pub icc: Option<Icc>,
}

impl Colours {
    pub fn icc(icc: Option<Icc>) -> Colours {
        Colours { cicp: None, icc }
    }

    /// PNG's `gAMA` and `cHRM` chunks: the exponent of the coded values and
    /// the chromaticities of red, green, blue and white.
    pub fn stated(gamma: f32, points: Option<[[f32; 2]; 4]>) -> Colours {
        if !(gamma > 0.0 && gamma.is_finite()) || points.is_none() && (gamma - 0.4545).abs() < 0.001
        {
            // (That alone is meant to be sRGB.)
            return Colours::default();
        }
        let curve = Curve::gamma(1.0 / gamma);
        let to_xyz = points.map_or(SRGB_TO_XYZ, rgb_to_xyz);
        // (As if it were a profile, but for its white.)
        Colours::icc(Some(Icc {
            curves: [curve.clone(), curve.clone(), curve],
            to_xyz,
            from_xyz: XYZ_TO_SRGB,
            gray: false,
        }))
    }

    /// The way to sRGB for samples that are sRGB if nothing is stated.
    pub fn conversion(&self) -> Option<ToSrgb> {
        self.to_srgb(&self.cicp.unwrap_or(Cicp {
            primaries: 1,
            transfer: 13,
            matrix: 0,
            full_range: true,
        }))
    }

    /// A profile for the other kind of picture says nothing.
    pub fn is_gray(&self) -> Option<bool> {
        self.icc.as_ref().map(|icc| icc.gray)
    }

    pub fn is_empty(&self) -> bool {
        self.cicp.is_none() && self.icc.is_none()
    }

    /// The container's code points win over the stream's.
    pub fn cicp(&self, stream: lumen_av1::Colour) -> Cicp {
        self.cicp.unwrap_or(Cicp {
            primaries: stream.primaries,
            transfer: stream.transfer,
            matrix: stream.matrix,
            full_range: stream.full_range,
        })
    }

    /// `None` when the values are sRGB already.
    pub fn to_srgb(&self, cicp: &Cicp) -> Option<ToSrgb> {
        let to = match &self.icc {
            Some(icc) => ToSrgb::new(&icc.curves, icc.to_xyz, icc.from_xyz),
            None => {
                let curve = transfer(cicp.transfer);
                let primaries = primaries(cicp.primaries);
                if primaries.is_none() && matches!(curve, Curve::Srgb) {
                    // (Most pictures: no tables for them.)
                    return None;
                }
                let to_xyz = primaries.map_or(SRGB_TO_XYZ, rgb_to_xyz);
                ToSrgb::new(&[curve.clone(), curve.clone(), curve], to_xyz, XYZ_TO_SRGB)
            }
        };
        (!to.changes_nothing()).then_some(to)
    }
}

type Matrix = [[f32; 3]; 3];

const SRGB_TO_XYZ: Matrix = [
    [0.412_390_8, 0.357_584_3, 0.180_480_8],
    [0.212_639, 0.715_168_7, 0.072_192_3],
    [0.019_330_8, 0.119_194_8, 0.950_532_2],
];
const XYZ_TO_SRGB: Matrix = [
    [3.240_97, -1.537_383_2, -0.498_610_8],
    [-0.969_243_6, 1.875_967_5, 0.041_555],
    [0.055_630_1, -0.203_976_9, 1.056_971_5],
];
/// From the D50 white of ICC profiles (Bradford).
const XYZ_D50_TO_SRGB: Matrix = [
    [3.133_856, -1.616_866_7, -0.490_614_6],
    [-0.978_768_4, 1.916_141_5, 0.033_454],
    [0.071_945_3, -0.228_991_4, 1.405_242_7],
];

/// A curve from coded to linear values, both 0 to 1.
#[derive(Clone, Debug)]
pub enum Curve {
    Srgb,
    /// `(a·x + b)^g + e` from `d` on, `c·x + f` below: g, a, b, c, d, e, f.
    Formula([f32; 7]),
    Table(Vec<u16>),
    /// High dynamic range, in units of 10,000 cd/m².
    Pq,
    Hlg,
}

impl Curve {
    fn is_hdr(&self) -> bool {
        matches!(self, Curve::Pq | Curve::Hlg)
    }

    fn gamma(gamma: f32) -> Curve {
        Curve::Formula([gamma, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0])
    }

    fn linear(&self, x: f32) -> f32 {
        match self {
            Curve::Srgb if x <= 0.040_45 => x / 12.92,
            Curve::Srgb => ((x + 0.055) / 1.055).powf(2.4),
            &Curve::Formula([g, a, b, c, d, e, f]) => {
                if x >= d {
                    (a * x + b).max(0.0).powf(g) + e
                } else {
                    c * x + f
                }
            }
            Curve::Table(table) => {
                let at = x * (table.len() - 1) as f32;
                let low = at as usize;
                let value = |i: usize| f32::from(table[i.min(table.len() - 1)]) / 65535.0;
                value(low) + (value(low + 1) - value(low)) * at.fract()
            }
            Curve::Pq => pq(x),
            Curve::Hlg => {
                let scene = if x <= 0.5 {
                    x * x / 3.0
                } else {
                    (((x - 0.559_910_7) / 0.178_832_8).exp() + 0.284_668_9) / 12.0
                };
                // On a display of 1,000 cd/m².
                scene.powf(1.2) / 10.0
            }
        }
    }
}

/// SMPTE ST 2084, as a part of its 10,000 cd/m².
fn pq(x: f32) -> f32 {
    let p = x.powf(1.0 / 78.843_75);
    let low = (p - 0.835_937_5).max(0.0);
    (low / (18.851_563 - 18.6875 * p)).powf(1.0 / 0.159_301_76)
}

fn transfer(code: u16) -> Curve {
    match code {
        4 => Curve::gamma(2.2),
        5 => Curve::gamma(2.8),
        7 => Curve::Formula([
            1.0 / 0.45,
            1.0 / 1.1115,
            0.1115 / 1.1115,
            0.25,
            0.0912,
            0.0,
            0.0,
        ]),
        8 => Curve::gamma(1.0),
        16 => Curve::Pq,
        18 => Curve::Hlg,
        // (BT.709 too, as in Chrome.)
        _ => Curve::Srgb,
    }
}

/// The chromaticities of red, green, blue and white; `None`: sRGB's.
fn primaries(code: u16) -> Option<[[f32; 2]; 4]> {
    const D65: [f32; 2] = [0.3127, 0.329];
    Some(match code {
        5 => [[0.64, 0.33], [0.29, 0.6], [0.15, 0.06], D65],
        6 | 7 => [[0.63, 0.34], [0.31, 0.595], [0.155, 0.07], D65],
        9 => [[0.708, 0.292], [0.17, 0.797], [0.131, 0.046], D65],
        12 => [[0.68, 0.32], [0.265, 0.69], [0.15, 0.06], D65],
        22 => [[0.63, 0.34], [0.295, 0.605], [0.155, 0.077], D65],
        _ => return None,
    })
}

fn rgb_to_xyz(points: [[f32; 2]; 4]) -> Matrix {
    let column = |[x, y]: [f32; 2]| [x / y, 1.0, (1.0 - x - y) / y];
    let [r, g, b, white] = points.map(column);
    let m = [0, 1, 2].map(|i| [r[i], g[i], b[i]]);
    let scale = apply(&inverse(&m), white);
    m.map(|row| [row[0] * scale[0], row[1] * scale[1], row[2] * scale[2]])
}

fn inverse(m: &Matrix) -> Matrix {
    let minor = |r: usize, c: usize| {
        let (r1, r2, c1, c2) = ((r + 1) % 3, (r + 2) % 3, (c + 1) % 3, (c + 2) % 3);
        m[r1][c1] * m[r2][c2] - m[r1][c2] * m[r2][c1]
    };
    let det = (0..3).map(|c| m[0][c] * minor(0, c)).sum::<f32>();
    [0, 1, 2].map(|r| [0, 1, 2].map(|c| minor(c, r) / det))
}

fn apply(m: &Matrix, v: [f32; 3]) -> [f32; 3] {
    m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

/// The luma weights of red and blue for a matrix that has them.
pub fn luma_weights(cicp: &Cicp) -> Option<(f32, f32)> {
    Some(match cicp.matrix {
        1 => (0.2126, 0.0722),
        4 => (0.3, 0.11),
        // Unspecified means BT.601, as in libavif.
        2 | 5 | 6 => (0.299, 0.114),
        7 => (0.212, 0.087),
        9 => (0.2627, 0.0593),
        // Derived from the primaries.
        12 => {
            let to_xyz = primaries(cicp.primaries).map_or(SRGB_TO_XYZ, rgb_to_xyz);
            (to_xyz[1][0], to_xyz[1][2])
        }
        _ => return None,
    })
}

/// High dynamic range as a part of the screen's: a straight line up to about
/// 200 cd/m², then ever less. (Fitted to what Chrome shows.)
fn tone(light: f32) -> f32 {
    const KNEE: f32 = 0.6;
    let x = light * 10_000.0 / 203.0 * 0.6;
    if x <= KNEE {
        return x;
    }
    let over = (x - KNEE) / (1.0 - KNEE);
    KNEE + (1.0 - KNEE) * over / (1.0 + over)
}

/// Steps of linear light on the way back to sRGB.
const STEPS: usize = 4096;

/// Coded values of one colour space to sRGB.
pub struct ToSrgb {
    linear: [Box<[f32; 256]>; 3],
    matrix: Matrix,
    hdr: bool,
}

/// Coded sRGB by the square root of the linear value, which spreads the dark
/// ones.
static CODED: LazyLock<Box<[u8]>> = LazyLock::new(|| {
    let coded = |i: usize| {
        let x = (i as f32 / (STEPS - 1) as f32).powi(2);
        let y = if x <= 0.003_130_8 {
            x * 12.92
        } else {
            1.055 * x.powf(1.0 / 2.4) - 0.055
        };
        (y * 255.0).round() as u8
    };
    (0..STEPS).map(coded).collect()
});

impl ToSrgb {
    fn new(curves: &[Curve; 3], to_xyz: Matrix, from_xyz: Matrix) -> ToSrgb {
        let table =
            |curve: &Curve| Box::new(std::array::from_fn(|i| curve.linear(i as f32 / 255.0)));
        let column = |c: usize| apply(&from_xyz, [to_xyz[0][c], to_xyz[1][c], to_xyz[2][c]]);
        let [r, g, b] = [column(0), column(1), column(2)];
        ToSrgb {
            linear: [table(&curves[0]), table(&curves[1]), table(&curves[2])],
            matrix: [0, 1, 2].map(|i| [r[i], g[i], b[i]]),
            hdr: curves[0].is_hdr(),
        }
    }

    pub fn convert(&self, rgb: [u8; 3]) -> [u8; 3] {
        let linear = |c: usize| self.linear[c][usize::from(rgb[c])];
        let mut light = apply(&self.matrix, [linear(0), linear(1), linear(2)]);
        if self.hdr {
            let most = light.iter().copied().fold(1e-6, f32::max);
            light = light.map(|x| x * tone(most) / most);
        }
        light.map(|x| {
            let at = x.clamp(0.0, 1.0).sqrt() * (STEPS - 1) as f32;
            CODED[(at + 0.5) as usize]
        })
    }

    /// Most files state sRGB in one way or another.
    fn changes_nothing(&self) -> bool {
        const LEVELS: [u8; 6] = [0, 30, 90, 150, 210, 255];
        LEVELS.iter().all(|&r| {
            LEVELS.iter().all(|&g| {
                LEVELS.iter().all(|&b| {
                    let out = self.convert([r, g, b]);
                    [r, g, b].iter().zip(out).all(|(a, b)| a.abs_diff(b) <= 1)
                })
            })
        })
    }
}

/// An ICC profile that is made of curves and a matrix, or of one curve.
pub struct Icc {
    curves: [Curve; 3],
    to_xyz: Matrix,
    from_xyz: Matrix,
    gray: bool,
}

/// sRGB's colours with the D50 white of ICC profiles.
const SRGB_TO_XYZ_D50: Matrix = [
    [0.436_065_7, 0.385_151_5, 0.143_078_4],
    [0.222_493_2, 0.716_887, 0.060_619_8],
    [0.013_923_9, 0.097_081_4, 0.714_099_4],
];

impl Icc {
    pub fn is_gray(&self) -> bool {
        self.gray
    }

    /// `None` for other kinds of profiles: the image is taken as it is.
    pub fn parse(profile: &[u8]) -> Option<Icc> {
        let word = |data: &[u8], at: usize| -> Option<u32> {
            Some(u32::from_be_bytes(*data.get(at..)?.first_chunk()?))
        };
        let gray = profile.get(16..20)? == b"GRAY";
        if !gray && profile.get(16..20)? != b"RGB " || profile.get(20..24)? != b"XYZ " {
            return None;
        }
        let tags = profile.get(132..)?.as_chunks::<12>().0;
        let tags = &tags[..tags.len().min(word(profile, 128)? as usize)];
        let tag = |name: &[u8; 4]| {
            let tag = tags.iter().find(|tag| tag.starts_with(name))?;
            let at = word(tag, 4)? as usize;
            profile.get(at..at.checked_add(word(tag, 8)? as usize)?)
        };
        // Whatever has a table (`A2B0`) means that, not the matrix.
        if tag(b"A2B0").is_some() {
            return None;
        }
        let fixed = |data: &[u8], at: usize| Some(word(data, at)? as i32 as f32 / 65536.0);
        let column = |name| {
            let xyz = tag(name)?;
            Some([fixed(xyz, 8)?, fixed(xyz, 12)?, fixed(xyz, 16)?])
        };
        let curve = |name| {
            let data = tag(name)?;
            match data.get(..4)? {
                b"curv" => match word(data, 8)? as usize {
                    0 => Some(Curve::gamma(1.0)),
                    1 => {
                        let gamma = u16::from_be_bytes(*data.get(12..)?.first_chunk()?);
                        Some(Curve::gamma(f32::from(gamma) / 256.0))
                    }
                    count => {
                        let table = data.get(12..12_usize.checked_add(count.checked_mul(2)?)?)?;
                        let table = table.as_chunks::<2>().0;
                        Some(Curve::Table(
                            table.iter().map(|v| u16::from_be_bytes(*v)).collect(),
                        ))
                    }
                },
                b"para" => {
                    let kind = u16::from_be_bytes(*data.get(8..)?.first_chunk()?);
                    let count = *[1, 3, 4, 5, 7].get(usize::from(kind))?;
                    let mut p = [0.0; 7];
                    for (i, value) in p[..count].iter_mut().enumerate() {
                        *value = fixed(data, 12 + 4 * i)?;
                    }
                    let [g, a, b, c, d, e, f] = p;
                    Some(Curve::Formula(match kind {
                        0 => [g, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0],
                        1 => [g, a, b, 0.0, -b / a, 0.0, 0.0],
                        2 => [g, a, b, 0.0, -b / a, c, c],
                        3 => [g, a, b, c, d, 0.0, 0.0],
                        _ => [g, a, b, c, d, e, f],
                    }))
                }
                _ => None,
            }
        };
        if gray {
            let curve = curve(b"kTRC")?;
            return Some(Icc {
                curves: [curve.clone(), curve.clone(), curve],
                to_xyz: SRGB_TO_XYZ_D50,
                from_xyz: XYZ_D50_TO_SRGB,
                gray,
            });
        }
        let (r, g, b) = (column(b"rXYZ")?, column(b"gXYZ")?, column(b"bXYZ")?);
        Some(Icc {
            curves: [curve(b"rTRC")?, curve(b"gTRC")?, curve(b"bTRC")?],
            to_xyz: [0, 1, 2].map(|i| [r[i], g[i], b[i]]),
            from_xyz: XYZ_D50_TO_SRGB,
            gray,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cicp(primaries: u16, transfer: u16) -> Cicp {
        Cicp {
            primaries,
            transfer,
            matrix: 1,
            full_range: true,
        }
    }

    #[test]
    fn wider_gamuts_become_srgb() {
        let colours = Colours::default();
        // Unspecified, sRGB, and BT.709 (which Chrome takes for sRGB).
        for (primaries, transfer) in [(2, 2), (1, 13), (1, 1)] {
            assert!(colours.to_srgb(&cicp(primaries, transfer)).is_none());
        }
        let p3 = colours.to_srgb(&cicp(12, 13)).expect("a change");
        for (from, to) in [([200, 100, 50], P3_ORANGE), ([60, 120, 180], P3_BLUE)] {
            let got = p3.convert(from);
            assert!(
                got.iter().zip(to).all(|(a, b)| a.abs_diff(b) <= 1),
                "{from:?}: {got:?}"
            );
        }
        assert_eq!(p3.convert([255; 3]), [255; 3]);
    }

    /// Computed with the matrix of CSS Color 4.
    const P3_ORANGE: [u8; 3] = [215, 93, 31];
    const P3_BLUE: [u8; 3] = [30, 122, 185];

    /// An ICC profile of sRGB's colours with a plain gamma curve.
    #[test]
    fn matrix_profiles_are_read() {
        let mut profile = vec![0; 132];
        profile[16..24].copy_from_slice(b"RGB XYZ ");
        let fixed = |v: f32| ((v * 65536.0) as i32).to_be_bytes();
        let xyz = |v: [f32; 3]| [&b"XYZ \0\0\0\0"[..], &v.map(fixed).concat()].concat();
        let curve = b"curv\0\0\0\0\0\0\0\x01\x01\x00\0\0".to_vec();
        let tags = [
            (b"rXYZ", xyz([0.4361, 0.2225, 0.0139])),
            (b"gXYZ", xyz([0.3851, 0.7169, 0.0971])),
            (b"bXYZ", xyz([0.1431, 0.0606, 0.7141])),
            (b"rTRC", curve.clone()),
            (b"gTRC", curve.clone()),
            (b"bTRC", curve),
        ];
        profile[128..].copy_from_slice(&(tags.len() as u32).to_be_bytes());
        let mut at = 132 + 12 * tags.len();
        for (name, data) in &tags {
            profile.extend_from_slice(*name);
            profile.extend((at as u32).to_be_bytes());
            profile.extend((data.len() as u32).to_be_bytes());
            at += data.len();
        }
        profile.extend(tags.iter().flat_map(|(_, data)| data));
        let colours = Colours {
            cicp: None,
            icc: Icc::parse(&profile),
        };
        let linear = colours.to_srgb(&cicp(1, 13)).expect("a change");
        // Half the light is 188 in sRGB.
        let gray = linear.convert([128; 3]);
        assert!(gray.iter().all(|v| v.abs_diff(188) <= 1), "{gray:?}");
        for len in 0..profile.len() {
            assert!(Icc::parse(&profile[..len]).is_none(), "{len}");
        }
    }
}
