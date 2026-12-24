//! NV12 → premultiplied RGBA8 conversion (BT.601/709, limited/full range,
//! display-aperture crop and a 2:1 box downscale).

use std::ops::Range;

use lumen_common::media::MAX_VIDEO_FRAME;

use crate::mp4::sps::{Matrix, Range as SampleRange};

/// A crop rectangle in coded-frame pixels (even-aligned, from the decoder's
/// `MF_MT_MINIMUM_DISPLAY_APERTURE`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Crop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// The bytes of a decoded frame.
pub enum FrameData {
    Owned(Vec<u8>),
    /// Still in the decoder's output buffer.
    #[cfg(windows)]
    Decoder(crate::sys::nv12::LockedFrame),
}

impl std::ops::Deref for FrameData {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            FrameData::Owned(data) => data,
            #[cfg(windows)]
            FrameData::Decoder(frame) => frame.bytes(),
        }
    }
}

impl From<Vec<u8>> for FrameData {
    fn from(data: Vec<u8>) -> FrameData {
        FrameData::Owned(data)
    }
}

impl Default for FrameData {
    fn default() -> FrameData {
        FrameData::Owned(Vec::new())
    }
}

impl std::fmt::Debug for FrameData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} bytes", self.len())
    }
}

/// One decoded NV12 frame. `data` holds the luma plane (`stride` bytes per
/// row, `height` rows) followed by the interleaved chroma plane
/// (`stride` bytes per row, `height/2` rows).
#[derive(Debug, Default)]
pub struct Nv12Frame {
    /// Coded size (16-row aligned; may be larger than the display size).
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub crop: Crop,
    pub data: FrameData,
    /// Presentation time in seconds.
    pub pts: f64,
    /// Frame duration in seconds (0 when unknown).
    pub dur: f64,
}

impl Nv12Frame {
    /// The display size in pixels (after cropping and the 2:1 downscale).
    pub fn display_size(&self, max: (u32, u32)) -> (u32, u32) {
        let scale = if self.crop.width > max.0 || self.crop.height > max.1 {
            2
        } else {
            1
        };
        (
            (self.crop.width / scale).max(1),
            (self.crop.height / scale).max(1),
        )
    }
}

/// Conversion parameters.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub matrix: Matrix,
    pub range: SampleRange,
    /// Frames wider/taller than this are downscaled 2:1 while converting.
    pub max: (u32, u32),
}

impl Default for Options {
    fn default() -> Options {
        Options {
            // The SPS VUI decides when present; the default matches common
            // HD content (and MF's own default for >= 720 rows).
            matrix: Matrix::Bt601,
            range: SampleRange::Limited,
            max: MAX_VIDEO_FRAME,
        }
    }
}

impl Options {
    /// Default matrix for content without a VUI: BT.709 from 720 rows up.
    pub fn matrix_for_height(height: u32) -> Matrix {
        if height >= 720 {
            Matrix::Bt709
        } else {
            Matrix::Bt601
        }
    }
}

/// Convert `frame` into `out` (RGBA8, opaque). Returns the pixel dimensions
/// written. `out` is resized as needed; only the used prefix is meaningful.
pub fn convert(frame: &Nv12Frame, opts: Options, out: &mut Vec<u8>) -> (u32, u32) {
    let scale = if frame.crop.width > opts.max.0 || frame.crop.height > opts.max.1 {
        2
    } else {
        1
    };
    let out_w = (frame.crop.width / scale).max(1);
    let out_h = (frame.crop.height / scale).max(1);
    let len = out_w as usize * out_h as usize * 4;
    out.resize(len, 255);
    // Single-threaded: per-frame thread spawning measured slower and, worse,
    // highly variable under CPU load (which shows up as dropped frames).
    convert_rows(frame, &opts, scale, out_w, 0..out_h, out);
    (out_w, out_h)
}

fn convert_rows(
    frame: &Nv12Frame,
    opts: &Options,
    scale: u32,
    out_w: u32,
    rows: Range<u32>,
    out: &mut [u8],
) {
    let (kr, kb) = match opts.matrix {
        Matrix::Bt601 => (0.299_f32, 0.114_f32),
        Matrix::Bt709 => (0.2126_f32, 0.0722_f32),
        Matrix::Bt2020 => (0.2627_f32, 0.0593_f32),
    };
    let kg = 1.0 - kr - kb;
    let (y_scale, y_off, c_scale): (f32, i32, f32) = match opts.range {
        SampleRange::Limited => (255.0 / 219.0, 16i32, 255.0 / 224.0),
        SampleRange::Full => (1.0, 0i32, 1.0),
    };
    let y_scale = (y_scale * 256.0).round() as i32;
    let q = |value: f32| (value * 256.0).round() as i32;
    let r_v = q(2.0 * (1.0 - kr) * c_scale);
    let b_u = q(2.0 * (1.0 - kb) * c_scale);
    let g_u = q(2.0 * (1.0 - kb) * kb / kg * c_scale);
    let g_v = q(2.0 * (1.0 - kr) * kr / kg * c_scale);

    let data: &[u8] = &frame.data;
    let mut parts = Row::new(if scale == 1 { out_w as usize } else { 0 });
    let mut chroma_of = None;
    let stride = frame.stride;
    let chroma_base = stride.saturating_mul(frame.height as usize);
    let coded_w = frame.width as usize;
    let coded_h = frame.height as usize;
    let out_w_usize = out_w as usize;
    let crop_x = frame.crop.x as usize;
    let crop_y = frame.crop.y as usize;

    // One output row at a time into a slice; integer math and pre-sliced
    // planes keep the inner loop free of bounds checks.
    for (local, oy) in rows.enumerate() {
        let sy = crop_y + oy as usize * scale as usize;
        let row_start = local * out_w_usize * 4;
        let row = &mut out[row_start..row_start + out_w_usize * 4];
        if sy >= coded_h {
            row.fill(0);
            continue;
        }
        let y_row = &data[sy * stride..sy * stride + coded_w];
        let chroma_row_base = chroma_base + (sy / 2) * stride;
        if scale == 2 {
            let y2 = if sy + 1 < coded_h {
                Some(&data[(sy + 1) * stride..(sy + 1) * stride + coded_w])
            } else {
                None
            };
            for (ox, pixel) in row.chunks_exact_mut(4).enumerate() {
                let sx = crop_x + ox * 2;
                let mut sum = y_row[sx] as u32;
                let mut count = 1u32;
                if sx + 1 < coded_w {
                    sum += y_row[sx + 1] as u32;
                    count += 1;
                }
                if let Some(y2) = y2 {
                    sum += y2[sx] as u32;
                    count += 1;
                    if sx + 1 < coded_w {
                        sum += y2[sx + 1] as u32;
                        count += 1;
                    }
                }
                let cx = (sx / 2).min(coded_w.saturating_sub(1) / 2);
                let cy = (sy / 2).min(coded_h.saturating_sub(2) / 2);
                let uv = chroma_row_base.min(chroma_base + cy * stride) + cx * 2;
                let y = sum / count;
                paint_pixel(
                    pixel,
                    y as i32,
                    data[uv] as i32,
                    data[uv + 1] as i32,
                    y_off,
                    y_scale,
                    r_v,
                    g_u,
                    g_v,
                    b_u,
                );
            }
        } else {
            // Two rows share their chroma: what it adds is worked out once.
            let cy = (sy / 2).min(coded_h.saturating_sub(2) / 2);
            if chroma_of != Some(cy) {
                chroma_of = Some(cy);
                let uv_row = &data[chroma_base + cy * stride..][..coded_w.next_multiple_of(2)];
                let add = |u: i32, v: i32, half: i32| ((u + v + half) >> 8) as i16;
                parts.r.add(uv_row, crop_x, |_, v| add(0, r_v * v, 128));
                parts
                    .g
                    .add(uv_row, crop_x, |u, v| -add(g_u * u, g_v * v, 128));
                parts.b.add(uv_row, crop_x, |u, _| add(b_u * u, 0, 128));
            }
            let y_row = &y_row[crop_x..][..out_w_usize];
            for (light, y) in parts.light.iter_mut().zip(y_row) {
                *light = (((i32::from(*y) - y_off) * y_scale + 128) >> 8) as i16;
            }
            parts.write(row);
        }
    }
}

/// One of the colours of a row.
struct Plane {
    /// What the chroma adds, a value per pixel and one more.
    add: Vec<i16>,
    out: Vec<u8>,
}

impl Plane {
    fn add(&mut self, uv: &[u8], crop_x: usize, add: impl Fn(i32, i32) -> i16) {
        let uv = &uv[crop_x / 2 * 2..];
        // (An odd crop starts with the second pixel of a pair.)
        let odd = crop_x % 2;
        if odd == 1 {
            self.add[0] = add(i32::from(uv[0]) - 128, i32::from(uv[1]) - 128);
        }
        let pairs = self.add[odd..].chunks_exact_mut(2);
        for (pair, c) in pairs.zip(uv[2 * odd..].chunks_exact(2)) {
            pair.fill(add(i32::from(c[0]) - 128, i32::from(c[1]) - 128));
        }
    }

    fn light(&mut self, light: &[i16]) {
        for ((out, light), add) in self.out.iter_mut().zip(light).zip(&self.add) {
            *out = (light + add).clamp(0, 255) as u8;
        }
    }
}

/// One row on its way to RGBA, step by step: each a loop the compiler turns
/// into vector code.
struct Row {
    light: Vec<i16>,
    r: Plane,
    g: Plane,
    b: Plane,
}

impl Row {
    fn new(width: usize) -> Row {
        let plane = || Plane {
            add: vec![0; width + 2],
            out: vec![0; width],
        };
        Row {
            light: vec![0; width],
            r: plane(),
            g: plane(),
            b: plane(),
        }
    }

    fn write(&mut self, row: &mut [u8]) {
        for plane in [&mut self.r, &mut self.g, &mut self.b] {
            plane.light(&self.light);
        }
        let parts = self.r.out.iter().zip(&self.g.out).zip(&self.b.out);
        for (pixel, ((r, g), b)) in row.chunks_exact_mut(4).zip(parts) {
            pixel.copy_from_slice(&u32::from_le_bytes([*r, *g, *b, 255]).to_le_bytes());
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn paint_pixel(
    pixel: &mut [u8],
    y: i32,
    u: i32,
    v: i32,
    y_off: i32,
    y_scale: i32,
    r_v: i32,
    g_u: i32,
    g_v: i32,
    b_u: i32,
) {
    let yv = ((y - y_off) * y_scale + 128) >> 8;
    let uu = u - 128;
    let vv = v - 128;
    let r = yv + ((r_v * vv + 128) >> 8);
    let g = yv - ((g_u * uu + g_v * vv + 128) >> 8);
    let b = yv + ((b_u * uu + 128) >> 8);
    pixel[0] = r.clamp(0, 255) as u8;
    pixel[1] = g.clamp(0, 255) as u8;
    pixel[2] = b.clamp(0, 255) as u8;
    pixel[3] = 255;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A uniform NV12 frame with the given Y/U/V values.
    fn owned(frame: &mut Nv12Frame) -> &mut [u8] {
        match &mut frame.data {
            FrameData::Owned(data) => data,
            #[cfg(windows)]
            FrameData::Decoder(_) => unreachable!(),
        }
    }

    fn gray_frame(w: u32, h: u32, y: u8, u: u8, v: u8) -> Nv12Frame {
        let stride = w as usize;
        let mut data = vec![y; stride * h as usize];
        // Chroma plane: U,V pairs.
        for _ in 0..(stride / 2) * (h as usize / 2) {
            data.push(u);
            data.push(v);
        }
        Nv12Frame {
            width: w,
            height: h,
            stride,
            crop: Crop {
                x: 0,
                y: 0,
                width: w,
                height: h,
            },
            data: data.into(),
            ..Nv12Frame::default()
        }
    }

    fn pixel(out: &[u8], w: u32, x: u32, y: u32) -> (u8, u8, u8) {
        let i = (y * w + x) as usize * 4;
        (out[i], out[i + 1], out[i + 2])
    }

    #[test]
    fn limited_range_white_black_grey() {
        let mut out = Vec::new();
        let white = gray_frame(4, 4, 235, 128, 128);
        assert_eq!(convert(&white, Options::default(), &mut out), (4, 4));
        assert_eq!(pixel(&out, 4, 0, 0), (255, 255, 255));
        assert_eq!(out[3], 255);

        let black = gray_frame(4, 4, 16, 128, 128);
        convert(&black, Options::default(), &mut out);
        assert_eq!(pixel(&out, 4, 1, 2), (0, 0, 0));

        let grey = gray_frame(4, 4, 126, 128, 128);
        convert(&grey, Options::default(), &mut out);
        let (r, g, b) = pixel(&out, 4, 0, 0);
        assert!((r as i32 - 128).abs() <= 2, "{r}");
        assert_eq!((r, g), (g, b));
    }

    #[test]
    fn full_range_is_identity_luma() {
        let mut out = Vec::new();
        let frame = gray_frame(4, 4, 200, 128, 128);
        convert(
            &frame,
            Options {
                range: SampleRange::Full,
                ..Options::default()
            },
            &mut out,
        );
        assert_eq!(pixel(&out, 4, 0, 0), (200, 200, 200));
    }

    #[test]
    fn bt709_red() {
        // Y=76 U=84 V=255 (BT.709 limited) is a saturated red patch.
        let mut out = Vec::new();
        let frame = gray_frame(4, 4, 76, 84, 255);
        convert(
            &frame,
            Options {
                matrix: Matrix::Bt709,
                ..Options::default()
            },
            &mut out,
        );
        let (r, g, b) = pixel(&out, 4, 0, 0);
        assert_eq!((r, b), (255, 0));
        assert!(g <= 16, "green {g}");
    }

    /// The fast rows give what the formula gives, pixel by pixel.
    #[test]
    fn rows_are_exact_for_every_crop() {
        let (w, h) = (22usize, 6usize);
        let mut data: Vec<u8> = Vec::new();
        let mut seed = 7u32;
        data.resize_with(w * h * 3 / 2, || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as u8
        });
        for (x, width) in [(0, 22), (1, 21), (3, 8), (4, 7), (21, 1)] {
            let crop = Crop {
                x,
                y: 1,
                width,
                height: 5,
            };
            let frame = Nv12Frame {
                width: w as u32,
                height: h as u32,
                stride: w,
                crop,
                data: data.clone().into(),
                ..Nv12Frame::default()
            };
            let mut out = Vec::new();
            let opts = Options {
                matrix: Matrix::Bt709,
                ..Options::default()
            };
            convert(&frame, opts, &mut out);
            // BT.709, limited range, in 1/256.
            for (i, got) in out.chunks_exact(4).enumerate() {
                let (px, py) = (x as usize + i % width as usize, 1 + i / width as usize);
                let uv = w * h + py / 2 * w + px / 2 * 2;
                let mut expected = [0; 4];
                paint_pixel(
                    &mut expected,
                    i32::from(data[py * w + px]),
                    i32::from(data[uv]),
                    i32::from(data[uv + 1]),
                    16,
                    298,
                    459,
                    55,
                    136,
                    541,
                );
                assert_eq!(got, expected, "{crop:?} pixel {i}");
            }
        }
    }

    #[test]
    fn crop_with_odd_origin() {
        // 6x6 coded frame; luma value 100 everywhere except the 3x3 crop
        // region at (1,1), which is 220.
        let mut frame = gray_frame(6, 6, 100, 128, 128);
        for y in 1..4 {
            for x in 1..4 {
                owned(&mut frame)[y * 6 + x] = 220;
            }
        }
        frame.crop = Crop {
            x: 1,
            y: 1,
            width: 3,
            height: 3,
        };
        let mut out = Vec::new();
        let opts = Options {
            range: SampleRange::Full,
            ..Options::default()
        };
        assert_eq!(convert(&frame, opts, &mut out), (3, 3));
        assert_eq!(pixel(&out, 3, 0, 0), (220, 220, 220));
        assert_eq!(pixel(&out, 3, 2, 2), (220, 220, 220));
    }

    #[test]
    fn two_to_one_downscale_averages() {
        // 4x4 frame, half black (16) and half white (235).
        let mut frame = gray_frame(4, 4, 16, 128, 128);
        for y in 0..4 {
            for x in 2..4 {
                owned(&mut frame)[y * 4 + x] = 235;
            }
        }
        let mut out = Vec::new();
        let opts = Options {
            max: (2, 2),
            ..Options::default()
        };
        assert_eq!(convert(&frame, opts, &mut out), (2, 2));
        // Left column averaged (16,16,16,16) -> black; right -> white.
        assert_eq!(pixel(&out, 2, 0, 0), (0, 0, 0));
        assert_eq!(pixel(&out, 2, 1, 1), (255, 255, 255));
    }
}
