//! Block-compressed textures: S3TC (BC1-3), RGTC (BC4-5) and BPTC (BC6H,
//! BC7). Blocks of 4x4 texels are decoded when a page uploads them, so the
//! samplers only see plain images.

use super::tex::{Format, Image, Kind, Texels, f16_to_f32};

/// GL enums of the formats.
mod e {
    pub const RGB_DXT1: u32 = 0x83F0;
    pub const RGBA_DXT1: u32 = 0x83F1;
    pub const RGBA_DXT3: u32 = 0x83F2;
    pub const RGBA_DXT5: u32 = 0x83F3;
    pub const SRGB_DXT1: u32 = 0x8C4C;
    pub const SRGB_ALPHA_DXT1: u32 = 0x8C4D;
    pub const SRGB_ALPHA_DXT3: u32 = 0x8C4E;
    pub const SRGB_ALPHA_DXT5: u32 = 0x8C4F;
    pub const RGBA_BPTC: u32 = 0x8E8C;
    pub const SRGB_ALPHA_BPTC: u32 = 0x8E8D;
    pub const RGB_BPTC_SIGNED: u32 = 0x8E8E;
    pub const RGB_BPTC_UNSIGNED: u32 = 0x8E8F;
    pub const RED_RGTC1: u32 = 0x8DBB;
    pub const SIGNED_RED_RGTC1: u32 = 0x8DBC;
    pub const RG_RGTC2: u32 = 0x8DBD;
    pub const SIGNED_RG_RGTC2: u32 = 0x8DBE;
}

/// The extensions and the formats they add, in the order Chrome lists them.
pub const EXTENSIONS: [(&str, &[u32]); 4] = [
    (
        "WEBGL_compressed_texture_s3tc",
        &[e::RGB_DXT1, e::RGBA_DXT1, e::RGBA_DXT3, e::RGBA_DXT5],
    ),
    (
        "WEBGL_compressed_texture_s3tc_srgb",
        &[
            e::SRGB_DXT1,
            e::SRGB_ALPHA_DXT1,
            e::SRGB_ALPHA_DXT3,
            e::SRGB_ALPHA_DXT5,
        ],
    ),
    (
        "EXT_texture_compression_bptc",
        &[
            e::RGBA_BPTC,
            e::SRGB_ALPHA_BPTC,
            e::RGB_BPTC_SIGNED,
            e::RGB_BPTC_UNSIGNED,
        ],
    ),
    (
        "EXT_texture_compression_rgtc",
        &[
            e::RED_RGTC1,
            e::SIGNED_RED_RGTC1,
            e::RG_RGTC2,
            e::SIGNED_RG_RGTC2,
        ],
    ),
];

/// Texels along the side of a block.
pub const SIDE: u32 = 4;

/// Bytes of a block of a compressed format (`None`: not one).
pub fn block_bytes(format: u32) -> Option<usize> {
    Some(match format {
        e::RGB_DXT1 | e::RGBA_DXT1 | e::SRGB_DXT1 | e::SRGB_ALPHA_DXT1 => 8,
        e::RED_RGTC1 | e::SIGNED_RED_RGTC1 => 8,
        e::RGBA_DXT3 | e::RGBA_DXT5 | e::SRGB_ALPHA_DXT3 | e::SRGB_ALPHA_DXT5 => 16,
        e::RGBA_BPTC..=e::RGB_BPTC_UNSIGNED | e::RG_RGTC2 | e::SIGNED_RG_RGTC2 => 16,
        _ => return None,
    })
}

/// How the decoded texels of a compressed format are stored.
pub fn info(format: u32) -> Option<Format> {
    block_bytes(format)?;
    let (kind, channels) = match format {
        e::RED_RGTC1 => (Kind::Unorm, 1),
        e::SIGNED_RED_RGTC1 => (Kind::Snorm, 1),
        e::RG_RGTC2 => (Kind::Unorm, 2),
        e::SIGNED_RG_RGTC2 => (Kind::Snorm, 2),
        e::RGB_BPTC_SIGNED | e::RGB_BPTC_UNSIGNED => (Kind::Float, 3),
        _ => (Kind::Unorm, 4),
    };
    Some(Format {
        internal: format,
        kind,
        channels,
        srgb: matches!(
            format,
            e::SRGB_DXT1..=e::SRGB_ALPHA_DXT5 | e::SRGB_ALPHA_BPTC
        ),
        float: kind != Kind::Unorm,
        renderable: false,
        float_renderable: false,
        bits: [0; 6],
    })
}

/// Bytes of `w`x`h`x`d` texels.
pub fn size(format: u32, w: u32, h: u32, d: u32) -> Option<usize> {
    let blocks = w.div_ceil(SIDE) as usize * h.div_ceil(SIDE) as usize * d as usize;
    Some(blocks * block_bytes(format)?)
}

/// Decode `src`, which holds `size` bytes, into the box `[x, y, z, w, h, d]`
/// of an image of its format. The box lies in the image, `x` and `y` on
/// block borders.
pub fn decode(image: &mut Image, [x, y, z, w, h, d]: [u32; 6], src: &[u8]) {
    let format = image.format.internal;
    let Some(bytes) = block_bytes(format).filter(|_| w > 0 && h > 0) else {
        return;
    };
    let c = image.format.channels as usize;
    let (width, height) = (image.w as usize, image.h as usize);
    let per_row = w.div_ceil(SIDE) as usize;
    let per_layer = per_row * h.div_ceil(SIDE) as usize;
    for (i, block) in src.chunks_exact(bytes).enumerate() {
        let layer = i / per_layer;
        if layer >= d as usize {
            return;
        }
        let (bx, by) = (i % per_row * 4, i % per_layer / per_row * 4);
        // Blocks reach over the edge of small levels.
        let columns = 4.min(w as usize - bx);
        let rows = 4.min(h as usize - by);
        let at = |row: usize| {
            let y = y as usize + by + row;
            let start = ((z as usize + layer) * height + y) * width + x as usize + bx;
            start * c..(start + columns) * c
        };
        match &mut image.data {
            Texels::U8(out) => {
                let texels = unorm_block(format, block);
                for row in 0..rows {
                    let from = texels[row * 4..].iter();
                    for (out, t) in out[at(row)].chunks_exact_mut(c).zip(from) {
                        out.copy_from_slice(&t[..c]);
                    }
                }
            }
            Texels::F32(out) => {
                let texels = float_block(format, block);
                for row in 0..rows {
                    let from = texels[row * 4..].iter();
                    for (out, t) in out[at(row)].chunks_exact_mut(c).zip(from) {
                        out.copy_from_slice(&t[..c]);
                    }
                }
            }
        }
    }
}

fn unorm_block(format: u32, block: &[u8]) -> [[u8; 4]; 16] {
    let mut out = [[0, 0, 0, 255]; 16];
    match format {
        // (Direct3D has one BC1: the RGB formats have transparent texels too.)
        e::RGB_DXT1 | e::SRGB_DXT1 | e::RGBA_DXT1 | e::SRGB_ALPHA_DXT1 => {
            colors(block, true, &mut out);
        }
        e::RGBA_DXT3 | e::SRGB_ALPHA_DXT3 => {
            colors(&block[8..], false, &mut out);
            for (i, t) in out.iter_mut().enumerate() {
                t[3] = (block[i / 2] >> (i % 2 * 4) & 15) * 17;
            }
        }
        e::RGBA_DXT5 | e::SRGB_ALPHA_DXT5 => {
            colors(&block[8..], false, &mut out);
            let palette = ramp([block[0], block[1]].map(i32::from), [0, 255]);
            for (t, i) in out.iter_mut().zip(ramp_indices(block)) {
                t[3] = palette[i].round() as u8;
            }
        }
        e::RED_RGTC1 | e::RG_RGTC2 => {
            for (c, block) in block.chunks_exact(8).enumerate() {
                let palette = ramp([block[0], block[1]].map(i32::from), [0, 255]);
                for (t, i) in out.iter_mut().zip(ramp_indices(block)) {
                    t[c] = palette[i].round() as u8;
                }
            }
        }
        _ => bc7(block, &mut out),
    }
    out
}

fn float_block(format: u32, block: &[u8]) -> [[f32; 3]; 16] {
    let mut out = [[0.0; 3]; 16];
    match format {
        e::SIGNED_RED_RGTC1 | e::SIGNED_RG_RGTC2 => {
            for (c, block) in block.chunks_exact(8).enumerate() {
                let ends = [block[0], block[1]].map(|v| i32::from(v as i8).max(-127));
                let palette = ramp(ends, [-127, 127]);
                for (t, i) in out.iter_mut().zip(ramp_indices(block)) {
                    t[c] = palette[i] / 127.0;
                }
            }
        }
        _ => bc6h(block, format == e::RGB_BPTC_SIGNED, &mut out),
    }
    out
}

/// The colours of a BC1 block, or of the colour half of BC2 and BC3 (which
/// have no `transparent` one).
fn colors(block: &[u8], transparent: bool, out: &mut [[u8; 4]; 16]) {
    let ends = [0, 2].map(|i| u16::from_le_bytes([block[i], block[i + 1]]));
    let [a, b] = ends.map(|c| {
        let (r, g, b) = (c >> 11, c >> 5 & 63, c & 31);
        [r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2]
    });
    let mix = |x: u16, y: u16| -> [u8; 4] {
        let c = |k: usize| ((a[k] * x + b[k] * y + (x + y) / 2) / (x + y)) as u8;
        [c(0), c(1), c(2), 255]
    };
    let palette = if ends[0] > ends[1] || !transparent {
        [mix(1, 0), mix(0, 1), mix(2, 1), mix(1, 2)]
    } else {
        [mix(1, 0), mix(0, 1), mix(1, 1), [0; 4]]
    };
    for (i, t) in out.iter_mut().enumerate() {
        *t = palette[usize::from(block[4 + i / 4] >> (i % 4 * 2) & 3)];
    }
}

/// The eight values between (or besides) the two ends of a BC3 alpha or RGTC
/// block.
fn ramp([a, b]: [i32; 2], limits: [i32; 2]) -> [f32; 8] {
    let steps = if a > b { 7 } else { 5 };
    let mut out = [0.0; 8];
    for (i, out) in out.iter_mut().enumerate() {
        *out = match i as i32 {
            0 => a as f32,
            1 => b as f32,
            i if i <= steps => ((steps + 1 - i) * a + (i - 1) * b) as f32 / steps as f32,
            i => limits[(i - 6) as usize] as f32,
        };
    }
    out
}

fn ramp_indices(block: &[u8]) -> impl Iterator<Item = usize> {
    let mut bits = 0u64;
    for (i, b) in block[2..8].iter().enumerate() {
        bits |= u64::from(*b) << (8 * i);
    }
    (0..16).map(move |i| (bits >> (3 * i) & 7) as usize)
}

/// Reads a block from its lowest bit on.
struct Bits(u128);

impl Bits {
    fn new(block: &[u8]) -> Bits {
        let mut bytes = [0; 16];
        bytes.copy_from_slice(&block[..16]);
        Bits(u128::from_le_bytes(bytes))
    }

    fn take(&mut self, n: u32) -> i32 {
        let out = (self.0 & ((1 << n) - 1)) as i32;
        self.0 >>= n;
        out
    }
}

/// Weights of the second end point (of 64) by index bits.
fn weight(index: i32, bits: u32) -> i32 {
    const TWO: [i32; 4] = [0, 21, 43, 64];
    const THREE: [i32; 8] = [0, 9, 18, 27, 37, 46, 55, 64];
    const FOUR: [i32; 16] = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64];
    let i = index as usize;
    match bits {
        2 => TWO[i],
        3 => THREE[i],
        _ => FOUR[i],
    }
}

fn mix(a: i32, b: i32, weight: i32) -> i32 {
    (a * (64 - weight) + b * weight + 32) >> 6
}

/// The subset of texel `i` in partition `shape`, and whether its index is
/// one bit shorter.
fn subset(subsets: usize, shape: usize, i: usize) -> (usize, bool) {
    match subsets {
        2 => (
            usize::from(TWO[shape] >> i & 1),
            i == 0 || i == usize::from(TWO_ANCHOR[shape]),
        ),
        3 => (
            (THREE[shape] >> (2 * i) & 3) as usize,
            i == 0 || THREE_ANCHORS.iter().any(|a| i == usize::from(a[shape])),
        ),
        _ => (0, i == 0),
    }
}

/// A BC7 block mode.
struct Mode {
    subsets: usize,
    shape_bits: u32,
    /// Bits of the channel swap and of the index swap.
    rotation: u32,
    selector: u32,
    /// End point bits of a colour and an alpha component.
    color: u32,
    alpha: u32,
    /// Lowest bits per end point: none, own ones or one for both.
    parity: Parity,
    /// Bits of the indices, and of separate ones for alpha.
    index: u32,
    second: u32,
}

#[derive(PartialEq)]
enum Parity {
    None,
    Own,
    Shared,
}

const fn mode(
    [subsets, shape_bits, rotation, selector]: [u32; 4],
    [color, alpha]: [u32; 2],
    parity: Parity,
    [index, second]: [u32; 2],
) -> Mode {
    Mode {
        subsets: subsets as usize,
        shape_bits,
        rotation,
        selector,
        color,
        alpha,
        parity,
        index,
        second,
    }
}

const MODES: [Mode; 8] = [
    mode([3, 4, 0, 0], [4, 0], Parity::Own, [3, 0]),
    mode([2, 6, 0, 0], [6, 0], Parity::Shared, [3, 0]),
    mode([3, 6, 0, 0], [5, 0], Parity::None, [2, 0]),
    mode([2, 6, 0, 0], [7, 0], Parity::Own, [2, 0]),
    mode([1, 0, 2, 1], [5, 6], Parity::None, [2, 3]),
    mode([1, 0, 2, 0], [7, 8], Parity::None, [2, 2]),
    mode([1, 0, 0, 0], [7, 7], Parity::Own, [4, 0]),
    mode([2, 6, 0, 0], [5, 5], Parity::Own, [2, 0]),
];

fn bc7(block: &[u8], out: &mut [[u8; 4]; 16]) {
    let Some(m) = MODES.get(block[0].trailing_zeros() as usize) else {
        // Reserved: transparent black.
        *out = [[0; 4]; 16];
        return;
    };
    let mut bits = Bits::new(block);
    bits.take(block[0].trailing_zeros() + 1);
    let shape = bits.take(m.shape_bits) as usize;
    let rotation = bits.take(m.rotation) as usize;
    let swapped = bits.take(m.selector) != 0;
    let ends = m.subsets * 2;
    let mut points = [[0i32; 4]; 6];
    for k in 0..4 {
        let size = if k < 3 { m.color } else { m.alpha };
        for p in &mut points[..ends] {
            p[k] = bits.take(size);
        }
    }
    let parity = u32::from(m.parity != Parity::None);
    if m.parity == Parity::Own {
        for p in &mut points[..ends] {
            let low = bits.take(1);
            *p = p.map(|v| v << 1 | low);
        }
    } else if m.parity == Parity::Shared {
        for pair in points[..ends].chunks_exact_mut(2) {
            let low = bits.take(1);
            for p in pair {
                *p = p.map(|v| v << 1 | low);
            }
        }
    }
    for p in &mut points[..ends] {
        for (k, v) in p.iter_mut().enumerate() {
            let size = if k < 3 { m.color } else { m.alpha };
            if size == 0 {
                *v = 255;
                continue;
            }
            // Repeat the highest bits below the lowest.
            let size = size + parity;
            *v <<= 8 - size;
            *v |= *v >> size;
        }
    }
    let mut indices = [[0i32; 16]; 2];
    for (i, index) in indices[0].iter_mut().enumerate() {
        let short = subset(m.subsets, shape, i).1;
        *index = bits.take(m.index - u32::from(short));
    }
    if m.second > 0 {
        for (i, index) in indices[1].iter_mut().enumerate() {
            *index = bits.take(m.second - u32::from(i == 0));
        }
    }
    for (i, t) in out.iter_mut().enumerate() {
        let (s, _) = subset(m.subsets, shape, i);
        let mut weights = [weight(indices[0][i], m.index); 2];
        if m.second > 0 {
            weights[1] = weight(indices[1][i], m.second);
        }
        if swapped {
            weights.swap(0, 1);
        }
        let (a, b) = (&points[s * 2], &points[s * 2 + 1]);
        for (k, v) in t.iter_mut().enumerate() {
            *v = mix(a[k], b[k], weights[usize::from(k == 3)]) as u8;
        }
        if rotation > 0 {
            t.swap(3, rotation - 1);
        }
    }
}

/// Bits of the first end point and of the other ones' red, green and blue,
/// per BC6H mode.
const SIZES: [[u32; 4]; 14] = [
    [10, 5, 5, 5],
    [7, 6, 6, 6],
    [11, 5, 4, 4],
    [11, 4, 5, 4],
    [11, 4, 4, 5],
    [9, 5, 5, 5],
    [8, 6, 5, 5],
    [8, 5, 6, 5],
    [8, 5, 5, 6],
    [6, 6, 6, 6],
    [10, 10, 10, 10],
    [11, 9, 9, 9],
    [12, 8, 8, 8],
    [16, 4, 4, 4],
];

fn sign_extend(v: i32, bits: u32) -> i32 {
    v << (32 - bits) >> (32 - bits)
}

fn bc6h(block: &[u8], signed: bool, out: &mut [[f32; 3]; 16]) {
    let mut bits = Bits::new(block);
    let low = bits.take(2);
    let m = if low < 2 {
        low as usize
    } else {
        // Ten with two subsets, then four with one; the rest is reserved
        // and black.
        let high = bits.take(3) as usize;
        match low {
            2 => high + 2,
            _ if high < 4 => high + 10,
            _ => return,
        }
    };
    let mut points = [[0i32; 4]; 3];
    for (field, shift, size) in FIELDS[m] {
        points[usize::from(field / 4)][usize::from(field % 4)] |=
            bits.take(u32::from(*size)) << shift;
    }
    let subsets = if m < 10 { 2 } else { 1 };
    let shape = if subsets == 2 { bits.take(5) } else { 0 } as usize;
    // Two modes store the end points themselves, the others differences.
    let delta = m != 9 && m != 10;
    let [size, deltas @ ..] = SIZES[m];
    for (p, delta_size) in points.iter_mut().zip(deltas) {
        if signed {
            p[0] = sign_extend(p[0], size);
        }
        for i in 1..subsets * 2 {
            if delta || signed {
                p[i] = sign_extend(p[i], delta_size);
            }
            if delta {
                p[i] = (p[i] + p[0]) & ((1 << size) - 1);
                if signed {
                    p[i] = sign_extend(p[i], size);
                }
            }
        }
        for v in &mut p[..subsets * 2] {
            *v = unquantize(*v, size, signed);
        }
    }
    let size = if subsets == 2 { 3 } else { 4 };
    for (i, t) in out.iter_mut().enumerate() {
        let (s, short) = subset(subsets, shape, i);
        let weight = weight(bits.take(size - u32::from(short)), size);
        for (v, p) in t.iter_mut().zip(&points) {
            let mixed = mix(p[s * 2], p[s * 2 + 1], weight);
            let half = if signed {
                let magnitude = (mixed.abs() * 31) >> 5;
                magnitude as u16 | if mixed < 0 { 0x8000 } else { 0 }
            } else {
                ((mixed * 31) >> 6) as u16
            };
            *v = f16_to_f32(half);
        }
    }
}

fn unquantize(v: i32, bits: u32, signed: bool) -> i32 {
    if signed {
        let max = (1 << (bits - 1)) - 1;
        let out = match v.abs() {
            _ if bits >= 16 => return v,
            0 => 0,
            m if m >= max => 0x7FFF,
            m => ((m << 15) + 0x4000) >> (bits - 1),
        };
        if v < 0 { -out } else { out }
    } else {
        match v {
            _ if bits >= 15 => v,
            0 => 0,
            v if v == (1 << bits) - 1 => 0xFFFF,
            v => ((v << 16) + 0x8000) >> bits,
        }
    }
}

/// Which of two subsets each texel of a block is in (bit = texel).
#[rustfmt::skip]
const TWO: [u16; 64] = [
    0xCCCC, 0x8888, 0xEEEE, 0xECC8, 0xC880, 0xFEEC, 0xFEC8, 0xEC80,
    0xC800, 0xFFEC, 0xFE80, 0xE800, 0xFFE8, 0xFF00, 0xFFF0, 0xF000,
    0xF710, 0x008E, 0x7100, 0x08CE, 0x008C, 0x7310, 0x3100, 0x8CCE,
    0x088C, 0x3110, 0x6666, 0x366C, 0x17E8, 0x0FF0, 0x718E, 0x399C,
    0xAAAA, 0xF0F0, 0x5A5A, 0x33CC, 0x3C3C, 0x55AA, 0x9696, 0xA55A,
    0x73CE, 0x13C8, 0x324C, 0x3BDC, 0x6996, 0xC33C, 0x9966, 0x0660,
    0x0272, 0x04E4, 0x4E40, 0x2720, 0xC936, 0x936C, 0x39C6, 0x639C,
    0x9336, 0x9CC6, 0x817E, 0xE718, 0xCCF0, 0x0FCC, 0x7744, 0xEE22,
];
/// The texel of the second subset whose index is a bit shorter.
#[rustfmt::skip]
const TWO_ANCHOR: [u8; 64] = [
    15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15,
    15, 2, 8, 2, 2, 8, 8, 15, 2, 8, 2, 2, 8, 8, 2, 2,
    15, 15, 6, 8, 2, 8, 15, 15, 2, 8, 2, 2, 2, 15, 15, 6,
    6, 2, 6, 8, 15, 15, 2, 2, 15, 15, 15, 15, 15, 2, 2, 15,
];
/// Which of three subsets each texel is in (two bits each).
#[rustfmt::skip]
const THREE: [u32; 64] = [
    0xAA68_5050, 0x6A5A_5040, 0x5A5A_4200, 0x5450_A0A8, 0xA5A5_0000, 0xA0A0_5050,
    0x5555_A0A0, 0x5A5A_5050, 0xAA55_0000, 0xAA55_5500, 0xAAAA_5500, 0x9090_9090,
    0x9494_9494, 0xA4A4_A4A4, 0xA9A5_9450, 0x2A0A_4250, 0xA594_5040, 0x0A42_5054,
    0xA5A5_A500, 0x55A0_A0A0, 0xA8A8_5454, 0x6A6A_4040, 0xA4A4_5000, 0x1A1A_0500,
    0x0050_A4A4, 0xAAA5_9090, 0x1469_6914, 0x6969_1400, 0xA085_85A0, 0xAA82_1414,
    0x50A4_A450, 0x6A5A_0200, 0xA9A5_8000, 0x5090_A0A8, 0xA8A0_9050, 0x2424_2424,
    0x00AA_5500, 0x2492_4924, 0x2449_9224, 0x50A5_0A50, 0x500A_A550, 0xAAAA_4444,
    0x6666_0000, 0xA5A0_A5A0, 0x50A0_50A0, 0x6928_6928, 0x44AA_AA44, 0x6666_6600,
    0xAA44_4444, 0x54A8_54A8, 0x9580_9580, 0x9696_9600, 0xA854_54A8, 0x8095_9580,
    0xAA14_1414, 0x9696_0000, 0xAAAA_1414, 0xA050_50A0, 0xA0A5_A5A0, 0x9600_0000,
    0x4080_4080, 0xA9A8_A9A8, 0xAAAA_AA44, 0x2A4A_5254,
];
/// The texels of the second and third subset with a shorter index.
#[rustfmt::skip]
const THREE_ANCHORS: [[u8; 64]; 2] = [
    [
    3, 3, 15, 15, 8, 3, 15, 15, 8, 8, 6, 6, 6, 5, 3, 3,
    3, 3, 8, 15, 3, 3, 6, 10, 5, 8, 8, 6, 8, 5, 15, 15,
    8, 15, 3, 5, 6, 10, 8, 15, 15, 3, 15, 5, 15, 15, 15, 15,
    3, 15, 5, 5, 5, 8, 5, 10, 5, 10, 8, 13, 15, 12, 3, 3,
],
    [
    15, 8, 8, 3, 15, 15, 3, 8, 15, 15, 15, 15, 15, 15, 15, 8,
    15, 8, 15, 3, 15, 8, 15, 8, 3, 15, 6, 10, 15, 15, 10, 8,
    15, 3, 15, 10, 10, 8, 9, 10, 6, 15, 8, 15, 3, 6, 6, 8,
    15, 3, 15, 15, 15, 15, 15, 15, 15, 15, 15, 15, 3, 15, 15, 8,
],
];
/// Where the endpoint bits of each BC6H mode go, from the first bit after
/// the mode on: component × 4 + endpoint, lowest bit, number of bits.
#[rustfmt::skip]
const FIELDS: [&[(u8, u8, u8)]; 14] = [
    &[(6, 4, 1), (10, 4, 1), (11, 4, 1), (0, 0, 10), (4, 0, 10), (8, 0, 10), (1, 0, 5), (7, 4, 1), (6, 0, 4), (5, 0, 5), (11, 0, 1), (7, 0, 4), (9, 0, 5), (11, 1, 1), (10, 0, 4), (2, 0, 5), (11, 2, 1), (3, 0, 5), (11, 3, 1)],
    &[(6, 5, 1), (7, 4, 1), (7, 5, 1), (0, 0, 7), (11, 0, 1), (11, 1, 1), (10, 4, 1), (4, 0, 7), (10, 5, 1), (11, 2, 1), (6, 4, 1), (8, 0, 7), (11, 3, 1), (11, 5, 1), (11, 4, 1), (1, 0, 6), (6, 0, 4), (5, 0, 6), (7, 0, 4), (9, 0, 6), (10, 0, 4), (2, 0, 6), (3, 0, 6)],
    &[(0, 0, 10), (4, 0, 10), (8, 0, 10), (1, 0, 5), (0, 10, 1), (6, 0, 4), (5, 0, 4), (4, 10, 1), (11, 0, 1), (7, 0, 4), (9, 0, 4), (8, 10, 1), (11, 1, 1), (10, 0, 4), (2, 0, 5), (11, 2, 1), (3, 0, 5), (11, 3, 1)],
    &[(0, 0, 10), (4, 0, 10), (8, 0, 10), (1, 0, 4), (0, 10, 1), (7, 4, 1), (6, 0, 4), (5, 0, 5), (4, 10, 1), (7, 0, 4), (9, 0, 4), (8, 10, 1), (11, 1, 1), (10, 0, 4), (2, 0, 4), (11, 0, 1), (11, 2, 1), (3, 0, 4), (6, 4, 1), (11, 3, 1)],
    &[(0, 0, 10), (4, 0, 10), (8, 0, 10), (1, 0, 4), (0, 10, 1), (10, 4, 1), (6, 0, 4), (5, 0, 4), (4, 10, 1), (11, 0, 1), (7, 0, 4), (9, 0, 5), (8, 10, 1), (10, 0, 4), (2, 0, 4), (11, 1, 1), (11, 2, 1), (3, 0, 4), (11, 4, 1), (11, 3, 1)],
    &[(0, 0, 9), (10, 4, 1), (4, 0, 9), (6, 4, 1), (8, 0, 9), (11, 4, 1), (1, 0, 5), (7, 4, 1), (6, 0, 4), (5, 0, 5), (11, 0, 1), (7, 0, 4), (9, 0, 5), (11, 1, 1), (10, 0, 4), (2, 0, 5), (11, 2, 1), (3, 0, 5), (11, 3, 1)],
    &[(0, 0, 8), (7, 4, 1), (10, 4, 1), (4, 0, 8), (11, 2, 1), (6, 4, 1), (8, 0, 8), (11, 3, 1), (11, 4, 1), (1, 0, 6), (6, 0, 4), (5, 0, 5), (11, 0, 1), (7, 0, 4), (9, 0, 5), (11, 1, 1), (10, 0, 4), (2, 0, 6), (3, 0, 6)],
    &[(0, 0, 8), (11, 0, 1), (10, 4, 1), (4, 0, 8), (6, 5, 1), (6, 4, 1), (8, 0, 8), (7, 5, 1), (11, 4, 1), (1, 0, 5), (7, 4, 1), (6, 0, 4), (5, 0, 6), (7, 0, 4), (9, 0, 5), (11, 1, 1), (10, 0, 4), (2, 0, 5), (11, 2, 1), (3, 0, 5), (11, 3, 1)],
    &[(0, 0, 8), (11, 1, 1), (10, 4, 1), (4, 0, 8), (10, 5, 1), (6, 4, 1), (8, 0, 8), (11, 5, 1), (11, 4, 1), (1, 0, 5), (7, 4, 1), (6, 0, 4), (5, 0, 5), (11, 0, 1), (7, 0, 4), (9, 0, 6), (10, 0, 4), (2, 0, 5), (11, 2, 1), (3, 0, 5), (11, 3, 1)],
    &[(0, 0, 6), (7, 4, 1), (11, 0, 1), (11, 1, 1), (10, 4, 1), (4, 0, 6), (6, 5, 1), (10, 5, 1), (11, 2, 1), (6, 4, 1), (8, 0, 6), (7, 5, 1), (11, 3, 1), (11, 5, 1), (11, 4, 1), (1, 0, 6), (6, 0, 4), (5, 0, 6), (7, 0, 4), (9, 0, 6), (10, 0, 4), (2, 0, 6), (3, 0, 6)],
    &[(0, 0, 10), (4, 0, 10), (8, 0, 10), (1, 0, 10), (5, 0, 10), (9, 0, 10)],
    &[(0, 0, 10), (4, 0, 10), (8, 0, 10), (1, 0, 9), (0, 10, 1), (5, 0, 9), (4, 10, 1), (9, 0, 9), (8, 10, 1)],
    &[(0, 0, 10), (4, 0, 10), (8, 0, 10), (1, 0, 8), (0, 11, 1), (0, 10, 1), (5, 0, 8), (4, 11, 1), (4, 10, 1), (9, 0, 8), (8, 11, 1), (8, 10, 1)],
    &[(0, 0, 10), (4, 0, 10), (8, 0, 10), (1, 0, 4), (0, 15, 1), (0, 14, 1), (0, 13, 1), (0, 12, 1), (0, 11, 1), (0, 10, 1), (5, 0, 4), (4, 15, 1), (4, 14, 1), (4, 13, 1), (4, 12, 1), (4, 11, 1), (4, 10, 1), (9, 0, 4), (8, 15, 1), (8, 14, 1), (8, 13, 1), (8, 12, 1), (8, 11, 1), (8, 10, 1)],
];
