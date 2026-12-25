//! The pixels of `ImageData` as script has them and as canvases store them:
//! straight sRGB bytes. `kind`, bit 0: Display P3 colors; bit 1: half floats
//! (`rgba-float16`) instead of bytes.

const P3: u8 = 1;
const FLOATS: u8 = 2;

/// Linear sRGB to linear Display P3, and back.
const TO_P3: [[f32; 3]; 3] = [
    [0.822_462, 0.177_538, 0.0],
    [0.033_194_2, 0.966_805_8, 0.0],
    [0.017_082_6, 0.072_397_4, 0.910_52],
];
const FROM_P3: [[f32; 3]; 3] = [
    [1.224_940_2, -0.224_940_2, 0.0],
    [-0.042_056_95, 1.042_057, 0.0],
    [-0.019_637_555, -0.078_636_04, 1.098_273_6],
];

/// Stored pixels for script.
pub(crate) fn shown(mut data: Vec<u8>, kind: u8) -> Vec<u8> {
    if kind & (P3 | FLOATS) == 0 {
        return data;
    }
    let floats = kind & FLOATS != 0;
    let mut out = Vec::with_capacity(if floats { data.len() * 2 } else { 0 });
    // (Neighbours are often the same.)
    let mut last: Option<([u8; 4], [f32; 4])> = None;
    for px in data.chunks_exact_mut(4) {
        let stored = [px[0], px[1], px[2], px[3]];
        let c = match last {
            Some((same, c)) if same == stored => c,
            _ => {
                let c = stored.map(|v| f32::from(v) / 255.0);
                if kind & P3 != 0 {
                    convert(c, &TO_P3)
                } else {
                    c
                }
            }
        };
        last = Some((stored, c));
        if floats {
            out.extend(c.into_iter().flat_map(|v| half(v).to_le_bytes()));
        } else {
            px.copy_from_slice(&c.map(byte));
        }
    }
    if floats { out } else { data }
}

/// Script's pixels to store. `None`: no whole pixels.
pub(crate) fn stored(mut data: Vec<u8>, kind: u8) -> Option<Vec<u8>> {
    if kind & (P3 | FLOATS) == 0 {
        return Some(data);
    }
    let own = |c: [f32; 4]| {
        let c = if kind & P3 != 0 {
            convert(c, &FROM_P3)
        } else {
            c
        };
        c.map(byte)
    };
    if kind & FLOATS == 0 {
        for px in data.chunks_exact_mut(4) {
            let c = own([px[0], px[1], px[2], px[3]].map(|v| f32::from(v) / 255.0));
            px.copy_from_slice(&c);
        }
        return Some(data);
    }
    if !data.len().is_multiple_of(8) {
        return None;
    }
    let mut out = Vec::with_capacity(data.len() / 2);
    for px in data.chunks_exact(8) {
        let at = |i: usize| single(u16::from_le_bytes([px[i * 2], px[i * 2 + 1]]));
        out.extend(own([at(0), at(1), at(2), at(3)]));
    }
    Some(out)
}

fn byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// A color through a matrix between linear spaces (both spaces have the
/// transfer function of sRGB).
fn convert([r, g, b, a]: [f32; 4], m: &[[f32; 3]; 3]) -> [f32; 4] {
    let linear = [r, g, b].map(|v| {
        let l = v.abs();
        let l = if l <= 0.040_45 {
            l / 12.92
        } else {
            ((l + 0.055) / 1.055).powf(2.4)
        };
        l.copysign(v)
    });
    let mixed = m.map(|row| row[0] * linear[0] + row[1] * linear[1] + row[2] * linear[2]);
    let [r, g, b] = mixed.map(|v| {
        let l = v.abs();
        let l = if l <= 0.003_130_8 {
            l * 12.92
        } else {
            1.055 * l.powf(1.0 / 2.4) - 0.055
        };
        l.copysign(v)
    });
    [r, g, b, a]
}

/// The nearest half float to `v`, of two equally near the even one.
fn half(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = (bits >> 16 & 0x8000) as u16;
    let magnitude = bits & 0x7fff_ffff;
    if magnitude >= 0x4780_0000 {
        // Too large, infinite or not a number.
        return sign
            | if magnitude > 0x7f80_0000 {
                0x7e00
            } else {
                0x7c00
            };
    }
    let exponent = (magnitude >> 23) as i32 - 112;
    if exponent < -10 {
        return sign;
    }
    let (mantissa, shift) = if exponent > 0 {
        (magnitude - (112 << 23), 13)
    } else {
        ((magnitude & 0x7f_ffff) | 0x80_0000, (14 - exponent) as u32)
    };
    let rest = mantissa & ((1 << shift) - 1);
    let middle = 1 << (shift - 1);
    let mut out = mantissa >> shift;
    if rest > middle || rest == middle && out & 1 == 1 {
        out += 1;
    }
    sign | out as u16
}

fn single(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let (exponent, mantissa) = (i32::from(h >> 10 & 31), f32::from(h & 0x3ff));
    sign * match exponent {
        0 => mantissa * 2f32.powi(-24),
        31 if mantissa == 0.0 => f32::INFINITY,
        31 => f32::NAN,
        e => (1.0 + mantissa / 1024.0) * 2f32.powi(e - 15),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_floats_round_trip() {
        for h in (0..=0xffffu16).filter(|h| h & 0x7c00 != 0x7c00) {
            assert_eq!(half(single(h)), h, "{h:#x}");
        }
        assert_eq!(
            [0.1, 65504.0, 65520.0, 1e-9].map(half),
            [0x2e66, 0x7bff, 0x7c00, 0]
        );
    }
}
