//! What the browser tells the helper to do on the card, in order. The page
//! has a say in every number: the helper checks all that Direct3D does not
//! ([`crate::card`]).

use lumen_sandbox::wire::{Malformed, Reader, Result, Writer};

/// The browser names its images, buffers, shaders and queries.
pub type Id = u32;

macro_rules! codes {
    ($(#[$doc:meta])* $name:ident { $($(#[$inner:meta])* $value:ident),* $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        #[repr(u8)]
        pub enum $name { $($(#[$inner])* $value),* }

        impl $name {
            pub const ALL: &[$name] = &[$($name::$value),*];

            fn read(r: &mut Reader<'_>) -> Result<$name> {
                $name::ALL.get(usize::from(r.u8()?)).copied().ok_or(Malformed)
            }
        }
    };
}

codes! {
    /// How texels lie in memory: components, bits, kind.
    Format {
        R8, Rg8, Rgba8, Srgba8, R8Snorm, Rg8Snorm, Rgba8Snorm, Rgb10A2,
        R16F, Rg16F, Rgba16F, R32F, Rg32F, Rgba32F, R11G11B10F,
        R8I, Rg8I, Rgba8I, R16I, Rg16I, Rgba16I, R32I, Rg32I, Rgba32I,
        R8U, Rg8U, Rgba8U, R16U, Rg16U, Rgba16U, R32U, Rg32U, Rgba32U,
        Rgb10A2U,
        D16,
        /// Depth in the low 24 bits, stencil above.
        D24S8,
        D32F,
        /// A float, then 8 bits of stencil in 4 bytes.
        D32FS8,
    }
}

impl Format {
    /// Of one texel.
    pub fn bytes(self) -> usize {
        use Format::*;
        match self {
            R8 | R8Snorm | R8I | R8U => 1,
            Rg8 | Rg8Snorm | R16F | Rg8I | R16I | Rg8U | R16U | D16 => 2,
            Rg32F | Rgba16F | Rgba16I | Rg32I | Rgba16U | Rg32U | D32FS8 => 8,
            Rgba32F | Rgba32I | Rgba32U => 16,
            _ => 4,
        }
    }

    pub fn is_depth(self) -> bool {
        matches!(
            self,
            Format::D16 | Format::D24S8 | Format::D32F | Format::D32FS8
        )
    }

    pub fn has_stencil(self) -> bool {
        matches!(self, Format::D24S8 | Format::D32FS8)
    }

    /// 0 float (or normalized), 1 int, 2 uint.
    pub fn scalar(self) -> u8 {
        use Format::*;
        match self {
            R8I | Rg8I | Rgba8I | R16I | Rg16I | Rgba16I | R32I | Rg32I | Rgba32I => 1,
            R8U | Rg8U | Rgba8U | R16U | Rg16U | Rgba16U | R32U | Rg32U | Rgba32U | Rgb10A2U => 2,
            _ => 0,
        }
    }
}

codes! {
    Shape { Flat, Array, Cube, Volume }
}

codes! {
    /// Vertex attributes as they lie in a buffer: components, bits, kind
    /// (`N` normalized).
    Attribute {
        F32, F32x2, F32x3, F32x4, F16, F16x2, F16x4,
        U8N, U8Nx2, U8Nx4, I8N, I8Nx2, I8Nx4,
        U16N, U16Nx2, U16Nx4, I16N, I16Nx2, I16Nx4,
        U8, U8x2, U8x4, I8, I8x2, I8x4,
        U16, U16x2, U16x4, I16, I16x2, I16x4,
        U32, U32x2, U32x3, U32x4, I32, I32x2, I32x3, I32x4,
        U10N,
    }
}

codes! {
    Topology { Points, Lines, LineStrip, Triangles, TriangleStrip }
}

codes! {
    Stage { Vertex, Geometry, Pixel }
}

codes! {
    /// What a copy keeps: components, or only depths or stencils.
    Keep { All, Opaque, Luminance, Alpha, LuminanceAlpha, Depth, Stencil }
}

codes! {
    Compare { Never, Less, Equal, LessEqual, Greater, NotEqual, GreaterEqual, Always }
}

codes! {
    StencilOp { Keep, Zero, Replace, IncrementLimited, DecrementLimited, Invert, Increment, Decrement }
}

codes! {
    Factor {
        Zero, One, Source, InverseSource, SourceAlpha, InverseSourceAlpha,
        Target, InverseTarget, TargetAlpha, InverseTargetAlpha,
        SourceAlphaSaturate, Constant, InverseConstant,
    }
}

codes! {
    Equation { Add, Subtract, ReverseSubtract, Min, Max }
}

codes! {
    Wrap { Repeat, Clamp, Mirror }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Picture {
    pub format: Format,
    pub shape: Shape,
    /// Width, height, layers (faces, slices).
    pub size: [u32; 3],
    pub samples: u32,
    /// Alpha is 1 from the start (the page's format has none).
    pub opaque: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Sampler {
    pub min_linear: bool,
    pub mag_linear: bool,
    /// Between mip levels; `None`: only the first.
    pub mip_linear: Option<bool>,
    pub wrap: [Wrap; 3],
    pub min_lod: f32,
    pub max_lod: f32,
    pub anisotropy: u32,
    pub compare: Option<Compare>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct StencilFace {
    pub compare: Compare,
    pub fail: StencilOp,
    pub depth_fail: StencilOp,
    pub pass: StencilOp,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Blend {
    /// Source, target, equation: of the colours, then of alpha.
    pub ways: Option<[(Factor, Factor, Equation); 2]>,
    /// Components written, bit by bit.
    pub mask: u8,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Raster {
    /// 0 nothing, 1 front, 2 back.
    pub cull: u8,
    pub front_clockwise: bool,
    /// Units and factor of the polygon offset.
    pub offset: Option<[f32; 2]>,
    pub scissor: bool,
}

/// A part of an image with one layer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Layer {
    pub image: Id,
    pub layer: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Input {
    pub location: u8,
    pub buffer: Id,
    pub offset: u32,
    pub stride: u32,
    pub format: Attribute,
    /// 0: a value per vertex.
    pub divisor: u32,
}

/// A texture of a shader: its mip levels and how it is read. No level: it is
/// incomplete, and black.
#[derive(Clone, PartialEq, Debug)]
pub struct Texture {
    pub levels: Vec<Id>,
    pub shape: Shape,
    pub sampler: Sampler,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Indices {
    pub buffer: Id,
    pub offset: u32,
    pub wide: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Command<'a> {
    /// New images, all zero: the levels of one texture, each half as large as
    /// the one before.
    Images {
        ids: Vec<Id>,
        picture: Picture,
    },
    DropImage {
        id: Id,
    },
    /// Texels, tightly packed.
    Write {
        id: Id,
        at: [u32; 3],
        size: [u32; 3],
        data: &'a [u8],
    },
    /// The levels after the first, made from it (new images, or old ones).
    Mips {
        ids: Vec<Id>,
        picture: Picture,
    },
    /// Stretch a part of a layer over a part of another; both as x0, y0, x1,
    /// y1. `clip`: nothing else is touched.
    Copy {
        from: Layer,
        to: Layer,
        source: [i32; 4],
        target: [i32; 4],
        clip: [i32; 4],
        linear: bool,
        keep: Keep,
    },
    /// Samples to pixels.
    Resolve {
        from: Id,
        to: Id,
    },
    /// `value`: bits of floats, ints or uints as the format has it.
    ClearColor {
        to: Layer,
        value: [u32; 4],
        mask: u8,
        rect: [i32; 4],
    },
    ClearDepth {
        to: Layer,
        depth: Option<f32>,
        stencil: Option<(u8, u8)>,
        rect: [i32; 4],
    },
    /// (What `data` leaves of `size` is zero.)
    Buffer {
        id: Id,
        size: u32,
        data: &'a [u8],
    },
    Patch {
        id: Id,
        at: u32,
        data: &'a [u8],
    },
    DropBuffer {
        id: Id,
    },
    /// `again`: other code for the same, if the compiler refuses the first.
    Shader {
        id: Id,
        stage: Stage,
        code: &'a str,
        again: &'a str,
    },
    DropShader {
        id: Id,
    },
    Targets {
        colors: Vec<Option<Layer>>,
        depth: Option<Layer>,
    },
    Blend {
        targets: Vec<Blend>,
        constant: [f32; 4],
        alpha_to_coverage: bool,
        samples: u32,
    },
    Depth {
        test: Option<Compare>,
        write: bool,
    },
    Stencil {
        faces: Option<[StencilFace; 2]>,
        read: u8,
        write: u8,
        reference: u8,
    },
    Raster(Raster),
    /// x, y, width, height; the depth range.
    Viewport {
        rect: [i32; 4],
        depth: [f32; 2],
    },
    Scissor {
        rect: [i32; 4],
    },
    Shaders {
        vertex: Id,
        geometry: Option<Id>,
        pixel: Id,
    },
    Inputs(Vec<Input>),
    Textures {
        stage: Stage,
        list: Vec<Texture>,
    },
    /// Of the stages in `stages` (bit by bit).
    Constants {
        stages: u8,
        slot: u8,
        data: &'a [u8],
    },
    Draw {
        topology: Topology,
        indices: Option<Indices>,
        first: u32,
        count: u32,
        instances: u32,
    },
    BeginQuery {
        id: Id,
    },
    EndQuery {
        id: Id,
    },
    DropQuery {
        id: Id,
    },
}

fn numbers<const N: usize>(w: &mut Writer, v: [u32; N]) {
    for v in v {
        w.u32(v);
    }
}

fn signed<const N: usize>(w: &mut Writer, v: [i32; N]) {
    numbers(w, v.map(|v| v as u32));
}

fn floats<const N: usize>(w: &mut Writer, v: [f32; N]) {
    numbers(w, v.map(f32::to_bits));
}

fn read<const N: usize>(r: &mut Reader<'_>) -> Result<[u32; N]> {
    let mut out = [0; N];
    for v in &mut out {
        *v = r.u32()?;
    }
    Ok(out)
}

fn read_signed<const N: usize>(r: &mut Reader<'_>) -> Result<[i32; N]> {
    Ok(read::<N>(r)?.map(|v| v as i32))
}

fn read_floats<const N: usize>(r: &mut Reader<'_>) -> Result<[f32; N]> {
    Ok(read::<N>(r)?.map(f32::from_bits))
}

fn write_list<T>(w: &mut Writer, list: &[T], mut each: impl FnMut(&mut Writer, &T)) {
    w.u32(list.len() as u32);
    for v in list {
        each(w, v);
    }
}

fn read_list<'a, T>(
    r: &mut Reader<'a>,
    mut each: impl FnMut(&mut Reader<'a>) -> Result<T>,
) -> Result<Vec<T>> {
    let mut list = Vec::new();
    for _ in 0..r.u32()? {
        list.push(each(r)?);
    }
    Ok(list)
}

fn write_option<T>(w: &mut Writer, v: Option<T>, each: impl FnOnce(&mut Writer, T)) {
    w.bool(v.is_some());
    if let Some(v) = v {
        each(w, v);
    }
}

fn read_option<'a, T>(
    r: &mut Reader<'a>,
    each: impl FnOnce(&mut Reader<'a>) -> Result<T>,
) -> Result<Option<T>> {
    r.bool()?.then(|| each(r)).transpose()
}

impl Layer {
    fn write(self, w: &mut Writer) {
        w.u32(self.image).u32(self.layer);
    }

    fn read(r: &mut Reader<'_>) -> Result<Layer> {
        Ok(Layer {
            image: r.u32()?,
            layer: r.u32()?,
        })
    }
}

impl Picture {
    fn write(self, w: &mut Writer) {
        w.u8(self.format as u8).u8(self.shape as u8);
        numbers(w, self.size);
        w.u32(self.samples).bool(self.opaque);
    }

    fn read(r: &mut Reader<'_>) -> Result<Picture> {
        Ok(Picture {
            format: Format::read(r)?,
            shape: Shape::read(r)?,
            size: read(r)?,
            samples: r.u32()?,
            opaque: r.bool()?,
        })
    }
}

impl Sampler {
    pub(crate) fn write(&self, w: &mut Writer) {
        w.bool(self.min_linear).bool(self.mag_linear);
        write_option(w, self.mip_linear, |w, v| {
            w.bool(v);
        });
        for wrap in self.wrap {
            w.u8(wrap as u8);
        }
        w.f32(self.min_lod).f32(self.max_lod).u32(self.anisotropy);
        write_option(w, self.compare, |w, v| {
            w.u8(v as u8);
        });
    }

    fn read(r: &mut Reader<'_>) -> Result<Sampler> {
        Ok(Sampler {
            min_linear: r.bool()?,
            mag_linear: r.bool()?,
            mip_linear: read_option(r, Reader::bool)?,
            wrap: [Wrap::read(r)?, Wrap::read(r)?, Wrap::read(r)?],
            min_lod: r.f32()?,
            max_lod: r.f32()?,
            anisotropy: r.u32()?,
            compare: read_option(r, Compare::read)?,
        })
    }
}

impl<'a> Command<'a> {
    pub fn write(&self, w: &mut Writer) {
        let id = |w: &mut Writer, id: &Id| {
            w.u32(*id);
        };
        match self {
            Command::Images { ids, picture } => {
                w.u8(1);
                write_list(w, ids, id);
                picture.write(w);
            }
            Command::DropImage { id } => {
                w.u8(2).u32(*id);
            }
            Command::Write { id, at, size, data } => {
                w.u8(3).u32(*id);
                numbers(w, *at);
                numbers(w, *size);
                w.bytes(data);
            }
            Command::Mips { ids, picture } => {
                w.u8(4);
                write_list(w, ids, id);
                picture.write(w);
            }
            Command::Copy {
                from,
                to,
                source,
                target,
                clip,
                linear,
                keep,
            } => {
                w.u8(5);
                from.write(w);
                to.write(w);
                for rect in [source, target, clip] {
                    signed(w, *rect);
                }
                w.bool(*linear).u8(*keep as u8);
            }
            Command::Resolve { from, to } => {
                w.u8(6).u32(*from).u32(*to);
            }
            Command::ClearColor {
                to,
                value,
                mask,
                rect,
            } => {
                w.u8(7);
                to.write(w);
                numbers(w, *value);
                w.u8(*mask);
                signed(w, *rect);
            }
            Command::ClearDepth {
                to,
                depth,
                stencil,
                rect,
            } => {
                w.u8(8);
                to.write(w);
                write_option(w, *depth, |w, v| {
                    w.f32(v);
                });
                write_option(w, *stencil, |w, (v, mask)| {
                    w.u8(v).u8(mask);
                });
                signed(w, *rect);
            }
            Command::Buffer { id, size, data } => {
                w.u8(9).u32(*id).u32(*size).bytes(data);
            }
            Command::Patch { id, at, data } => {
                w.u8(10).u32(*id).u32(*at).bytes(data);
            }
            Command::DropBuffer { id } => {
                w.u8(11).u32(*id);
            }
            Command::Shader {
                id,
                stage,
                code,
                again,
            } => {
                w.u8(12).u32(*id).u8(*stage as u8).str(code).str(again);
            }
            Command::DropShader { id } => {
                w.u8(13).u32(*id);
            }
            Command::Targets { colors, depth } => {
                w.u8(14);
                write_list(w, colors, |w, c| write_option(w, *c, |w, l| l.write(w)));
                write_option(w, *depth, |w, l| l.write(w));
            }
            Command::Blend {
                targets,
                constant,
                alpha_to_coverage,
                samples,
            } => {
                w.u8(15);
                write_list(w, targets, |w, t| {
                    write_option(w, t.ways, |w, ways| {
                        for (source, target, equation) in ways {
                            w.u8(source as u8).u8(target as u8).u8(equation as u8);
                        }
                    });
                    w.u8(t.mask);
                });
                floats(w, *constant);
                w.bool(*alpha_to_coverage).u32(*samples);
            }
            Command::Depth { test, write } => {
                w.u8(16);
                write_option(w, *test, |w, c| {
                    w.u8(c as u8);
                });
                w.bool(*write);
            }
            Command::Stencil {
                faces,
                read,
                write,
                reference,
            } => {
                w.u8(17);
                write_option(w, *faces, |w, faces| {
                    for f in faces {
                        w.u8(f.compare as u8).u8(f.fail as u8);
                        w.u8(f.depth_fail as u8).u8(f.pass as u8);
                    }
                });
                w.u8(*read).u8(*write).u8(*reference);
            }
            Command::Raster(raster) => {
                w.u8(18).u8(raster.cull).bool(raster.front_clockwise);
                write_option(w, raster.offset, floats);
                w.bool(raster.scissor);
            }
            Command::Viewport { rect, depth } => {
                w.u8(19);
                signed(w, *rect);
                floats(w, *depth);
            }
            Command::Scissor { rect } => {
                w.u8(20);
                signed(w, *rect);
            }
            Command::Shaders {
                vertex,
                geometry,
                pixel,
            } => {
                w.u8(21).u32(*vertex);
                write_option(w, *geometry, |w, id| {
                    w.u32(id);
                });
                w.u32(*pixel);
            }
            Command::Inputs(list) => {
                w.u8(22);
                write_list(w, list, |w, i| {
                    w.u8(i.location).u32(i.buffer).u32(i.offset);
                    w.u32(i.stride).u8(i.format as u8).u32(i.divisor);
                });
            }
            Command::Textures { stage, list } => {
                w.u8(23).u8(*stage as u8);
                write_list(w, list, |w, t| {
                    write_list(w, &t.levels, id);
                    w.u8(t.shape as u8);
                    t.sampler.write(w);
                });
            }
            Command::Constants { stages, slot, data } => {
                w.u8(24).u8(*stages).u8(*slot).bytes(data);
            }
            Command::Draw {
                topology,
                indices,
                first,
                count,
                instances,
            } => {
                w.u8(25).u8(*topology as u8);
                write_option(w, *indices, |w, i| {
                    w.u32(i.buffer).u32(i.offset).bool(i.wide);
                });
                numbers(w, [*first, *count, *instances]);
            }
            Command::BeginQuery { id } => {
                w.u8(26).u32(*id);
            }
            Command::EndQuery { id } => {
                w.u8(27).u32(*id);
            }
            Command::DropQuery { id } => {
                w.u8(28).u32(*id);
            }
        }
    }

    pub fn read(r: &mut Reader<'a>) -> Result<Command<'a>> {
        let id = Reader::u32;
        Ok(match r.u8()? {
            1 => Command::Images {
                ids: read_list(r, id)?,
                picture: Picture::read(r)?,
            },
            2 => Command::DropImage { id: r.u32()? },
            3 => Command::Write {
                id: r.u32()?,
                at: read(r)?,
                size: read(r)?,
                data: r.bytes()?,
            },
            4 => Command::Mips {
                ids: read_list(r, id)?,
                picture: Picture::read(r)?,
            },
            5 => Command::Copy {
                from: Layer::read(r)?,
                to: Layer::read(r)?,
                source: read_signed(r)?,
                target: read_signed(r)?,
                clip: read_signed(r)?,
                linear: r.bool()?,
                keep: Keep::read(r)?,
            },
            6 => Command::Resolve {
                from: r.u32()?,
                to: r.u32()?,
            },
            7 => Command::ClearColor {
                to: Layer::read(r)?,
                value: read(r)?,
                mask: r.u8()?,
                rect: read_signed(r)?,
            },
            8 => Command::ClearDepth {
                to: Layer::read(r)?,
                depth: read_option(r, Reader::f32)?,
                stencil: read_option(r, |r| Ok((r.u8()?, r.u8()?)))?,
                rect: read_signed(r)?,
            },
            9 => Command::Buffer {
                id: r.u32()?,
                size: r.u32()?,
                data: r.bytes()?,
            },
            10 => Command::Patch {
                id: r.u32()?,
                at: r.u32()?,
                data: r.bytes()?,
            },
            11 => Command::DropBuffer { id: r.u32()? },
            12 => Command::Shader {
                id: r.u32()?,
                stage: Stage::read(r)?,
                code: r.str()?,
                again: r.str()?,
            },
            13 => Command::DropShader { id: r.u32()? },
            14 => Command::Targets {
                colors: read_list(r, |r| read_option(r, Layer::read))?,
                depth: read_option(r, Layer::read)?,
            },
            15 => Command::Blend {
                targets: read_list(r, |r| {
                    let ways = read_option(r, |r| {
                        let mut way =
                            || Ok((Factor::read(r)?, Factor::read(r)?, Equation::read(r)?));
                        Ok([way()?, way()?])
                    })?;
                    Ok(Blend {
                        ways,
                        mask: r.u8()?,
                    })
                })?,
                constant: read_floats(r)?,
                alpha_to_coverage: r.bool()?,
                samples: r.u32()?,
            },
            16 => Command::Depth {
                test: read_option(r, Compare::read)?,
                write: r.bool()?,
            },
            17 => Command::Stencil {
                faces: read_option(r, |r| {
                    let mut face = || {
                        Ok(StencilFace {
                            compare: Compare::read(r)?,
                            fail: StencilOp::read(r)?,
                            depth_fail: StencilOp::read(r)?,
                            pass: StencilOp::read(r)?,
                        })
                    };
                    Ok([face()?, face()?])
                })?,
                read: r.u8()?,
                write: r.u8()?,
                reference: r.u8()?,
            },
            18 => Command::Raster(Raster {
                cull: r.u8()?,
                front_clockwise: r.bool()?,
                offset: read_option(r, read_floats)?,
                scissor: r.bool()?,
            }),
            19 => Command::Viewport {
                rect: read_signed(r)?,
                depth: read_floats(r)?,
            },
            20 => Command::Scissor {
                rect: read_signed(r)?,
            },
            21 => Command::Shaders {
                vertex: r.u32()?,
                geometry: read_option(r, id)?,
                pixel: r.u32()?,
            },
            22 => Command::Inputs(read_list(r, |r| {
                Ok(Input {
                    location: r.u8()?,
                    buffer: r.u32()?,
                    offset: r.u32()?,
                    stride: r.u32()?,
                    format: Attribute::read(r)?,
                    divisor: r.u32()?,
                })
            })?),
            23 => Command::Textures {
                stage: Stage::read(r)?,
                list: read_list(r, |r| {
                    Ok(Texture {
                        levels: read_list(r, id)?,
                        shape: Shape::read(r)?,
                        sampler: Sampler::read(r)?,
                    })
                })?,
            },
            24 => Command::Constants {
                stages: r.u8()?,
                slot: r.u8()?,
                data: r.bytes()?,
            },
            25 => {
                let topology = Topology::read(r)?;
                let indices = read_option(r, |r| {
                    Ok(Indices {
                        buffer: r.u32()?,
                        offset: r.u32()?,
                        wide: r.bool()?,
                    })
                })?;
                let [first, count, instances] = read(r)?;
                Command::Draw {
                    topology,
                    indices,
                    first,
                    count,
                    instances,
                }
            }
            26 => Command::BeginQuery { id: r.u32()? },
            27 => Command::EndQuery { id: r.u32()? },
            28 => Command::DropQuery { id: r.u32()? },
            _ => return Err(Malformed),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_arrive_as_they_were_sent() {
        let layer = Layer { image: 7, layer: 3 };
        let picture = Picture {
            format: Format::Rgba16F,
            shape: Shape::Cube,
            size: [4, 4, 6],
            samples: 1,
            opaque: true,
        };
        let sampler = Sampler {
            min_linear: true,
            mag_linear: false,
            mip_linear: Some(true),
            wrap: [Wrap::Clamp, Wrap::Mirror, Wrap::Repeat],
            min_lod: -1000.0,
            max_lod: 2.5,
            anisotropy: 16,
            compare: Some(Compare::LessEqual),
        };
        let face = StencilFace {
            compare: Compare::Always,
            fail: StencilOp::Keep,
            depth_fail: StencilOp::Invert,
            pass: StencilOp::Decrement,
        };
        let way = (
            Factor::SourceAlpha,
            Factor::InverseSourceAlpha,
            Equation::Add,
        );
        let commands = [
            Command::Images {
                ids: vec![1, 2, 3],
                picture,
            },
            Command::DropImage { id: 9 },
            Command::Write {
                id: 1,
                at: [1, 2, 3],
                size: [4, 5, 6],
                data: b"texels",
            },
            Command::Mips {
                ids: vec![1, 5],
                picture,
            },
            Command::Copy {
                from: layer,
                to: layer,
                source: [-1, 2, 3, 4],
                target: [0, 0, 9, 9],
                clip: [0, 0, 5, 5],
                linear: true,
                keep: Keep::Luminance,
            },
            Command::Resolve { from: 1, to: 2 },
            Command::ClearColor {
                to: layer,
                value: [1, 2, 3, 4],
                mask: 7,
                rect: [0, 0, 2, 2],
            },
            Command::ClearDepth {
                to: layer,
                depth: Some(0.5),
                stencil: Some((3, 255)),
                rect: [0, 0, 2, 2],
            },
            Command::Buffer {
                id: 4,
                size: 100,
                data: b"vertices",
            },
            Command::Patch {
                id: 4,
                at: 8,
                data: b"more",
            },
            Command::DropBuffer { id: 4 },
            Command::Shader {
                id: 5,
                stage: Stage::Pixel,
                code: "code",
                again: "",
            },
            Command::DropShader { id: 5 },
            Command::Targets {
                colors: vec![Some(layer), None],
                depth: Some(layer),
            },
            Command::Blend {
                targets: vec![Blend {
                    ways: Some([way, way]),
                    mask: 15,
                }],
                constant: [0.0, 0.25, 0.5, 1.0],
                alpha_to_coverage: true,
                samples: u32::MAX,
            },
            Command::Depth {
                test: Some(Compare::Less),
                write: true,
            },
            Command::Stencil {
                faces: Some([face, face]),
                read: 1,
                write: 2,
                reference: 3,
            },
            Command::Raster(Raster {
                cull: 2,
                front_clockwise: true,
                offset: Some([1.0, 2.0]),
                scissor: false,
            }),
            Command::Viewport {
                rect: [-5, 0, 10, 10],
                depth: [0.0, 1.0],
            },
            Command::Scissor { rect: [0, 0, 1, 1] },
            Command::Shaders {
                vertex: 1,
                geometry: Some(2),
                pixel: 3,
            },
            Command::Inputs(vec![Input {
                location: 2,
                buffer: 4,
                offset: 12,
                stride: 32,
                format: Attribute::F32x3,
                divisor: 1,
            }]),
            Command::Textures {
                stage: Stage::Pixel,
                list: vec![Texture {
                    levels: vec![1, 2],
                    shape: Shape::Flat,
                    sampler,
                }],
            },
            Command::Constants {
                stages: 5,
                slot: 13,
                data: &[0; 16],
            },
            Command::Draw {
                topology: Topology::TriangleStrip,
                indices: Some(Indices {
                    buffer: 4,
                    offset: 2,
                    wide: false,
                }),
                first: 1,
                count: 2,
                instances: 3,
            },
            Command::BeginQuery { id: 1 },
            Command::EndQuery { id: 1 },
            Command::DropQuery { id: 1 },
        ];
        let mut w = Writer::new();
        commands.iter().for_each(|c| c.write(&mut w));
        let bytes = w.finish();
        let mut r = Reader::new(&bytes);
        for c in &commands {
            assert_eq!(Command::read(&mut r).as_ref(), Ok(c));
        }
        assert_eq!(r.end(), Ok(()));
        // Cut off anywhere it is refused, not read beyond its end.
        for end in 0..bytes.len() {
            let mut r = Reader::new(&bytes[..end]);
            while Command::read(&mut r).is_ok() {}
        }
    }
}
