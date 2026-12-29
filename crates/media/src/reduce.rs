//! Decoded pictures made smaller before they leave the decoder: a 4K video in
//! a box of 900 pixels would be copied from process to process, 12 MB a
//! picture, to end up as one pixel for every sixteen.

use crate::convert::{Crop, FrameData, Nv12Frame, Turn, converted_size};

/// Largest `shrink`: the sums of 8 bit samples of one column fit 16 bits.
pub const MOST: u32 = 256;

/// Makes picture after picture smaller; keeps its memory for the next one.
#[derive(Default)]
pub struct Reducer {
    narrow: Vec<u16>,
    wide: Vec<u32>,
    pub spare: Vec<u8>,
}

/// Where the samples of a picture are: what to add of a row to sums, one for
/// each sample.
pub trait Rows {
    /// Add the luma row `y`.
    fn luma<T: Sum>(&self, y: usize, sums: &mut [T]);
    /// Add the chroma row `y`, blue and red in turn.
    fn chroma<T: Sum>(&self, y: usize, sums: &mut [T]);
}

/// Room for sums of samples.
pub trait Sum: Copy + Default {
    fn add(&mut self, sample: u16);
    fn get(self) -> u32;
}

// (`wrapping`: nothing overflows, and the checks would keep the compiler from
// making vector code.)
impl Sum for u16 {
    #[inline(always)]
    fn add(&mut self, sample: u16) {
        *self = self.wrapping_add(sample);
    }

    #[inline(always)]
    fn get(self) -> u32 {
        u32::from(self)
    }
}

impl Sum for u32 {
    #[inline(always)]
    fn add(&mut self, sample: u16) {
        *self = self.wrapping_add(u32::from(sample));
    }

    #[inline(always)]
    fn get(self) -> u32 {
        self
    }
}

/// Add a row of samples.
#[inline(always)]
pub fn add_row<T: Sum>(sums: &mut [T], row: &[u8]) {
    for (sum, &sample) in sums.iter_mut().zip(row) {
        sum.add(u16::from(sample));
    }
}

/// [`add_row`] of two planes in turn.
#[inline(always)]
pub fn add_pairs<T: Sum>(sums: &mut [T], blue: &[u8], red: &[u8]) {
    let pairs = sums.as_chunks_mut::<2>().0.iter_mut();
    for (sums, (&blue, &red)) in pairs.zip(blue.iter().zip(red)) {
        sums[0].add(u16::from(blue));
        sums[1].add(u16::from(red));
    }
}

fn add_deep_row<T: Sum>(sums: &mut [T], row: &[u8]) {
    for (sum, &sample) in sums.iter_mut().zip(row.as_chunks::<2>().0) {
        sum.add(u16::from_le_bytes(sample));
    }
}

impl Rows for Nv12Frame {
    fn luma<T: Sum>(&self, y: usize, sums: &mut [T]) {
        let row = &self.data[y * self.stride..][..self.stride];
        match self.deep {
            true => add_deep_row(sums, row),
            false => add_row(sums, row),
        }
    }

    fn chroma<T: Sum>(&self, y: usize, sums: &mut [T]) {
        self.luma(self.height as usize + y, sums);
    }
}

/// How sums become the samples of a row: `groups` means of `across` columns
/// from `from` on, each of `down` rows.
#[derive(Clone, Copy)]
struct Groups {
    from: usize,
    groups: usize,
    across: usize,
    down: usize,
    deep: bool,
}

/// `CHANNELS`: sums in turn.
fn means<const CHANNELS: usize, T: Sum>(sums: &[T], how: Groups, out: &mut [u8]) {
    let count = (how.across * how.down) as u64;
    // (Division by it: the means have at most 16 bits.)
    let factor = (1u64 << 40).div_ceil(count);
    let mean = |sum: u32| ((u64::from(sum) + count / 2) * factor) >> 40;
    let columns = sums.as_chunks::<CHANNELS>().0;
    let mut put = |group: usize, sums: [u32; CHANNELS]| {
        for (channel, sum) in sums.into_iter().enumerate() {
            let at = group * CHANNELS + channel;
            if how.deep {
                out[at * 2..at * 2 + 2].copy_from_slice(&(mean(sum) as u16).to_le_bytes());
            } else {
                out[at] = mean(sum) as u8;
            }
        }
    };
    let add = |mut total: [u32; CHANNELS], column: &[T; CHANNELS]| {
        for (total, sum) in total.iter_mut().zip(column) {
            *total = total.wrapping_add(sum.get());
        }
        total
    };
    let whole = columns[how.from.min(columns.len())..].chunks_exact(how.across);
    let whole = whole.take(how.groups);
    let done = whole.len();
    for (group, columns) in whole.enumerate() {
        put(group, columns.iter().fold([0; CHANNELS], add));
    }
    // What reaches beyond the picture repeats its last column.
    for group in done..how.groups {
        let start = how.from + group * how.across;
        let columns = (start..start + how.across).map(|x| &columns[x.min(columns.len() - 1)]);
        put(group, columns.fold([0; CHANNELS], add));
    }
}

/// The shape of a picture whose samples `Rows` has.
#[derive(Clone, Copy)]
pub struct Shape {
    pub width: u32,
    pub height: u32,
    pub crop: Crop,
    pub deep: bool,
}

impl Reducer {
    /// The visible part of a 4:2:0 picture `shrink` times smaller; what
    /// belongs to its time is left empty.
    pub fn reduce(&mut self, rows: &impl Rows, shape: Shape, shrink: u32) -> Nv12Frame {
        let shrink = shrink.clamp(1, MOST);
        let size = converted_size(&shape.crop, shrink, Turn::default());
        let width = size.0.next_multiple_of(2) as usize;
        let height = size.1.next_multiple_of(2) as usize;
        let stride = width << u32::from(shape.deep);
        let mut data = std::mem::take(&mut self.spare);
        data.resize(stride * height * 3 / 2, 0);
        if shape.deep {
            planes(
                &mut self.wide,
                rows,
                shape,
                shrink as usize,
                (stride, height),
                &mut data,
            );
        } else {
            planes(
                &mut self.narrow,
                rows,
                shape,
                shrink as usize,
                (stride, height),
                &mut data,
            );
        }
        Nv12Frame {
            width: width as u32,
            height: height as u32,
            stride,
            crop: Crop {
                x: 0,
                y: 0,
                width: size.0,
                height: size.1,
            },
            deep: shape.deep,
            data: FrameData::Owned(data),
            reduced: Some((shrink, (shape.crop.width, shape.crop.height))),
            ..Nv12Frame::default()
        }
    }
}

fn planes<T: Sum>(
    sums: &mut Vec<T>,
    rows: &impl Rows,
    shape: Shape,
    shrink: usize,
    (stride, height): (usize, usize),
    data: &mut [u8],
) {
    let bytes = 1 + usize::from(shape.deep);
    let (width, coded) = (shape.width as usize, shape.height as usize);
    let (x, y) = (shape.crop.x as usize, shape.crop.y as usize);
    let how = Groups {
        from: x,
        groups: stride / bytes,
        across: shrink,
        down: shrink,
        deep: shape.deep,
    };
    let (luma, chroma) = data.split_at_mut(stride * height);
    for (out, row) in luma.chunks_exact_mut(stride).zip(0..) {
        sums.clear();
        sums.resize(width, T::default());
        for down in 0..shrink {
            rows.luma((y + row * shrink + down).min(coded - 1), sums);
        }
        means::<1, T>(sums, how, out);
    }
    let how = Groups {
        from: x / 2,
        groups: how.groups / 2,
        ..how
    };
    for (out, row) in chroma.chunks_exact_mut(stride).zip(0..) {
        sums.clear();
        sums.resize(width.next_multiple_of(2), T::default());
        for down in 0..shrink {
            let last = coded.div_ceil(2) - 1;
            rows.chroma((y / 2 + row * shrink + down).min(last), sums);
        }
        means::<2, T>(sums, how, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(width: u32, height: u32, crop: Crop, deep: bool) -> Nv12Frame {
        let stride = (width as usize) << u32::from(deep);
        let samples = width as usize * height as usize * 3 / 2;
        let sample = |i: usize| (i * 37 + i / 91 * 11) % 251;
        let data: Vec<u8> = match deep {
            false => (0..samples).map(|i| sample(i) as u8).collect(),
            true => (0..samples)
                .flat_map(|i| ((sample(i) as u16) << 8).to_le_bytes())
                .collect(),
        };
        Nv12Frame {
            width,
            height,
            stride,
            crop,
            deep,
            data: data.into(),
            ..Nv12Frame::default()
        }
    }

    /// Every sample of the smaller picture is the mean of those in its place.
    #[test]
    fn smaller_pictures_are_means() {
        let crop = |x, y, width, height| Crop {
            x,
            y,
            width,
            height,
        };
        for (width, height, crop, shrink) in [
            (64, 48, crop(0, 0, 64, 46), 2),
            (64, 48, crop(4, 2, 55, 43), 3),
            (96, 80, crop(0, 0, 96, 80), 5),
            (16, 64, crop(0, 0, 3, 64), 4),
        ] {
            for deep in [false, true] {
                let frame = picture(width, height, crop, deep);
                let shape = Shape {
                    width,
                    height,
                    crop,
                    deep,
                };
                let small = Reducer::default().reduce(&frame, shape, shrink);
                let size = converted_size(&crop, shrink, Turn::default());
                assert_eq!((small.crop.width, small.crop.height), size);
                assert_eq!(small.reduced, Some((shrink, (crop.width, crop.height))));
                assert_eq!(small.size(), (crop.width, crop.height));
                let at = |f: &Nv12Frame, row: usize, x: usize| {
                    let row = &f.data[row * f.stride..][..f.stride];
                    match deep {
                        false => u64::from(row[x]),
                        true => u64::from(u16::from_le_bytes([row[2 * x], row[2 * x + 1]])),
                    }
                };
                let n = shrink as usize;
                let (w, h) = (width as usize, height as usize);
                let mean = |total: u64| (total + (n * n / 2) as u64) / (n * n) as u64;
                for y in 0..small.crop.height as usize {
                    for x in 0..small.crop.width as usize {
                        let (left, top) = (crop.x as usize + x * n, crop.y as usize + y * n);
                        let all = (0..n * n).map(|i| {
                            at(&frame, (top + i / n).min(h - 1), (left + i % n).min(w - 1))
                        });
                        assert_eq!(at(&small, y, x), mean(all.sum()), "{x} {y} {shrink}");
                    }
                }
                for y in 0..small.height as usize / 2 {
                    for x in 0..small.width as usize {
                        let (left, top) = (crop.x as usize / 2, crop.y as usize / 2 + y * n);
                        let all = (0..n * n).map(|i| {
                            let column = (left + x / 2 * n + i % n).min(w / 2 - 1);
                            let row = (top + i / n).min(h / 2 - 1);
                            at(&frame, h + row, column * 2 + x % 2)
                        });
                        let got = at(&small, small.height as usize + y, x);
                        assert_eq!(got, mean(all.sum()), "chroma {x} {y} {shrink}");
                    }
                }
            }
        }
    }
}
