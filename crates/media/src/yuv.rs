//! Conversions between the pixel formats of live tracks (limited range,
//! BT.601 or BT.709).

use lumen_common::tracks::{PixelFormat, VideoFrame};

/// `(kr, kb)` of the luma weights.
fn weights(bt709: bool) -> (f32, f32) {
    if bt709 {
        (0.2126, 0.0722)
    } else {
        (0.299, 0.114)
    }
}

/// Pictures without a stated matrix are read as BT.709 from this height on,
/// by players (ours included) as by cameras.
pub fn default_bt709(height: u32) -> bool {
    height >= 720
}

/// Write `frame` as opaque RGBA8.
pub fn to_rgba(frame: &VideoFrame, out: &mut Vec<u8>) {
    let (w, h) = (frame.width as usize, frame.height as usize);
    out.resize(w * h * 4, 255);
    if frame.format == PixelFormat::Rgba {
        out.copy_from_slice(&frame.data);
        for px in out.chunks_exact_mut(4) {
            px[3] = 255;
        }
        return;
    }
    let (kr, kb) = weights(frame.bt709);
    let kg = 1.0 - kr - kb;
    let q = |v: f32| (v * 256.0).round() as i32;
    let y_scale = q(255.0 / 219.0);
    let c = 255.0 / 224.0;
    let (r_v, b_u) = (q(2.0 * (1.0 - kr) * c), q(2.0 * (1.0 - kb) * c));
    let g_u = q(2.0 * (1.0 - kb) * kb / kg * c);
    let g_v = q(2.0 * (1.0 - kr) * kr / kg * c);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let (luma, chroma) = frame.data.split_at(w * h);
    // Distance between neighbours and between the U and V of one sample.
    let (step, v_at) = match frame.format {
        PixelFormat::I420 => (1, cw * ch),
        _ => (2, 1),
    };
    for (y, row) in out.chunks_exact_mut(w * 4).enumerate() {
        let luma = &luma[y * w..][..w];
        let chroma = &chroma[y / 2 * cw * step..];
        for (x, px) in row.chunks_exact_mut(4).enumerate() {
            let at = x / 2 * step;
            let (u, v) = (
                i32::from(chroma[at]) - 128,
                i32::from(chroma[at + v_at]) - 128,
            );
            let l = (i32::from(luma[x]) - 16) * y_scale + 128;
            px[0] = ((l + r_v * v) >> 8).clamp(0, 255) as u8;
            px[1] = ((l - g_u * u - g_v * v) >> 8).clamp(0, 255) as u8;
            px[2] = ((l + b_u * u) >> 8).clamp(0, 255) as u8;
            px[3] = 255;
        }
    }
}

/// Write `frame` as tightly packed NV12 in the given matrix. Its width and
/// height must be even.
pub fn to_nv12(frame: &VideoFrame, bt709: bool, out: &mut Vec<u8>) {
    let (w, h) = (frame.width as usize, frame.height as usize);
    debug_assert!(w.is_multiple_of(2) && h.is_multiple_of(2));
    let size = PixelFormat::Nv12.size(frame.width, frame.height);
    match frame.format {
        PixelFormat::Nv12 => {
            out.clear();
            out.extend_from_slice(&frame.data);
        }
        PixelFormat::I420 => {
            out.clear();
            out.extend_from_slice(&frame.data[..w * h]);
            let (u, v) = frame.data[w * h..].split_at(w * h / 4);
            out.extend(u.iter().zip(v).flat_map(|(&u, &v)| [u, v]));
        }
        PixelFormat::Rgba => {
            out.resize(size, 0);
            rgba_to_nv12(&frame.data, w, bt709, out);
            return;
        }
    }
    if frame.bt709 != bt709 {
        rematrix(out, PixelFormat::Nv12, w, h, bt709);
    }
}

/// Bring a tight NV12 or I420 picture from one matrix into the other (limited
/// range both), without the way over RGB.
pub fn rematrix(data: &mut [u8], format: PixelFormat, w: usize, h: usize, bt709: bool) {
    // In 1/4096: what U and V add to Y; U from U and V; V from U and V.
    let [yu, yv, uu, uv, vu, vv]: [i32; 6] = if bt709 {
        [-473, -852, 4172, 469, 307, 4200]
    } else {
        [407, 785, 4055, -453, -297, 4029]
    };
    let cw = w.div_ceil(2);
    let (luma, chroma) = data.split_at_mut(w * h);
    let (step, v_at) = match format {
        PixelFormat::Nv12 => (2, 1),
        PixelFormat::I420 => (1, cw * h.div_ceil(2)),
        PixelFormat::Rgba => return,
    };
    let clamp = |v: i32| v.clamp(0, 255) as u8;
    for (row, two) in luma.chunks_mut(w * 2).enumerate() {
        let (top, low) = two.split_at_mut(w);
        for x in 0..cw {
            let at = (row * cw + x) * step;
            let u = i32::from(chroma[at]) - 128;
            let v = i32::from(chroma[at + v_at]) - 128;
            chroma[at] = clamp(((uu * u + uv * v + 2048) >> 12) + 128);
            chroma[at + v_at] = clamp(((vu * u + vv * v + 2048) >> 12) + 128);
            let add = (yu * u + yv * v + 2048) >> 12;
            let end = (2 * x + 2).min(w);
            for y in &mut top[2 * x..end] {
                *y = clamp(i32::from(*y) + add);
            }
            if !low.is_empty() {
                for y in &mut low[2 * x..end] {
                    *y = clamp(i32::from(*y) + add);
                }
            }
        }
    }
}

fn rgba_to_nv12(rgba: &[u8], w: usize, bt709: bool, out: &mut [u8]) {
    let (kr, kb) = weights(bt709);
    let kg = 1.0 - kr - kb;
    let q = |v: f32| (v * 65536.0).round() as i32;
    let y_scale = 219.0 / 255.0;
    let (yr, yg, yb) = (q(kr * y_scale), q(kg * y_scale), q(kb * y_scale));
    let c = 224.0 / 255.0 * 0.5;
    let (ur, ug) = (q(-kr / (1.0 - kb) * c), q(-kg / (1.0 - kb) * c));
    let (vg, vb) = (q(-kg / (1.0 - kr) * c), q(-kb / (1.0 - kr) * c));
    let full = q(c);
    let (luma, chroma) = out.split_at_mut(rgba.len() / 4);
    let rows = rgba.chunks_exact(w * 8);
    for ((two, luma), chroma) in rows
        .zip(luma.chunks_exact_mut(w * 2))
        .zip(chroma.chunks_exact_mut(w))
    {
        for (px, y) in two.chunks_exact(4).zip(luma.iter_mut()) {
            let l = yr * i32::from(px[0]) + yg * i32::from(px[1]) + yb * i32::from(px[2]);
            *y = (((l + (1 << 15)) >> 16) + 16) as u8;
        }
        let (top, low) = two.split_at(w * 4);
        for ((a, b), uv) in top
            .chunks_exact(8)
            .zip(low.chunks_exact(8))
            .zip(chroma.chunks_exact_mut(2))
        {
            let sum = |c: usize| {
                i32::from(a[c]) + i32::from(a[c + 4]) + i32::from(b[c]) + i32::from(b[c + 4])
            };
            let (r, g, b) = (sum(0), sum(1), sum(2));
            let round = (128 << 18) + (1 << 17);
            uv[0] = ((ur * r + ug * g + full * b + round) >> 18).clamp(0, 255) as u8;
            uv[1] = ((full * r + vg * g + vb * b + round) >> 18).clamp(0, 255) as u8;
        }
    }
}

/// Bring the `rows` of an I420 picture up to date with `pixels`
/// (`0x00RRGGBB`, `w` in a row; both sides even). BT.601.
pub fn xrgb_to_i420(pixels: &[u32], w: usize, rows: std::ops::Range<usize>, out: &mut [u8]) {
    let h = pixels.len() / w;
    let (luma, chroma) = out.split_at_mut(w * h);
    let (u, v) = chroma.split_at_mut(w * h / 4);
    let (first, last) = (rows.start / 2, rows.end.div_ceil(2).min(h / 2));
    let half = w / 2;
    for y in first..last {
        let two = &pixels[2 * y * w..][..2 * w];
        for (p, l) in two.iter().zip(&mut luma[2 * y * w..][..2 * w]) {
            let (r, g, b) = (p >> 16 & 255, p >> 8 & 255, p & 255);
            *l = ((66 * r + 129 * g + 25 * b + (16 << 8) + 128) >> 8) as u8;
        }
        let (top, low) = two.split_at(w);
        let (u, v) = (&mut u[y * half..][..half], &mut v[y * half..][..half]);
        for (((a, b), u), v) in top
            .chunks_exact(2)
            .zip(low.chunks_exact(2))
            .zip(u.iter_mut())
            .zip(v.iter_mut())
        {
            // (Red and blue in one number, ten bits each.)
            let rb: u32 = [a[0], a[1], b[0], b[1]]
                .iter()
                .map(|p| p & 0x00ff_00ff)
                .sum();
            let g: u32 = [a[0], a[1], b[0], b[1]].iter().map(|p| p >> 8 & 255).sum();
            let (r, g, b) = ((rb >> 16) as i32, g as i32, (rb & 0xffff) as i32);
            let round = (128 << 10) + 512;
            *u = ((-38 * r - 74 * g + 112 * b + round) >> 10) as u8;
            *v = ((112 * r - 94 * g - 18 * b + round) >> 10) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_pixels_become_yuv_where_they_changed() {
        let mut out = vec![0; PixelFormat::I420.size(4, 4)];
        let red = vec![0x00ff_0000u32; 16];
        xrgb_to_i420(&red, 4, 0..4, &mut out);
        assert_eq!((out[0], out[16], out[20]), (82, 90, 240));
        let white = vec![0x00ff_ffffu32; 16];
        xrgb_to_i420(&white, 4, 3..4, &mut out);
        assert_eq!(
            (out[4], out[8], out[15]),
            (82, 235, 235),
            "the last two rows"
        );
        assert_eq!((out[17], out[18], out[23]), (90, 128, 128));
    }

    #[test]
    fn colors_survive_the_way_through_yuv() {
        let colors = [
            [255u8, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
            [255, 255, 255],
            [0, 0, 0],
            [90, 160, 200],
        ];
        for bt709 in [false, true] {
            for color in colors {
                let mut frame = VideoFrame::black(6, 4, PixelFormat::Rgba, 0);
                for px in frame.data.chunks_exact_mut(4) {
                    px[..3].copy_from_slice(&color);
                }
                let mut nv12 = VideoFrame::black(6, 4, PixelFormat::Nv12, 0);
                nv12.bt709 = bt709;
                to_nv12(&frame, bt709, &mut nv12.data);
                let mut i420 = VideoFrame::black(6, 4, PixelFormat::I420, 0);
                i420.bt709 = bt709;
                i420.data[..24].copy_from_slice(&nv12.data[..24]);
                for i in 0..6 {
                    i420.data[24 + i] = nv12.data[24 + 2 * i];
                    i420.data[30 + i] = nv12.data[25 + 2 * i];
                }
                let mut again = Vec::new();
                to_nv12(&i420, bt709, &mut again);
                assert_eq!(again, nv12.data);
                // Into the other matrix as if it had been made in it.
                let (mut other, mut direct) = (Vec::new(), Vec::new());
                to_nv12(&i420, !bt709, &mut other);
                to_nv12(&frame, !bt709, &mut direct);
                for (a, b) in other.iter().zip(&direct) {
                    assert!(a.abs_diff(*b) <= 2, "{color:?} {bt709}: {a} {b}");
                }
                for yuv in [&nv12, &i420] {
                    let mut out = Vec::new();
                    to_rgba(yuv, &mut out);
                    for px in out.chunks_exact(4) {
                        assert_eq!(px[3], 255);
                        for c in 0..3 {
                            let off = i32::from(px[c]) - i32::from(color[c]);
                            assert!(off.abs() <= 3, "{color:?} {bt709}: {px:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn odd_sizes_convert() {
        let mut frame = VideoFrame::black(5, 3, PixelFormat::I420, 0);
        frame.data[..15].fill(235);
        let mut out = Vec::new();
        to_rgba(&frame, &mut out);
        assert_eq!(out, vec![255; 5 * 3 * 4]);
    }
}
