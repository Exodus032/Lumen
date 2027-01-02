//! One WebGL context on the card: runs its [`Command`]s.
//!
//! What the page wants is kept here as a whole ([`Wanted`]) and handed to
//! Direct3D before a draw, as far as it changed: other pages use the same
//! device in between.
//!
//! A command that makes no sense (a part outside its image, an unknown
//! buffer) does nothing. One the card cannot do is an error: the page loses
//! its context.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use lumen_sandbox::wire::{Reader, Writer};
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, RECT, S_OK};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_HUNG;
use windows::core::{Interface, Result, s};

use super::device::{Device, Making, lock, some};
use super::image::{Look, Memory, Staging, level_size, samples, target_format};
use super::own::{Kit, Own, Pass};
use crate::command::*;

/// Vertex inputs, textures of a stage, constant buffers of a stage, targets.
const INPUTS: usize = 16;
const TEXTURES: usize = 16;
const CONSTANTS: usize = 14;
const TARGETS: usize = 8;
/// Largest buffer.
const MAX_BUFFER: u32 = 1 << 30;
/// Longest wait for what a page has the card do. (Windows resets a card that
/// does not get on with a draw after two seconds; many slow ones it lets be.)
const LONGEST: Duration = Duration::from_secs(10);

/// An image: one level of a texture.
#[derive(Clone)]
struct Image {
    memory: Rc<Memory>,
    level: u32,
}

impl Image {
    fn size(&self) -> [u32; 3] {
        level_size(&self.memory.picture, self.level)
    }
}

enum Code {
    Vertex(ID3D11VertexShader, Arc<[u8]>),
    Geometry(ID3D11GeometryShader),
    Pixel(ID3D11PixelShader),
}

struct Shader {
    stage: Stage,
    making: Making,
    made: Option<Code>,
}

struct Buffer {
    buffer: ID3D11Buffer,
    size: u32,
}

/// Counts samples; interrupted where we draw something of our own.
#[derive(Default)]
struct Query {
    parts: Vec<ID3D11Query>,
    active: bool,
    /// The last of `parts` runs.
    open: bool,
}

#[derive(Default)]
struct Constants {
    data: Vec<u8>,
    buffer: Option<ID3D11Buffer>,
    room: u32,
    changed: bool,
}

/// Bits of [`Page::changed`].
mod part {
    pub const TARGETS: u32 = 1;
    pub const BLEND: u32 = 2;
    pub const DEPTH: u32 = 4;
    pub const RASTER: u32 = 8;
    pub const VIEW: u32 = 16;
    pub const SHADERS: u32 = 32;
    pub const INPUTS: u32 = 64;
    pub const TEXTURES: u32 = 128;
    pub const CONSTANTS: u32 = 256;
    pub const ALL: u32 = 511;
}

/// The state the next draw needs.
struct Wanted {
    colors: Vec<Option<Layer>>,
    depth: Option<Layer>,
    blend: Vec<Blend>,
    constant: [f32; 4],
    alpha_to_coverage: bool,
    samples: u32,
    test: Option<Compare>,
    write: bool,
    faces: Option<[StencilFace; 2]>,
    stencil: [u8; 3],
    raster: Raster,
    viewport: [i32; 4],
    range: [f32; 2],
    scissor: [i32; 4],
    vertex: Id,
    geometry: Option<Id>,
    pixel: Id,
    inputs: Vec<Input>,
    textures: [Vec<Texture>; 2],
}

pub struct Page {
    shared: Arc<Device>,
    id: u64,
    kit: Kit,
    images: HashMap<Id, Image>,
    /// Images without memory until the page goes on ([`Page::rest`]).
    resting: HashMap<Id, Picture>,
    /// Bytes of images dropped by the batch that runs.
    dropped: u64,
    buffers: HashMap<Id, Buffer>,
    shaders: HashMap<Id, Shader>,
    queries: HashMap<Id, Query>,
    wanted: Wanted,
    changed: u32,
    /// By stages (bit by bit) and slot.
    constants: HashMap<(u8, u8), Constants>,
    blends: HashMap<Vec<u8>, ID3D11BlendState>,
    depths: HashMap<Vec<u8>, ID3D11DepthStencilState>,
    rasters: HashMap<Vec<u8>, ID3D11RasterizerState>,
    samplers: HashMap<Vec<u8>, ID3D11SamplerState>,
    layouts: HashMap<Vec<u8>, ID3D11InputLayout>,
    /// Stand in for incomplete textures, by shape.
    black: HashMap<Shape, Rc<Memory>>,
    /// The picture shown last, and on its way to the processor.
    shown: Option<(Memory, Staging)>,
    /// For the parts that are read.
    reading: Option<Staging>,
    /// Flat targets that stand in for layers of 3D textures: Direct3D does
    /// not draw to those and to others at a time.
    flat: Vec<(Image, Layer)>,
    /// [`LONGEST`], and whether something took longer.
    limit: Duration,
    late: Cell<bool>,
}

fn d3d_compare(c: Compare) -> D3D11_COMPARISON_FUNC {
    match c {
        Compare::Never => D3D11_COMPARISON_NEVER,
        Compare::Less => D3D11_COMPARISON_LESS,
        Compare::Equal => D3D11_COMPARISON_EQUAL,
        Compare::LessEqual => D3D11_COMPARISON_LESS_EQUAL,
        Compare::Greater => D3D11_COMPARISON_GREATER,
        Compare::NotEqual => D3D11_COMPARISON_NOT_EQUAL,
        Compare::GreaterEqual => D3D11_COMPARISON_GREATER_EQUAL,
        Compare::Always => D3D11_COMPARISON_ALWAYS,
    }
}

fn d3d_stencil(op: StencilOp) -> D3D11_STENCIL_OP {
    match op {
        StencilOp::Keep => D3D11_STENCIL_OP_KEEP,
        StencilOp::Zero => D3D11_STENCIL_OP_ZERO,
        StencilOp::Replace => D3D11_STENCIL_OP_REPLACE,
        StencilOp::IncrementLimited => D3D11_STENCIL_OP_INCR_SAT,
        StencilOp::DecrementLimited => D3D11_STENCIL_OP_DECR_SAT,
        StencilOp::Invert => D3D11_STENCIL_OP_INVERT,
        StencilOp::Increment => D3D11_STENCIL_OP_INCR,
        StencilOp::Decrement => D3D11_STENCIL_OP_DECR,
    }
}

/// `alpha`: for the alpha, which has no colours to be multiplied with.
fn d3d_factor(f: Factor, alpha: bool) -> D3D11_BLEND {
    match f {
        Factor::Zero => D3D11_BLEND_ZERO,
        Factor::One => D3D11_BLEND_ONE,
        Factor::Source if !alpha => D3D11_BLEND_SRC_COLOR,
        Factor::InverseSource if !alpha => D3D11_BLEND_INV_SRC_COLOR,
        Factor::Source | Factor::SourceAlpha => D3D11_BLEND_SRC_ALPHA,
        Factor::InverseSource | Factor::InverseSourceAlpha => D3D11_BLEND_INV_SRC_ALPHA,
        Factor::Target if !alpha => D3D11_BLEND_DEST_COLOR,
        Factor::InverseTarget if !alpha => D3D11_BLEND_INV_DEST_COLOR,
        Factor::Target | Factor::TargetAlpha => D3D11_BLEND_DEST_ALPHA,
        Factor::InverseTarget | Factor::InverseTargetAlpha => D3D11_BLEND_INV_DEST_ALPHA,
        Factor::SourceAlphaSaturate if alpha => D3D11_BLEND_ONE,
        Factor::SourceAlphaSaturate => D3D11_BLEND_SRC_ALPHA_SAT,
        Factor::Constant => D3D11_BLEND_BLEND_FACTOR,
        Factor::InverseConstant => D3D11_BLEND_INV_BLEND_FACTOR,
    }
}

fn d3d_equation(e: Equation) -> D3D11_BLEND_OP {
    match e {
        Equation::Add => D3D11_BLEND_OP_ADD,
        Equation::Subtract => D3D11_BLEND_OP_SUBTRACT,
        Equation::ReverseSubtract => D3D11_BLEND_OP_REV_SUBTRACT,
        Equation::Min => D3D11_BLEND_OP_MIN,
        Equation::Max => D3D11_BLEND_OP_MAX,
    }
}

fn d3d_attribute(a: Attribute) -> DXGI_FORMAT {
    use Attribute::*;
    match a {
        F32 => DXGI_FORMAT_R32_FLOAT,
        F32x2 => DXGI_FORMAT_R32G32_FLOAT,
        F32x3 => DXGI_FORMAT_R32G32B32_FLOAT,
        F32x4 => DXGI_FORMAT_R32G32B32A32_FLOAT,
        F16 => DXGI_FORMAT_R16_FLOAT,
        F16x2 => DXGI_FORMAT_R16G16_FLOAT,
        F16x4 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        U8N => DXGI_FORMAT_R8_UNORM,
        U8Nx2 => DXGI_FORMAT_R8G8_UNORM,
        U8Nx4 => DXGI_FORMAT_R8G8B8A8_UNORM,
        I8N => DXGI_FORMAT_R8_SNORM,
        I8Nx2 => DXGI_FORMAT_R8G8_SNORM,
        I8Nx4 => DXGI_FORMAT_R8G8B8A8_SNORM,
        U16N => DXGI_FORMAT_R16_UNORM,
        U16Nx2 => DXGI_FORMAT_R16G16_UNORM,
        U16Nx4 => DXGI_FORMAT_R16G16B16A16_UNORM,
        I16N => DXGI_FORMAT_R16_SNORM,
        I16Nx2 => DXGI_FORMAT_R16G16_SNORM,
        I16Nx4 => DXGI_FORMAT_R16G16B16A16_SNORM,
        U8 => DXGI_FORMAT_R8_UINT,
        U8x2 => DXGI_FORMAT_R8G8_UINT,
        U8x4 => DXGI_FORMAT_R8G8B8A8_UINT,
        I8 => DXGI_FORMAT_R8_SINT,
        I8x2 => DXGI_FORMAT_R8G8_SINT,
        I8x4 => DXGI_FORMAT_R8G8B8A8_SINT,
        U16 => DXGI_FORMAT_R16_UINT,
        U16x2 => DXGI_FORMAT_R16G16_UINT,
        U16x4 => DXGI_FORMAT_R16G16B16A16_UINT,
        I16 => DXGI_FORMAT_R16_SINT,
        I16x2 => DXGI_FORMAT_R16G16_SINT,
        I16x4 => DXGI_FORMAT_R16G16B16A16_SINT,
        U32 => DXGI_FORMAT_R32_UINT,
        U32x2 => DXGI_FORMAT_R32G32_UINT,
        U32x3 => DXGI_FORMAT_R32G32B32_UINT,
        U32x4 => DXGI_FORMAT_R32G32B32A32_UINT,
        I32 => DXGI_FORMAT_R32_SINT,
        I32x2 => DXGI_FORMAT_R32G32_SINT,
        I32x3 => DXGI_FORMAT_R32G32B32_SINT,
        I32x4 => DXGI_FORMAT_R32G32B32A32_SINT,
        U10N => DXGI_FORMAT_R10G10B10A2_UNORM,
    }
}

/// `at + size` inside `limit`, and not empty.
fn inside(at: [u32; 3], size: [u32; 3], limit: [u32; 3]) -> bool {
    (0..3).all(|k| size[k] > 0 && u64::from(at[k]) + u64::from(size[k]) <= u64::from(limit[k]))
}

fn region(at: [u32; 3], size: [u32; 3]) -> D3D11_BOX {
    D3D11_BOX {
        left: at[0],
        top: at[1],
        front: at[2],
        right: at[0] + size[0],
        bottom: at[1] + size[1],
        back: at[2] + size[2],
    }
}

/// States a context keeps of each kind. A device has at most 4096, which all
/// contexts share, and a page can ask for another one with every draw.
const STATES: usize = 128;

/// Gives all states of a full cache back; those in use are made again.
fn make_room<T>(states: &mut HashMap<Vec<u8>, T>) {
    if states.len() >= STATES {
        states.clear();
    }
}

/// The bytes a command is made of, as the name of a state object.
fn key(write: impl FnOnce(&mut Writer)) -> Vec<u8> {
    let mut w = Writer::new();
    write(&mut w);
    w.finish()
}

impl Page {
    pub fn open(software: bool) -> Result<Page> {
        static COUNT: AtomicU64 = AtomicU64::new(1);
        let shared = Device::shared(software)?;
        let kit = Kit::new(&shared.device, shared.level == D3D_FEATURE_LEVEL_11_0)?;
        Ok(Page {
            id: COUNT.fetch_add(1, Ordering::Relaxed),
            kit,
            images: HashMap::new(),
            resting: HashMap::new(),
            dropped: 0,
            buffers: HashMap::new(),
            shaders: HashMap::new(),
            queries: HashMap::new(),
            wanted: Wanted {
                colors: Vec::new(),
                depth: None,
                blend: Vec::new(),
                constant: [0.0; 4],
                alpha_to_coverage: false,
                samples: u32::MAX,
                test: None,
                write: false,
                faces: None,
                stencil: [0; 3],
                raster: Raster {
                    cull: 0,
                    front_clockwise: false,
                    offset: None,
                    scissor: false,
                },
                viewport: [0; 4],
                range: [0.0, 1.0],
                scissor: [0; 4],
                vertex: 0,
                geometry: None,
                pixel: 0,
                inputs: Vec::new(),
                textures: [Vec::new(), Vec::new()],
            },
            changed: part::ALL,
            constants: HashMap::new(),
            blends: HashMap::new(),
            depths: HashMap::new(),
            rasters: HashMap::new(),
            samplers: HashMap::new(),
            layouts: HashMap::new(),
            black: HashMap::new(),
            shown: None,
            reading: None,
            flat: Vec::new(),
            limit: LONGEST,
            late: Cell::new(false),
            shared,
        })
    }

    /// The device is gone, or the page takes too long; `true`: because of
    /// what it was told to do.
    pub fn lost(&self) -> Option<bool> {
        self.shared.lost().or(self.late.get().then_some(true))
    }

    /// Run a batch of commands.
    pub fn run(&mut self, batch: &[u8]) -> Result<()> {
        let shared = self.shared.clone();
        let mut held = lock(&shared.context);
        if held.page != self.id {
            held.page = self.id;
            self.changed = part::ALL;
            // SAFETY: plain call; nobody else uses the context now.
            unsafe { held.context.ClearState() };
        }
        let context = held.context.clone();
        let mut r = Reader::new(batch);
        let mut result = Ok(());
        while !r.clone().rest().is_empty() {
            let Ok(command) = Command::read(&mut r) else {
                result = Err(E_INVALIDARG.into());
                break;
            };
            result = self.command(&context, command);
            if result.is_err() {
                break;
            }
        }
        self.interrupt(&context);
        // SAFETY: plain call.
        unsafe { context.Flush() };
        shared.dropped(&mut held, std::mem::take(&mut self.dropped));
        result
    }

    fn device(&self) -> &ID3D11Device {
        &self.shared.device
    }

    fn image(&self, id: Id) -> Option<&Image> {
        self.images.get(&id)
    }

    /// The image of `at` if it has the layer.
    fn layer(&self, at: Layer) -> Option<&Image> {
        self.image(at.image).filter(|i| at.layer < i.size()[2])
    }

    fn command(&mut self, context: &ID3D11DeviceContext, command: Command<'_>) -> Result<()> {
        match command {
            Command::Images { ids, picture } => {
                let memory = Memory::new(self.device(), picture, ids.len() as u32)?;
                memory.clear(self.device(), context)?;
                self.insert(&ids, memory);
            }
            Command::DropImage { id } => {
                self.resting.remove(&id);
                self.drop_image(id);
            }
            Command::Write { id, at, size, data } => self.write(context, id, at, size, data)?,
            Command::Mips { ids, picture } => self.mips(context, &ids, picture)?,
            Command::Copy {
                from,
                to,
                source,
                target,
                clip,
                linear,
                keep,
            } => self.copy(context, (from, to), [source, target, clip], linear, keep)?,
            Command::Resolve { from, to } => {
                if let (Some(a), Some(b)) = (self.image(from), self.image(to))
                    && a.size() == b.size()
                    && a.memory.picture.samples > 1
                    && !a.memory.picture.format.is_depth()
                    && a.memory.picture.format == b.memory.picture.format
                {
                    let format = target_format(a.memory.picture.format);
                    let to = (&b.memory.resource, b.memory.part(b.level, 0));
                    // SAFETY: two images of one size and format, checked.
                    unsafe {
                        context.ResolveSubresource(to.0, to.1, &a.memory.resource, 0, format);
                    }
                }
            }
            Command::ClearColor {
                to,
                value,
                mask,
                rect,
            } => self.clear_color(context, to, value, mask, rect)?,
            Command::ClearDepth {
                to,
                depth,
                stencil,
                rect,
            } => self.clear_depth(context, to, depth, stencil, rect)?,
            Command::Buffer { id, size, data } => {
                let buffer = self.buffer(size, data)?;
                self.buffers.insert(id, buffer);
                self.changed |= part::INPUTS;
            }
            Command::Patch { id, at, data } => {
                let end = u64::from(at) + data.len() as u64;
                if let Some(b) = self.buffers.get(&id)
                    && end <= u64::from(b.size)
                    && !data.is_empty()
                {
                    let part = D3D11_BOX {
                        left: at,
                        right: end as u32,
                        bottom: 1,
                        back: 1,
                        ..Default::default()
                    };
                    // SAFETY: inside the buffer, and `data` is as long.
                    unsafe {
                        let from = data.as_ptr().cast();
                        context.UpdateSubresource(&b.buffer, 0, Some(&part), from, 0, 0);
                    }
                }
            }
            Command::DropBuffer { id } => {
                self.buffers.remove(&id);
            }
            Command::Shader {
                id,
                stage,
                code,
                again,
            } => {
                let modern = self.shared.level == D3D_FEATURE_LEVEL_11_0;
                let shader = Shader {
                    stage,
                    making: Making::start(stage, code, again, modern),
                    made: None,
                };
                self.shaders.insert(id, shader);
            }
            Command::DropShader { id } => {
                self.shaders.remove(&id);
                let name = id.to_le_bytes();
                self.layouts.retain(|key, _| !key.starts_with(&name));
            }
            Command::Targets { colors, depth } => {
                self.wanted.colors = colors;
                self.wanted.depth = depth;
                self.changed |= part::TARGETS | part::RASTER;
            }
            Command::Blend {
                targets,
                constant,
                alpha_to_coverage,
                samples,
            } => {
                self.wanted.blend = targets;
                self.wanted.constant = constant;
                self.wanted.alpha_to_coverage = alpha_to_coverage;
                self.wanted.samples = samples;
                self.changed |= part::BLEND;
            }
            Command::Depth { test, write } => {
                (self.wanted.test, self.wanted.write) = (test, write);
                self.changed |= part::DEPTH;
            }
            Command::Stencil {
                faces,
                read,
                write,
                reference,
            } => {
                self.wanted.faces = faces;
                self.wanted.stencil = [read, write, reference];
                self.changed |= part::DEPTH;
            }
            Command::Raster(raster) => {
                self.wanted.raster = raster;
                self.changed |= part::RASTER;
            }
            Command::Viewport { rect, depth } => {
                (self.wanted.viewport, self.wanted.range) = (rect, depth);
                self.changed |= part::VIEW;
            }
            Command::Scissor { rect } => {
                self.wanted.scissor = rect;
                self.changed |= part::VIEW;
            }
            Command::Shaders {
                vertex,
                geometry,
                pixel,
            } => {
                self.wanted.vertex = vertex;
                self.wanted.geometry = geometry;
                self.wanted.pixel = pixel;
                self.changed |= part::SHADERS | part::INPUTS;
            }
            Command::Inputs(inputs) => {
                self.wanted.inputs = inputs;
                self.changed |= part::INPUTS;
            }
            Command::Textures { stage, list } => {
                self.wanted.textures[usize::from(stage == Stage::Pixel)] = list;
                self.changed |= part::TEXTURES;
            }
            Command::Constants { stages, slot, data } => {
                if usize::from(slot) < CONSTANTS && data.len() <= 65_536 {
                    let held = self.constants.entry((stages, slot)).or_default();
                    held.data.clear();
                    held.data.extend_from_slice(data);
                    held.changed = true;
                    self.changed |= part::CONSTANTS;
                }
            }
            Command::Draw {
                topology,
                indices,
                first,
                count,
                instances,
            } => {
                let ready = self.apply(context)?;
                if ready {
                    self.draw(context, topology, indices, [first, count, instances])?;
                }
            }
            Command::BeginQuery { id } => {
                let query = Query {
                    active: true,
                    ..Query::default()
                };
                self.queries.insert(id, query);
            }
            Command::EndQuery { id } => {
                self.interrupt(context);
                if let Some(q) = self.queries.get_mut(&id) {
                    q.active = false;
                }
            }
            Command::DropQuery { id } => {
                self.queries.remove(&id);
            }
        }
        Ok(())
    }

    fn drop_image(&mut self, id: Id) {
        if let Some(image) = self.images.remove(&id)
            && Rc::strong_count(&image.memory) == 1
        {
            self.dropped += image.memory.bytes();
        }
    }

    /// Nothing will happen for a while: what is only needed for that, and the
    /// contents of `spent`, need no memory. (`spent` images are whole ones;
    /// they are blank when the page goes on.)
    pub fn rest(&mut self, spent: &[Id]) {
        for &id in spent {
            if let Some(image) = self.images.get(&id)
                && image.memory.levels == 1
            {
                self.resting.insert(id, image.memory.picture);
                self.drop_image(id);
            }
        }
        (self.shown, self.reading) = (None, None);
        self.changed = part::ALL;
        let shared = self.shared.clone();
        let mut held = lock(&shared.context);
        held.page = 0;
        // SAFETY: plain calls; nobody else uses the context now.
        unsafe {
            held.context.ClearState();
            held.context.Flush();
        }
        shared.trim(&mut held);
    }

    /// Give the images their memory back.
    pub fn wake(&mut self) -> Result<()> {
        if self.resting.is_empty() {
            return Ok(());
        }
        let shared = self.shared.clone();
        let held = lock(&shared.context);
        for (id, picture) in std::mem::take(&mut self.resting) {
            let memory = Memory::new(self.device(), picture, 1)?;
            memory.clear(self.device(), &held.context)?;
            self.insert(&[id], memory);
        }
        Ok(())
    }

    fn insert(&mut self, ids: &[Id], memory: Memory) {
        let memory = Rc::new(memory);
        for (level, id) in ids.iter().enumerate() {
            let image = Image {
                memory: memory.clone(),
                level: level as u32,
            };
            self.images.insert(*id, image);
        }
        self.changed |= part::TARGETS | part::TEXTURES;
    }

    fn buffer(&self, size: u32, data: &[u8]) -> Result<Buffer> {
        if size > MAX_BUFFER {
            return Err(E_INVALIDARG.into());
        }
        let room = size.max(4).next_multiple_of(4);
        let mut whole;
        let start = if data.len() >= room as usize {
            data
        } else {
            whole = vec![0; room as usize];
            whole[..data.len()].copy_from_slice(data);
            &whole
        };
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: room,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_VERTEX_BUFFER.0 | D3D11_BIND_INDEX_BUFFER.0) as u32,
            ..Default::default()
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: start.as_ptr().cast(),
            ..Default::default()
        };
        let mut buffer = None;
        // SAFETY: `start` has at least `room` bytes; a valid out-pointer.
        unsafe {
            self.device()
                .CreateBuffer(&desc, Some(&init), Some(&mut buffer))?;
        }
        Ok(Buffer {
            buffer: some(buffer)?,
            size: room,
        })
    }

    // --- images --------------------------------------------------------------

    fn write(
        &mut self,
        context: &ID3D11DeviceContext,
        id: Id,
        at: [u32; 3],
        size: [u32; 3],
        data: &[u8],
    ) -> Result<()> {
        let Some(image) = self.image(id).cloned() else {
            return Ok(());
        };
        let memory = &image.memory;
        let format = memory.picture.format;
        if !inside(at, size, image.size()) || memory.picture.samples != 1 {
            return Ok(());
        }
        let row = size[0] as usize * format.bytes();
        let layer = row * size[1] as usize;
        if layer * size[2] as usize != data.len() {
            return Ok(());
        }
        if format.is_depth() {
            for (i, texels) in data.chunks_exact(layer).enumerate() {
                let z = at[2] + i as u32;
                self.write_depth(context, &image, [at[0], at[1], z], size, texels)?;
            }
            return Ok(());
        }
        // SAFETY: the part is inside the image, and `data` has its texels one
        // after the other.
        unsafe {
            let resource = &memory.resource;
            if memory.picture.shape == Shape::Volume {
                let part = region(at, size);
                let from = data.as_ptr().cast();
                let (row, layer) = (row as u32, layer as u32);
                context.UpdateSubresource(resource, image.level, Some(&part), from, row, layer);
            } else {
                let part = region([at[0], at[1], 0], [size[0], size[1], 1]);
                for (i, texels) in data.chunks_exact(layer).enumerate() {
                    let to = memory.part(image.level, at[2] + i as u32);
                    let from = texels.as_ptr().cast();
                    context.UpdateSubresource(resource, to, Some(&part), from, row as u32, 0);
                }
            }
        }
        Ok(())
    }

    /// Depths only move a layer at a time.
    fn write_depth(
        &mut self,
        context: &ID3D11DeviceContext,
        image: &Image,
        [x, y, z]: [u32; 3],
        [w, h, _]: [u32; 3],
        texels: &[u8],
    ) -> Result<()> {
        let format = image.memory.picture.format;
        let whole = image.size();
        let staging = Staging::new(self.device(), format, (whole[0], whole[1]))?;
        let part = image.memory.part(image.level, z);
        let resource = &image.memory.resource;
        let all = (w, h) == (whole[0], whole[1]);
        if !all {
            // SAFETY: a layer of the same size and format.
            unsafe {
                context.CopySubresourceRegion(&staging.texture, 0, 0, 0, 0, resource, part, None);
            }
        }
        let how = if all {
            D3D11_MAP_WRITE
        } else {
            D3D11_MAP_READ_WRITE
        };
        let bytes = format.bytes();
        let row = w as usize * bytes;
        staging.rows(context, how, true, |at, to| {
            let Some(from) = at.checked_sub(y as usize) else {
                return;
            };
            if let Some(from) = texels.chunks_exact(row).nth(from) {
                to[x as usize * bytes..][..row].copy_from_slice(from);
            }
        })?;
        // SAFETY: as above.
        unsafe {
            context.CopySubresourceRegion(resource, part, 0, 0, 0, &staging.texture, 0, None);
        }
        Ok(())
    }

    /// The images `ids` as the levels of one texture, which `picture` is the
    /// first of.
    fn chain(
        &mut self,
        context: &ID3D11DeviceContext,
        ids: &[Id],
        picture: Picture,
        keep: usize,
    ) -> Result<Rc<Memory>> {
        let first = self.image(ids[0]).cloned();
        if let Some(first) = &first {
            let same = ids.iter().enumerate().all(|(i, id)| {
                self.image(*id).is_some_and(|image| {
                    Rc::ptr_eq(&image.memory, &first.memory)
                        && image.level == first.level + i as u32
                })
            });
            if same {
                return Ok(first.memory.clone());
            }
        }
        let memory = Memory::new(self.device(), picture, ids.len() as u32)?;
        if keep < ids.len() {
            memory.clear(self.device(), context)?;
        }
        for (level, id) in ids.iter().enumerate().take(keep) {
            let level = level as u32;
            let size = level_size(&picture, level);
            let Some(old) = self.image(*id) else {
                memory.clear(self.device(), context)?;
                continue;
            };
            let from = &old.memory;
            let fits = old.size() == size
                && from.picture.samples == 1
                && from.picture.shape == picture.shape
                && from.picture.format == picture.format;
            if !fits {
                return Err(E_INVALIDARG.into());
            }
            let parts = if picture.shape == Shape::Volume {
                1
            } else {
                size[2]
            };
            for layer in 0..parts {
                let to = memory.part(level, layer);
                let part = from.part(old.level, layer);
                // SAFETY: levels of the same size and format, checked.
                unsafe {
                    context.CopySubresourceRegion(
                        &memory.resource,
                        to,
                        0,
                        0,
                        0,
                        &from.resource,
                        part,
                        None,
                    );
                }
            }
        }
        self.insert(ids, memory);
        let made = self.image(ids[0]).map(|i| i.memory.clone());
        made.ok_or_else(|| E_FAIL.into())
    }

    fn mips(&mut self, context: &ID3D11DeviceContext, ids: &[Id], picture: Picture) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let memory = self.chain(context, ids, picture, 1)?;
        if !memory.own_mips {
            for (i, pair) in ids.windows(2).enumerate() {
                let sizes = [i, i + 1].map(|level| level_size(&picture, level as u32));
                if picture.shape == Shape::Volume {
                    break;
                }
                for layer in 0..picture.size[2] {
                    let [from, to] = [pair[0], pair[1]].map(|image| Layer { image, layer });
                    let rects = sizes.map(|[w, h, _]| [0, 0, w as i32, h as i32]);
                    let rects = [rects[0], rects[1], rects[1]];
                    self.copy(context, (from, to), rects, true, Keep::All)?;
                }
            }
            return Ok(());
        }
        let first = self.image(ids[0]).map_or(0, |i| i.level);
        let count = ids.len() as u32;
        let look = memory.look(self.device(), first, count, Look::Whole(false))?;
        self.changed |= part::TARGETS | part::TEXTURES;
        // SAFETY: a view of levels that were made for it.
        unsafe {
            context.OMSetRenderTargets(None, None);
            context.GenerateMips(&look);
        }
        Ok(())
    }

    fn pass(&mut self, context: &ID3D11DeviceContext, pass: &Pass<'_>) -> Result<()> {
        self.interrupt(context);
        self.changed = part::ALL;
        self.kit.run(&self.shared.device, context, pass)
    }

    fn copy(
        &mut self,
        context: &ID3D11DeviceContext,
        (from, to): (Layer, Layer),
        [source, target, clip]: [[i32; 4]; 3],
        linear: bool,
        keep: Keep,
    ) -> Result<()> {
        let (Some(a), Some(b)) = (self.layer(from).cloned(), self.layer(to).cloned()) else {
            return Ok(());
        };
        let (fa, fb) = (a.memory.picture, b.memory.picture);
        let depth = fa.format.is_depth();
        let fits = (fa.samples == 1 || depth)
            && fb.samples == 1
            && depth == fb.format.is_depth()
            && fa.format.scalar() == fb.format.scalar();
        let (sizes, sizet) = (a.size(), b.size());
        if !fits || source[0] == source[2] || source[1] == source[3] {
            return Ok(());
        }
        let extent = |r: [i32; 4]| {
            [
                i64::from(r[2]) - i64::from(r[0]),
                i64::from(r[3]) - i64::from(r[1]),
            ]
        };
        // Texels that only move.
        let by = [
            i64::from(source[0]) - i64::from(target[0]),
            i64::from(source[1]) - i64::from(target[1]),
        ];
        let moves = extent(source) == extent(target)
            && extent(source).iter().all(|e| *e > 0)
            && fa.format == fb.format
            && keep == Keep::All
            && fa.samples == 1
            && !Rc::ptr_eq(&a.memory, &b.memory);
        if moves {
            let limit = |k: usize| {
                let k2 = k % 2;
                let ends = [i64::from(sizet[k2]), i64::from(sizes[k2]) - by[k2]];
                if k < 2 {
                    i64::from(target[k])
                        .max(i64::from(clip[k]))
                        .max(0)
                        .max(-by[k2])
                } else {
                    i64::from(target[k])
                        .min(i64::from(clip[k]))
                        .min(ends[0])
                        .min(ends[1])
                }
            };
            let r = [limit(0), limit(1), limit(2), limit(3)];
            if r[0] >= r[2] || r[1] >= r[3] {
                return Ok(());
            }
            let whole = r == [0, 0, i64::from(sizet[0]), i64::from(sizet[1])]
                && by == [0, 0]
                && sizes[..2] == sizet[..2];
            if !depth || whole {
                self.copy_part(
                    context,
                    (&a, from.layer),
                    (&b, to.layer),
                    r,
                    by,
                    whole && depth,
                );
                return Ok(());
            }
        }
        if depth && b.memory.picture.shape == Shape::Volume {
            return Ok(());
        }
        // (A texture is never read and written at a time.)
        let mut view = (a.memory.clone(), a.level, from.layer);
        if Rc::ptr_eq(&a.memory, &b.memory) {
            let picture = Picture {
                shape: Shape::Flat,
                size: [sizes[0], sizes[1], 1],
                ..fa
            };
            let copy = Rc::new(Memory::new(self.device(), picture, 1)?);
            let here = Image {
                memory: copy.clone(),
                level: 0,
            };
            let all = [0, 0, i64::from(sizes[0]), i64::from(sizes[1])];
            self.copy_part(context, (&a, from.layer), (&here, 0), all, [0, 0], depth);
            view = (copy, 0, 0);
        }
        let e = extent(source).map(|v| v as f32);
        let t = extent(target).map(|v| v as f32);
        if t[0] == 0.0 || t[1] == 0.0 {
            return Ok(());
        }
        let scale = [e[0] / t[0], e[1] / t[1]];
        let start = [
            source[0] as f32 - target[0] as f32 * scale[0],
            source[1] as f32 - target[1] as f32 * scale[1],
        ];
        let bound = |k: usize| {
            let (lo, hi) = (source[k].min(source[k + 2]), source[k].max(source[k + 2]));
            let end = sizes[k] as i32;
            // (A linear copy reads a little beyond its part, not beyond the
            // image.)
            (lo.clamp(0, end) as f32, hi.clamp(0, end) as f32)
        };
        let (bx, by) = (bound(0), bound(1));
        let floats = [
            scale[0], scale[1], start[0], start[1], bx.0, by.0, bx.1, by.1,
        ];
        let mut values = [0; 12];
        for (to, v) in values.iter_mut().zip(floats) {
            *to = v.to_bits();
        }
        values[8..].copy_from_slice(&[view.2, keep as u32, u32::from(linear), 0]);
        let (lo, hi) = (
            [target[0].min(target[2]), target[1].min(target[3])],
            [target[0].max(target[2]), target[1].max(target[3])],
        );
        let rect = [
            lo[0].max(clip[0]),
            lo[1].max(clip[1]),
            hi[0].min(clip[2]),
            hi[1].min(clip[3]),
        ];
        let size = (sizet[0], sizet[1]);
        let samples = fa.samples > 1;
        if depth {
            let to = b.memory.depth(self.device(), b.level, to.layer)?;
            let into = Pass {
                own: Own::CopyDepth { samples },
                color: None,
                depth: Some(&to),
                source: None,
                size,
                rect,
                mask: 0,
                z: None,
                stencil: None,
                values,
            };
            if keep != Keep::Stencil {
                let look = view.0.look(self.device(), view.1, 1, Look::Layers(false))?;
                let pass = Pass {
                    source: Some(&look),
                    z: Some(0.0),
                    ..into
                };
                self.pass(context, &pass)?;
            }
            if keep == Keep::Depth || !fa.format.has_stencil() || !fb.format.has_stencil() {
                return Ok(());
            }
            // Shaders cannot write stencils: bit by bit, the hardware sets
            // those the shader lets through.
            let look = view.0.look(self.device(), view.1, 1, Look::Stencils)?;
            for bit in std::iter::once(0).chain((0..8).map(|b| 1 << b)) {
                let mut pass = Pass {
                    own: Own::CopyStencil { samples },
                    source: Some(&look),
                    stencil: Some(if bit == 0 { (0, 0xFF) } else { (0xFF, bit) }),
                    ..into
                };
                pass.values[9] = u32::from(bit);
                self.pass(context, &pass)?;
            }
            return Ok(());
        }
        let look = view.0.look(self.device(), view.1, 1, Look::Layers(false))?;
        let to = b.memory.target(self.device(), b.level, to.layer)?;
        self.pass(
            context,
            &Pass {
                own: Own::Copy {
                    scalar: fa.format.scalar(),
                    volume: fa.shape == Shape::Volume,
                },
                color: Some(&to),
                depth: None,
                source: Some(&look),
                size,
                rect,
                mask: if fb.opaque { 7 } else { 15 },
                z: None,
                stencil: None,
                values,
            },
        )
    }

    /// Copy `r` (of the target; the source is `by` away), inside both.
    fn copy_part(
        &mut self,
        context: &ID3D11DeviceContext,
        (a, from): (&Image, u32),
        (b, to): (&Image, u32),
        r: [i64; 4],
        by: [i64; 2],
        whole: bool,
    ) {
        self.changed |= part::TARGETS | part::TEXTURES;
        let slice = |i: &Image, layer: u32| {
            if i.memory.picture.shape == Shape::Volume {
                layer
            } else {
                0
            }
        };
        let z = slice(a, from);
        let part = D3D11_BOX {
            left: (r[0] + by[0]) as u32,
            top: (r[1] + by[1]) as u32,
            front: z,
            right: (r[2] + by[0]) as u32,
            bottom: (r[3] + by[1]) as u32,
            back: z + 1,
        };
        // SAFETY: the callers checked formats and bounds. (Depths move as a
        // whole.)
        unsafe {
            context.OMSetRenderTargets(None, None);
            context.CopySubresourceRegion(
                &b.memory.resource,
                b.memory.part(b.level, to),
                r[0] as u32,
                r[1] as u32,
                slice(b, to),
                &a.memory.resource,
                a.memory.part(a.level, from),
                (!whole).then_some(&raw const part),
            );
        }
    }

    fn clear_color(
        &mut self,
        context: &ID3D11DeviceContext,
        to: Layer,
        mut value: [u32; 4],
        mut mask: u8,
        rect: [i32; 4],
    ) -> Result<()> {
        let Some(image) = self.layer(to).cloned() else {
            return Ok(());
        };
        let picture = image.memory.picture;
        if picture.format.is_depth() {
            return Ok(());
        }
        let [w, h, _] = image.size();
        let scalar = picture.format.scalar();
        if picture.opaque && mask & 7 == 7 {
            value[3] = if scalar == 0 { 1.0f32.to_bits() } else { 1 };
            mask = 15;
        } else if picture.opaque {
            mask &= 7;
        }
        let view = image.memory.target(self.device(), image.level, to.layer)?;
        let whole = rect[0] <= 0 && rect[1] <= 0 && rect[2] >= w as i32 && rect[3] >= h as i32;
        if whole && mask == 15 && scalar == 0 {
            // SAFETY: a view of this device.
            unsafe { context.ClearRenderTargetView(&view, &value.map(f32::from_bits)) };
            return Ok(());
        }
        let mut values = [0; 12];
        values[..4].copy_from_slice(&value);
        self.pass(
            context,
            &Pass {
                own: Own::Fill { scalar },
                color: Some(&view),
                depth: None,
                source: None,
                size: (w, h),
                rect,
                mask,
                z: None,
                stencil: None,
                values,
            },
        )
    }

    fn clear_depth(
        &mut self,
        context: &ID3D11DeviceContext,
        to: Layer,
        depth: Option<f32>,
        stencil: Option<(u8, u8)>,
        rect: [i32; 4],
    ) -> Result<()> {
        let Some(image) = self.layer(to).cloned() else {
            return Ok(());
        };
        let format = image.memory.picture.format;
        let stencil = stencil.filter(|_| format.has_stencil());
        if !format.is_depth() || depth.is_none() && stencil.is_none() {
            return Ok(());
        }
        let depth = depth.map(|d| if d > 0.0 { d.min(1.0) } else { 0.0 });
        let [w, h, _] = image.size();
        let view = image.memory.depth(self.device(), image.level, to.layer)?;
        let whole = rect[0] <= 0 && rect[1] <= 0 && rect[2] >= w as i32 && rect[3] >= h as i32;
        if whole && stencil.is_none_or(|s| s.1 == 0xFF) {
            let mut flags = 0;
            if depth.is_some() {
                flags |= D3D11_CLEAR_DEPTH.0;
            }
            if stencil.is_some() {
                flags |= D3D11_CLEAR_STENCIL.0;
            }
            let values = (depth.unwrap_or(1.0), stencil.map_or(0, |s| s.0));
            // SAFETY: a view of this device.
            unsafe { context.ClearDepthStencilView(&view, flags, values.0, values.1) };
            return Ok(());
        }
        self.pass(
            context,
            &Pass {
                own: Own::FillDepth,
                color: None,
                depth: Some(&view),
                source: None,
                size: (w, h),
                rect,
                mask: 0,
                z: depth,
                stencil,
                values: [0; 12],
            },
        )
    }

    // --- draws ---------------------------------------------------------------

    /// End what counts samples until the next draw of the page.
    fn interrupt(&mut self, context: &ID3D11DeviceContext) {
        for q in self.queries.values_mut() {
            if std::mem::take(&mut q.open)
                && let Some(part) = q.parts.last()
            {
                // SAFETY: a query that was begun.
                unsafe { context.End(part) };
            }
        }
    }

    fn resume(&mut self, context: &ID3D11DeviceContext) -> Result<()> {
        for q in self.queries.values_mut().filter(|q| q.active && !q.open) {
            let desc = D3D11_QUERY_DESC {
                Query: D3D11_QUERY_OCCLUSION,
                MiscFlags: 0,
            };
            let mut made = None;
            // SAFETY: a complete description, a valid out-pointer; the query
            // is ended in `interrupt`.
            unsafe {
                self.shared.device.CreateQuery(&desc, Some(&mut made))?;
                let query = some(made)?;
                context.Begin(&query);
                q.parts.push(query);
            }
            q.open = true;
        }
        Ok(())
    }

    /// Bring the context's state up to date; `false`: there is nothing to
    /// draw with.
    fn apply(&mut self, context: &ID3D11DeviceContext) -> Result<bool> {
        if self.changed & part::SHADERS != 0 && !self.apply_shaders(context)? {
            return Ok(false);
        }
        if self.changed & (part::TARGETS | part::TEXTURES) != 0 {
            // (Textures first: putting them together moves images.)
            let views = self.views(context)?;
            self.apply_targets(context)?;
            let slices = [&views[0], &views[1]];
            // SAFETY: views and samplers of this device.
            unsafe {
                context.VSSetShaderResources(0, Some(&slices[0].0));
                context.VSSetSamplers(0, Some(&slices[0].1));
                context.PSSetShaderResources(0, Some(&slices[1].0));
                context.PSSetSamplers(0, Some(&slices[1].1));
            }
        }
        if self.changed & part::BLEND != 0 {
            self.apply_blend(context)?;
        }
        if self.changed & part::DEPTH != 0 {
            self.apply_depth(context)?;
        }
        if self.changed & part::RASTER != 0 {
            self.apply_raster(context)?;
        }
        if self.changed & part::VIEW != 0 {
            let [x, y, w, h] = self.wanted.viewport.map(|v| v as f32);
            let [near, far] = self.wanted.range.map(|v| v.clamp(0.0, 1.0));
            let limit = |v: f32| v.clamp(-32_768.0, 32_767.0);
            let viewport = D3D11_VIEWPORT {
                TopLeftX: limit(x),
                TopLeftY: limit(y),
                Width: w.clamp(0.0, 32_767.0),
                Height: h.clamp(0.0, 32_767.0),
                MinDepth: near,
                MaxDepth: far,
            };
            let [x, y, w, h] = self.wanted.scissor;
            let rect = RECT {
                left: x,
                top: y,
                right: x.saturating_add(w.max(0)),
                bottom: y.saturating_add(h.max(0)),
            };
            // SAFETY: slices of one.
            unsafe {
                context.RSSetViewports(Some(&[viewport]));
                context.RSSetScissorRects(Some(&[rect]));
            }
        }
        if self.changed & part::INPUTS != 0 {
            self.apply_inputs(context)?;
        }
        if self.changed & part::CONSTANTS != 0 {
            // (After something of our own none of them is bound.)
            self.apply_constants(context, self.changed == part::ALL)?;
        }
        self.changed = 0;
        Ok(true)
    }

    fn apply_shaders(&mut self, context: &ID3D11DeviceContext) -> Result<bool> {
        let Wanted {
            vertex,
            geometry,
            pixel,
            ..
        } = self.wanted;
        for id in [Some(vertex), geometry, Some(pixel)].into_iter().flatten() {
            let Some(shader) = self.shaders.get_mut(&id) else {
                return Ok(false);
            };
            if shader.made.is_some() {
                continue;
            }
            let Ok(code) = shader.making.wait() else {
                return Ok(false);
            };
            let device = &self.shared.device;
            // SAFETY: code of the compiler for the stage; valid out-pointers.
            shader.made = Some(unsafe {
                match shader.stage {
                    Stage::Vertex => {
                        let mut made = None;
                        device.CreateVertexShader(&code, None, Some(&mut made))?;
                        Code::Vertex(some(made)?, code)
                    }
                    Stage::Geometry => {
                        let mut made = None;
                        device.CreateGeometryShader(&code, None, Some(&mut made))?;
                        Code::Geometry(some(made)?)
                    }
                    Stage::Pixel => {
                        let mut made = None;
                        device.CreatePixelShader(&code, None, Some(&mut made))?;
                        Code::Pixel(some(made)?)
                    }
                }
            });
        }
        let made = |id: Id| self.shaders.get(&id).and_then(|s| s.made.as_ref());
        let (Some(Code::Vertex(vs, _)), Some(Code::Pixel(ps))) = (made(vertex), made(pixel)) else {
            return Ok(false);
        };
        let gs = match geometry.map(made) {
            None => None,
            Some(Some(Code::Geometry(gs))) => Some(gs),
            Some(_) => return Ok(false),
        };
        // SAFETY: shaders of this device.
        unsafe {
            context.VSSetShader(vs, None);
            context.GSSetShader(gs, None);
            context.PSSetShader(ps, None);
        }
        Ok(true)
    }

    #[allow(clippy::type_complexity)]
    fn views(
        &mut self,
        context: &ID3D11DeviceContext,
    ) -> Result<
        [(
            Vec<Option<ID3D11ShaderResourceView>>,
            Vec<Option<ID3D11SamplerState>>,
        ); 2],
    > {
        let lists = std::mem::take(&mut self.wanted.textures);
        let mut out = [(Vec::new(), Vec::new()), (Vec::new(), Vec::new())];
        let mut result = Ok(());
        'all: for (list, (views, samplers)) in lists.iter().zip(&mut out) {
            for texture in list.iter().take(TEXTURES) {
                match self
                    .view(context, texture)
                    .and_then(|v| Ok((v, self.sampler(&texture.sampler)?)))
                {
                    Ok((view, sampler)) => {
                        views.push(view);
                        samplers.push(Some(sampler));
                    }
                    Err(e) => {
                        result = Err(e);
                        break 'all;
                    }
                }
            }
        }
        self.wanted.textures = lists;
        result.map(|()| {
            for (views, samplers) in &mut out {
                // (What others left there must not stay.)
                views.resize(TEXTURES, None);
                samplers.resize(TEXTURES, None);
            }
            out
        })
    }

    fn view(
        &mut self,
        context: &ID3D11DeviceContext,
        texture: &Texture,
    ) -> Result<Option<ID3D11ShaderResourceView>> {
        let first = texture.levels.first().and_then(|id| self.image(*id));
        let Some(first) = first.filter(|i| i.memory.picture.samples == 1) else {
            return self.black(context, texture.shape).map(Some);
        };
        let picture = Picture {
            size: first.size(),
            ..first.memory.picture
        };
        if picture.shape != texture.shape {
            return self.black(context, texture.shape).map(Some);
        }
        let memory = self.chain(context, &texture.levels, picture, texture.levels.len())?;
        let first = self.image(texture.levels[0]).map_or(0, |i| i.level);
        let faces = picture.format.scalar() != 0;
        let count = texture.levels.len() as u32;
        memory
            .look(self.device(), first, count, Look::Whole(faces))
            .map(Some)
    }

    fn black(
        &mut self,
        context: &ID3D11DeviceContext,
        shape: Shape,
    ) -> Result<ID3D11ShaderResourceView> {
        if !self.black.contains_key(&shape) {
            let layers = if shape == Shape::Cube { 6 } else { 1 };
            let picture = Picture {
                format: Format::Rgba8,
                shape,
                size: [1, 1, layers],
                samples: 1,
                opaque: true,
            };
            let memory = Memory::new(self.device(), picture, 1)?;
            memory.clear(self.device(), context)?;
            self.black.insert(shape, Rc::new(memory));
        }
        self.black[&shape].look(self.device(), 0, 1, Look::Whole(false))
    }

    fn sampler(&mut self, sampler: &Sampler) -> Result<ID3D11SamplerState> {
        let key = key(|w| sampler.write(w));
        if let Some(state) = self.samplers.get(&key) {
            return Ok(state.clone());
        }
        let anisotropic = sampler.anisotropy > 1
            && sampler.min_linear
            && sampler.mag_linear
            && sampler.mip_linear.is_some();
        let bits = |on: bool, bit: i32| if on { bit } else { 0 };
        // (Bits of `D3D11_FILTER`: mip 1, magnify 4, minify 16, comparison
        // 0x80, anisotropic 0x55.)
        let mut filter = if anisotropic {
            0x55
        } else {
            bits(sampler.mip_linear == Some(true), 1)
                | bits(sampler.mag_linear, 4)
                | bits(sampler.min_linear, 16)
        };
        filter |= bits(sampler.compare.is_some(), 0x80);
        let wrap = |w: Wrap| match w {
            Wrap::Repeat => D3D11_TEXTURE_ADDRESS_WRAP,
            Wrap::Clamp => D3D11_TEXTURE_ADDRESS_CLAMP,
            Wrap::Mirror => D3D11_TEXTURE_ADDRESS_MIRROR,
        };
        let lod = |v: f32| {
            if v.is_nan() {
                0.0
            } else {
                v.clamp(-1000.0, 1000.0)
            }
        };
        let (min, max) = match sampler.mip_linear {
            Some(_) => (lod(sampler.min_lod), lod(sampler.max_lod)),
            None => (-1000.0, 0.0),
        };
        let desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER(filter),
            AddressU: wrap(sampler.wrap[0]),
            AddressV: wrap(sampler.wrap[1]),
            AddressW: wrap(sampler.wrap[2]),
            MipLODBias: 0.0,
            MaxAnisotropy: sampler.anisotropy.clamp(1, 16),
            ComparisonFunc: sampler.compare.map_or(D3D11_COMPARISON_NEVER, d3d_compare),
            BorderColor: [0.0; 4],
            MinLOD: min.min(max),
            MaxLOD: max,
        };
        let mut state = None;
        // SAFETY: a complete description and a valid out-pointer.
        unsafe {
            self.device().CreateSamplerState(&desc, Some(&mut state))?;
        }
        let state = some(state)?;
        make_room(&mut self.samplers);
        self.samplers.insert(key, state.clone());
        Ok(state)
    }

    fn apply_targets(&mut self, context: &ID3D11DeviceContext) -> Result<()> {
        self.flat.clear();
        let colors: Vec<Option<(Image, Layer)>> = self
            .wanted
            .colors
            .iter()
            .take(TARGETS)
            .map(|c| c.and_then(|c| Some((self.layer(c)?.clone(), c))))
            .map(|c| c.filter(|(i, _)| !i.memory.picture.format.is_depth()))
            .collect();
        let is_volume = |i: &Image| i.memory.picture.shape == Shape::Volume;
        let mixed =
            self.wanted.depth.is_some() || colors.iter().flatten().any(|(i, _)| !is_volume(i));
        let mut views = Vec::with_capacity(TARGETS);
        for color in colors {
            let Some((image, at)) = color else {
                views.push(None);
                continue;
            };
            if !(mixed && is_volume(&image)) {
                let view = image.memory.target(self.device(), image.level, at.layer)?;
                views.push(Some(view));
                continue;
            }
            let [w, h, _] = image.size();
            let picture = Picture {
                shape: Shape::Flat,
                size: [w, h, 1],
                ..image.memory.picture
            };
            let flat = Image {
                memory: Rc::new(Memory::new(self.device(), picture, 1)?),
                level: 0,
            };
            let all = [0, 0, i64::from(w), i64::from(h)];
            self.copy_part(context, (&image, at.layer), (&flat, 0), all, [0, 0], false);
            views.push(Some(flat.memory.target(self.device(), 0, 0)?));
            self.flat.push((flat, at));
        }
        let depth = self
            .wanted
            .depth
            .and_then(|c| Some((self.layer(c)?, c.layer)));
        let depth = match depth.filter(|(i, _)| i.memory.picture.format.is_depth()) {
            Some((i, layer)) => Some(i.memory.depth(self.device(), i.level, layer)?),
            None => None,
        };
        // SAFETY: views of this device; textures leave their places first, so
        // that nothing is read and written at a time.
        unsafe {
            context.VSSetShaderResources(0, Some(&[const { None }; TEXTURES]));
            context.PSSetShaderResources(0, Some(&[const { None }; TEXTURES]));
            context.OMSetRenderTargets(Some(&views), depth.as_ref());
        }
        Ok(())
    }

    fn apply_blend(&mut self, context: &ID3D11DeviceContext) -> Result<()> {
        let wanted = &self.wanted;
        let command = Command::Blend {
            targets: wanted.blend.clone(),
            constant: [0.0; 4],
            alpha_to_coverage: wanted.alpha_to_coverage,
            samples: 0,
        };
        let key = key(|w| command.write(w));
        let (constant, samples) = (wanted.constant, wanted.samples);
        if !self.blends.contains_key(&key) {
            let mut desc = D3D11_BLEND_DESC {
                AlphaToCoverageEnable: wanted.alpha_to_coverage.into(),
                IndependentBlendEnable: true.into(),
                ..Default::default()
            };
            for (to, from) in desc.RenderTarget.iter_mut().zip(&wanted.blend) {
                let one = (Factor::One, Factor::Zero, Equation::Add);
                let [c, a] = from.ways.unwrap_or([one, one]);
                *to = D3D11_RENDER_TARGET_BLEND_DESC {
                    BlendEnable: from.ways.is_some().into(),
                    SrcBlend: d3d_factor(c.0, false),
                    DestBlend: d3d_factor(c.1, false),
                    BlendOp: d3d_equation(c.2),
                    SrcBlendAlpha: d3d_factor(a.0, true),
                    DestBlendAlpha: d3d_factor(a.1, true),
                    BlendOpAlpha: d3d_equation(a.2),
                    RenderTargetWriteMask: from.mask & 15,
                };
            }
            // (Those without a target need sound values, too.)
            for to in desc.RenderTarget.iter_mut().skip(wanted.blend.len()) {
                *to = D3D11_RENDER_TARGET_BLEND_DESC {
                    BlendEnable: false.into(),
                    SrcBlend: D3D11_BLEND_ONE,
                    DestBlend: D3D11_BLEND_ZERO,
                    BlendOp: D3D11_BLEND_OP_ADD,
                    SrcBlendAlpha: D3D11_BLEND_ONE,
                    DestBlendAlpha: D3D11_BLEND_ZERO,
                    BlendOpAlpha: D3D11_BLEND_OP_ADD,
                    RenderTargetWriteMask: 15,
                };
            }
            let mut state = None;
            // SAFETY: a complete description and a valid out-pointer.
            unsafe { self.device().CreateBlendState(&desc, Some(&mut state))? };
            make_room(&mut self.blends);
            self.blends.insert(key.clone(), some(state)?);
        }
        // SAFETY: a state of this device.
        unsafe { context.OMSetBlendState(&self.blends[&key], Some(&constant), samples) };
        Ok(())
    }

    fn apply_depth(&mut self, context: &ID3D11DeviceContext) -> Result<()> {
        let wanted = &self.wanted;
        let [read, write, reference] = wanted.stencil;
        let key = key(|w| {
            Command::Depth {
                test: wanted.test,
                write: wanted.write,
            }
            .write(w);
            Command::Stencil {
                faces: wanted.faces,
                read,
                write,
                reference: 0,
            }
            .write(w);
        });
        if !self.depths.contains_key(&key) {
            let idle = StencilFace {
                compare: Compare::Always,
                fail: StencilOp::Keep,
                depth_fail: StencilOp::Keep,
                pass: StencilOp::Keep,
            };
            let [front, back] =
                wanted
                    .faces
                    .unwrap_or([idle, idle])
                    .map(|f| D3D11_DEPTH_STENCILOP_DESC {
                        StencilFailOp: d3d_stencil(f.fail),
                        StencilDepthFailOp: d3d_stencil(f.depth_fail),
                        StencilPassOp: d3d_stencil(f.pass),
                        StencilFunc: d3d_compare(f.compare),
                    });
            let desc = D3D11_DEPTH_STENCIL_DESC {
                DepthEnable: wanted.test.is_some().into(),
                DepthWriteMask: if wanted.write {
                    D3D11_DEPTH_WRITE_MASK_ALL
                } else {
                    D3D11_DEPTH_WRITE_MASK_ZERO
                },
                DepthFunc: d3d_compare(wanted.test.unwrap_or(Compare::Always)),
                StencilEnable: wanted.faces.is_some().into(),
                StencilReadMask: read,
                StencilWriteMask: write,
                FrontFace: front,
                BackFace: back,
            };
            let mut state = None;
            // SAFETY: a complete description and a valid out-pointer.
            unsafe {
                self.device()
                    .CreateDepthStencilState(&desc, Some(&mut state))?;
            }
            make_room(&mut self.depths);
            self.depths.insert(key.clone(), some(state)?);
        }
        // SAFETY: a state of this device.
        unsafe { context.OMSetDepthStencilState(&self.depths[&key], u32::from(reference)) };
        Ok(())
    }

    fn apply_raster(&mut self, context: &ID3D11DeviceContext) -> Result<()> {
        let raster = self.wanted.raster;
        let targets = self
            .wanted
            .colors
            .iter()
            .flatten()
            .chain(&self.wanted.depth);
        let several = targets
            .filter_map(|at| self.layer(*at))
            .any(|image| image.memory.picture.samples > 1);
        let key = key(|w| {
            Command::Raster(raster).write(w);
            w.bool(several);
        });
        if !self.rasters.contains_key(&key) {
            let [units, factor] = raster.offset.unwrap_or([0.0; 2]);
            let desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: match raster.cull {
                    1 => D3D11_CULL_FRONT,
                    2 => D3D11_CULL_BACK,
                    _ => D3D11_CULL_NONE,
                },
                FrontCounterClockwise: (!raster.front_clockwise).into(),
                DepthBias: units as i32,
                DepthBiasClamp: 0.0,
                SlopeScaledDepthBias: if factor.is_finite() { factor } else { 0.0 },
                DepthClipEnable: true.into(),
                ScissorEnable: raster.scissor.into(),
                // (With several samples per pixel lines are rectangles.)
                MultisampleEnable: several.into(),
                AntialiasedLineEnable: false.into(),
            };
            let mut state = None;
            // SAFETY: a complete description and a valid out-pointer.
            unsafe {
                self.device()
                    .CreateRasterizerState(&desc, Some(&mut state))?;
            }
            make_room(&mut self.rasters);
            self.rasters.insert(key.clone(), some(state)?);
        }
        // SAFETY: a state of this device.
        unsafe { context.RSSetState(&self.rasters[&key]) };
        Ok(())
    }

    fn apply_inputs(&mut self, context: &ID3D11DeviceContext) -> Result<()> {
        let inputs = &self.wanted.inputs;
        let shader = self.shaders.get(&self.wanted.vertex);
        let Some(Code::Vertex(_, code)) = shader.and_then(|s| s.made.as_ref()) else {
            return Ok(());
        };
        let key = key(|w| {
            w.u32(self.wanted.vertex);
            for i in inputs {
                w.u8(i.location).u8(i.format as u8).u32(i.divisor);
            }
        });
        if !self.layouts.contains_key(&key) {
            let elements: Vec<D3D11_INPUT_ELEMENT_DESC> = inputs
                .iter()
                .take(INPUTS)
                .enumerate()
                .map(|(slot, i)| D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: s!("A"),
                    SemanticIndex: u32::from(i.location),
                    Format: d3d_attribute(i.format),
                    InputSlot: slot as u32,
                    AlignedByteOffset: 0,
                    InputSlotClass: if i.divisor == 0 {
                        D3D11_INPUT_PER_VERTEX_DATA
                    } else {
                        D3D11_INPUT_PER_INSTANCE_DATA
                    },
                    InstanceDataStepRate: i.divisor,
                })
                .collect();
            let mut layout = None;
            if !elements.is_empty() {
                // SAFETY: complete descriptions with a name that lives as
                // long as the program; the vertex shader's code.
                unsafe {
                    self.shared
                        .device
                        .CreateInputLayout(&elements, code, Some(&mut layout))?;
                }
            }
            if let Some(layout) = layout {
                make_room(&mut self.layouts);
                self.layouts.insert(key.clone(), layout);
            }
        }
        let mut buffers: [Option<ID3D11Buffer>; INPUTS] = [const { None }; INPUTS];
        let (mut strides, mut offsets) = ([0; INPUTS], [0; INPUTS]);
        for (slot, i) in inputs.iter().take(INPUTS).enumerate() {
            // (Reads beyond the end of a buffer give zeros.)
            if let Some(b) = self.buffers.get(&i.buffer)
                && i.offset < b.size
                && i.stride <= 2048
            {
                buffers[slot] = Some(b.buffer.clone());
                (strides[slot], offsets[slot]) = (i.stride, i.offset);
            }
        }
        // SAFETY: three lists of `INPUTS` entries.
        unsafe {
            context.IASetInputLayout(self.layouts.get(&key));
            context.IASetVertexBuffers(
                0,
                INPUTS as u32,
                Some(buffers.as_ptr()),
                Some(strides.as_ptr()),
                Some(offsets.as_ptr()),
            );
        }
        Ok(())
    }

    fn apply_constants(&mut self, context: &ID3D11DeviceContext, all: bool) -> Result<()> {
        let device = &self.shared.device;
        for ((stages, slot), held) in &mut self.constants {
            if !held.changed && !all {
                continue;
            }
            if std::mem::take(&mut held.changed) {
                let size = (held.data.len() as u32).max(16).next_multiple_of(16);
                if held.room < size || held.room > size * 4 {
                    let room = size.next_power_of_two().min(65_536);
                    let desc = D3D11_BUFFER_DESC {
                        ByteWidth: room,
                        Usage: D3D11_USAGE_DYNAMIC,
                        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                        ..Default::default()
                    };
                    let mut made = None;
                    // SAFETY: a complete description, a valid out-pointer.
                    unsafe { device.CreateBuffer(&desc, None, Some(&mut made))? };
                    (held.buffer, held.room) = (Some(some(made)?), room);
                }
                let buffer = held.buffer.as_ref().ok_or(E_FAIL)?;
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                // SAFETY: the mapped memory is `room` bytes long, at least as
                // long as the data; what is left becomes zero.
                unsafe {
                    context.Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
                    let to = mapped.pData.cast::<u8>();
                    let (len, room) = (held.data.len(), held.room as usize);
                    std::ptr::copy_nonoverlapping(held.data.as_ptr(), to, len);
                    std::ptr::write_bytes(to.add(len), 0, room - len);
                    context.Unmap(buffer, 0);
                }
            }
            let (list, slot) = ([held.buffer.clone()], u32::from(*slot));
            // SAFETY: a buffer of this device, for a slot there is.
            unsafe {
                if stages & 1 != 0 {
                    context.VSSetConstantBuffers(slot, Some(&list));
                }
                if stages & 2 != 0 {
                    context.GSSetConstantBuffers(slot, Some(&list));
                }
                if stages & 4 != 0 {
                    context.PSSetConstantBuffers(slot, Some(&list));
                }
            }
        }
        Ok(())
    }

    fn draw(
        &mut self,
        context: &ID3D11DeviceContext,
        topology: Topology,
        indices: Option<Indices>,
        [first, count, instances]: [u32; 3],
    ) -> Result<()> {
        self.resume(context)?;
        let topology = match topology {
            Topology::Points => D3D_PRIMITIVE_TOPOLOGY_POINTLIST,
            Topology::Lines => D3D_PRIMITIVE_TOPOLOGY_LINELIST,
            Topology::LineStrip => D3D_PRIMITIVE_TOPOLOGY_LINESTRIP,
            Topology::Triangles => D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
            Topology::TriangleStrip => D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
        };
        // SAFETY: plain calls; reads beyond the end of a buffer give zeros.
        unsafe {
            context.IASetPrimitiveTopology(topology);
            match indices {
                Some(i) => {
                    let Some(b) = self.buffers.get(&i.buffer) else {
                        return Ok(());
                    };
                    let (format, size) = if i.wide {
                        (DXGI_FORMAT_R32_UINT, 4)
                    } else {
                        (DXGI_FORMAT_R16_UINT, 2)
                    };
                    let end = u64::from(i.offset) + (u64::from(first) + u64::from(count)) * size;
                    if end > u64::from(b.size) || !u64::from(i.offset).is_multiple_of(size) {
                        return Ok(());
                    }
                    context.IASetIndexBuffer(&b.buffer, format, i.offset);
                    if instances == 1 {
                        context.DrawIndexed(count, first, 0);
                    } else {
                        context.DrawIndexedInstanced(count, instances, first, 0, 0);
                    }
                }
                None if instances == 1 => context.Draw(count, first),
                None => context.DrawInstanced(count, instances, first, 0),
            }
        }
        for (flat, at) in std::mem::take(&mut self.flat) {
            if let Some(image) = self.layer(at).cloned() {
                let [w, h, _] = flat.size();
                let all = [0, 0, i64::from(w), i64::from(h)];
                self.copy_part(context, (&flat, 0), (&image, at.layer), all, [0, 0], false);
            }
        }
        Ok(())
    }

    // --- answers -------------------------------------------------------------

    /// Why one of the shaders cannot be used.
    pub fn check(&self, ids: &[Id]) -> std::result::Result<(), String> {
        for id in ids {
            let shader = self.shaders.get(id).ok_or("an unknown shader")?;
            shader.making.wait()?;
        }
        Ok(())
    }

    /// Samples a query counted; `None`: they are not known yet.
    pub fn count(&self, id: Id, wait: bool) -> Result<Option<u64>> {
        let Some(query) = self.queries.get(&id) else {
            return Ok(Some(0));
        };
        let (mut sum, mut left) = (0, self.limit);
        for part in &query.parts {
            loop {
                let held = lock(&self.shared.context);
                let mut samples = 0u64;
                // SAFETY: an ended query, whose answer is a `u64`. (The
                // method of the crate does not tell "not yet", `S_FALSE`,
                // from an answer.)
                let code = unsafe {
                    let get = Interface::vtable(&held.context).GetData;
                    let to = (&raw mut samples).cast();
                    get(held.context.as_raw(), part.as_raw(), to, 8, 0)
                };
                drop(held);
                code.ok()?;
                if code == S_OK {
                    sum += samples;
                    break;
                }
                if !wait {
                    return Ok(None);
                }
                self.pause(&mut left)?;
            }
        }
        Ok(Some(sum))
    }

    /// Give the card a moment of what is `left`.
    fn pause(&self, left: &mut Duration) -> Result<()> {
        // SAFETY: plain call.
        unsafe { self.device().GetDeviceRemovedReason()? };
        if left.is_zero() {
            self.late.set(true);
            return Err(DXGI_ERROR_DEVICE_HUNG.into());
        }
        let start = Instant::now();
        std::thread::sleep(Duration::from_millis(1));
        // (The computer may have slept, too.)
        *left = left.saturating_sub(start.elapsed().min(Duration::from_millis(50)));
        Ok(())
    }

    /// The size of an image's picture, if it can be shown.
    pub fn picture(&self, id: Id) -> Option<(u32, u32)> {
        let image = self.image(id)?;
        let flat = image.memory.picture.samples == 1
            && image.memory.picture.format.scalar() == 0
            && !image.memory.picture.format.is_depth()
            && image.memory.picture.shape == Shape::Flat;
        let [w, h, _] = image.size();
        flat.then_some((w, h))
    }

    /// The page's picture as it shows it: premultiplied RGBA rows, top row
    /// first. `way`: 0 without alpha, 1 premultiplied, 2 not.
    pub fn show(&mut self, id: Id, way: u32, out: &mut [u8]) -> Result<()> {
        let (Some((w, h)), Some(image)) = (self.picture(id), self.image(id).cloned()) else {
            return Err(E_INVALIDARG.into());
        };
        if out.len() != w as usize * h as usize * 4 {
            return Err(E_INVALIDARG.into());
        }
        let known = self.shown.as_ref();
        if known.is_none_or(|(_, staging)| staging.size != (w, h)) {
            self.shown = None;
            let picture = Picture {
                format: Format::Rgba8,
                shape: Shape::Flat,
                size: [w, h, 1],
                samples: 1,
                opaque: false,
            };
            let memory = Memory::new(self.device(), picture, 1)?;
            let staging = Staging::new(self.device(), Format::Rgba8, (w, h))?;
            self.shown = Some((memory, staging));
        }
        let Some((memory, staging)) = self.shown.take() else {
            return Err(E_FAIL.into());
        };
        let shared = self.shared.clone();
        {
            let held = self.enter(&shared);
            let look = image
                .memory
                .look(self.device(), image.level, 1, Look::Layers(true))?;
            let target = memory.target(self.device(), 0, 0)?;
            let mut values = [0; 12];
            values[..2].copy_from_slice(&[h, way]);
            self.pass(
                &held.context,
                &Pass {
                    own: Own::Show,
                    color: Some(&target),
                    depth: None,
                    source: Some(&look),
                    size: (w, h),
                    rect: [0, 0, w as i32, h as i32],
                    mask: 15,
                    z: None,
                    stencil: None,
                    values,
                },
            )?;
            // SAFETY: two textures of one size and format.
            unsafe {
                held.context
                    .CopyResource(&staging.texture, &memory.resource);
                held.context.Flush();
            }
        }
        self.fetch(&staging, out)?;
        self.shown = Some((memory, staging));
        Ok(())
    }

    /// The context for something that is no batch of commands.
    fn enter<'a>(
        &mut self,
        shared: &'a Device,
    ) -> std::sync::MutexGuard<'a, super::device::Context> {
        let mut held = lock(&shared.context);
        if held.page != self.id {
            held.page = self.id;
            self.changed = part::ALL;
        }
        held
    }

    /// The rows of `staging`, once the card is done.
    fn fetch(&self, staging: &Staging, out: &mut [u8]) -> Result<()> {
        let row = staging.size.0 as usize * staging.format.bytes();
        let mut left = self.limit;
        loop {
            let held = lock(&self.shared.context);
            let done = staging.rows(&held.context, D3D11_MAP_READ, false, |y, from| {
                out[y * row..][..row].copy_from_slice(from);
            })?;
            drop(held);
            if done {
                return Ok(());
            }
            self.pause(&mut left)?;
        }
    }

    /// The format of an image that can be read, and its size.
    pub fn readable(&self, at: Layer) -> Option<(Format, [u32; 2])> {
        let image = self.layer(at)?;
        let picture = image.memory.picture;
        let [w, h, _] = image.size();
        (picture.samples == 1).then_some((picture.format, [w, h]))
    }

    /// Texels of a layer as they are, tightly packed (of depths only the
    /// whole layer).
    pub fn read(&mut self, from: Layer, [x, y, w, h]: [u32; 4], out: &mut [u8]) -> Result<()> {
        let (Some((format, size)), Some(image)) = (self.readable(from), self.layer(from).cloned())
        else {
            return Err(E_INVALIDARG.into());
        };
        let whole = [x, y, w, h] == [0, 0, size[0], size[1]];
        let fits = inside([x, y, 0], [w, h, 1], [size[0], size[1], 1])
            && (whole || !format.is_depth())
            && out.len() == w as usize * h as usize * format.bytes();
        if !fits {
            return Err(E_INVALIDARG.into());
        }
        let known = self.reading.take();
        let staging = match known.filter(|s| s.format == format && s.size == (w, h)) {
            Some(staging) => staging,
            None => Staging::new(self.device(), format, (w, h))?,
        };
        let shared = self.shared.clone();
        {
            let held = self.enter(&shared);
            let volume = image.memory.picture.shape == Shape::Volume;
            let z = if volume { from.layer } else { 0 };
            let part = region([x, y, z], [w, h, 1]);
            let index = image.memory.part(image.level, from.layer);
            // SAFETY: inside the image; formats of one kind.
            unsafe {
                held.context.CopySubresourceRegion(
                    &staging.texture,
                    0,
                    0,
                    0,
                    0,
                    &image.memory.resource,
                    index,
                    (!format.is_depth()).then_some(&raw const part),
                );
                held.context.Flush();
            }
        }
        self.fetch(&staging, out)?;
        self.reading = Some(staging);
        Ok(())
    }

    /// Samples the card has for a format of at most 8.
    pub fn samples(&self, format: Format) -> u32 {
        samples(self.device(), format, 8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Draws that keep the card busy for longer than a page may wait end its
    /// context, as its fault.
    #[test]
    fn a_draw_has_a_time_limit() {
        const VERTEX: &str = "\
float4 main(uint i : SV_VertexID) : SV_Position {
return float4(i == 1u ? 3.0f : -1.0f, i == 2u ? 3.0f : -1.0f, 0, 1); }";
        const PIXEL: &str = "\
float4 main(float4 p : SV_Position) : SV_Target {
float v = p.x; [loop] for (uint i = 0u; i < 20000u; i++) v = frac(v * 1.7f + p.y);
return v; }";
        let mut page = Page::open(true).expect("Windows' own rasterizer");
        page.limit = Duration::ZERO;
        let target = Layer { image: 1, layer: 0 };
        let shader = |id, stage, code| Command::Shader {
            id,
            stage,
            code,
            again: "",
        };
        let commands = [
            Command::Images {
                ids: vec![1],
                picture: Picture {
                    format: Format::Rgba8,
                    shape: Shape::Flat,
                    size: [256, 256, 1],
                    samples: 1,
                    opaque: false,
                },
            },
            shader(2, Stage::Vertex, VERTEX),
            shader(3, Stage::Pixel, PIXEL),
            Command::Shaders {
                vertex: 2,
                geometry: None,
                pixel: 3,
            },
            Command::Targets {
                colors: vec![Some(target)],
                depth: None,
            },
            Command::Viewport {
                rect: [0, 0, 256, 256],
                depth: [0.0, 1.0],
            },
            Command::Draw {
                topology: Topology::Triangles,
                indices: None,
                first: 0,
                count: 3,
                instances: 1,
            },
        ];
        let mut w = Writer::new();
        commands.iter().for_each(|c| c.write(&mut w));
        page.run(&w.finish()).unwrap();
        assert_eq!(page.lost(), None);
        assert!(page.read(target, [0, 0, 1, 1], &mut [0; 4]).is_err());
        assert_eq!(page.lost(), Some(true));
    }
}
