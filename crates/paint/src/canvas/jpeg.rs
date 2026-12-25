//! Baseline JPEG for `toDataURL('image/jpeg')` and its relatives: YCbCr with
//! halved chroma (full at the best quality) and the tables of Annex K, scaled
//! by quality as libjpeg does.

/// Zigzag position → index in a block.
const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// Quantization by index in a block: luminance, chrominance.
const QUANT: [[u16; 64]; 2] = [
    [
        16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69,
        56, 14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81,
        104, 113, 92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
    ],
    [
        17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99,
        99, 47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
        99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
    ],
];

/// Codes per length and the symbols: DC luminance and chrominance, then AC.
const DC: [([u8; 16], &[u8]); 2] = [
    (
        [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0],
        &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
    ),
    (
        [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0],
        &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
    ),
];
const AC: [([u8; 16], &[u8]); 2] = [
    (
        [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d],
        &[
            0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51,
            0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1,
            0x15, 0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18,
            0x19, 0x1a, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39,
            0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57,
            0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75,
            0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92,
            0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
            0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
            0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8,
            0xd9, 0xda, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2,
            0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
        ],
    ),
    (
        [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77],
        &[
            0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07,
            0x61, 0x71, 0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09,
            0x23, 0x33, 0x52, 0xf0, 0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25,
            0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38,
            0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56,
            0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74,
            0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
            0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
            0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba,
            0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6,
            0xd7, 0xd8, 0xd9, 0xda, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2,
            0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
        ],
    ),
];

/// Code and length by symbol.
type Codes = [(u16, u8); 256];

fn codes((lengths, symbols): &([u8; 16], &[u8])) -> Codes {
    let mut out = [(0, 0); 256];
    let mut symbols = symbols.iter();
    let mut code = 0u16;
    for (bits, &n) in (1u8..).zip(lengths) {
        for &symbol in symbols.by_ref().take(usize::from(n)) {
            out[usize::from(symbol)] = (code, bits);
            code += 1;
        }
        code <<= 1;
    }
    out
}

struct Bits {
    out: Vec<u8>,
    held: u32,
    count: u32,
}

impl Bits {
    fn put(&mut self, value: u16, bits: u8) {
        self.held = self.held << bits | u32::from(value);
        self.count += u32::from(bits);
        while self.count >= 8 {
            self.count -= 8;
            let byte = (self.held >> self.count) as u8;
            self.out.push(byte);
            if byte == 0xff {
                self.out.push(0);
            }
        }
    }

    /// The code of `run` zeros (AC) and `value`, then its bits.
    fn number(&mut self, codes: &Codes, run: u8, value: i32) {
        let bits = (32 - value.unsigned_abs().leading_zeros()) as u8;
        let (code, length) = codes[usize::from(run << 4 | bits)];
        self.put(code, length);
        let low = if value < 0 { value - 1 } else { value };
        self.put(low as u16 & ((1u32 << bits) - 1) as u16, bits);
    }
}

/// `w`×`h` premultiplied RGBA pixels (transparent parts turn black) as a JPEG
/// file. `quality` is 0–1. `None` when a side is longer than the format
/// allows.
pub(super) fn encode(rgba: &[u8], w: usize, h: usize, quality: f32) -> Option<Vec<u8>> {
    let (width, height) = (u16::try_from(w).ok()?, u16::try_from(h).ok()?);
    let percent = ((quality * 100.0).round() as i32).clamp(1, 100);
    let scale = if percent < 50 {
        5000 / percent
    } else {
        200 - percent * 2
    };
    let quant = QUANT.map(|t| t.map(|q| ((i32::from(q) * scale + 50) / 100).clamp(1, 255) as u8));
    let step = if percent == 100 { 1 } else { 2 };

    let mut out = vec![0xff, 0xd8];
    segment(&mut out, 0xe0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
    for (id, table) in (0u8..).zip(&quant) {
        let mut data = vec![id];
        data.extend(ZIGZAG.map(|i| table[i]));
        segment(&mut out, 0xdb, &data);
    }
    let ([y1, y0], [x1, x0]) = (height.to_be_bytes(), width.to_be_bytes());
    let luma = (step << 4 | step) as u8;
    let frame = [8, y1, y0, x1, x0, 3, 1, luma, 0, 2, 0x11, 1, 3, 0x11, 1];
    segment(&mut out, 0xc0, &frame);
    for (class, tables) in [(0u8, &DC), (0x10, &AC)] {
        for (id, (lengths, symbols)) in (0u8..).zip(tables) {
            let mut data = vec![class | id];
            data.extend(lengths);
            data.extend(*symbols);
            segment(&mut out, 0xc4, &data);
        }
    }
    segment(&mut out, 0xda, &[3, 1, 0, 2, 0x11, 3, 0x11, 0, 63, 0]);

    let (dc, ac) = (DC.each_ref().map(codes), AC.each_ref().map(codes));
    let cosines = cosines();
    let mut bits = Bits {
        out,
        held: 0,
        count: 0,
    };
    let mut last = [0i32; 3];
    let side = 8 * step;
    // One unit of the picture (edges repeat): Y, Cb, Cr.
    let mut planes = [[0f32; 256]; 3];
    for top in (0..h).step_by(side) {
        for left in (0..w).step_by(side) {
            for y in 0..side {
                let row = (top + y).min(h - 1) * w;
                for x in 0..side {
                    let at = (row + (left + x).min(w - 1)) * 4;
                    let [r, g, b] = [0, 1, 2].map(|i| f32::from(rgba[at + i]));
                    let k = y * side + x;
                    planes[0][k] = 0.299 * r + 0.587 * g + 0.114 * b - 128.0;
                    planes[1][k] = -0.168_736 * r - 0.331_264 * g + 0.5 * b;
                    planes[2][k] = 0.5 * r - 0.418_688 * g - 0.081_312 * b;
                }
            }
            let mut write = |plane: usize, sample: &dyn Fn(usize, usize) -> f32| {
                let kind = plane.min(1);
                let block = transform(&cosines, sample, &quant[kind]);
                bits.number(&dc[kind], 0, block[0] - last[plane]);
                last[plane] = block[0];
                let mut run = 0;
                for &v in &block[1..] {
                    if v == 0 {
                        run += 1;
                        continue;
                    }
                    while run > 15 {
                        let (code, length) = ac[kind][0xf0];
                        bits.put(code, length);
                        run -= 16;
                    }
                    bits.number(&ac[kind], run, v);
                    run = 0;
                }
                if run > 0 {
                    let (code, length) = ac[kind][0];
                    bits.put(code, length);
                }
            };
            for part in 0..step * step {
                let (dx, dy) = (part % step * 8, part / step * 8);
                write(0, &|x, y| planes[0][(dy + y) * side + dx + x]);
            }
            for plane in 1..3 {
                let p = &planes[plane];
                if step == 1 {
                    write(plane, &|x, y| p[y * side + x]);
                } else {
                    write(plane, &|x, y| {
                        let k = 2 * (y * side + x);
                        (p[k] + p[k + 1] + p[k + side] + p[k + side + 1]) / 4.0
                    });
                }
            }
        }
    }
    // (Unused bits are ones.)
    bits.put(0x7f, 7);
    let mut out = bits.out;
    out.extend([0xff, 0xd9]);
    Some(out)
}

fn segment(out: &mut Vec<u8>, marker: u8, data: &[u8]) {
    out.extend([0xff, marker]);
    out.extend((data.len() as u16 + 2).to_be_bytes());
    out.extend(data);
}

/// The matrix of the DCT: `[frequency][sample]`.
fn cosines() -> [[f32; 8]; 8] {
    std::array::from_fn(|u| {
        let scale = if u == 0 { 0.125f32.sqrt() } else { 0.5 };
        std::array::from_fn(|x| {
            let angle = (2 * x + 1) as f32 * u as f32 * std::f32::consts::PI / 16.0;
            scale * angle.cos()
        })
    })
}

/// The quantized coefficients of a block in zigzag order.
fn transform(
    cosines: &[[f32; 8]; 8],
    sample: &dyn Fn(usize, usize) -> f32,
    quant: &[u8; 64],
) -> [i32; 64] {
    let mut rows = [[0f32; 8]; 8];
    for (y, row) in rows.iter_mut().enumerate() {
        let samples: [f32; 8] = std::array::from_fn(|x| sample(x, y));
        for (v, c) in row.iter_mut().zip(cosines) {
            *v = c.iter().zip(&samples).map(|(c, s)| c * s).sum();
        }
    }
    ZIGZAG.map(|i| {
        let (v, u) = (i / 8, i % 8);
        let sum: f32 = (0..8).map(|y| cosines[v][y] * rows[y][u]).sum();
        (sum / f32::from(quant[i])).round() as i32
    })
}
