//! From the planes of an image to premultiplied RGBA, cropped, turned and
//! mirrored on the way: the only buffers of the image's size are its planes
//! and the result.

use lumen_av1::{Layout, Picture, Plane};
use lumen_common::{Error, Result};

use super::super::colour::{Colours, luma_weights};
use super::boxes::{self, File, Item, Parsed, Transformations};

pub enum Planes {
    Whole(Box<Picture>),
    Grid(Grid),
}

impl Planes {
    fn format(&self) -> (Layout, u8, lumen_av1::Colour) {
        match self {
            Planes::Whole(p) => (p.layout, p.depth, p.colour),
            Planes::Grid(g) => (g.layout, g.depth, g.colour),
        }
    }

    fn plane(&self, index: usize) -> Option<Plane<'_>> {
        match self {
            Planes::Whole(picture) => picture.plane(index),
            Planes::Grid(grid) => grid.planes.get(index).map(|(data, stride)| Plane {
                data,
                stride: *stride,
            }),
        }
    }
}

/// The cells of a grid put together.
pub struct Grid {
    size: (u32, u32),
    layout: Layout,
    depth: u8,
    colour: lumen_av1::Colour,
    /// Samples and bytes per row.
    planes: Vec<(Vec<u8>, usize)>,
}

impl Grid {
    /// `like` its first cell.
    pub fn new(grid: &boxes::Grid, like: &Picture) -> Grid {
        let (x, y) = like.layout.shifts();
        let bytes = if like.depth > 8 { 2 } else { 1 };
        let plane = |x: u32, y: u32| {
            let stride = grid.width.div_ceil(1 << x) as usize * bytes;
            (
                vec![0; stride * grid.height.div_ceil(1 << y) as usize],
                stride,
            )
        };
        let mut planes = vec![plane(0, 0)];
        if like.layout != Layout::Gray {
            planes.extend([plane(x, y), plane(x, y)]);
        }
        Grid {
            size: (grid.width, grid.height),
            layout: like.layout,
            depth: like.depth,
            colour: like.colour,
            planes,
        }
    }

    /// Copy the part of a cell that is inside the image.
    pub fn put(&mut self, cell: &Picture, at: (u32, u32)) -> Parsed<()> {
        if (cell.layout, cell.depth) != (self.layout, self.depth) {
            return Err("cells of different formats".to_owned());
        }
        let bytes = if self.depth > 8 { 2 } else { 1 };
        for (index, (data, stride)) in self.planes.iter_mut().enumerate() {
            let (x, y) = if index == 0 {
                (0, 0)
            } else {
                self.layout.shifts()
            };
            if !at.0.is_multiple_of(1 << x) || !at.1.is_multiple_of(1 << y) {
                return Err("cells that share chroma samples".to_owned());
            }
            let source = cell.plane(index).ok_or("a cell without colours")?;
            let width = cell.width.min(self.size.0 - at.0).div_ceil(1 << x) as usize * bytes;
            let height = cell.height.min(self.size.1 - at.1).div_ceil(1 << y);
            for row in 0..height {
                let to = ((at.1 >> y) + row) as usize * *stride + (at.0 >> x) as usize * bytes;
                data[to..to + width].copy_from_slice(&source.row(row)[..width]);
            }
        }
        Ok(())
    }
}

/// Which part of an image shows, and which way round.
pub struct Placement {
    /// Width and height from the upper left corner on.
    shown: (u32, u32),
    turns: u8,
    mirror: Option<u8>,
}

impl Placement {
    pub fn plain(width: u32, height: u32) -> Placement {
        Placement {
            shown: (width, height),
            turns: 0,
            mirror: None,
        }
    }

    pub fn of(file: &File<'_>, item: &Item) -> Parsed<Placement> {
        let (width, height) = file.size(item)?;
        let Transformations {
            crop,
            turns,
            mirror,
        } = file.transformations(item)?;
        let crop = crop.and_then(|clap| clean_aperture(clap, width, height));
        Ok(Placement {
            shown: crop.unwrap_or((width, height)),
            turns,
            mirror,
        })
    }

    pub fn size(&self) -> (u32, u32) {
        let (width, height) = self.shown;
        if self.turns % 2 == 1 {
            (height, width)
        } else {
            (width, height)
        }
    }

    /// Where the pixels of the cropped image go: the index of the first one,
    /// and the steps to the next one of its row and of its column.
    fn steps(&self) -> (isize, isize, isize) {
        let (width, height) = self.size();
        let (w, h) = (width as isize, height as isize);
        // Positions as (x, y) of the first pixel, and of both steps.
        let [mut first, mut along, mut down] = match self.turns {
            0 => [(0, 0), (1, 0), (0, 1)],
            1 => [(0, h - 1), (0, -1), (1, 0)],
            2 => [(w - 1, h - 1), (-1, 0), (0, -1)],
            _ => [(w - 1, 0), (0, 1), (-1, 0)],
        };
        match self.mirror {
            Some(0) => {
                first.1 = h - 1 - first.1;
                (along.1, down.1) = (-along.1, -down.1);
            }
            Some(_) => {
                first.0 = w - 1 - first.0;
                (along.0, down.0) = (-along.0, -down.0);
            }
            None => {}
        }
        let index = |(x, y): (isize, isize)| x + y * w;
        (index(first), index(along), index(down))
    }
}

/// The size of a `clap` that keeps the upper left corner. Chrome ignores all
/// others, damaged ones too.
fn clean_aperture(clap: [u32; 8], width: u32, height: u32) -> Option<(u32, u32)> {
    let [wn, wd, hn, hd, xn, xd, yn, yd] = clap.map(|v| i64::from(v as i32));
    let side = |n: i64, d: i64, (offset, of): (i64, i64), whole: u32| {
        let whole = i64::from(whole);
        if n <= 0 || d <= 0 || of <= 0 || n % d != 0 || n / d > whole {
            return None;
        }
        // The middle of the image moved by the offset, less half the size.
        let first = (whole - n / d) * of + 2 * offset;
        (first == 0).then_some((n / d) as u32)
    };
    Some((
        side(wn, wd, (xn, xd), width)?,
        side(hn, hd, (yn, yd), height)?,
    ))
}

/// How three samples become red, green and blue.
enum Formula {
    /// Fixed point numbers of [`SHIFT`] bits.
    Weights {
        y: i32,
        red: i32,
        green: (i32, i32),
        blue: i32,
    },
    /// Green, blue and red as they are (lossless images).
    Identity,
    YCgCo,
}

const SHIFT: u32 = 16;

struct Range {
    black: i32,
    /// From a luma step to an 8-bit step, and from a chroma step.
    luma: f32,
    chroma: f32,
    half: i32,
}

impl Range {
    fn new(depth: u8, full: bool) -> Range {
        let steps = 1 << (depth - 8);
        let most = ((256 * steps) - 1) as f32;
        let (black, luma, chroma) = if full {
            (0, most, most)
        } else {
            (16 * steps, (219 * steps) as f32, (224 * steps) as f32)
        };
        Range {
            black,
            luma: 255.0 / luma,
            chroma: 255.0 / chroma,
            half: 128 * steps,
        }
    }
}

fn fixed(value: f32) -> i32 {
    (value * (1 << SHIFT) as f32).round() as i32
}

fn rounded(value: i32) -> u8 {
    ((value + (1 << (SHIFT - 1))) >> SHIFT).clamp(0, 255) as u8
}

/// Read a row of samples.
fn widen(row: &[u8], deep: bool, out: &mut [i32]) {
    if deep {
        for (to, from) in out.iter_mut().zip(row.as_chunks::<2>().0) {
            *to = i32::from(u16::from_le_bytes(*from));
        }
    } else {
        for (to, from) in out.iter_mut().zip(row) {
            *to = i32::from(*from);
        }
    }
}

/// The chroma samples of a row, one for each pixel. A sample lies between the
/// pixels that share it, so each pixel gets three parts of its own and one of
/// the nearest other one, in both directions.
struct Chroma<'a> {
    plane: Plane<'a>,
    shifts: (u32, u32),
    /// Samples per row, and rows.
    size: (usize, u32),
    deep: bool,
    near: Vec<i32>,
    far: Vec<i32>,
    out: Vec<i32>,
}

impl Chroma<'_> {
    fn row(&mut self, y: u32) {
        let (across, down) = self.shifts;
        let own = y >> down;
        widen(self.plane.row(own), self.deep, &mut self.near);
        if across == 0 {
            self.out.copy_from_slice(&self.near);
            return;
        }
        let mut parts = 4;
        if down == 1 {
            let other = if y.is_multiple_of(2) {
                own.saturating_sub(1)
            } else {
                own + 1
            };
            let other = other.min(self.size.1 - 1);
            widen(self.plane.row(other), self.deep, &mut self.far);
            for (near, far) in self.near.iter_mut().zip(&self.far) {
                *near = 3 * *near + far;
            }
            parts = 16;
        }
        let shift = if parts == 16 { 4 } else { 2 };
        let row = &self.near;
        let last = row.len() - 1;
        let mix = |own: i32, other: i32| (3 * own + other + parts / 2) >> shift;
        let count = self.out.len();
        self.out[0] = mix(row[0], row[0]);
        for (pair, two) in self.out[1..].chunks_exact_mut(2).zip(row.windows(2)) {
            pair[0] = mix(two[0], two[1]);
            pair[1] = mix(two[1], two[0]);
        }
        if count.is_multiple_of(2) {
            self.out[count - 1] = mix(row[last], row[last]);
        }
    }
}

/// Premultiplied RGBA of an image. `alpha`: its planes, and whether the
/// colours are multiplied already.
pub fn to_rgba(
    image: &Planes,
    alpha: Option<(&Planes, bool)>,
    colours: &Colours,
    placement: &Placement,
) -> Result<Vec<u8>> {
    let bad = |what: &str| Error::Decode(format!("AVIF: {what}"));
    let (layout, depth, stream) = image.format();
    let cicp = colours.cicp(stream);
    let range = Range::new(depth, cicp.full_range);
    let formula = match cicp.matrix {
        0 if layout == Layout::Yuv444 => Formula::Identity,
        8 if layout != Layout::Gray => Formula::YCgCo,
        // (Without colours any matrix does.)
        _ => {
            let weights = luma_weights(&cicp);
            let (kr, kb) = match layout {
                Layout::Gray => weights.unwrap_or((0.299, 0.114)),
                _ => weights.ok_or_else(|| bad("a colour matrix that is not supported"))?,
            };
            let kg = 1.0 - kr - kb;
            let part = |k: f32| 2.0 * (1.0 - k) * range.chroma;
            Formula::Weights {
                y: fixed(range.luma),
                red: fixed(part(kr)),
                green: (fixed(part(kb) * kb / kg), fixed(part(kr) * kr / kg)),
                blue: fixed(part(kb)),
            }
        }
    };
    let to_srgb = colours.to_srgb(&cicp);

    let (width, height) = placement.shown;
    let across = width as usize;
    let deep = depth > 8;
    let whole = match image {
        Planes::Whole(picture) => (picture.width, picture.height),
        Planes::Grid(grid) => grid.size,
    };
    let luma = image.plane(0).ok_or_else(|| bad("no luma"))?;
    let chroma = |index| {
        let shifts = layout.shifts();
        let samples = whole.0.div_ceil(1 << shifts.0) as usize;
        image.plane(index).map(|plane| Chroma {
            plane,
            shifts,
            size: (samples, whole.1.div_ceil(1 << shifts.1)),
            deep,
            near: vec![0; samples],
            far: vec![0; samples],
            out: vec![0; whole.0 as usize],
        })
    };
    let mut chroma = chroma(1).zip(chroma(2));
    let mut y_row = vec![0; across];
    let alpha = match alpha {
        Some((planes, multiplied)) => {
            let (_, depth, colour) = planes.format();
            let plane = planes.plane(0).ok_or_else(|| bad("no alpha"))?;
            Some((
                plane,
                depth > 8,
                Range::new(depth, colour.full_range),
                multiplied,
            ))
        }
        None => None,
    };
    let mut a_row = vec![0; if alpha.is_some() { across } else { 0 }];

    let mut line = vec![[0, 0, 0, 255]; across];
    let mut out = vec![0; across * height as usize * 4];
    let (mut start, along, down) = placement.steps();
    for y in 0..height {
        widen(luma.row(y), deep, &mut y_row);
        match &mut chroma {
            Some((u, v)) => {
                u.row(y);
                v.row(y);
                colour_row(&formula, &range, [&y_row, &u.out, &v.out], &mut line);
            }
            None => {
                let scale = fixed(range.luma);
                for (pixel, y) in line.iter_mut().zip(&y_row) {
                    let gray = rounded((y - range.black) * scale);
                    pixel[..3].fill(gray);
                }
            }
        }
        if let Some(to) = &to_srgb {
            for pixel in &mut line {
                let [r, g, b, _] = *pixel;
                [pixel[0], pixel[1], pixel[2]] = to.convert([r, g, b]);
            }
        }
        if let Some((plane, deep, range, multiplied)) = &alpha {
            widen(plane.row(y), *deep, &mut a_row);
            let scale = fixed(range.luma);
            for (pixel, a) in line.iter_mut().zip(&a_row) {
                let a = rounded((a - range.black) * scale);
                pixel[3] = a;
                for c in &mut pixel[..3] {
                    *c = if *multiplied {
                        (*c).min(a)
                    } else {
                        ((u16::from(*c) * u16::from(a) + 127) / 255) as u8
                    };
                }
            }
        }
        let pixels = out.as_chunks_mut::<4>().0;
        if along == 1 {
            pixels[start as usize..][..line.len()].copy_from_slice(&line);
        } else {
            let mut at = start;
            for pixel in &line {
                pixels[at as usize] = *pixel;
                at += along;
            }
        }
        start += down;
    }
    Ok(out)
}

fn colour_row(formula: &Formula, range: &Range, rows: [&[i32]; 3], line: &mut [[u8; 4]]) {
    let [ys, us, vs] = rows.map(|row| &row[..line.len()]);
    let samples = ys.iter().zip(us).zip(vs);
    match *formula {
        Formula::Weights {
            y: scale,
            red,
            green,
            blue,
        } => {
            for (pixel, ((y, u), v)) in line.iter_mut().zip(samples) {
                let light = (y - range.black) * scale;
                let (u, v) = (u - range.half, v - range.half);
                *pixel = [
                    rounded(light + red * v),
                    rounded(light - green.0 * u - green.1 * v),
                    rounded(light + blue * u),
                    255,
                ];
            }
        }
        Formula::Identity => {
            let scale = fixed(range.luma);
            let value = |sample: i32| rounded((sample - range.black) * scale);
            for (pixel, ((g, b), r)) in line.iter_mut().zip(samples) {
                *pixel = [value(*r), value(*g), value(*b), 255];
            }
        }
        Formula::YCgCo => {
            let (luma, chroma) = (fixed(range.luma), fixed(range.chroma));
            for (pixel, ((y, cg), co)) in line.iter_mut().zip(samples) {
                let y = (y - range.black) * luma;
                let (cg, co) = ((cg - range.half) * chroma, (co - range.half) * chroma);
                *pixel = [
                    rounded(y - cg + co),
                    rounded(y + cg),
                    rounded(y - cg - co),
                    255,
                ];
            }
        }
    }
}
