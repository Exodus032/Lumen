//! From a video's own colours to those of an sRGB screen: primaries, transfer
//! curves and the tone mapping of high dynamic range, as Chromium shows them.
//!
//! Most videos need none of it ([`Look::needed`]): BT.709 values go to the
//! screen as they are.

use crate::mp4::{Colour, Matrix};

/// Steps of a coded value in the tables: those of 10 bits.
pub const LEVELS: usize = 1024;
/// Steps of linear light on the way back, by its square root.
const STEPS: usize = 4096;
/// Steps of the luminance for the HLG display curve, by its square root.
const GLOW_STEPS: usize = 1024;

/// Diffuse white of high dynamic range in cd/m² (ITU-R BT.2408).
const WHITE: f32 = 203.0;
/// The brightest value of a PQ video that does not state one, and of HLG.
const PEAK: u16 = 1000;
/// What the tone curve leaves of diffuse white. (Fitted, with [`BEND`], to
/// Chromium's pictures: 0.6 of 255 steps off on average.)
const WHITE_TO: f32 = 0.488;
const BEND: f32 = 0.65;

/// Which colours a video has, as far as they matter for showing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    primaries: u8,
    transfer: u8,
    /// cd/m², of PQ only.
    peak: u16,
}

/// sRGB, or what is shown as if it were.
pub const PLAIN: Look = Look {
    primaries: 1,
    transfer: 1,
    peak: 0,
};

const GAMMA_22: u8 = 4;
const GAMMA_28: u8 = 5;
const SMPTE_240: u8 = 7;
const LINEAR: u8 = 8;
const PQ: u8 = 16;
const HLG: u8 = 18;

impl Look {
    /// What is not stated follows from the matrix.
    pub fn of(colour: &Colour) -> Look {
        let implied = match colour.matrix {
            Some(Matrix::Bt601) => 6,
            Some(Matrix::Smpte240) => 7,
            Some(Matrix::Bt2020) => 9,
            Some(Matrix::Bt709) | None => 1,
        };
        let primaries = match colour.primaries.unwrap_or(implied) {
            // SMPTE 170M and 240M have the same.
            6 | 7 => 6,
            // (The others: too rare, or those of BT.709.)
            known @ (4 | 5 | 9 | 11 | 12) => known,
            _ => 1,
        };
        let transfer = match (colour.transfer, implied) {
            (Some(known @ (GAMMA_22 | GAMMA_28 | SMPTE_240 | LINEAR | PQ | HLG)), _) => known,
            (None, 7) => SMPTE_240,
            // BT.709 and its kin too, as in Chromium.
            _ => 1,
        };
        let peak = match transfer {
            PQ => colour.peak.filter(|&p| p > 0).unwrap_or(PEAK),
            _ => 0,
        };
        Look {
            primaries,
            transfer,
            peak,
        }
    }

    pub fn needed(&self) -> bool {
        (self.primaries, self.transfer) != (PLAIN.primaries, PLAIN.transfer)
    }

    /// The usual colours of small pictures, which every reader of BT.601
    /// samples assumes.
    pub fn is_bt601(&self) -> bool {
        (self.primaries, self.transfer) == (6, 1)
    }

    pub fn is_hdr(&self) -> bool {
        matches!(self.transfer, PQ | HLG)
    }
}

pub(crate) type Rows = [[f32; 3]; 3];

/// What linear light of BT.601's red, green and blue is on the screen.
pub(crate) fn screen_of_bt601() -> Rows {
    let (source, back) = (to_xyz(6), inverse(&to_xyz(1)));
    let columns = [0, 1, 2].map(|c| apply(&back, [source[0][c], source[1][c], source[2][c]]));
    [0, 1, 2].map(|r| columns.map(|column| column[r]))
}

/// Columns: X, Y and Z of red, green and blue.
fn to_xyz(primaries: u8) -> Rows {
    const D65: [f32; 2] = [0.3127, 0.329];
    let points = match primaries {
        4 => [[0.67, 0.33], [0.21, 0.71], [0.14, 0.08], [0.31, 0.316]],
        5 => [[0.64, 0.33], [0.29, 0.6], [0.15, 0.06], D65],
        6 => [[0.63, 0.34], [0.31, 0.595], [0.155, 0.07], D65],
        9 => [[0.708, 0.292], [0.17, 0.797], [0.131, 0.046], D65],
        11 => [[0.68, 0.32], [0.265, 0.69], [0.15, 0.06], [0.314, 0.351]],
        12 => [[0.68, 0.32], [0.265, 0.69], [0.15, 0.06], D65],
        _ => [[0.64, 0.33], [0.3, 0.6], [0.15, 0.06], D65],
    };
    let [r, g, b, white] = points.map(|[x, y]: [f32; 2]| [x / y, 1.0, (1.0 - x - y) / y]);
    let m = [0, 1, 2].map(|i| [r[i], g[i], b[i]]);
    let scale = apply(&inverse(&m), white);
    m.map(|row| [row[0] * scale[0], row[1] * scale[1], row[2] * scale[2]])
}

fn inverse(m: &Rows) -> Rows {
    let minor = |r: usize, c: usize| {
        let (r1, r2, c1, c2) = ((r + 1) % 3, (r + 2) % 3, (c + 1) % 3, (c + 2) % 3);
        m[r1][c1] * m[r2][c2] - m[r1][c2] * m[r2][c1]
    };
    let det = (0..3).map(|c| m[0][c] * minor(0, c)).sum::<f32>();
    [0, 1, 2].map(|r| [0, 1, 2].map(|c| minor(c, r) / det))
}

fn apply(m: &Rows, v: [f32; 3]) -> [f32; 3] {
    m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

/// Linear light of a coded value (0 to 1): a part of white, for high dynamic
/// range of diffuse white. That of HLG still lacks the display's curve.
fn linear(transfer: u8, x: f32) -> f32 {
    match transfer {
        GAMMA_22 => x.powf(2.2),
        GAMMA_28 => x.powf(2.8),
        SMPTE_240 if x < 0.0912 => x / 4.0,
        SMPTE_240 => ((x + 0.1115) / 1.1115).powf(1.0 / 0.45),
        LINEAR => x,
        PQ => {
            let p = x.powf(1.0 / 78.843_75);
            let low = (p - 0.835_937_5).max(0.0);
            (low / (18.851_563 - 18.6875 * p)).powf(1.0 / 0.159_301_76) * 10_000.0 / WHITE
        }
        HLG if x <= 0.5 => x * x / 3.0,
        HLG => (((x - 0.559_910_7) / 0.178_832_77).exp() + 0.284_668_92) / 12.0,
        _ if x <= 0.040_45 => x / 12.92,
        _ => ((x + 0.055) / 1.055).powf(2.4),
    }
}

/// The tone curve: a straight line up to diffuse white, then a quadratic
/// Bézier curve to the peak (the reference white tone mapping of SMPTE
/// ST 2094-50).
struct Tone {
    /// `a·t² + b·t = light − 1` along the curve.
    a: f32,
    b: f32,
    /// `WHITE_TO + c·t + d·t²` is what comes out.
    c: f32,
    d: f32,
    peak: f32,
}

impl Tone {
    fn new(peak: u16) -> Tone {
        let peak = (f32::from(peak) / WHITE).max(1.01);
        // The point between the two ends that pulls the curve, on the line
        // through the first.
        let x = (1.0 - BEND) + BEND / WHITE_TO;
        let y = (1.0 - BEND) * WHITE_TO + BEND;
        // (The curve must not turn back for a low peak.)
        let x = x.min((1.0 + peak) / 2.0);
        Tone {
            a: 1.0 - 2.0 * x + peak,
            b: 2.0 * (x - 1.0),
            c: 2.0 * (y - WHITE_TO),
            d: WHITE_TO - 2.0 * y + 1.0,
            peak,
        }
    }

    /// What to multiply a colour with whose brightest part is `light`.
    fn gain(&self, light: f32) -> f32 {
        if light <= 1.0 {
            return WHITE_TO;
        }
        if light >= self.peak {
            return 1.0 / light;
        }
        let rest = light - 1.0;
        // (A form without a division by `a`, which may be 0.)
        let t = 2.0 * rest / (self.b + (self.b * self.b + 4.0 * self.a * rest).sqrt());
        (WHITE_TO + t * (self.c + t * self.d)) / light
    }
}

/// The way of one [`Look`] to the screen.
pub struct ToScreen {
    pub look: Look,
    /// Per coded value of red, green and blue: its part of the three screen
    /// colours and of the luminance.
    parts: Box<[[[f32; 4]; LEVELS]; 3]>,
    /// Factor for the brightest coded value (without the HLG display's).
    gain: Box<[f32]>,
    hlg: Option<Hlg>,
    coded: Box<[u8]>,
}

/// The display's own curve depends on the luminance.
struct Hlg {
    light: Box<[f32]>,
    glow: Box<[f32]>,
    /// The tone curve's factor, by the square root of the light.
    tone: Box<[f32]>,
}

/// Pixels that are worked on at a time, step by step: each a loop the
/// compiler turns into vector code.
const BLOCK: usize = 16;

/// `value` (0 to `last`) as the nearest index into a table of a power of two.
fn index(value: f32, last: usize) -> usize {
    // Adding it leaves the rounded value in the lowest bits.
    const WHOLE: f32 = 12_582_912.0;
    (value + WHOLE).to_bits() as usize & last
}

impl ToScreen {
    pub fn new(look: Look) -> ToScreen {
        let light: Box<[f32]> = (0..LEVELS)
            .map(|i| linear(look.transfer, i as f32 / (LEVELS - 1) as f32))
            .collect();
        let source = to_xyz(look.primaries);
        let back = inverse(&to_xyz(1));
        let mut parts = vec![[[0.0; 4]; LEVELS]; 3];
        for (c, part) in parts.iter_mut().enumerate() {
            let xyz = [source[0][c], source[1][c], source[2][c]];
            let [r, g, b] = apply(&back, xyz);
            for (out, light) in part.iter_mut().zip(&light) {
                *out = [r * light, g * light, b * light, xyz[1] * light];
            }
        }
        let gain = if look.transfer == PQ {
            let tone = Tone::new(look.peak);
            light.iter().map(|&light| tone.gain(light)).collect()
        } else {
            Box::default()
        };
        let coded = |i: usize| {
            let x = (i as f32 / (STEPS - 1) as f32).powi(2);
            let y = if x <= 0.003_130_8 {
                x * 12.92
            } else {
                1.055 * x.powf(1.0 / 2.4) - 0.055
            };
            (y * 255.0).round() as u8
        };
        let hlg = (look.transfer == HLG).then(|| Hlg {
            light,
            // On a display of 1,000 cd/m².
            glow: (0..GLOW_STEPS)
                .map(|i| {
                    let luminance = (i as f32 / (GLOW_STEPS - 1) as f32).powi(2);
                    luminance.powf(0.2) * f32::from(PEAK) / WHITE
                })
                .collect(),
            tone: {
                let tone = Tone::new(PEAK);
                (0..STEPS)
                    .map(|i| {
                        let part = i as f32 / (STEPS - 1) as f32;
                        tone.gain(part * part * f32::from(PEAK) / WHITE)
                    })
                    .collect()
            },
        });
        ToScreen {
            look,
            parts: parts.try_into().unwrap_or_else(|_| unreachable!()),
            gain,
            hlg,
            coded: (0..STEPS).map(coded).collect(),
        }
    }

    /// Opaque sRGB pixels of the coded values (below [`LEVELS`]) `r`, `g` and
    /// `b`.
    pub fn row(&self, r: &[u16], g: &[u16], b: &[u16], out: &mut [u8]) {
        let blocks = r.chunks(BLOCK).zip(g.chunks(BLOCK)).zip(b.chunks(BLOCK));
        for (out, ((r, g), b)) in out.chunks_mut(4 * BLOCK).zip(blocks) {
            self.block(r, g, b, out);
        }
    }

    fn block(&self, r: &[u16], g: &[u16], b: &[u16], out: &mut [u8]) {
        let [red, green, blue] = &*self.parts;
        let mut lights = [[0.0f32; 4]; BLOCK];
        let mut most = [0; BLOCK];
        let values = r.iter().zip(g).zip(b);
        for ((light, most), ((&r, &g), &b)) in lights.iter_mut().zip(&mut most).zip(values) {
            let [r, g, b] = [r, g, b].map(|v| usize::from(v) & (LEVELS - 1));
            *most = r.max(g).max(b);
            let (r, g, b) = (&red[r], &green[g], &blue[b]);
            *light = std::array::from_fn(|i| r[i] + g[i] + b[i]);
        }
        let mut gains = [1.0f32; BLOCK];
        if let Some(hlg) = &self.hlg {
            // (Light of 1.0 on the display's scale.)
            let bright = f32::from(PEAK) / WHITE;
            for ((gain, light), &most) in gains.iter_mut().zip(&lights).zip(&most) {
                let step = light[3].clamp(0.0, 1.0).sqrt() * (GLOW_STEPS - 1) as f32;
                let glow = hlg.glow[index(step, GLOW_STEPS - 1)];
                let part = (hlg.light[most] * glow / bright).clamp(0.0, 1.0).sqrt();
                *gain = glow * hlg.tone[index(part * (STEPS - 1) as f32, STEPS - 1)];
            }
        } else if let Ok(table) = <&[f32; LEVELS]>::try_from(&*self.gain) {
            for (gain, &most) in gains.iter_mut().zip(&most) {
                *gain = table[most & (LEVELS - 1)];
            }
        }
        let mut steps = [[0.0f32; 4]; BLOCK];
        for ((step, light), gain) in steps.iter_mut().zip(&lights).zip(&gains) {
            *step = light.map(|x| (x * gain).clamp(0.0, 1.0).sqrt() * (STEPS - 1) as f32);
        }
        for (out, step) in out.as_chunks_mut::<4>().0.iter_mut().zip(&steps) {
            let code = |x: f32| self.coded[index(x, STEPS - 1)];
            *out = [code(step[0]), code(step[1]), code(step[2]), 255];
        }
    }
}

/// sRGB pixels (RGBA) to Display P3 values of the same colours.
pub fn to_p3(pixels: &mut [u8]) {
    let (from, back) = (to_xyz(1), inverse(&to_xyz(12)));
    let light: [f32; 256] = std::array::from_fn(|i| linear(1, i as f32 / 255.0));
    let coded = |x: f32| {
        let x = x.clamp(0.0, 1.0);
        let y = if x <= 0.003_130_8 {
            x * 12.92
        } else {
            1.055 * x.powf(1.0 / 2.4) - 0.055
        };
        (y * 255.0).round() as u8
    };
    for px in pixels.as_chunks_mut::<4>().0 {
        let rgb = [px[0], px[1], px[2]].map(|v| light[usize::from(v)]);
        let [r, g, b] = apply(&back, apply(&from, rgb)).map(coded);
        *px = [r, g, b, px[3]];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(colour: Colour, rgb: [f32; 3]) -> [u8; 3] {
        let to = ToScreen::new(Look::of(&colour));
        let [r, g, b] = rgb.map(|v| [(v * (LEVELS - 1) as f32).round() as u16]);
        let mut out = [0; 4];
        to.row(&r, &g, &b, &mut out);
        [out[0], out[1], out[2]]
    }

    fn colour(primaries: u8, transfer: u8) -> Colour {
        Colour {
            primaries: Some(primaries),
            transfer: Some(transfer),
            ..Colour::default()
        }
    }

    /// Grays of a chart in 24 steps, as Chromium 159 shows them.
    #[test]
    fn high_dynamic_range_looks_as_in_chromium() {
        let bright = Colour {
            peak: Some(4000),
            ..colour(9, PQ)
        };
        for (colour, grays) in [
            (colour(9, PQ), PQ_1000),
            (bright, PQ_4000),
            (colour(9, HLG), HLG_GRAYS),
        ] {
            for (i, expected) in grays.into_iter().enumerate() {
                let got = shown(colour, [i as f32 / 23.0; 3]);
                let off = got.map(|v| v.abs_diff(expected));
                assert!(
                    off.iter().all(|&off| off <= 4),
                    "step {i}: {got:?}, {expected}"
                );
            }
        }
        // Saturated colours keep their hue.
        let [r, g, b] = shown(bright, [1.0, 0.0, 0.0]);
        assert_eq!((r, g, b), (255, 0, 0));
    }

    const PQ_1000: [u8; 24] = [
        0, 0, 2, 5, 12, 21, 32, 44, 59, 75, 95, 116, 144, 173, 204, 222, 238, 250, 255, 255, 255,
        255, 255, 255,
    ];
    const PQ_4000: [u8; 24] = [
        0, 0, 2, 5, 12, 21, 32, 44, 59, 75, 95, 116, 144, 173, 200, 206, 215, 222, 231, 240, 248,
        255, 255, 255,
    ];
    const HLG_GRAYS: [u8; 24] = [
        0, 1, 6, 15, 25, 34, 45, 54, 64, 74, 84, 93, 104, 115, 128, 143, 161, 180, 200, 215, 226,
        237, 246, 255,
    ];

    #[test]
    fn other_primaries_and_curves_become_srgb() {
        // BT.601 red; the screen's white stays.
        let [r, g, b] = shown(colour(6, 6), [0.875, 0.0, 0.0]);
        assert!((214..=219).contains(&r) && (27..=32).contains(&g) && b <= 1);
        assert_eq!(shown(colour(6, 6), [1.0; 3]), [255; 3]);
        assert_eq!(shown(colour(9, 14), [1.0; 3]), [255; 3]);
        // Half the light is 188.
        assert_eq!(shown(colour(1, LINEAR), [0.5; 3]), [188; 3]);
        assert_eq!(shown(colour(5, GAMMA_28), [0.5217; 3]), [112; 3]);
    }

    /// Pixels Chromium's `VideoFrame.copyTo()` gives for Display P3.
    #[test]
    fn display_p3_values() {
        let mut pixels = [0, 63, 0, 255, 0, 69, 0, 128];
        to_p3(&mut pixels);
        for (got, expected) in pixels.iter().zip([23u8, 62, 12, 255, 26, 68, 14, 128]) {
            assert!(got.abs_diff(expected) <= 1, "{pixels:?}");
        }
    }

    #[test]
    fn only_unusual_colours_need_the_way() {
        let of = |colour| Look::of(&colour).needed();
        assert!(!of(Colour::default()));
        for transfer in [1, 6, 13, 14, 15] {
            assert!(!of(colour(1, transfer)), "{transfer}");
        }
        assert!(of(colour(1, PQ)) && of(colour(12, 13)));
        let implied = |matrix| {
            of(Colour {
                matrix: Some(matrix),
                ..Colour::default()
            })
        };
        assert!(!implied(Matrix::Bt709));
        assert!(implied(Matrix::Bt601) && implied(Matrix::Bt2020) && implied(Matrix::Smpte240));
    }
}
