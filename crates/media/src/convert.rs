//! NV12 and P010 → premultiplied RGBA8: matrix and range, display-aperture
//! crop, colours of other spaces than the screen's (`colour`), turning, and
//! shrinking to what is shown.

use crate::colour::{LEVELS, Look, PLAIN, ToScreen};
use crate::mp4::sps::{Colour, Matrix, Range as SampleRange};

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
    /// On the graphics card. (Players get a copy, [`crate::decode`].)
    #[cfg(windows)]
    Card(crate::sys::card::CardFrame),
    #[cfg(windows)]
    Mapped(crate::sys::card::Mapped),
}

impl FrameData {
    /// Let go of the graphics card, if the pixels are in memory of its.
    pub fn detach(&mut self) {
        #[cfg(windows)]
        if let FrameData::Mapped(frame) = self {
            *self = FrameData::Owned(frame.bytes().to_vec());
        }
    }
}

impl std::ops::Deref for FrameData {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            FrameData::Owned(data) => data,
            #[cfg(windows)]
            FrameData::Decoder(frame) => frame.bytes(),
            #[cfg(windows)]
            FrameData::Card(_) => &[],
            #[cfg(windows)]
            FrameData::Mapped(frame) => frame.bytes(),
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
    /// P010: two bytes per sample (little endian), the upper bits used.
    pub deep: bool,
    pub data: FrameData,
    /// Presentation time in seconds.
    pub pts: f64,
    /// Frame duration in seconds (0 when unknown).
    pub dur: f64,
    /// It is this many times smaller than the video's picture, whose visible
    /// size follows: enough for where it is shown.
    pub reduced: Option<(u32, (u32, u32))>,
    /// Another picture whose brightness is how opaque this one is.
    pub alpha: Option<Box<Nv12Frame>>,
}

impl Nv12Frame {
    /// The visible size of the picture as the video has it.
    pub fn size(&self) -> (u32, u32) {
        let own = (self.crop.width, self.crop.height);
        self.reduced.map_or(own, |(_, size)| size)
    }

    /// Bytes per sample.
    fn depth(&self) -> usize {
        1 + usize::from(self.deep)
    }

    /// The first `count` bytes of a row of samples from `x` on. Rows below
    /// the last luma row are those of the chroma plane.
    fn row(&self, row: usize, x: usize, count: usize) -> &[u8] {
        &self.data[row * self.stride + x * self.depth()..][..count * self.depth()]
    }
}

/// How the picture has to be turned to stand upright.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Turn {
    /// Rows become columns.
    pub swap: bool,
    /// Then: right to left, and bottom to top.
    pub flip_x: bool,
    pub flip_y: bool,
}

impl Turn {
    /// From the upper left of a transformation matrix, `[a, b, c, d]` with
    /// `x' = a·x + c·y` and `y' = b·x + d·y`. Any but quarter turns and
    /// mirrorings are ignored, as in Chromium.
    pub fn from_matrix([a, b, c, d]: [i32; 4]) -> Turn {
        match (a != 0, b != 0, c != 0, d != 0) {
            (true, false, false, true) => Turn {
                swap: false,
                flip_x: a < 0,
                flip_y: d < 0,
            },
            (false, true, true, false) => Turn {
                swap: true,
                flip_x: c < 0,
                flip_y: b < 0,
            },
            _ => Turn::default(),
        }
    }

    /// Counter-clockwise in degrees; mirrored after that.
    pub fn from_degrees(degrees: f64, mirrored: bool) -> Turn {
        let quarters = (degrees / 90.0).round();
        let off = (quarters * 90.0 - degrees).abs();
        if off.is_nan() || off >= 0.5 {
            return Turn::default();
        }
        let mut turn = Turn::from_matrix(match (quarters as i64).rem_euclid(4) {
            0 => [1, 0, 0, 1],
            1 => [0, -1, 1, 0],
            2 => [-1, 0, 0, -1],
            _ => [0, 1, -1, 0],
        });
        turn.flip_x ^= mirrored;
        turn
    }

    /// A size after the turn.
    pub fn size(self, (width, height): (u32, u32)) -> (u32, u32) {
        if self.swap {
            (height, width)
        } else {
            (width, height)
        }
    }

    /// `from` (RGBA, `width` pixels per row) upright.
    fn apply(self, from: &[u8], width: usize, out: &mut [u8]) {
        let from = from.as_chunks::<4>().0;
        let out = out.as_chunks_mut::<4>().0;
        let height = from.len() / width;
        if !self.swap {
            for (y, row) in out.chunks_exact_mut(width).enumerate() {
                let y = if self.flip_y { height - 1 - y } else { y };
                let from = &from[y * width..][..width];
                if self.flip_x {
                    for (out, px) in row.iter_mut().zip(from.iter().rev()) {
                        *out = *px;
                    }
                } else {
                    row.copy_from_slice(from);
                }
            }
            return;
        }
        // In squares, so that neither side leaves the cache.
        const SIDE: usize = 16;
        for top in (0..width).step_by(SIDE) {
            for left in (0..height).step_by(SIDE) {
                for y in top..(top + SIDE).min(width) {
                    let column = if self.flip_y { width - 1 - y } else { y };
                    let row = &mut out[y * height..][..height];
                    for (x, out) in row.iter_mut().enumerate().skip(left).take(SIDE) {
                        let line = if self.flip_x { height - 1 - x } else { x };
                        *out = from[line * width + column];
                    }
                }
            }
        }
    }
}

/// Conversion parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    pub matrix: Matrix,
    pub range: SampleRange,
    pub look: Look,
    pub turn: Turn,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            matrix: Matrix::Bt601,
            range: SampleRange::Limited,
            look: PLAIN,
            turn: Turn::default(),
        }
    }
}

impl Options {
    /// For a picture of this height whose stream states `colour`.
    pub fn new(colour: Colour, height: u32, turn: Turn) -> Options {
        Options {
            matrix: colour
                .matrix
                .unwrap_or_else(|| Options::matrix_for_height(height)),
            range: colour.range.unwrap_or_default(),
            look: Look::of(&colour),
            turn,
        }
    }

    /// Default matrix for content without a VUI: BT.709 from 720 rows up.
    pub fn matrix_for_height(height: u32) -> Matrix {
        if height >= 720 {
            Matrix::Bt709
        } else {
            Matrix::Bt601
        }
    }
}

/// How often to halve, or divide otherwise, a picture that need not be larger
/// than `wanted`.
pub fn shrink_to(size: (u32, u32), wanted: (u32, u32)) -> u32 {
    const MOST: u32 = 16;
    (size.0 / wanted.0.max(1))
        .min(size.1 / wanted.1.max(1))
        .clamp(1, MOST)
}

/// The size of a picture of `crop` that is shrunk and turned.
pub fn converted_size(crop: &Crop, shrink: u32, turn: Turn) -> (u32, u32) {
    let side = |length: u32| (length / shrink).max(1);
    turn.size((side(crop.width), side(crop.height)))
}

/// Factors from coded samples to colours.
pub(crate) struct Factors {
    pub light: f32,
    pub red: f32,
    pub green: (f32, f32),
    pub blue: f32,
    /// Where black is, of 8 bits.
    pub black: i32,
}

impl Factors {
    pub fn new(opts: &Options) -> Factors {
        let (kr, kb) = match opts.matrix {
            Matrix::Bt601 => (0.299_f32, 0.114_f32),
            Matrix::Bt709 => (0.2126_f32, 0.0722_f32),
            Matrix::Bt2020 => (0.2627_f32, 0.0593_f32),
            Matrix::Smpte240 => (0.212_f32, 0.087_f32),
        };
        let kg = 1.0 - kr - kb;
        let (light, c, black) = match opts.range {
            SampleRange::Limited => (255.0 / 219.0, 255.0 / 224.0, 16),
            SampleRange::Full => (1.0, 1.0, 0),
        };
        Factors {
            light,
            red: 2.0 * (1.0 - kr) * c,
            green: (
                2.0 * (1.0 - kb) * kb / kg * c,
                2.0 * (1.0 - kr) * kr / kg * c,
            ),
            blue: 2.0 * (1.0 - kb) * c,
            black,
        }
    }
}

/// Converts frame after frame. Keeps its tables and rows for the next one.
#[derive(Default)]
pub struct Converter {
    rows: Row,
    wide: Wide,
    look: Option<ToScreen>,
    /// A picture before its turn.
    lying: Vec<u8>,
}

impl Converter {
    /// Convert `frame` into `out` (premultiplied RGBA8), each `shrink`² pixels
    /// to one. Returns the pixel dimensions written. `out` is resized as needed.
    pub fn convert(
        &mut self,
        frame: &Nv12Frame,
        opts: &Options,
        shrink: u32,
        out: &mut Vec<u8>,
    ) -> (u32, u32) {
        let size = converted_size(&frame.crop, shrink, opts.turn);
        out.resize(size.0 as usize * size.1 as usize * 4, 255);
        if opts.turn == Turn::default() {
            self.rows(frame, opts, shrink, out);
            return size;
        }
        let mut lying = std::mem::take(&mut self.lying);
        lying.resize(out.len(), 255);
        self.rows(frame, opts, shrink, &mut lying);
        let width = converted_size(&frame.crop, shrink, Turn::default()).0;
        opts.turn.apply(&lying, width as usize, out);
        self.lying = lying;
        size
    }

    // Single-threaded: per-frame thread spawning measured slower and, worse,
    // highly variable under CPU load (which shows up as dropped frames).
    fn rows(&mut self, frame: &Nv12Frame, opts: &Options, shrink: u32, out: &mut [u8]) {
        self.opaque_rows(frame, opts, shrink, out);
        if let Some(alpha) = &frame.alpha {
            let size = converted_size(&frame.crop, shrink, Turn::default());
            see_through(alpha, size, out);
        }
    }

    fn opaque_rows(&mut self, frame: &Nv12Frame, opts: &Options, shrink: u32, out: &mut [u8]) {
        let width = converted_size(&frame.crop, shrink, Turn::default()).0 as usize;
        let factors = Factors::new(opts);
        let look = opts.look.needed().then(|| {
            if self.look.as_ref().is_none_or(|look| look.look != opts.look) {
                self.look = Some(ToScreen::new(opts.look));
            }
            self.look.as_ref().expect("made above")
        });
        let rows = out.chunks_exact_mut(width * 4).enumerate();
        if shrink == 1 && look.is_none() {
            self.rows.resize(width);
            let mut chroma_of = None;
            for (y, row) in rows {
                self.rows.convert(frame, &factors, y, &mut chroma_of, row);
            }
            return;
        }
        self.wide.resize(width);
        for (y, row) in rows {
            self.wide.read(frame, shrink as usize, y);
            self.wide.colours(frame.deep, shrink as usize, &factors);
            let [r, g, b] = &self.wide.colours;
            match look {
                Some(look) => look.row(r, g, b, row),
                None => {
                    let parts = r.iter().zip(g).zip(b);
                    for (pixel, ((r, g), b)) in row.as_chunks_mut::<4>().0.iter_mut().zip(parts) {
                        let narrow = |v: u16| ((u32::from(v) * 255 + 512) >> 10) as u8;
                        *pixel = [narrow(*r), narrow(*g), narrow(*b), 255];
                    }
                }
            }
        }
    }
}

/// Make the pixels of `out`, a picture of `size`, as opaque as `alpha` is
/// bright: 0 to 255, whatever its range says.
fn see_through(alpha: &Nv12Frame, size: (u32, u32), out: &mut [u8]) {
    let (width, height) = (size.0 as usize, size.1 as usize);
    let (columns, rows) = (alpha.crop.width as usize, alpha.crop.height as usize);
    if columns == 0 || rows == 0 {
        return;
    }
    for (y, row) in out.chunks_exact_mut(width * 4).enumerate() {
        let line = alpha.crop.y as usize + (2 * y + 1) * rows / (2 * height);
        let line = alpha.row(line, alpha.crop.x as usize, columns);
        // (The upper byte of two.)
        let (step, first) = (alpha.depth(), alpha.depth() - 1);
        for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = if columns == width {
                x
            } else {
                (2 * x + 1) * columns / (2 * width)
            };
            let a = u32::from(line[x * step + first]);
            for part in &mut pixel[..3] {
                *part = ((u32::from(*part) * a + 127) / 255) as u8;
            }
            pixel[3] = a as u8;
        }
    }
}

/// Convert one `frame` in full. See [`Converter`] for more of them.
pub fn convert(frame: &Nv12Frame, opts: Options, out: &mut Vec<u8>) -> (u32, u32) {
    Converter::default().convert(frame, &opts, 1, out)
}

/// The row of a plane with this many rows that is nearest to `row`.
fn within(row: usize, rows: usize) -> usize {
    row.min(rows.saturating_sub(1))
}

/// One row on its way to RGBA in more than 8 bits: of deep samples, of
/// several rows that become one, or for other colours than the screen's.
#[derive(Default)]
struct Wide {
    /// Sums of the samples of each pixel.
    luma: Vec<u32>,
    blue: Vec<u32>,
    red: Vec<u32>,
    colours: [Vec<u16>; 3],
}

impl Wide {
    fn resize(&mut self, width: usize) {
        for sums in [&mut self.luma, &mut self.blue, &mut self.red] {
            sums.resize(width, 0);
        }
        for colour in &mut self.colours {
            colour.resize(width, 0);
        }
    }

    /// Sum up what row `y` is made of.
    fn read(&mut self, frame: &Nv12Frame, shrink: usize, y: usize) {
        for sums in [&mut self.luma, &mut self.blue, &mut self.red] {
            sums.fill(0);
        }
        let width = self.luma.len();
        let (x, top) = (frame.crop.x as usize, frame.crop.y as usize + y * shrink);
        let (coded_w, coded_h) = (frame.width as usize, frame.height as usize);
        // (A picture narrower than its shrinking is one pixel wide.)
        let count = (width * shrink).min(coded_w - x);
        for row in top..top + shrink {
            let row = frame.row(within(row, coded_h), x, count);
            if frame.deep {
                let samples = row.as_chunks::<2>().0;
                add_up(
                    samples,
                    shrink,
                    |s| u32::from(u16::from_le_bytes(s)),
                    &mut self.luma,
                );
            } else {
                add_up(row, shrink, u32::from, &mut self.luma);
            }
        }
        let (across, chroma_top) = ((shrink / 2).max(1), top / 2);
        for row in chroma_top..chroma_top + across {
            let row = coded_h + within(row, coded_h / 2);
            let row = frame.row(row, 0, coded_w.next_multiple_of(2));
            if frame.deep {
                let pairs = row.as_chunks::<4>().0;
                let pair = |p: [u8; 4]| {
                    let sample = |a, b| u32::from(u16::from_le_bytes([a, b]));
                    (sample(p[0], p[1]), sample(p[2], p[3]))
                };
                self.add_chroma(pairs, x, shrink, pair);
            } else {
                let pair = |p: [u8; 2]| (u32::from(p[0]), u32::from(p[1]));
                self.add_chroma(row.as_chunks::<2>().0, x, shrink, pair);
            }
        }
    }

    fn add_chroma<T: Copy>(
        &mut self,
        pairs: &[T],
        x: usize,
        shrink: usize,
        read: impl Fn(T) -> (u32, u32),
    ) {
        let sums = self.blue.iter_mut().zip(&mut self.red).enumerate();
        for (column, (blue, red)) in sums {
            let first = (x + column * shrink) / 2;
            for at in first..first + (shrink / 2).max(1) {
                let (u, v) = read(pairs[within(at, pairs.len())]);
                *blue = blue.wrapping_add(u);
                *red = red.wrapping_add(v);
            }
        }
    }

    /// Colours of 10 bits from the sums.
    fn colours(&mut self, deep: bool, shrink: usize, factors: &Factors) {
        // A sum's part of the 10-bit value.
        let unit = if deep { 1.0 / 64.0 } else { 4.0 };
        let white = if deep && factors.black == 0 {
            1.0
        } else {
            (LEVELS - 1) as f32 / 1020.0
        };
        let luma = unit * white / (shrink * shrink) as f32;
        let chroma = unit * white / ((shrink / 2).max(1) as f32).powi(2);
        let (light, black) = (
            luma * factors.light,
            factors.black as f32 * 4.0 * white * factors.light,
        );
        let middle = 512.0 * white;
        let (red, blue) = (factors.red, factors.blue);
        let (green_u, green_v) = factors.green;
        let round = |value: f32| {
            // Adding it leaves the rounded value in the lowest bits.
            const WHOLE: f32 = 12_582_912.0;
            (value.clamp(0.0, (LEVELS - 1) as f32) + WHOLE).to_bits() as u16
        };
        let [r, g, b] = &mut self.colours;
        let sums = self.luma.iter().zip(&self.blue).zip(&self.red);
        let out = r.iter_mut().zip(g).zip(b);
        for (((r, g), b), ((y, u), v)) in out.zip(sums) {
            let y = *y as i32 as f32 * light - black;
            let u = *u as i32 as f32 * chroma - middle;
            let v = *v as i32 as f32 * chroma - middle;
            *r = round(y + red * v);
            *g = round(y - green_u * u - green_v * v);
            *b = round(y + blue * u);
        }
    }
}

/// Add each `shrink` samples to their sum.
fn add_up<T: Copy>(samples: &[T], shrink: usize, read: impl Fn(T) -> u32, sums: &mut [u32]) {
    fn each<const N: usize, T: Copy>(samples: &[T], read: impl Fn(T) -> u32, sums: &mut [u32]) {
        for (sum, group) in sums.iter_mut().zip(samples.as_chunks::<N>().0) {
            let total = group.iter().fold(0u32, |t, s| t.wrapping_add(read(*s)));
            *sum = sum.wrapping_add(total);
        }
    }
    match shrink {
        1 => each::<1, T>(samples, read, sums),
        2 => each::<2, T>(samples, read, sums),
        3 => each::<3, T>(samples, read, sums),
        4 => each::<4, T>(samples, read, sums),
        _ => {
            for (sum, group) in sums.iter_mut().zip(samples.chunks(shrink)) {
                // (Only a very narrow picture ends in a shorter group.)
                let total: u32 = group.iter().map(|s| read(*s)).sum();
                *sum += total * shrink as u32 / group.len() as u32;
            }
        }
    }
}

// The loops over pixels below say `wrapping`: nothing in them can overflow,
// and the checks this crate is built with (for its readers) would keep the
// compiler from making vector code of them, which costs four times as much.

/// A coded sample as the integer path reads it.
trait Sample: Copy {
    /// Bits below those of 8.
    const MORE: u32;
    const MIDDLE: i32 = 128 << Self::MORE;
    fn wide(self) -> i32;
}

impl Sample for u8 {
    const MORE: u32 = 0;
    fn wide(self) -> i32 {
        i32::from(self)
    }
}

/// P010, little endian. (14 bits: products stay small.)
impl Sample for [u8; 2] {
    const MORE: u32 = 6;
    fn wide(self) -> i32 {
        i32::from(u16::from_le_bytes(self) >> 2)
    }
}

/// One of the colours of a row.
#[derive(Default)]
struct Plane {
    /// What the chroma adds, a value per pixel and one more.
    add: Vec<i16>,
    out: Vec<u8>,
}

impl Plane {
    /// `uv`: from the pair on that the first pixel belongs to.
    fn add<S: Sample>(&mut self, uv: &[[S; 2]], odd: bool, add: impl Fn(i32, i32) -> i16) {
        let of = |pair: &[S; 2]| {
            let [u, v] = pair.map(|s| s.wide().wrapping_sub(S::MIDDLE));
            add(u, v)
        };
        let (mut uv, mut first) = (uv, 0);
        // (An odd crop starts with the second pixel of a pair.)
        if odd && let Some((pair, pairs)) = uv.split_first() {
            self.add[0] = of(pair);
            (uv, first) = (pairs, 1);
        }
        let to = &mut self.add[first..];
        for (pair, c) in to.as_chunks_mut::<2>().0.iter_mut().zip(uv) {
            *pair = [of(c); 2];
        }
    }

    fn light(&mut self, light: &[i16]) {
        for ((out, light), add) in self.out.iter_mut().zip(light).zip(&self.add) {
            *out = light.wrapping_add(*add).clamp(0, 255) as u8;
        }
    }
}

/// One row on its way to RGBA in 8 bits, step by step: each a loop the
/// compiler turns into vector code.
#[derive(Default)]
struct Row {
    light: Vec<i16>,
    r: Plane,
    g: Plane,
    b: Plane,
}

/// In 1/256.
fn fixed(factor: f32) -> i32 {
    (factor * 256.0).round() as i32
}

impl Row {
    fn resize(&mut self, width: usize) {
        self.light.resize(width, 0);
        for plane in [&mut self.r, &mut self.g, &mut self.b] {
            plane.add.resize(width + 2, 0);
            plane.out.resize(width, 0);
        }
    }

    /// Row `y` of the picture. `chroma_of`: the chroma row that is worked
    /// out; two rows share it.
    fn convert(
        &mut self,
        frame: &Nv12Frame,
        factors: &Factors,
        y: usize,
        chroma_of: &mut Option<usize>,
        out: &mut [u8],
    ) {
        let (x, y) = (frame.crop.x as usize, frame.crop.y as usize + y);
        let (coded_w, coded_h) = (frame.width as usize, frame.height as usize);
        if y >= coded_h {
            out.fill(0);
            return;
        }
        let cy = within(y / 2, coded_h / 2);
        let uv = (*chroma_of != Some(cy)).then(|| {
            *chroma_of = Some(cy);
            frame.row(
                coded_h + cy,
                x / 2 * 2,
                coded_w.next_multiple_of(2) - x / 2 * 2,
            )
        });
        let luma = frame.row(y, x, self.light.len());
        let odd = x % 2 == 1;
        if frame.deep {
            let uv = uv.map(|uv| uv.as_chunks::<2>().0.as_chunks::<2>().0);
            self.values(factors, luma.as_chunks::<2>().0, uv, odd);
        } else {
            self.values(factors, luma, uv.map(|uv| uv.as_chunks::<2>().0), odd);
        }
        self.write(out);
    }

    /// `uv`: if it is another row than before.
    fn values<S: Sample>(
        &mut self,
        factors: &Factors,
        luma: &[S],
        uv: Option<&[[S; 2]]>,
        odd: bool,
    ) {
        let shift = 8 + S::MORE;
        let half = 1i32 << (shift - 1);
        if let Some(uv) = uv {
            let (red, blue) = (fixed(factors.red), fixed(factors.blue));
            let green = (fixed(factors.green.0), fixed(factors.green.1));
            let part = |sum: i32| (sum.wrapping_add(half) >> shift) as i16;
            self.r.add(uv, odd, |_, v| part(red.wrapping_mul(v)));
            self.g.add(uv, odd, |u, v| {
                let sum = green
                    .0
                    .wrapping_mul(u)
                    .wrapping_add(green.1.wrapping_mul(v));
                part(sum).wrapping_neg()
            });
            self.b.add(uv, odd, |u, _| part(blue.wrapping_mul(u)));
        }
        let (scale, black) = (fixed(factors.light), factors.black << S::MORE);
        for (light, y) in self.light.iter_mut().zip(luma) {
            let y = y.wide().wrapping_sub(black).wrapping_mul(scale);
            *light = (y.wrapping_add(half) >> shift) as i16;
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A uniform NV12 frame with the given Y/U/V values.
    fn owned(frame: &mut Nv12Frame) -> &mut [u8] {
        match &mut frame.data {
            FrameData::Owned(data) => data,
            #[cfg(windows)]
            _ => unreachable!(),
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

    /// The formula of BT.709 in limited range, in 1/256.
    fn formula(y: u8, u: u8, v: u8) -> [u8; 4] {
        let (y, u, v) = (i32::from(y), i32::from(u) - 128, i32::from(v) - 128);
        let light = ((y - 16) * 298 + 128) >> 8;
        let add = |sum: i32| (sum + 128) >> 8;
        let colours = [
            light + add(459 * v),
            light - add(55 * u + 136 * v),
            light + add(541 * u),
        ];
        let [r, g, b] = colours.map(|c| c.clamp(0, 255) as u8);
        [r, g, b, 255]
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
            for (i, got) in out.chunks_exact(4).enumerate() {
                let (px, py) = (x as usize + i % width as usize, 1 + i / width as usize);
                let uv = w * h + py / 2 * w + px / 2 * 2;
                let expected = formula(data[py * w + px], data[uv], data[uv + 1]);
                assert_eq!(got, expected, "{crop:?} pixel {i}");
            }
            // The same picture in 16 bits.
            let deep = Nv12Frame {
                stride: 2 * w,
                deep: true,
                data: data.iter().flat_map(|&v| [0, v]).collect::<Vec<_>>().into(),
                ..frame
            };
            let mut wide = Vec::new();
            convert(&deep, opts, &mut wide);
            let off = out.iter().zip(&wide).map(|(a, b)| a.abs_diff(*b));
            assert!(off.max() <= Some(2), "{crop:?}");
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
        let mut converter = Converter::default();
        let opts = Options::default();
        assert_eq!(converter.convert(&frame, &opts, 2, &mut out), (2, 2));
        // Left column averaged (16,16,16,16) -> black; right -> white.
        assert_eq!(pixel(&out, 2, 0, 0), (0, 0, 0));
        assert_eq!(pixel(&out, 2, 1, 1), (255, 255, 255));
        // Half black, half white.
        assert_eq!(converter.convert(&frame, &opts, 4, &mut out), (1, 1));
        assert!((127..=128).contains(&out[0]), "{}", out[0]);
        assert_eq!(converter.convert(&frame, &opts, 16, &mut out), (1, 1));
        assert_eq!(out.len(), 4);
    }

    #[test]
    fn pictures_shrink_to_what_is_shown() {
        assert_eq!(shrink_to((1920, 1080), (1920, 1080)), 1);
        assert_eq!(shrink_to((1920, 1080), (961, 540)), 1);
        assert_eq!(shrink_to((1920, 1080), (640, 360)), 3);
        assert_eq!(shrink_to((1920, 1080), (0, 0)), 16);
    }

    /// `ab/cd/ef` after each turn, as Chromium shows such files.
    #[test]
    fn turned_pictures_stand_upright() {
        let from: Vec<u8> = b"abcdef".iter().flat_map(|&c| [c; 4]).collect();
        let turned = |turn: Turn| {
            let mut out = vec![0; from.len()];
            turn.apply(&from, 2, &mut out);
            String::from_utf8(out.iter().copied().step_by(4).collect()).unwrap()
        };
        const ONE: i32 = 1 << 16;
        for (matrix, expected) in [
            ([ONE, 0, 0, ONE], "abcdef"),
            // Quarter turns: clockwise, half, counter-clockwise.
            ([0, ONE, -ONE, 0], "ecafdb"),
            ([-ONE, 0, 0, -ONE], "fedcba"),
            ([0, -ONE, ONE, 0], "bdface"),
            // Mirrored.
            ([-ONE, 0, 0, ONE], "badcfe"),
            ([ONE, 0, 0, -ONE], "efcdab"),
            // Not a quarter turn.
            ([46341, 46341, -46341, 46341], "abcdef"),
        ] {
            assert_eq!(turned(Turn::from_matrix(matrix)), expected, "{matrix:?}");
        }
        assert_eq!(turned(Turn::from_degrees(90.0, false)), "bdface");
        assert_eq!(turned(Turn::from_degrees(-90.0, false)), "ecafdb");
        assert_eq!(turned(Turn::from_degrees(0.0, true)), "badcfe");
        assert_eq!(turned(Turn::from_degrees(90.0, true)), "fdbeca");
        for odd in [30.0, f64::NAN, f64::INFINITY] {
            assert_eq!(Turn::from_degrees(odd, false), Turn::default());
        }
        let quarter = Turn::from_degrees(90.0, false);
        assert_eq!(quarter.size((3, 2)), (2, 3));
    }
}
