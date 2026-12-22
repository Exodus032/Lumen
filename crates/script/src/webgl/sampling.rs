//! Filtered texture lookups for all lanes of a batch at once: coordinates,
//! wrapping and interpolation run over whole [`Lanes`], only the texel
//! reads go lane by lane. The arithmetic is that of [`Sampler::sample`],
//! step for step.

use super::lanes::{self, ALL, Lanes, Mask, N, bits};
use super::tex::{Dim, Sampler, Texels, cube_face, e, srgb_lut, wrap_coord};

type Ints = [i32; N];

/// Mip levels of the largest textures (4096²: 13), as a power of two.
const MAX_LEVELS: usize = 16;

/// Levels each lane reads.
struct Levels {
    near: Ints,
    far: Ints,
    /// Weight of `far`.
    weight: [f32; N],
    /// Lanes that interpolate between texels (the others take the nearest).
    linear: Mask,
    /// Lanes that read both levels.
    blended: Mask,
}

/// Texel coordinates along one axis.
struct Axis {
    /// The nearest texel, or the lower one of the two to interpolate.
    a: Ints,
    b: Ints,
    /// Weight of `b`.
    t: [f32; N],
}

/// Wrap `x` into 0…size - 1.
fn wrap(x: &mut Ints, size: &Ints, mode: u32) {
    let powers = size.iter().fold(0, |any, s| any | s & (s - 1)) == 0;
    if mode == e::REPEAT && powers {
        for (x, s) in x.iter_mut().zip(size) {
            *x &= s - 1;
        }
    } else if mode == e::CLAMP_TO_EDGE {
        for (x, s) in x.iter_mut().zip(size) {
            *x = (*x).min(s - 1).max(0);
        }
    } else {
        for (x, s) in x.iter_mut().zip(size) {
            *x = wrap_coord(*x, *s, mode);
        }
    }
}

impl Axis {
    /// `at`: coordinates in units of the texture; `offset` in texels.
    fn new(at: &Lanes, size: &Ints, offset: Option<&Lanes>, linear: bool, mode: u32) -> Axis {
        let mut axis = Axis {
            a: [0; N],
            b: [0; N],
            t: [0.0; N],
        };
        let mut x = [0.0f32; N];
        for ((x, at), size) in x.iter_mut().zip(at.as_flat()).zip(size) {
            let at = if at.abs() < f32::INFINITY { *at } else { 0.0 };
            *x = at * *size as f32 - 0.5;
        }
        if let Some(offset) = offset {
            for (x, o) in x.iter_mut().zip(offset.as_flat()) {
                *x += lanes::to_i32(*o) as f32;
            }
        }
        if linear {
            for ((x, a), t) in x.iter().zip(&mut axis.a).zip(&mut axis.t) {
                let low = lanes::floor(*x);
                *a = low as i32;
                *t = x - low;
            }
            for (a, b) in axis.a.iter().zip(&mut axis.b) {
                *b = a.wrapping_add(1);
            }
            wrap(&mut axis.b, size, mode);
        } else {
            for (x, a) in x.iter().zip(&mut axis.a) {
                *a = lanes::floor(x + 0.5) as i32;
            }
        }
        wrap(&mut axis.a, size, mode);
        axis
    }
}

/// `out = v` in the lanes of `mask`.
fn assign(out: &mut Lanes, v: &[f32; N], mask: Mask) {
    if mask == ALL {
        out.as_flat_mut().copy_from_slice(v);
        return;
    }
    for ((o, v), m) in out
        .as_flat_mut()
        .iter_mut()
        .zip(v)
        .zip(lanes::expand(mask).as_flattened())
    {
        *o = f32::from_bits(v.to_bits() & m | o.to_bits() & !m);
    }
}

impl Sampler<'_> {
    /// [`Sampler::sample`] in the lanes of `mask`, for the components in
    /// `want`.
    pub fn sample_lanes(
        &self,
        coord: &[Lanes; 4],
        lod: &Lanes,
        offset: Option<&[Lanes; 3]>,
        mask: Mask,
        want: [bool; 4],
        out: &mut [Lanes; 4],
    ) {
        if self.dim == Dim::D3 {
            for l in bits(mask) {
                let offset = offset.map_or([0; 3], |o| o.map(|o| lanes::to_i32(o.get(l))));
                let c = self.sample(coord.map(|c| c.get(l)), lod.get(l), offset);
                for (o, c) in out.iter_mut().zip(c) {
                    o.set(l, c);
                }
            }
            return;
        }
        let levels = self.levels(lod);
        let (linear, blended) = (levels.linear, levels.blended);
        let place = self.place(coord);
        for (mask, smooth) in [(mask & linear, true), (mask & !linear, false)] {
            if mask == 0 {
                continue;
            }
            self.filter(&levels.near, coord, &place, offset, mask, smooth, want, out);
            let blended = blended & mask;
            if blended == 0 {
                continue;
            }
            let mut second = [Lanes::ZERO; 4];
            self.filter(
                &levels.far,
                coord,
                &place,
                offset,
                blended,
                smooth,
                want,
                &mut second,
            );
            for k in 0..4 {
                if !want[k] {
                    continue;
                }
                let mut mixed = [0.0f32; N];
                for (((m, a), b), t) in mixed
                    .iter_mut()
                    .zip(out[k].as_flat())
                    .zip(second[k].as_flat())
                    .zip(&levels.weight)
                {
                    *m = lanes::mix(*a, *b, *t);
                }
                assign(&mut out[k], &mixed, blended);
            }
        }
    }

    /// [`Sampler::select`] in every lane.
    fn levels(&self, lod: &Lanes) -> Levels {
        let mut out = Levels {
            near: [0; N],
            far: [0; N],
            weight: [0.0; N],
            linear: 0,
            blended: 0,
        };
        let magnify = Mask::from(self.mag_filter == e::LINEAR) * ALL;
        let minify = Mask::from(matches!(
            self.min_filter,
            e::LINEAR | e::LINEAR_MIPMAP_NEAREST | e::LINEAR_MIPMAP_LINEAR
        )) * ALL;
        if magnify == minify && !self.mipmapped() {
            out.linear = magnify;
            return out;
        }
        let mut lod = *lod;
        let mut small = Lanes::ZERO;
        for (lod, small) in lod.as_flat_mut().iter_mut().zip(small.as_flat_mut()) {
            *lod = lod.max(self.min_lod).min(self.max_lod);
            *small = lanes::truth(*lod > 0.0);
            *lod = if *lod > 0.0 { *lod } else { 0.0 };
        }
        let minified = lanes::nonzero(&small);
        out.linear = minify & minified | magnify & !minified;
        let last = self.levels.len().saturating_sub(1) as f32;
        let lods = lod.as_flat().iter();
        match self.min_filter {
            e::NEAREST_MIPMAP_NEAREST | e::LINEAR_MIPMAP_NEAREST => {
                for (near, lod) in out.near.iter_mut().zip(lods) {
                    *near = (lanes::ceil(lod + 0.5) - 1.0).max(0.0).min(last) as i32;
                }
            }
            e::NEAREST_MIPMAP_LINEAR | e::LINEAR_MIPMAP_LINEAR => {
                let mut two = Lanes::ZERO;
                for ((((near, far), weight), two), lod) in out
                    .near
                    .iter_mut()
                    .zip(&mut out.far)
                    .zip(&mut out.weight)
                    .zip(two.as_flat_mut())
                    .zip(lods)
                {
                    let whole = lanes::floor(*lod);
                    let (a, b) = (whole.min(last), (whole + 1.0).min(last));
                    *near = a as i32;
                    *far = b as i32;
                    *weight = lod - whole;
                    *two = lanes::truth((*weight > 0.0) & (a < b));
                }
                out.blended = lanes::nonzero(&two);
            }
            _ => {}
        }
        out
    }

    /// Image layer and coordinates on it.
    fn place(&self, coord: &[Lanes; 4]) -> (Ints, Lanes, Lanes) {
        let mut layer = [0; N];
        match self.dim {
            Dim::Cube => {
                let (mut s, mut t) = (Lanes::ZERO, Lanes::ZERO);
                for (l, layer) in layer.iter_mut().enumerate() {
                    let (face, u, v) = cube_face(coord[0].get(l), coord[1].get(l), coord[2].get(l));
                    *layer = face as i32;
                    s.set(l, u);
                    t.set(l, v);
                }
                (layer, s, t)
            }
            Dim::Array => {
                let last = self.levels.first().map_or(0, |img| img.d as i32 - 1);
                for (l, c) in layer.iter_mut().zip(coord[2].as_flat()) {
                    *l = (lanes::floor(c + 0.5) as i32).clamp(0, last.max(0));
                }
                (layer, coord[0], coord[1])
            }
            _ => (layer, coord[0], coord[1]),
        }
    }

    /// Read level `level[l]` with one filter.
    #[allow(clippy::too_many_arguments)]
    fn filter(
        &self,
        level: &Ints,
        coord: &[Lanes; 4],
        (layer, s, t): &(Ints, Lanes, Lanes),
        offset: Option<&[Lanes; 3]>,
        mask: Mask,
        linear: bool,
        want: [bool; 4],
        out: &mut [Lanes; 4],
    ) {
        let Some(first) = self.levels.first() else {
            return;
        };
        let mut sizes = [(1, 1); MAX_LEVELS];
        for (size, img) in sizes.iter_mut().zip(&self.levels) {
            *size = (img.w as i32, img.h as i32);
        }
        let (mut w, mut h) = ([0; N], [0; N]);
        for ((w, h), level) in w.iter_mut().zip(&mut h).zip(level) {
            (*w, *h) = sizes[*level as usize % MAX_LEVELS];
        }
        let modes = if self.dim == Dim::Cube {
            [e::CLAMP_TO_EDGE; 2]
        } else {
            [self.wrap[0], self.wrap[1]]
        };
        let x = Axis::new(s, &w, offset.map(|o| &o[0]), linear, modes[0]);
        let y = Axis::new(t, &h, offset.map(|o| &o[1]), linear, modes[1]);
        let mut at = [[0; N]; 4];
        let corners = if linear { 4 } else { 1 };
        for (c, at) in at.iter_mut().enumerate().take(corners) {
            let x = if c & 1 == 0 { &x.a } else { &x.b };
            let y = if c & 2 == 0 { &y.a } else { &y.b };
            for l in 0..N {
                at[l] = (layer[l] * h[l] + y[l]) * w[l] + x[l];
            }
        }
        let format = first.format;
        let channels = usize::from(format.channels);
        let mut words = [[0u32; N]; 4];
        let packed = !format.float && channels == 4;
        if packed {
            let mut texels: [&[[u8; 4]]; MAX_LEVELS] = [&[]; MAX_LEVELS];
            for (texels, img) in texels.iter_mut().zip(&self.levels) {
                if let Texels::U8(bytes) = &img.data {
                    *texels = bytes.as_chunks().0;
                }
            }
            for (words, at) in words.iter_mut().zip(&at).take(corners) {
                for ((word, at), level) in words.iter_mut().zip(at).zip(level) {
                    if let Some(px) = texels[*level as usize % MAX_LEVELS].get(*at as usize) {
                        *word = u32::from_le_bytes(*px);
                    }
                }
            }
        }
        let mut v = [[0.0f32; N]; 4];
        for k in (0..4).filter(|k| want[*k]) {
            if k >= channels {
                assign(
                    &mut out[k],
                    &[if k == 3 { format.one() } else { 0.0 }; N],
                    mask,
                );
                continue;
            }
            if packed && format.srgb && k < 3 {
                let lut = srgb_lut();
                for (v, words) in v.iter_mut().zip(&words).take(corners) {
                    for (v, w) in v.iter_mut().zip(words) {
                        *v = lut[usize::from((w >> (8 * k)) as u8)];
                    }
                }
            } else if packed {
                for (v, words) in v.iter_mut().zip(&words).take(corners) {
                    for (v, w) in v.iter_mut().zip(words) {
                        *v = (w >> (8 * k) & 255) as i32 as f32 * (1.0 / 255.0);
                    }
                }
            } else {
                for (v, at) in v.iter_mut().zip(&at).take(corners) {
                    for ((v, at), level) in v.iter_mut().zip(at).zip(level) {
                        let at = *at as usize * channels + k;
                        *v = match self.levels.get(*level as usize).map(|img| &img.data) {
                            Some(Texels::U8(bytes)) => {
                                f32::from(bytes.get(at).copied().unwrap_or(0)) * (1.0 / 255.0)
                            }
                            Some(Texels::F32(values)) => values.get(at).copied().unwrap_or(0.0),
                            None => 0.0,
                        };
                    }
                }
            }
            if !linear {
                assign(&mut out[k], &v[0], mask);
                continue;
            }
            let [c00, c10, c01, c11] = &v;
            let mut mixed = [0.0f32; N];
            for l in 0..N {
                let a = lanes::mix(c00[l], c10[l], x.t[l]);
                let b = lanes::mix(c01[l], c11[l], x.t[l]);
                mixed[l] = lanes::mix(a, b, y.t[l]);
            }
            assign(&mut out[k], &mixed, mask);
        }
        if linear && self.dim == Dim::Cube {
            // Filters that reach over an edge read the neighbouring face.
            let mut edge = [0; N];
            for (l, edge) in edge.iter_mut().enumerate() {
                let within = |v: f32, n: i32| {
                    let v = v * n as f32;
                    (v >= 0.5) & (v < n as f32 - 0.5)
                };
                *edge = Mask::from(!within(s.get(l), w[l]) | !within(t.get(l), h[l])) << l;
            }
            for l in bits(edge.iter().fold(0, |a, b| a | b) & mask) {
                let c = self.sample_level(level[l] as usize, coord.map(|c| c.get(l)), true, [0; 3]);
                for (o, c) in out.iter_mut().zip(c) {
                    o.set(l, c);
                }
            }
        }
    }
}
