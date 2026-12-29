//! A context on the graphics card (lumen-gpu). State and rules are the same
//! as without it ([`super::api`]); what a call does to pixels becomes a
//! [`Command`] here. The images, whose texels are only there then, know
//! theirs by an id ([`CardImage`]).
//!
//! Rows of an image go upwards on the card as they do here, so nothing has to
//! be turned over but the finished picture.
//!
//! A program the card's compiler refuses ends the stay: [`leave`] brings the
//! images back, and the software goes on with them.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lumen_gpu::command::{
    Attribute, Blend, Command, Compare, Equation, Factor, Format as Texel, Id, Indices, Input,
    Keep, Layer, Picture, Raster, Sampler as CardSampler, Shape, Stage as CardStage,
    StencilFace as Face, StencilOp, Texture as CardTexture, Topology, Wrap,
};
use lumen_gpu::{Card, Loss};
use lumen_sandbox::wire::Writer;

use super::api::{DrawTargets, clear_region};
use super::glsl::hlsl::{self, AttribInput, Link, Translated, Wiring};
use super::raster::{DrawCall, read_attrib};
use super::state::{
    ATTRIB_SLOTS, Attachment, AttribPointer, Buffer, GlContext, Program, SamplerSpec, Texture, g,
};
use super::tex::{self, Format, Image, Kind, Texels, e};
use super::vm::{Base, Dim, Stage};

/// Commands wait for company up to this many bytes.
const BATCH: usize = 1 << 20;
/// Bytes of texels written at a time.
const LARGEST: u64 = 64 << 20;
/// Converted index lists and vertices that are kept.
const KEPT: usize = 256;

/// What goes to the card next, and new names for what is there.
#[derive(Default)]
pub struct Queue {
    commands: Mutex<Waiting>,
    next: AtomicU32,
}

#[derive(Default)]
struct Waiting {
    /// Those of [`BATCH`] bytes.
    full: Vec<Vec<u8>>,
    last: Writer,
    /// How long the last one became: so will the next.
    length: usize,
}

impl Waiting {
    fn last(&mut self) -> &mut Writer {
        if self.last.is_empty() {
            self.last = Writer::with_capacity(self.length + self.length / 4 + 256);
        }
        &mut self.last
    }

    fn close(&mut self) {
        self.length = self.last.len();
        self.full.push(std::mem::take(&mut self.last).finish());
    }
}

impl Queue {
    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.commands.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn push(&self, command: &Command<'_>) {
        self.write(|to| command.write(to));
    }

    fn write(&self, write: impl FnOnce(&mut Writer)) {
        let mut waiting = self.waiting();
        write(waiting.last());
        if waiting.last.len() > BATCH {
            waiting.close();
        }
    }

    fn take(&self) -> Vec<Vec<u8>> {
        let mut waiting = self.waiting();
        if !waiting.last.is_empty() {
            waiting.close();
        }
        std::mem::take(&mut waiting.full)
    }

    fn id(&self) -> Id {
        self.next.fetch_add(1, Ordering::Relaxed) + 1
    }
}

/// The texels of an image, on the card.
#[derive(Debug)]
pub struct CardImage {
    queue: Arc<Queue>,
    pub id: Id,
    picture: Picture,
}

impl std::fmt::Debug for Queue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Queue")
    }
}

impl Drop for CardImage {
    fn drop(&mut self) {
        self.queue.push(&Command::DropImage { id: self.id });
    }
}

/// A buffer's bytes on the card.
pub struct CardBuffer {
    queue: Arc<Queue>,
    id: Id,
    size: usize,
}

impl Drop for CardBuffer {
    fn drop(&mut self) {
        self.queue.push(&Command::DropBuffer { id: self.id });
    }
}

struct CardShader {
    queue: Arc<Queue>,
    id: Id,
}

impl Drop for CardShader {
    fn drop(&mut self) {
        self.queue.push(&Command::DropShader { id: self.id });
    }
}

/// A linked program as shaders of the card.
pub struct CardProgram {
    links: Vec<Link>,
    pixel: CardShader,
    points: Option<CardShader>,
    /// By what the attributes are made of.
    vertex: HashMap<[AttribInput; ATTRIB_SLOTS], CardShader>,
    stages: [Uses; 2],
    /// The shaders are known to compile: the last vertex shader's inputs, and
    /// whether that is with the geometry shader.
    checked: Option<([AttribInput; ATTRIB_SLOTS], bool)>,
    flat: bool,
}

/// What a stage reads.
struct Uses {
    /// Byte in the constants, slot of the program, components.
    uniforms: Vec<(u32, u32, u8)>,
    bytes: u32,
    /// Slot of the program with the unit, and its kind.
    samplers: Vec<(u32, super::vm::SamplerKind)>,
    /// Blocks of the program.
    blocks: Vec<u32>,
}

/// Converted copies of buffers.
#[derive(Default)]
struct Kept {
    indices: HashMap<IndexKey, (Arc<CardBuffer>, u32)>,
    vertices: HashMap<VertexKey, Arc<CardBuffer>>,
    /// Lists of indices by whether they restart.
    restarts: HashMap<(u64, u32, u64, i32), bool>,
}

/// Version of the buffer, type, offset, count, mode, first, turned.
type IndexKey = (u64, u32, u64, i32, u32, i32, bool);
/// Version of the buffer, type, components, stride, offset, normalized.
type VertexKey = (u64, u32, u32, i32, i64, bool);

/// The card as a context has it.
pub struct Gpu {
    pub card: Card,
    pub queue: Arc<Queue>,
    /// The state the helper has, by kind: only what changed is sent.
    sent: Vec<Writer>,
    next: Writer,
    generic: Option<([u32; 4 * ATTRIB_SLOTS], CardBuffer)>,
    kept: Kept,
}

impl Gpu {
    /// `None`: there is no card for this context.
    pub fn open(software: bool, lost: impl Fn() + Send + 'static) -> Option<Gpu> {
        Some(Gpu {
            card: Card::open(software, lost)?,
            queue: Arc::default(),
            sent: Vec::new(),
            next: Writer::new(),
            generic: None,
            kept: Kept::default(),
        })
    }

    /// Hand the commands over.
    pub fn flush(&self) {
        for batch in self.queue.take() {
            self.card.run(batch);
        }
    }

    /// The same once there is enough to hand over.
    pub fn trickle(&self) {
        if !self.queue.waiting().full.is_empty() {
            self.flush();
        }
    }

    fn set(&mut self, kind: usize, command: &Command<'_>) {
        self.next.clear();
        command.write(&mut self.next);
        if self.sent.len() <= kind {
            self.sent.resize_with(kind + 1, Writer::new);
        }
        let sent = &mut self.sent[kind];
        if sent.as_bytes() != self.next.as_bytes() {
            self.queue.write(|to| {
                to.append(self.next.as_bytes());
            });
            std::mem::swap(sent, &mut self.next);
        }
    }
}

/// Kinds of [`Gpu::sent`].
mod kinds {
    pub const BLEND: usize = 0;
    pub const DEPTH: usize = 1;
    pub const STENCIL: usize = 2;
    pub const RASTER: usize = 3;
    pub const VIEWPORT: usize = 4;
    pub const SCISSOR: usize = 5;
    pub const SHADERS: usize = 6;
    pub const INPUTS: usize = 7;
    pub const TARGETS: usize = 8;
    /// And the next: by stage.
    pub const TEXTURES: usize = 9;
    /// And up to 127 more: by stages and slot.
    pub const CONSTANTS: usize = 11;
}

// --- formats ----------------------------------------------------------------

/// The page's format has no alpha, the card's has: it is always 1. (Compressed
/// formats do not say how many bits they have.)
fn is_opaque(f: &Format) -> bool {
    f.is_color() && (f.channels == 3 || f.channels == 4 && f.bits[3] == 0 && f.bits[0] > 0)
}

fn texel(f: &Format) -> Texel {
    let by_channels = |one, two, four| match f.channels {
        1 => one,
        2 => two,
        _ => four,
    };
    match f.kind {
        Kind::Unorm if f.internal == e::RGB10_A2 => Texel::Rgb10A2,
        Kind::Unorm if f.srgb => Texel::Srgba8,
        Kind::Unorm => by_channels(Texel::R8, Texel::Rg8, Texel::Rgba8),
        Kind::Snorm => by_channels(Texel::R8Snorm, Texel::Rg8Snorm, Texel::Rgba8Snorm),
        Kind::Float if f.internal == e::R11F_G11F_B10F => Texel::R11G11B10F,
        Kind::Float if f.bits[0] == 32 => by_channels(Texel::R32F, Texel::Rg32F, Texel::Rgba32F),
        Kind::Float => by_channels(Texel::R16F, Texel::Rg16F, Texel::Rgba16F),
        Kind::Int => match f.bits[0] {
            8 => by_channels(Texel::R8I, Texel::Rg8I, Texel::Rgba8I),
            16 => by_channels(Texel::R16I, Texel::Rg16I, Texel::Rgba16I),
            _ => by_channels(Texel::R32I, Texel::Rg32I, Texel::Rgba32I),
        },
        Kind::UInt => match f.bits[0] {
            8 => by_channels(Texel::R8U, Texel::Rg8U, Texel::Rgba8U),
            10 => Texel::Rgb10A2U,
            16 => by_channels(Texel::R16U, Texel::Rg16U, Texel::Rgba16U),
            _ => by_channels(Texel::R32U, Texel::Rg32U, Texel::Rgba32U),
        },
        Kind::Depth if f.bits[4] == 16 => Texel::D16,
        Kind::Depth if f.bits[4] == 32 => Texel::D32F,
        Kind::DepthStencil if f.bits[4] == 32 => Texel::D32FS8,
        Kind::Depth | Kind::DepthStencil | Kind::Stencil => Texel::D24S8,
    }
}

/// Components of a texel on the card.
fn components(t: Texel) -> usize {
    use Texel::*;
    match t {
        R8 | R8Snorm | R16F | R32F | R8I | R16I | R32I | R8U | R16U | R32U => 1,
        Rg8 | Rg8Snorm | Rg16F | Rg32F | Rg8I | Rg16I | Rg32I | Rg8U | Rg16U | Rg32U => 2,
        _ => 4,
    }
}

/// A float with 5 bits of exponent, `mantissa` bits and no sign.
fn small_float(v: f32, mantissa: u32) -> u32 {
    let half = u32::from(tex::f32_to_f16(v.max(0.0)));
    if v.is_nan() {
        return (31 << mantissa) | 1;
    }
    let drop = 10 - mantissa;
    let rounded = (half + (1 << (drop - 1))) >> drop;
    let most = if v.is_infinite() {
        31 << mantissa
    } else {
        (31 << mantissa) - 1
    };
    rounded.min(most)
}

fn from_small_float(v: u32, mantissa: u32) -> f32 {
    tex::f16_to_f32((v << (10 - mantissa)) as u16)
}

/// The texels of `image` as the card has them.
fn encode(image: Image) -> Vec<u8> {
    let f = &image.format;
    let to = texel(f);
    let opaque = is_opaque(f);
    let n = image.texel_count();
    let stencil = |i: usize| image.stencil.get(i).copied().unwrap_or(0);
    let floats = match image.data {
        Texels::U8(mut bytes) => {
            if opaque {
                bytes
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .for_each(|p| p[3] = 255);
            }
            if to == Texel::D24S8 {
                // (A stencil buffer has nothing else.)
                bytes = (0..n)
                    .flat_map(|i| (u32::from(stencil(i)) << 24).to_le_bytes())
                    .collect();
            }
            return bytes;
        }
        Texels::F32(floats) => floats,
    };
    let from = usize::from(f.channels);
    let mut out = Vec::with_capacity(n * to.bytes());
    if f.is_depth() {
        for (i, d) in floats.iter().enumerate() {
            let unit = f64::from(d.clamp(0.0, 1.0));
            match to {
                Texel::D16 => out.extend(((unit * 65_535.0).round() as u16).to_le_bytes()),
                Texel::D32F => out.extend(d.to_le_bytes()),
                Texel::D32FS8 => {
                    out.extend(d.to_le_bytes());
                    out.extend(u32::from(stencil(i)).to_le_bytes());
                }
                _ => {
                    let depth = (unit * 16_777_215.0).round() as u32;
                    out.extend((depth | u32::from(stencil(i)) << 24).to_le_bytes());
                }
            }
        }
        return out;
    }
    let count = components(to);
    let one = f.one();
    for from in floats.chunks_exact(from) {
        let mut v = [0.0, 0.0, 0.0, one];
        v[..from.len()].copy_from_slice(from);
        let packed = |sizes: [f32; 4]| {
            let part = |k: usize| (v[k].clamp(0.0, 1.0) * sizes[k]).round() as u32;
            part(0) | part(1) << 10 | part(2) << 20 | part(3) << 30
        };
        match to {
            Texel::Rgb10A2 => {
                out.extend(packed([1023.0, 1023.0, 1023.0, 3.0]).to_le_bytes());
            }
            Texel::Rgb10A2U => {
                let [r, g, b, a] = v.map(f32::to_bits);
                let all = r & 1023 | (g & 1023) << 10 | (b & 1023) << 20 | a << 30;
                out.extend(all.to_le_bytes());
            }
            Texel::R11G11B10F => {
                let all =
                    small_float(v[0], 6) | small_float(v[1], 6) << 11 | small_float(v[2], 5) << 22;
                out.extend(all.to_le_bytes());
            }
            _ => {
                for v in &v[..count] {
                    match (f.kind, to.bytes() / count) {
                        (Kind::Snorm, _) => {
                            out.push((v.clamp(-1.0, 1.0) * 127.0).round() as i8 as u8);
                        }
                        (Kind::Float, 2) => out.extend(tex::f32_to_f16(*v).to_le_bytes()),
                        (_, 1) => out.push(v.to_bits() as u8),
                        (_, 2) => out.extend((v.to_bits() as u16).to_le_bytes()),
                        _ => out.extend(v.to_le_bytes()),
                    }
                }
            }
        }
    }
    out
}

/// An image of `format` from texels as the card has them.
fn decode(format: Format, w: u32, h: u32, bytes: &[u8]) -> Option<Image> {
    let mut image = Image::new(format, w, h, 1)?;
    let from = texel(&format);
    if bytes.len() != image.texel_count() * from.bytes() {
        return None;
    }
    let word = |b: &[u8]| u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    let texels = bytes.chunks_exact(from.bytes());
    if format.has_stencil() {
        let at = if from == Texel::D24S8 { 3 } else { 4 };
        for (to, t) in image.stencil.iter_mut().zip(texels.clone()) {
            *to = t[at];
        }
    }
    let floats = match &mut image.data {
        Texels::U8(to) => {
            if format.is_color() {
                to.copy_from_slice(bytes);
            }
            return Some(image);
        }
        Texels::F32(floats) => floats,
    };
    let count = components(from);
    for (to, t) in floats
        .chunks_exact_mut(usize::from(format.channels))
        .zip(texels)
    {
        let value = |k: usize| -> f32 {
            match from {
                Texel::D16 => f32::from(u16::from_le_bytes([t[0], t[1]])) / 65_535.0,
                Texel::D24S8 => ((word(t) & 0xFF_FFFF) as f64 / 16_777_215.0) as f32,
                Texel::D32F | Texel::D32FS8 => f32::from_bits(word(t)),
                Texel::Rgb10A2 | Texel::Rgb10A2U => {
                    let part = word(t) >> (10 * k) & 1023;
                    if from == Texel::Rgb10A2U {
                        f32::from_bits(part)
                    } else {
                        part as f32 / if k == 3 { 3.0 } else { 1023.0 }
                    }
                }
                Texel::R11G11B10F => match k {
                    2 => from_small_float(word(t) >> 22, 5),
                    k => from_small_float(word(t) >> (11 * k) & 2047, 6),
                },
                _ => {
                    let size = from.bytes() / count;
                    let b = &t[k * size..][..size];
                    match (format.kind, b) {
                        (Kind::Snorm, _) => (f32::from(b[0] as i8) / 127.0).max(-1.0),
                        (Kind::Float, [a, b]) => tex::f16_to_f32(u16::from_le_bytes([*a, *b])),
                        (Kind::Int, [a]) => f32::from_bits(i32::from(*a as i8) as u32),
                        (_, [a]) => f32::from_bits(u32::from(*a)),
                        (Kind::Int, [a, b]) => {
                            f32::from_bits(i32::from(i16::from_le_bytes([*a, *b])) as u32)
                        }
                        (_, [a, b]) => f32::from_bits(u32::from(u16::from_le_bytes([*a, *b]))),
                        _ => f32::from_bits(word(b)),
                    }
                }
            }
        };
        for (k, to) in to.iter_mut().enumerate() {
            *to = value(k);
        }
    }
    Some(image)
}

// --- images -----------------------------------------------------------------

pub fn shape(dim: Dim) -> Shape {
    match dim {
        Dim::D2 => Shape::Flat,
        Dim::D3 => Shape::Volume,
        Dim::Cube => Shape::Cube,
        Dim::Array => Shape::Array,
    }
}

/// Where new images go: here, or to the card.
#[derive(Clone)]
pub struct Place(Option<(Arc<Queue>, Shape)>);

impl Place {
    pub fn of(ctx: &GlContext, dim: Option<Dim>) -> Place {
        let gpu = ctx.gpu.as_ref();
        Place(gpu.map(|gpu| (gpu.queue.clone(), dim.map_or(Shape::Flat, shape))))
    }

    /// Put the levels of a texture, which have no texels here, on the card.
    fn put(&self, images: &mut [Image], opaque: bool) {
        let Some((queue, shape)) = &self.0 else {
            return;
        };
        let Some(first) = images.first() else {
            return;
        };
        let size = [first.w, first.h, first.d];
        if size.contains(&0) {
            return;
        }
        let picture = Picture {
            format: texel(&first.format),
            shape: *shape,
            size,
            samples: first.samples,
            opaque,
        };
        let ids: Vec<Id> = images.iter().map(|_| queue.id()).collect();
        for (image, id) in images.iter_mut().zip(&ids) {
            image.data = Texels::U8(Vec::new());
            image.stencil = Vec::new();
            image.card = Some(Arc::new(CardImage {
                queue: queue.clone(),
                id: *id,
                picture: Picture {
                    size: [image.w, image.h, image.d],
                    ..picture
                },
            }));
        }
        queue.push(&Command::Images { ids, picture });
    }

    /// The levels `sizes` of a new texture, all zero, if there is `room`.
    pub fn levels(
        &self,
        room: &mut super::tabs::Room,
        format: Format,
        sizes: &[[u32; 3]],
        samples: u32,
    ) -> Option<Vec<Image>> {
        let mut images = Vec::with_capacity(sizes.len());
        for &[w, h, d] in sizes {
            let texels = u64::from(w) * u64::from(h) * u64::from(d.max(1)) * u64::from(samples);
            if texels > tex::MAX_TEXELS || !room.claim(texels * format.texel_bytes()) {
                return None;
            }
            images.push(if self.0.is_some() {
                Image {
                    w,
                    h,
                    d: d.max(1),
                    samples,
                    format,
                    data: Texels::U8(Vec::new()),
                    stencil: Vec::new(),
                    card: None,
                }
            } else if samples > 1 {
                Image::multisampled(format, w, h, samples)?
            } else {
                Image::new(format, w, h, d)?
            });
        }
        self.put(&mut images, is_opaque(&format));
        Some(images)
    }

    pub fn image(
        &self,
        room: &mut super::tabs::Room,
        format: Format,
        size: [u32; 3],
    ) -> Option<Image> {
        self.levels(room, format, &[size], 1)?.pop()
    }

    /// A render target with `samples` texels per pixel (depths are 1).
    /// `opaque`: its alpha stays 1.
    pub fn target(
        &self,
        format: Format,
        w: u32,
        h: u32,
        samples: u32,
        opaque: bool,
    ) -> Option<Image> {
        let Some((queue, _)) = &self.0 else {
            return Image::multisampled(format, w, h, samples);
        };
        let texels = u64::from(w) * u64::from(h) * u64::from(samples);
        if texels > tex::MAX_TEXELS * 4 {
            return None;
        }
        let mut image = [Image {
            w,
            h,
            d: 1,
            samples,
            format,
            data: Texels::U8(Vec::new()),
            stencil: Vec::new(),
            card: None,
        }];
        self.put(&mut image, opaque || is_opaque(&format));
        let [image] = image;
        if let Some(to) = layer((&image, 0)).filter(|_| !format.is_color()) {
            queue.push(&Command::ClearDepth {
                to,
                depth: Some(1.0),
                stencil: None,
                rect: [0, 0, i32::MAX, i32::MAX],
            });
        }
        Some(image)
    }
}

/// Change the `[x, y, z, w, h, d]` part of `image`: `write` gets an image and
/// where in it to write.
pub fn write(
    image: &mut Image,
    region: [u32; 6],
    write: impl FnOnce(&mut Image, [u32; 6]) -> bool,
) -> bool {
    let Some(card) = image.card.clone() else {
        return write(image, region);
    };
    let [x, y, z, w, h, d] = region;
    let Some(mut part) = Image::new(image.format, w, h, d) else {
        return false;
    };
    if !write(&mut part, [0, 0, 0, w, h, d]) {
        return false;
    }
    let layer = u64::from(w) * u64::from(h) * part.format.texel_bytes().max(4);
    let texels = encode(part);
    if texels.is_empty() {
        return true;
    }
    // (A batch has a limit.)
    let rows = if layer > LARGEST {
        (u64::from(h) * LARGEST / layer).max(1) as u32
    } else {
        h
    };
    let row = texels.len() / (h as usize * d as usize);
    for (slice, texels) in texels.chunks_exact(row * h as usize).enumerate() {
        for (part, data) in texels.chunks(row * rows as usize).enumerate() {
            card.queue.push(&Command::Write {
                id: card.id,
                at: [x, y + part as u32 * rows, z + slice as u32],
                size: [w, (data.len() / row) as u32, 1],
                data,
            });
        }
    }
    true
}

fn layer((image, layer): (&Image, u32)) -> Option<Layer> {
    let image = image.card.as_ref()?.id;
    Some(Layer { image, layer })
}

/// The part `[x, y, w, h]` of a layer, brought here.
pub fn read(gpu: &Gpu, image: &Image, at: u32, [x, y, w, h]: [u32; 4]) -> Option<Image> {
    let from = layer((image, at))?;
    gpu.flush();
    let (_, bytes) = gpu.card.read(from, [x, y, w, h])?;
    decode(image.format, w, h, &bytes)
}

/// All of an image as it is without the card.
fn bring(gpu: &Gpu, image: &Image) -> Option<Image> {
    let mut out = Image::new(image.format, image.w, image.h, image.d)?;
    let plane = image.w as usize * image.h as usize;
    for z in 0..image.d {
        let Some(part) = read(gpu, image, z, [0, 0, image.w, image.h]) else {
            continue;
        };
        let n = plane * usize::from(image.format.channels);
        let at = z as usize * n;
        match (&mut out.data, &part.data) {
            (Texels::U8(to), Texels::U8(from)) => to[at..at + n].copy_from_slice(from),
            (Texels::F32(to), Texels::F32(from)) => to[at..at + n].copy_from_slice(from),
            _ => {}
        }
        if !part.stencil.is_empty() {
            out.stencil[z as usize * plane..][..plane].copy_from_slice(&part.stencil);
        }
    }
    Some(out)
}

pub fn resolve(to: &Image, from: &Image) {
    if let (Some(to), Some(from)) = (&to.card, &from.card) {
        to.queue.push(&Command::Resolve {
            from: from.id,
            to: to.id,
        });
    }
}

/// The image with one sample per pixel, for a copy. (Depths are read as they
/// are.)
pub fn resolved(ctx: &GlContext, image: Arc<Image>) -> Arc<Image> {
    if image.samples == 1 || !image.format.is_color() {
        return image;
    }
    let place = Place::of(ctx, None);
    let Some(one) = place.target(image.format, image.w, image.h, 1, false) else {
        return image;
    };
    resolve(&one, &image);
    Arc::new(one)
}

/// Whether alpha is always 1 there.
fn has_one(image: &Image) -> bool {
    image.card.as_ref().is_some_and(|c| c.picture.opaque)
}

/// How a colour is stored in an image.
fn keep(to: &Image, from: &Image) -> Keep {
    match to.format.internal {
        e::LUMINANCE => Keep::Luminance,
        e::ALPHA => Keep::Alpha,
        e::LUMINANCE_ALPHA => Keep::LuminanceAlpha,
        _ if has_one(to) && !has_one(from) => Keep::Opaque,
        _ => Keep::All,
    }
}

/// Copy a part of a layer over a part of another (x0, y0, x1, y1).
pub fn copy(
    (from, from_layer): (&Image, u32),
    (to, to_layer): (&Image, u32),
    [source, target, clip]: [[i32; 4]; 3],
    linear: bool,
    depths: Keep,
) {
    let (Some(a), Some(b), Some(card)) =
        (layer((from, from_layer)), layer((to, to_layer)), &to.card)
    else {
        return;
    };
    card.queue.push(&Command::Copy {
        from: a,
        to: b,
        source,
        target,
        clip,
        linear,
        keep: if to.format.is_color() {
            keep(to, from)
        } else {
            depths
        },
    });
}

/// The mip levels of `texture` from its base level on; `sizes`: those after
/// it.
pub fn mips(texture: &mut Texture, base: usize, sizes: usize, volume: bool) {
    let Some(first) = texture.levels.get(base).cloned().flatten() else {
        return;
    };
    let Some(card) = first.card.clone() else {
        return;
    };
    let mut ids = vec![card.id];
    let (mut w, mut h, mut d) = (first.w, first.h, first.d);
    for i in 1..=sizes {
        (w, h) = ((w / 2).max(1), (h / 2).max(1));
        if volume {
            d = (d / 2).max(1);
        }
        // (Levels the page made keep their place: they may be targets.)
        let old = texture.level((base + i) as u32);
        let old = old.filter(|o| (o.w, o.h, o.d, o.format) == (w, h, d, first.format));
        if let Some(id) = old.and_then(|o| Some(o.card.as_ref()?.id)) {
            ids.push(id);
            continue;
        }
        let id = card.queue.id();
        ids.push(id);
        let image = Image {
            w,
            h,
            d,
            samples: 1,
            format: first.format,
            data: Texels::U8(Vec::new()),
            stencil: Vec::new(),
            card: Some(Arc::new(CardImage {
                queue: card.queue.clone(),
                id,
                picture: Picture {
                    size: [w, h, d],
                    ..card.picture
                },
            })),
        };
        texture.set_level((base + i) as u32, image);
    }
    card.queue.push(&Command::Mips {
        ids,
        picture: card.picture,
    });
}

// --- clears -----------------------------------------------------------------

/// [`super::api`]'s `fill_targets`.
pub(super) fn fill(
    ctx: &GlContext,
    dt: &DrawTargets,
    colors: &[Option<[f32; 4]>],
    depth: Option<f32>,
    stencil: Option<u8>,
) {
    let Some(gpu) = &ctx.gpu else {
        return;
    };
    let (x0, y0, x1, y1) = clear_region(ctx, dt);
    let rect = [x0, y0, x1, y1].map(|v| v as i32);
    let mask = ctx.state.color_mask;
    let mask = (0..4).fold(0, |bits, k| bits | u8::from(mask[k]) << k);
    for (target, color) in dt.colors.iter().zip(colors) {
        let (Some((i, at)), Some(color)) = (target, color) else {
            continue;
        };
        if let Some(to) = layer((&dt.taken[*i].image, *at)) {
            gpu.queue.push(&Command::ClearColor {
                to,
                value: color.map(f32::to_bits),
                mask,
                rect,
            });
        }
    }
    let stencil_mask = ctx.state.stencil[0].write_mask as u8;
    let parts = [
        (dt.depth, depth, None),
        (dt.stencil, None, stencil.map(|v| (v, stencil_mask))),
    ];
    for (target, depth, stencil) in parts {
        if depth.is_none() && stencil.is_none() {
            continue;
        }
        if let Some((i, at)) = target
            && let Some(to) = layer((&dt.taken[i].image, at))
        {
            gpu.queue.push(&Command::ClearDepth {
                to,
                depth,
                stencil,
                rect,
            });
        }
    }
}

/// An empty drawing buffer.
pub fn clear_drawing_buffer(ctx: &GlContext) {
    let Some(gpu) = &ctx.gpu else {
        return;
    };
    let rect = [0, 0, i32::MAX, i32::MAX];
    for image in [Some(&ctx.color), ctx.samples.as_ref()]
        .into_iter()
        .flatten()
    {
        if let Some(to) = layer((image, 0)) {
            gpu.queue.push(&Command::ClearColor {
                to,
                value: [0; 4],
                mask: 15,
                rect,
            });
        }
    }
    if let Some(to) = layer((&ctx.depth_buf, 0)) {
        gpu.queue.push(&Command::ClearDepth {
            to,
            depth: Some(1.0),
            stencil: Some((0, 0xFF)),
            rect,
        });
    }
}

// --- programs ---------------------------------------------------------------

fn shader(queue: &Arc<Queue>, stage: CardStage, code: &str, again: &str) -> CardShader {
    let id = queue.id();
    queue.push(&Command::Shader {
        id,
        stage,
        code,
        again,
    });
    CardShader {
        queue: queue.clone(),
        id,
    }
}

/// The code of a stage, and other code in case the compiler refuses it.
fn translate(
    p: &Program,
    stage: Stage,
    links: &[Link],
    inputs: [AttribInput; ATTRIB_SLOTS],
) -> Result<(Translated, String), String> {
    let shader = match stage {
        Stage::Vertex => &p.vs,
        Stage::Fragment => &p.fs,
    };
    let source = &shader.as_ref().ok_or("not linked")?.source;
    let mut wiring = Wiring {
        links,
        locations: &p.vs_attrib_map,
        inputs,
        careful: false,
    };
    let first = hlsl::translate(source, stage, &wiring)?;
    let mut again = String::new();
    if first.delicate {
        wiring.careful = true;
        again = hlsl::translate(source, stage, &wiring)?.code;
    }
    Ok((first, again))
}

fn uses(p: &Program, stage: Stage, made: &Translated) -> Uses {
    let (map, shader) = match stage {
        Stage::Vertex => (&p.vs_uniform_map, &p.vs),
        Stage::Fragment => (&p.fs_uniform_map, &p.fs),
    };
    let slot = |s: u32| map.get(s as usize).copied().unwrap_or(0);
    let named = shader.iter().flat_map(|s| &s.uniform_blocks);
    let block = |name: &str| p.blocks.iter().position(|b| b.name == name);
    Uses {
        uniforms: made
            .uniforms
            .iter()
            .map(|l| (l.byte, slot(l.slot), l.comps))
            .collect(),
        bytes: made.uniform_bytes,
        samplers: made
            .samplers
            .iter()
            .map(|s| (slot(s.slot), s.kind))
            .collect(),
        blocks: named.map(|b| block(&b.name).unwrap_or(0) as u32).collect(),
    }
}

/// What the attributes will most likely be made of.
fn usual_inputs(p: &Program) -> [AttribInput; ATTRIB_SLOTS] {
    let mut inputs = [AttribInput::default(); ATTRIB_SLOTS];
    for a in &p.attributes {
        if let Some(input) = inputs.get_mut(a.location as usize) {
            input.scalar = scalar_of(a.base);
        }
    }
    inputs
}

fn scalar_of(base: Base) -> u8 {
    match base.scalar() {
        Base::Int => 1,
        Base::UInt => 2,
        _ => 0,
    }
}

/// Have the shaders of a program made as soon as it is linked.
pub fn link(gpu: &Gpu, p: &Program) -> Result<CardProgram, String> {
    let Some(vs) = &p.vs else {
        return Err("not linked".to_owned());
    };
    let mut links = Vec::with_capacity(p.varying_links.len());
    for l in &p.varying_links {
        let decl = vs.varyings.iter().find(|v| v.off == l.vs_off);
        links.push(Link {
            vs_off: l.vs_off,
            fs_off: l.fs_off,
            flat: l.flat,
            leaves: decl.map_or(Vec::new(), |d| hlsl::varying_leaves(vs, d.ty)),
        });
    }
    let inputs = usual_inputs(p);
    let (v, v_again) = translate(p, Stage::Vertex, &links, inputs)?;
    let (f, f_again) = translate(p, Stage::Fragment, &links, inputs)?;
    let queue = &gpu.queue;
    let pixel = shader(queue, CardStage::Pixel, &f.code, &f_again);
    let vertex = shader(queue, CardStage::Vertex, &v.code, &v_again);
    let program = CardProgram {
        stages: [uses(p, Stage::Vertex, &v), uses(p, Stage::Fragment, &f)],
        flat: links.iter().any(|l| l.flat),
        links,
        pixel,
        points: None,
        vertex: HashMap::from([(inputs, vertex)]),
        checked: None,
    };
    // (The compiler starts while the page prepares its first frame.)
    gpu.flush();
    Ok(program)
}

// --- draws ------------------------------------------------------------------

fn compare(func: u32) -> Compare {
    match func {
        g::NEVER => Compare::Never,
        g::LESS => Compare::Less,
        g::EQUAL => Compare::Equal,
        g::LEQUAL => Compare::LessEqual,
        g::GREATER => Compare::Greater,
        g::NOTEQUAL => Compare::NotEqual,
        g::GEQUAL => Compare::GreaterEqual,
        _ => Compare::Always,
    }
}

fn stencil_op(op: u32) -> StencilOp {
    match op {
        g::ZERO => StencilOp::Zero,
        g::REPLACE => StencilOp::Replace,
        g::INCR => StencilOp::IncrementLimited,
        g::DECR => StencilOp::DecrementLimited,
        g::INVERT => StencilOp::Invert,
        g::INCR_WRAP => StencilOp::Increment,
        g::DECR_WRAP => StencilOp::Decrement,
        _ => StencilOp::Keep,
    }
}

fn factor(f: u32) -> Factor {
    match f {
        g::ZERO => Factor::Zero,
        g::SRC_COLOR => Factor::Source,
        g::ONE_MINUS_SRC_COLOR => Factor::InverseSource,
        g::SRC_ALPHA => Factor::SourceAlpha,
        g::ONE_MINUS_SRC_ALPHA => Factor::InverseSourceAlpha,
        g::DST_COLOR => Factor::Target,
        g::ONE_MINUS_DST_COLOR => Factor::InverseTarget,
        g::DST_ALPHA => Factor::TargetAlpha,
        g::ONE_MINUS_DST_ALPHA => Factor::InverseTargetAlpha,
        g::SRC_ALPHA_SATURATE => Factor::SourceAlphaSaturate,
        g::CONSTANT_COLOR | g::CONSTANT_ALPHA => Factor::Constant,
        g::ONE_MINUS_CONSTANT_COLOR | g::ONE_MINUS_CONSTANT_ALPHA => Factor::InverseConstant,
        _ => Factor::One,
    }
}

fn equation(e: u32) -> Equation {
    match e {
        g::FUNC_SUBTRACT => Equation::Subtract,
        g::FUNC_REVERSE_SUBTRACT => Equation::ReverseSubtract,
        g::MIN => Equation::Min,
        g::MAX => Equation::Max,
        _ => Equation::Add,
    }
}

fn wrap(mode: u32) -> Wrap {
    match mode {
        e::CLAMP_TO_EDGE => Wrap::Clamp,
        e::MIRRORED_REPEAT => Wrap::Mirror,
        _ => Wrap::Repeat,
    }
}

fn sampler(spec: &SamplerSpec) -> CardSampler {
    let (min_linear, mip_linear) = match spec.min_filter {
        e::NEAREST => (false, None),
        e::LINEAR => (true, None),
        e::NEAREST_MIPMAP_NEAREST => (false, Some(false)),
        e::LINEAR_MIPMAP_NEAREST => (true, Some(false)),
        e::NEAREST_MIPMAP_LINEAR => (false, Some(true)),
        _ => (true, Some(true)),
    };
    CardSampler {
        min_linear,
        mag_linear: spec.mag_filter == e::LINEAR,
        mip_linear,
        wrap: spec.wrap.map(wrap),
        min_lod: spec.min_lod,
        max_lod: spec.max_lod,
        anisotropy: spec.max_anisotropy as u32,
        compare: spec.compare.map(compare),
    }
}

/// How the card reads an attribute; `None`: only after a conversion.
fn attribute(p: &AttribPointer) -> Option<(Attribute, AttribInput)> {
    use Attribute as A;
    let n = p.size.clamp(1, 4) as usize;
    let three = n == 3;
    let four = |one, two, four| {
        if n == 1 {
            one
        } else if n == 2 {
            two
        } else {
            four
        }
    };
    let norm = p.normalized && !p.integer;
    let (format, scalar, whole) = match (p.ty, norm) {
        (0x1406, _) => ([A::F32, A::F32x2, A::F32x3, A::F32x4][n - 1], 0, true),
        (0x140B, _) => (four(A::F16, A::F16x2, A::F16x4), 0, false),
        (0x1400, true) => (four(A::I8N, A::I8Nx2, A::I8Nx4), 0, false),
        (0x1401, true) => (four(A::U8N, A::U8Nx2, A::U8Nx4), 0, false),
        (0x1402, true) => (four(A::I16N, A::I16Nx2, A::I16Nx4), 0, false),
        (0x1403, true) => (four(A::U16N, A::U16Nx2, A::U16Nx4), 0, false),
        (0x1400, false) => (four(A::I8, A::I8x2, A::I8x4), 1, false),
        (0x1401, false) => (four(A::U8, A::U8x2, A::U8x4), 2, false),
        (0x1402, false) => (four(A::I16, A::I16x2, A::I16x4), 1, false),
        (0x1403, false) => (four(A::U16, A::U16x2, A::U16x4), 2, false),
        (0x1404, false) => ([A::I32, A::I32x2, A::I32x3, A::I32x4][n - 1], 1, true),
        (0x1405, false) => ([A::U32, A::U32x2, A::U32x3, A::U32x4][n - 1], 2, true),
        (0x8368, true) => (A::U10N, 0, true),
        _ => return None,
    };
    let three = three && !whole;
    Some((format, AttribInput { scalar, three }))
}

/// Bytes of a vertex without a stride.
fn tight(p: &AttribPointer) -> u32 {
    let n = p.size.clamp(1, 4);
    match p.ty {
        0x1400 | 0x1401 => n,
        0x1402 | 0x1403 | 0x140B => 2 * n,
        0x8368 | 0x8D9F => 4,
        _ => 4 * n,
    }
}

/// The buffer on the card, brought up to date.
fn synced(queue: &Arc<Queue>, buffer: &mut Buffer) -> Id {
    let size = buffer.data.len();
    let dirty = std::mem::take(&mut buffer.dirty);
    if let Some(card) = buffer.card.as_ref().filter(|c| c.size == size) {
        if let Some(part) = dirty {
            queue.push(&Command::Patch {
                id: card.id,
                at: part.start as u32,
                data: &buffer.data[part],
            });
        }
        return card.id;
    }
    let made = new_buffer(queue, &buffer.data);
    let id = made.id;
    buffer.card = Some(made);
    id
}

fn new_buffer(queue: &Arc<Queue>, data: &[u8]) -> CardBuffer {
    let id = queue.id();
    queue.push(&Command::Buffer {
        id,
        size: data.len() as u32,
        data,
    });
    CardBuffer {
        queue: queue.clone(),
        id,
        size: data.len(),
    }
}

fn index_bytes(ty: u32) -> usize {
    match ty {
        0x1401 => 1,
        0x1403 => 2,
        _ => 4,
    }
}

fn read_index(raw: &[u8]) -> u32 {
    match *raw {
        [a] => u32::from(a),
        [a, b] => u32::from(u16::from_le_bytes([a, b])),
        [a, b, c, d] => u32::from_le_bytes([a, b, c, d]),
        _ => 0,
    }
}

/// The indices of a draw as a list of lines or triangles. `last_first`: the
/// last vertex of each, whose `flat` values count, comes first.
fn as_list(mode: u32, indices: &[Option<u32>], last_first: bool) -> Vec<u32> {
    let mut out = Vec::with_capacity(indices.len() * 3);
    let mut triangle = |a: u32, b: u32, c: u32| {
        out.extend(if last_first { [c, a, b] } else { [a, b, c] });
    };
    let mut lines = Vec::new();
    let mut line = |a: u32, b: u32| {
        lines.extend(if last_first { [b, a] } else { [a, b] });
    };
    for part in indices.split(Option::is_none) {
        let v: Vec<u32> = part.iter().flatten().copied().collect();
        let n = v.len();
        match mode {
            g::TRIANGLES => v
                .as_chunks()
                .0
                .iter()
                .for_each(|[a, b, c]| triangle(*a, *b, *c)),
            g::TRIANGLE_STRIP => {
                for i in 0..n.saturating_sub(2) {
                    if i % 2 == 0 {
                        triangle(v[i], v[i + 1], v[i + 2]);
                    } else {
                        triangle(v[i + 1], v[i], v[i + 2]);
                    }
                }
            }
            g::TRIANGLE_FAN => {
                (1..n.max(1) - usize::from(n > 0)).for_each(|i| triangle(v[0], v[i], v[i + 1]))
            }
            g::LINES => v.as_chunks().0.iter().for_each(|[a, b]| line(*a, *b)),
            _ => {
                v.windows(2).for_each(|w| line(w[0], w[1]));
                if mode == g::LINE_LOOP && n > 2 {
                    line(v[n - 1], v[0]);
                }
            }
        }
    }
    if lines.is_empty() { out } else { lines }
}

/// What a draw takes its vertices from.
struct Vertices {
    topology: Topology,
    indices: Option<Indices>,
    first: u32,
    count: u32,
    held: Option<Arc<CardBuffer>>,
}

/// `None`: nothing is drawn.
fn vertices(ctx: &mut GlContext, call: &DrawCall, last_first: bool) -> Option<Vertices> {
    let mode = call.mode;
    let gpu = ctx.gpu.as_mut()?;
    let queue = gpu.queue.clone();
    let restarts = ctx.webgl2;
    let topology = match mode {
        g::POINTS => Topology::Points,
        g::LINES | g::LINE_LOOP => Topology::Lines,
        g::LINE_STRIP => Topology::LineStrip,
        g::TRIANGLE_STRIP => Topology::TriangleStrip,
        _ => Topology::Triangles,
    };
    let count = call.count.max(0) as usize;
    let turned = last_first && mode != g::POINTS;
    let other = matches!(mode, g::LINE_LOOP | g::TRIANGLE_FAN) || turned;
    let list = if matches!(mode, g::LINES | g::LINE_LOOP | g::LINE_STRIP) {
        Topology::Lines
    } else {
        Topology::Triangles
    };
    let Some((ty, offset)) = call.elements else {
        if !other {
            return Some(Vertices {
                topology,
                indices: None,
                first: call.first.max(0) as u32,
                count: call.count as u32,
                held: None,
            });
        }
        let key = (0, 0, 0, call.count, mode, call.first, turned);
        let (held, count) = match gpu.kept.indices.get(&key) {
            Some(known) => known.clone(),
            None => {
                let first = call.first.max(0) as u32;
                let indices: Vec<_> = (0..count as u32).map(|i| Some(first + i)).collect();
                keep_indices(gpu, key, &as_list(mode, &indices, turned))
            }
        };
        return Some(Vertices {
            topology: list,
            indices: Some(wide(held.id)),
            first: 0,
            count,
            held: Some(held),
        });
    };
    let element = ctx.vaos.get(&ctx.state.vao).or_else(|| ctx.vaos.get(&0));
    let buffer = ctx.buffers.get_mut(&element?.element_buffer)?;
    let size = index_bytes(ty);
    let from = usize::try_from(offset).ok()?;
    let raw = buffer.data.get(from..from.checked_add(count * size)?)?;
    // (Primitives restart at the largest index on the card, always.)
    let largest = u32::MAX >> (32 - 8 * size as u32);
    let is_strip = matches!(mode, g::LINE_STRIP | g::TRIANGLE_STRIP);
    let key = (buffer.version, ty, offset, call.count);
    let cuts = if (restarts && !is_strip && size > 1) || (!restarts && size == 2) {
        let kept = &mut gpu.kept.restarts;
        if kept.len() > KEPT {
            kept.clear();
        }
        *kept
            .entry(key)
            .or_insert_with(|| raw.chunks_exact(size).any(|i| read_index(i) == largest))
    } else {
        false
    };
    if !other && !cuts && size > 1 {
        let id = synced(&queue, buffer);
        return Some(Vertices {
            topology,
            indices: Some(Indices {
                buffer: id,
                offset: offset as u32,
                wide: size == 4,
            }),
            first: 0,
            count: call.count as u32,
            held: None,
        });
    }
    let as_strip = !other && is_strip;
    let key = (buffer.version, ty, offset, call.count, mode, 0, turned);
    let (held, count) = match gpu.kept.indices.get(&key) {
        Some(known) => known.clone(),
        None => {
            let indices: Vec<Option<u32>> = raw
                .chunks_exact(size)
                .map(read_index)
                .map(|i| (!restarts || i != largest).then_some(i))
                .collect();
            let indices = if mode == g::POINTS {
                indices.into_iter().flatten().collect()
            } else if as_strip {
                indices.into_iter().map(|i| i.unwrap_or(u32::MAX)).collect()
            } else {
                as_list(mode, &indices, turned)
            };
            keep_indices(gpu, key, &indices)
        }
    };
    Some(Vertices {
        topology: match mode {
            g::POINTS => topology,
            _ if as_strip => topology,
            _ => list,
        },
        indices: Some(wide(held.id)),
        first: 0,
        count,
        held: Some(held),
    })
}

fn wide(buffer: Id) -> Indices {
    Indices {
        buffer,
        offset: 0,
        wide: true,
    }
}

fn keep_indices(gpu: &mut Gpu, key: IndexKey, list: &[u32]) -> (Arc<CardBuffer>, u32) {
    let bytes: Vec<u8> = list.iter().flat_map(|i| i.to_le_bytes()).collect();
    let made = (Arc::new(new_buffer(&gpu.queue, &bytes)), list.len() as u32);
    if gpu.kept.indices.len() >= KEPT {
        gpu.kept.indices.clear();
    }
    gpu.kept.indices.insert(key, made.clone());
    made
}

/// The attributes the program reads.
fn inputs(
    ctx: &mut GlContext,
    program_id: u32,
) -> (
    Vec<Input>,
    [AttribInput; ATTRIB_SLOTS],
    Vec<Arc<CardBuffer>>,
) {
    let mut kinds = [AttribInput::default(); ATTRIB_SLOTS];
    let mut list = Vec::new();
    let mut held = Vec::new();
    let GlContext {
        gpu: Some(gpu),
        programs,
        vaos,
        buffers,
        state,
        ..
    } = ctx
    else {
        return (list, kinds, held);
    };
    let (Some(p), Some(vao)) = (
        programs.get(&program_id),
        vaos.get(&state.vao).or_else(|| vaos.get(&0)),
    ) else {
        return (list, kinds, held);
    };
    let mut generic = false;
    for a in &p.attributes {
        for c in 0..a.base.mat_dims().0.max(1) as u32 {
            let location = a.location + c;
            let at = location as usize;
            if at >= ATTRIB_SLOTS {
                continue;
            }
            let pointer = vao.pointers[at].filter(|_| vao.enabled[at]);
            let buffer = pointer.and_then(|p| Some((p, buffers.get_mut(&p.buffer)?)));
            let Some((pointer, buffer)) = buffer else {
                generic = true;
                let scalar = state.attrib_value_types[at].min(2);
                kinds[at].scalar = scalar;
                list.push(Input {
                    location: location as u8,
                    buffer: 0,
                    offset: 16 * location,
                    stride: 0,
                    format: [Attribute::F32x4, Attribute::I32x4, Attribute::U32x4]
                        [usize::from(scalar)],
                    divisor: 0,
                });
                continue;
            };
            let stride = match pointer.stride {
                n if n > 0 => n as u32,
                _ => tight(&pointer),
            };
            if let Some((format, input)) = attribute(&pointer) {
                kinds[at] = input;
                list.push(Input {
                    location: location as u8,
                    buffer: synced(&gpu.queue, buffer),
                    offset: pointer.offset.clamp(0, i64::from(u32::MAX)) as u32,
                    stride,
                    format,
                    divisor: vao.divisors[at],
                });
                continue;
            }
            let key = (
                buffer.version,
                pointer.ty,
                pointer.size,
                pointer.stride,
                pointer.offset,
                pointer.normalized,
            );
            let made = gpu.kept.vertices.get(&key).cloned().unwrap_or_else(|| {
                let from = pointer.offset.max(0) as usize;
                let count = buffer
                    .data
                    .len()
                    .saturating_sub(from)
                    .div_ceil(stride as usize);
                let bytes: Vec<u8> = (0..count)
                    .flat_map(|i| read_attrib(&buffer.data, &pointer, i))
                    .flat_map(f32::to_le_bytes)
                    .collect();
                let made = Arc::new(new_buffer(&gpu.queue, &bytes));
                if gpu.kept.vertices.len() >= KEPT {
                    gpu.kept.vertices.clear();
                }
                gpu.kept.vertices.insert(key, made.clone());
                made
            });
            list.push(Input {
                location: location as u8,
                buffer: made.id,
                offset: 0,
                stride: 16,
                format: Attribute::F32x4,
                divisor: vao.divisors[at],
            });
            held.push(made);
        }
    }
    if generic {
        let mut values = [0; 4 * ATTRIB_SLOTS];
        for (to, from) in values
            .as_chunks_mut()
            .0
            .iter_mut()
            .zip(&state.attrib_values)
        {
            *to = from.map(f32::to_bits);
        }
        if gpu
            .generic
            .as_ref()
            .is_none_or(|(known, _)| *known != values)
        {
            let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
            let made = new_buffer(&gpu.queue, &bytes);
            gpu.generic = Some((values, made));
        }
        let id = gpu.generic.as_ref().map_or(0, |(_, b)| b.id);
        list.iter_mut()
            .filter(|i| i.buffer == 0)
            .for_each(|i| i.buffer = id);
    }
    (list, kinds, held)
}

/// Whether the card can run the program with these inputs; its shaders.
fn ready(
    ctx: &mut GlContext,
    program_id: u32,
    kinds: [AttribInput; ATTRIB_SLOTS],
    points: bool,
) -> Result<(Id, Option<Id>, Id), String> {
    let (Some(gpu), Some(p)) = (&ctx.gpu, ctx.programs.get_mut(&program_id)) else {
        return Err("no program".to_owned());
    };
    let mut card = match p.card.take() {
        Some(made) => made?,
        None => link(gpu, p)?,
    };
    if !card.vertex.contains_key(&kinds) {
        let (made, again) = translate(p, Stage::Vertex, &card.links, kinds)?;
        let made = shader(&gpu.queue, CardStage::Vertex, &made.code, &again);
        card.vertex.insert(kinds, made);
    }
    if points && card.points.is_none() {
        let code = hlsl::points(&card.links);
        card.points = Some(shader(&gpu.queue, CardStage::Geometry, &code, ""));
    }
    let vertex = card.vertex[&kinds].id;
    let geometry = card.points.as_ref().filter(|_| points).map(|s| s.id);
    let pixel = card.pixel.id;
    if card.checked != Some((kinds, points)) {
        gpu.flush();
        let all = [Some(vertex), geometry, Some(pixel)];
        gpu.card.check(all.into_iter().flatten().collect())?;
        card.checked = Some((kinds, points));
    }
    p.card = Some(Ok(card));
    Ok((vertex, geometry, pixel))
}

/// Draw `call` into `dt`. An error: the card cannot, and says why.
pub(super) fn draw(
    ctx: &mut GlContext,
    dt: &DrawTargets,
    program_id: u32,
    call: &DrawCall,
) -> Result<(), String> {
    let (list, kinds, held) = inputs(ctx, program_id);
    let points = call.mode == g::POINTS;
    let (vertex, geometry, pixel) = ready(ctx, program_id, kinds, points)?;
    let flat = ctx.programs[&program_id]
        .card
        .as_ref()
        .and_then(|c| c.as_ref().ok())
        .is_some_and(|c| c.flat);
    let triangles = call.mode >= g::TRIANGLES;
    if triangles && ctx.state.cull_face && ctx.state.cull_mode == g::FRONT_AND_BACK {
        return Ok(());
    }
    let Some(from) = vertices(ctx, call, flat) else {
        return Ok(());
    };
    if from.count == 0 {
        return Ok(());
    }
    let textures = textures(ctx, program_id);
    let Some(mut gpu) = ctx.gpu.take() else {
        return Ok(());
    };
    state(&mut gpu, ctx, dt, program_id, points);
    gpu.set(
        kinds::SHADERS,
        &Command::Shaders {
            vertex,
            geometry,
            pixel,
        },
    );
    gpu.set(kinds::INPUTS, &Command::Inputs(list));
    let mut driver = [[0u32; 4]; hlsl::DRIVER];
    let [_, _, w, h] = ctx.state.viewport;
    driver[0] = [(w as f32).to_bits(), (h as f32).to_bits(), 0, 0];
    let first = if call.elements.is_none() && from.indices.is_none() {
        from.first
    } else {
        0
    };
    driver[1] = [first, call.draw_id as u32, 0, 0];
    for (k, (stage, list, wraps)) in textures.into_iter().enumerate() {
        driver[2 + k * hlsl::SAMPLERS..][..wraps.len()].copy_from_slice(&wraps);
        gpu.set(kinds::TEXTURES + k, &Command::Textures { stage, list });
    }
    let mut bytes = [0; 16 * hlsl::DRIVER];
    let to = bytes.as_chunks_mut().0.iter_mut();
    to.zip(driver.iter().flatten())
        .for_each(|(to, v)| *to = v.to_le_bytes());
    gpu.set(
        kinds::CONSTANTS + (7 << 4 | 13),
        &Command::Constants {
            stages: 7,
            slot: 13,
            data: &bytes,
        },
    );
    constants(&mut gpu, ctx, program_id);
    gpu.queue.push(&Command::Draw {
        topology: from.topology,
        indices: from.indices,
        first: from.first,
        count: from.count,
        instances: call.instances,
    });
    drop((held, from.held));
    gpu.trickle();
    ctx.gpu = Some(gpu);
    Ok(())
}

type Textures = [(CardStage, Vec<CardTexture>, Vec<[u32; 4]>); 2];

fn textures(ctx: &GlContext, program_id: u32) -> Textures {
    let mut out = [
        (CardStage::Vertex, Vec::new(), Vec::new()),
        (CardStage::Pixel, Vec::new(), Vec::new()),
    ];
    let p = &ctx.programs[&program_id];
    let Some(Ok(card)) = &p.card else {
        return out;
    };
    for ((_, list, wraps), uses) in out.iter_mut().zip(&card.stages) {
        for (slot, kind) in &uses.samplers {
            let unit = p.uniform_values.get(*slot as usize);
            let unit = unit.map_or(0, |v| v.to_bits() as usize);
            let spec = ctx.sampler_for(unit, kind.dim);
            let levels: Option<Vec<Id>> = spec.as_ref().and_then(|s| {
                let ids = s.levels.iter().map(|l| Some(l.card.as_ref()?.id));
                ids.collect()
            });
            let mut sampler = spec.as_ref().map_or(
                CardSampler {
                    min_linear: false,
                    mag_linear: false,
                    mip_linear: None,
                    wrap: [Wrap::Clamp; 3],
                    min_lod: 0.0,
                    max_lod: 0.0,
                    anisotropy: 1,
                    compare: None,
                },
                sampler,
            );
            // (The shader decides which kind of sampler it needs.)
            sampler.compare = match (kind.shadow, sampler.compare) {
                (true, None) => Some(Compare::Always),
                (true, some) => some,
                (false, _) => None,
            };
            let mode = |w: Wrap| w as u32;
            wraps.push([
                mode(sampler.wrap[0]),
                mode(sampler.wrap[1]),
                mode(sampler.wrap[2]),
                u32::from(sampler.mip_linear.is_some()),
            ]);
            list.push(CardTexture {
                levels: levels.unwrap_or_default(),
                shape: shape(kind.dim),
                sampler,
            });
        }
    }
    out
}

/// The constant buffers of the program.
fn constants(gpu: &mut Gpu, ctx: &GlContext, program_id: u32) {
    let p = &ctx.programs[&program_id];
    let Some(Ok(card)) = &p.card else {
        return;
    };
    let mut set = |stages: u8, slot: u8, data: &[u8]| {
        gpu.set(
            kinds::CONSTANTS + usize::from(stages << 4 | slot),
            &Command::Constants { stages, slot, data },
        );
    };
    for (stage, uses) in [1u8, 4].into_iter().zip(&card.stages) {
        if uses.bytes > 0 {
            let mut room = [0; 1024];
            let mut large;
            let bytes = match room.get_mut(..uses.bytes as usize) {
                Some(few) => few,
                None => {
                    large = vec![0; uses.bytes as usize];
                    &mut large[..]
                }
            };
            for &(byte, slot, comps) in &uses.uniforms {
                let from = &p.uniform_values[slot as usize..][..usize::from(comps)];
                let to = bytes[byte as usize..].as_chunks_mut().0;
                for (to, v) in to.iter_mut().zip(from) {
                    *to = v.to_le_bytes();
                }
            }
            set(stage, 0, bytes);
        }
        for (i, block) in uses.blocks.iter().enumerate() {
            let Some(block) = p.blocks.get(*block as usize) else {
                continue;
            };
            let binding = ctx.state.uniform_bindings[block.binding as usize];
            let start = binding.offset as usize;
            let data = ctx.buffers.get(&binding.buffer).and_then(|b| {
                let end = start.checked_add(block.size as usize)?;
                b.data.get(start..end)
            });
            if let Some(data) = data {
                set(stage, 1 + i as u8, data);
            }
        }
    }
}

/// The state around the shaders.
fn state(gpu: &mut Gpu, ctx: &GlContext, dt: &DrawTargets, program_id: u32, points: bool) {
    let st = &ctx.state;
    let image = |t: &Option<(usize, u32)>| t.map(|(i, at)| (&*dt.taken[i].image, at));
    let colors: Vec<_> = dt.colors.iter().map(image).collect();
    let depth = dt.depth.or(dt.stencil);
    gpu.set(
        kinds::TARGETS,
        &Command::Targets {
            colors: colors.iter().map(|c| c.and_then(layer)).collect(),
            depth: image(&depth).and_then(layer),
        },
    );
    let written: Vec<u32> = ctx.programs[&program_id]
        .fs
        .as_ref()
        .map_or(Vec::new(), |fs| {
            if fs.version == 100 {
                vec![0]
            } else {
                let outputs = fs.frag_outputs.iter();
                outputs
                    .flat_map(|(_, o)| o.location..o.location + o.count)
                    .collect()
            }
        });
    let mask = (0..4).fold(0, |bits, k| bits | u8::from(st.color_mask[k]) << k);
    let ways = [
        (st.blend_src_rgb, st.blend_dst_rgb, st.blend_eq_rgb),
        (st.blend_src_alpha, st.blend_dst_alpha, st.blend_eq_alpha),
    ];
    let targets = colors
        .iter()
        .enumerate()
        .map(|(i, target)| {
            let Some((image, _)) = target.filter(|_| written.contains(&(i as u32))) else {
                return Blend {
                    ways: None,
                    mask: 0,
                };
            };
            let blends = st.blend && !image.format.is_integer();
            Blend {
                ways: blends.then(|| ways.map(|(s, d, e)| (factor(s), factor(d), equation(e)))),
                mask: if has_one(image) { mask & 7 } else { mask },
            }
        })
        .collect();
    let by_alpha = |f| matches!(f, g::CONSTANT_ALPHA | g::ONE_MINUS_CONSTANT_ALPHA);
    let mut constant = st.blend_color;
    if by_alpha(st.blend_src_rgb) || by_alpha(st.blend_dst_rgb) {
        constant = [constant[3]; 4];
    }
    let samples = dt.samples.max(1);
    let coverage = if st.sample_coverage && samples > 1 {
        let [value, invert] = st.sample_coverage_value;
        let n = (value.clamp(0.0, 1.0) * samples as f32).round() as u32;
        let bits = (1u32 << n) - 1;
        if invert != 0.0 { !bits } else { bits }
    } else {
        u32::MAX
    };
    gpu.set(
        kinds::BLEND,
        &Command::Blend {
            targets,
            constant,
            alpha_to_coverage: st.sample_alpha_to_coverage && samples > 1,
            samples: coverage,
        },
    );
    let tests = st.depth_test && dt.depth.is_some();
    gpu.set(
        kinds::DEPTH,
        &Command::Depth {
            test: tests.then(|| compare(st.depth_func)),
            write: tests && st.depth_mask,
        },
    );
    let stencil = st.stencil_test && dt.stencil.is_some();
    let front = &st.stencil[0];
    gpu.set(
        kinds::STENCIL,
        &Command::Stencil {
            faces: stencil.then(|| {
                [0, 1].map(|i| {
                    let f = &st.stencil[i];
                    Face {
                        compare: compare(f.func),
                        fail: stencil_op(f.fail),
                        depth_fail: stencil_op(f.zfail),
                        pass: stencil_op(f.zpass),
                    }
                })
            }),
            read: front.value_mask as u8,
            write: front.write_mask as u8,
            reference: front.reference.clamp(0, 255) as u8,
        },
    );
    gpu.set(
        kinds::RASTER,
        &Command::Raster(Raster {
            cull: match st.cull_mode {
                _ if !st.cull_face || points => 0,
                g::FRONT => 1,
                _ => 2,
            },
            // (The squares of points always show their front.)
            front_clockwise: st.front_face != g::CW && !points,
            offset: st
                .polygon_offset_fill
                .then_some([st.polygon_offset[1], st.polygon_offset[0]]),
            scissor: st.scissor_test,
        }),
    );
    gpu.set(
        kinds::VIEWPORT,
        &Command::Viewport {
            rect: st.viewport,
            depth: st.depth_range,
        },
    );
    gpu.set(kinds::SCISSOR, &Command::Scissor { rect: st.scissor });
}

// --- queries ----------------------------------------------------------------

pub fn query(ctx: &GlContext, id: u32, begins: bool) {
    if let Some(gpu) = &ctx.gpu {
        gpu.queue.push(&if begins {
            Command::BeginQuery { id }
        } else {
            Command::EndQuery { id }
        });
    }
}

// --- the drawing buffer -----------------------------------------------------

/// A picture that is on its way to the canvas has this revision.
pub const UNDER_WAY: u64 = u64::MAX;

/// Have the drawing buffer shown on `surface`. `presented` becomes the
/// surface's revision with it; `arrived` is called then, by another thread.
pub fn show(
    ctx: &GlContext,
    surface: u32,
    (width, height): (u32, u32),
    presented: &Arc<AtomicU64>,
    arrived: Option<Box<dyn Fn() + Send>>,
) {
    let (Some(gpu), Some(image)) = (&ctx.gpu, &ctx.color.card) else {
        return;
    };
    gpu.flush();
    let way = match (ctx.alpha, ctx.premultiplied_alpha) {
        (false, _) => 0,
        (_, true) => 1,
        _ => 2,
    };
    presented.store(UNDER_WAY, Ordering::Release);
    // (The drawing buffer is cleared before it is used again: see
    // `settle_frame`.)
    let buffer = [Some(&ctx.color), Some(&ctx.depth_buf), ctx.samples.as_ref()];
    let buffer: Vec<Id> = (buffer.into_iter().flatten())
        .filter_map(|image| Some(image.card.as_ref()?.id))
        .collect();
    let spent = {
        let (presented, canvas, preserve) = (presented.clone(), ctx.canvas.clone(), ctx.preserve);
        Box::new(move || {
            let revision = presented.load(Ordering::Acquire);
            let seen = !matches!(revision, 0 | UNDER_WAY) && canvas.shown(surface) >= revision;
            if seen && !preserve {
                buffer.clone()
            } else {
                Vec::new()
            }
        })
    };
    let (presented, canvas) = (presented.clone(), ctx.canvas.clone());
    let wanted = (width as usize, height as usize);
    gpu.card.show(
        image.id,
        way,
        move |(w, h), fill| {
            let (w, h) = (w as usize, h as usize);
            let revision = canvas.write(surface, &mut |out| {
                if out.len() != wanted.0 * wanted.1 * 4 {
                    return;
                }
                if (w, h) == wanted {
                    fill(out);
                    return;
                }
                // (The canvas shows a drawing buffer of another size stretched.)
                let mut picture = vec![0; w * h * 4];
                if !fill(&mut picture) {
                    return;
                }
                for (y, out) in out.chunks_exact_mut(wanted.0 * 4).enumerate() {
                    let row = &picture[(2 * y + 1) * h / (2 * wanted.1) * w * 4..][..w * 4];
                    for (x, out) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        out.copy_from_slice(&row[(2 * x + 1) * w / (2 * wanted.0) * 4..][..4]);
                    }
                }
            });
            presented.store(revision, Ordering::Release);
            if let Some(arrived) = arrived {
                arrived();
            }
        },
        spent,
    );
}

/// The software goes on: bring everything back from the card.
pub fn leave(ctx: &mut GlContext, why: &str) {
    let Some(gpu) = ctx.gpu.take() else {
        return;
    };
    if *crate::profile::TRACE {
        eprintln!("lumen-engine: WebGL goes on without the graphics card: {why}");
    }
    ctx.left = Some(why.to_owned());
    gpu.flush();
    gpu.card.settle();
    let here = |image: &mut Arc<Image>| {
        if image.card.is_none() {
            return;
        }
        let brought = if image.samples == 1 {
            bring(&gpu, image)
        } else {
            // (Samples stay behind: every one becomes the average, and the
            // depths start again.)
            spread(&gpu, image)
        };
        if let Some(brought) = brought {
            *image = Arc::new(brought);
        }
    };
    for t in ctx.textures.values_mut() {
        t.levels.iter_mut().flatten().for_each(here);
    }
    for r in ctx.renderbuffers.values_mut() {
        r.image.iter_mut().for_each(here);
    }
    // The drawing buffer has fewer pixels from now on.
    let old = [
        Some(ctx.color.clone()),
        Some(ctx.depth_buf.clone()),
        ctx.samples.clone(),
    ]
    .map(|image| {
        let mut image = image?;
        here(&mut image);
        image.card.is_none().then_some(image)
    });
    for p in ctx.programs.values_mut() {
        p.card = None;
    }
    for b in ctx.buffers.values_mut() {
        b.card = None;
    }
    let dirty = ctx.dirty;
    ctx.reallocate();
    ctx.dirty = dirty;
    let [color, depth, samples] = old;
    if let Some(from) = color {
        shrink(Arc::make_mut(&mut ctx.color), &from);
    }
    if let (Some(to), Some(from)) = (&mut ctx.samples, samples) {
        shrink(Arc::make_mut(to), &from);
    }
    if let Some(from) = depth {
        shrink(Arc::make_mut(&mut ctx.depth_buf), &from);
    }
}

fn spread(gpu: &Gpu, image: &Image) -> Option<Image> {
    let mut out = Image::multisampled(image.format, image.w, image.h, image.samples)?;
    if !image.format.is_color() {
        return Some(out);
    }
    let place = Place(Some((gpu.queue.clone(), Shape::Flat)));
    let one = place.target(image.format, image.w, image.h, 1, false)?;
    resolve(&one, image);
    let one = bring(gpu, &one)?;
    let (c, n) = (usize::from(image.format.channels), image.samples as usize);
    match (&mut out.data, &one.data) {
        (Texels::U8(to), Texels::U8(from)) => repeat(to, from, c, n),
        (Texels::F32(to), Texels::F32(from)) => repeat(to, from, c, n),
        _ => {}
    }
    Some(out)
}

fn repeat<T: Copy>(to: &mut [T], from: &[T], c: usize, n: usize) {
    for (to, from) in to.chunks_exact_mut(c * n).zip(from.chunks_exact(c)) {
        to.chunks_exact_mut(c)
            .for_each(|to| to.copy_from_slice(from));
    }
}

/// The nearest pixels of `from` for a smaller image of its kind.
fn shrink(to: &mut Image, from: &Image) {
    let n = to.samples as usize;
    if from.samples as usize != n || from.format != to.format || from.w == 0 || from.h == 0 {
        return;
    }
    let (w, h) = (to.w as usize, to.h as usize);
    let (fw, fh) = (from.w as usize, from.h as usize);
    let c = usize::from(from.format.channels) * n;
    fn rows<T: Copy>(
        to: &mut [T],
        from: &[T],
        ((w, h), (fw, fh), c): ((usize, usize), (usize, usize), usize),
    ) {
        if c == 0 || to.len() < w * h * c || from.len() < fw * fh * c {
            return;
        }
        for y in 0..h {
            let row = (2 * y + 1) * fh / (2 * h) * fw;
            for x in 0..w {
                let at = (row + (2 * x + 1) * fw / (2 * w)) * c;
                to[(y * w + x) * c..][..c].copy_from_slice(&from[at..at + c]);
            }
        }
    }
    let sizes = ((w, h), (fw, fh), c);
    match (&mut to.data, &from.data) {
        (Texels::U8(to), Texels::U8(from)) => rows(to, from, sizes),
        (Texels::F32(to), Texels::F32(from)) => rows(to, from, sizes),
        _ => {}
    }
    rows(&mut to.stencil, &from.stencil, ((w, h), (fw, fh), n));
}

/// Why the card is gone, if it is.
pub fn loss(ctx: &GlContext) -> Option<Loss> {
    ctx.gpu.as_ref()?.card.loss().map(|(loss, _)| loss)
}

/// Whether the draw would read a texture it writes to.
pub fn reads_target(ctx: &GlContext, program: &Program) -> bool {
    let Some(fb) = ctx.framebuffers.get(&ctx.state.draw_framebuffer) else {
        return false;
    };
    let written: Vec<(u32, u32)> = fb
        .attachments()
        .filter_map(|a| match a {
            Attachment::Texture { id, level, .. } => Some((id, level)),
            Attachment::Renderbuffer(_) => None,
        })
        .collect();
    !written.is_empty()
        && program.uniforms.iter().any(|u| {
            let Some(kind) = u.base.sampler() else {
                return false;
            };
            (u.offset..u.offset + u.size).any(|slot| {
                let unit = program.uniform_values.get(slot as usize);
                let unit = unit.map_or(0, |v| v.to_bits() as usize);
                let bound = ctx.state.texture_bindings.get(unit);
                let id = bound.map_or(0, |b| b[kind.dim.index()]);
                written.iter().any(|(target, level)| {
                    *target == id
                        && ctx.sampler_for(unit, kind.dim).is_some_and(|s| {
                            let base = ctx.textures.get(&id).map_or(0, |t| t.base_level);
                            (base..base + s.levels.len() as u32).contains(level)
                        })
                })
            })
        })
}
