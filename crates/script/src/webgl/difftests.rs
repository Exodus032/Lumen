//! Differential tests: every scene is drawn by the production rasterizer
//! and by the scalar reference renderer ([`super::reference`]) and the
//! resulting colour, depth and stencil planes are compared. The ignored
//! `bench_scenes` test is the micro-benchmark over the same harness:
//!
//! `cargo test -p lumen-script --release --lib webgl::difftests::bench -- --ignored --nocapture`

use std::sync::Arc;
use std::time::Instant;

use super::card::{self, Gpu, Place};
use super::lanes::from_i32;
use super::raster::{self, ColorTarget, DrawCall, DrawRequest, DrawResult, TargetData, Targets};
use super::reference;
use super::state::{
    Attachment, AttribPointer, Buffer, ContextOptions, Framebuffer, GlContext, GlState, Program,
    SamplerSpec, TEXTURE_UNITS, Texture, VertexArray, compile_shader, g, link_program,
};
use super::tabs::{Room, Tab};
use super::tex::{self, Dim, Image, Texels, e};
use super::vm::Stage;

type DrawFn = fn(&DrawRequest<'_>, &mut Targets<'_>, &DrawCall) -> DrawResult;

const NEW: DrawFn = raster::draw;
const OLD: DrawFn = reference::raster::draw;

/// One draw with everything it reads.
struct Scene {
    program: Program,
    buffers: super::state::IdMap<Buffer>,
    state: GlState,
    vao: VertexArray,
    specs: Vec<Option<SamplerSpec>>,
    call: DrawCall,
}

#[derive(Clone)]
struct Frame {
    w: u32,
    h: u32,
    /// Colour attachments.
    colors: Vec<Image>,
    depth: Vec<f32>,
    stencil: Vec<u8>,
}

impl Frame {
    fn new(w: u32, h: u32) -> Frame {
        Frame::with_formats(w, h, &[e::RGBA8])
    }

    fn with_formats(w: u32, h: u32, formats: &[u32]) -> Frame {
        Frame {
            w,
            h,
            colors: formats
                .iter()
                .map(|f| Image::new(tex::info(*f).unwrap(), w, h, 1).unwrap())
                .collect(),
            depth: vec![1.0; (w * h) as usize],
            stencil: vec![0; (w * h) as usize],
        }
    }

    fn bytes(&self) -> &[u8] {
        match &self.colors[0].data {
            Texels::U8(b) => b,
            Texels::F32(_) => panic!("float target"),
        }
    }

    fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * self.w + x) * 4) as usize;
        self.bytes()[at..at + 4].try_into().unwrap()
    }
}

fn program(vs: &str, fs: &str) -> Program {
    let mut p = Program::new();
    let (v, log) = compile_shader(vs, Stage::Vertex);
    p.vs = Some(v.unwrap_or_else(|| panic!("vertex shader: {log}\n{vs}")));
    let (f, log) = compile_shader(fs, Stage::Fragment);
    p.fs = Some(f.unwrap_or_else(|| panic!("fragment shader: {log}\n{fs}")));
    link_program(&mut p);
    assert!(p.linked, "{}", p.log);
    p
}

impl Scene {
    /// A draw of `count` vertices without attributes.
    fn new(vs: &str, fs: &str, w: u32, h: u32) -> Scene {
        Scene {
            program: program(vs, fs),
            buffers: Default::default(),
            state: GlState::new([0, 0, w as i32, h as i32]),
            vao: VertexArray::default(),
            specs: (0..TEXTURE_UNITS * 4).map(|_| None).collect(),
            call: DrawCall {
                mode: g::TRIANGLES,
                first: 0,
                count: 0,
                elements: None,
                instances: 1,
                draw_id: 0,
            },
        }
    }

    fn mode(mut self, mode: u32) -> Scene {
        self.call.mode = mode;
        self
    }

    /// Float attribute `name` with `size` components; sets the draw count.
    fn attrib(mut self, name: &str, size: u32, data: &[f32]) -> Scene {
        let loc = self
            .program
            .attributes
            .iter()
            .find(|a| a.name == name)
            .unwrap_or_else(|| panic!("no attribute {name}"))
            .location as usize;
        let id = self.buffers.len() as u32 + 1;
        self.buffers.insert(
            id,
            Buffer::new(
                data.iter().flat_map(|v| v.to_le_bytes()).collect(),
                g::STATIC_DRAW,
                0,
            ),
        );
        self.vao.enabled[loc] = true;
        self.vao.pointers[loc] = Some(AttribPointer {
            buffer: id,
            size,
            ty: e::FLOAT,
            normalized: false,
            integer: false,
            stride: 0,
            offset: 0,
        });
        if self.call.elements.is_none() {
            self.call.count = data.len() as i32 / size as i32;
        }
        self
    }

    fn indices(mut self, list: &[u32]) -> Scene {
        let id = self.buffers.len() as u32 + 1;
        self.buffers.insert(
            id,
            Buffer::new(
                list.iter().flat_map(|v| v.to_le_bytes()).collect(),
                g::STATIC_DRAW,
                1,
            ),
        );
        self.vao.element_buffer = id;
        self.call.elements = Some((e::UNSIGNED_INT, 0));
        self.call.count = list.len() as i32;
        self
    }

    fn uniform(mut self, name: &str, values: &[f32]) -> Scene {
        self.set_uniform(name, values);
        self
    }

    fn set_uniform(&mut self, name: &str, values: &[f32]) {
        let at = self
            .program
            .uniform_location(name)
            .unwrap_or_else(|| panic!("no uniform {name}")) as usize;
        self.program.uniform_values[at..at + values.len()].copy_from_slice(values);
    }

    fn texture(mut self, unit: usize, spec: SamplerSpec) -> Scene {
        let slot = unit * 4 + spec.dim.index();
        self.specs[slot] = Some(spec);
        self
    }

    fn with(mut self, f: impl FnOnce(&mut GlState)) -> Scene {
        f(&mut self.state);
        self
    }

    fn draw(&self, frame: &mut Frame, f: DrawFn) -> DrawResult {
        let samplers: Vec<_> = self
            .specs
            .iter()
            .map(|s| s.as_ref().map(SamplerSpec::view))
            .collect();
        let fs = self.program.fs.as_ref().unwrap();
        let quads =
            fs.derivatives || (fs.implicit_lod && samplers.iter().flatten().any(|s| s.needs_lod()));
        let req = DrawRequest {
            program: &self.program,
            buffers: &self.buffers,
            state: &self.state,
            vao: &self.vao,
            samplers: &samplers,
            scale_x: 1.0,
            scale_y: 1.0,
            restart: true,
            quads,
            tf: None,
        };
        let mut targets = Targets {
            colors: frame
                .colors
                .iter_mut()
                .map(|img| {
                    Some(ColorTarget {
                        format: img.format,
                        data: match &mut img.data {
                            Texels::U8(b) => TargetData::U8(b),
                            Texels::F32(f) => TargetData::F32(f),
                        },
                    })
                })
                .collect(),
            depth: Some(&mut frame.depth),
            stencil: Some(&mut frame.stencil),
            width: frame.w,
            height: frame.h,
            samples: 1,
        };
        f(&req, &mut targets, &self.call)
    }
}

/// Median frame time in milliseconds of `runs` alternating old/new frames.
fn alternate(scenes: &[&Scene], frame: &Frame, runs: usize) -> (f64, f64) {
    let time = |f: DrawFn| {
        let mut target = frame.clone();
        let start = Instant::now();
        for scene in scenes {
            scene.draw(&mut target, f);
        }
        start.elapsed().as_secs_f64() * 1e3
    };
    let (mut old, mut new) = (Vec::new(), Vec::new());
    for _ in 0..runs {
        old.push(time(OLD));
        new.push(time(NEW));
    }
    let median = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    (median(&mut old), median(&mut new))
}

const FULLSCREEN_VS: &str = "attribute vec2 p; varying vec2 uv; \
    void main() { uv = p * 0.5 + 0.5; gl_Position = vec4(p, 0.0, 1.0); }";
/// One triangle covering the viewport.
const FULLSCREEN: [f32; 6] = [-1.0, -1.0, 3.0, -1.0, -1.0, 3.0];

fn fullscreen(fs: &str, w: u32, h: u32) -> Scene {
    Scene::new(FULLSCREEN_VS, fs, w, h).attrib("p", 2, &FULLSCREEN)
}

/// Column-major perspective × translation(0, 0, -dist) × rotation.
fn camera(aspect: f32, dist: f32, yaw: f32, pitch: f32) -> ([f32; 16], [f32; 16]) {
    let f = 1.0 / (0.4f32).tan();
    let (near, far) = (0.1, 50.0);
    let proj = [
        f / aspect,
        0.0,
        0.0,
        0.0,
        0.0,
        f,
        0.0,
        0.0,
        0.0,
        0.0,
        (far + near) / (near - far),
        -1.0,
        0.0,
        0.0,
        2.0 * far * near / (near - far),
        0.0,
    ];
    let (sy, cy) = yaw.sin_cos();
    let (sp, cp) = pitch.sin_cos();
    // Rx(pitch) · Ry(yaw), then translate.
    let view = [
        cy,
        sp * sy,
        -cp * sy,
        0.0,
        0.0,
        cp,
        sp,
        0.0,
        sy,
        -sp * cy,
        cp * cy,
        0.0,
        0.0,
        0.0,
        -dist,
        1.0,
    ];
    (proj, view)
}

/// Unit sphere: positions (= normals), uvs and triangle indices.
fn sphere(cols: u32, rows: u32) -> (Vec<f32>, Vec<f32>, Vec<u32>) {
    let (mut pos, mut uv, mut index) = (Vec::new(), Vec::new(), Vec::new());
    for r in 0..=rows {
        for c in 0..=cols {
            let (u, v) = (c as f32 / cols as f32, r as f32 / rows as f32);
            let (theta, phi) = (u * std::f32::consts::TAU, v * std::f32::consts::PI);
            pos.extend([-theta.cos() * phi.sin(), phi.cos(), theta.sin() * phi.sin()]);
            uv.extend([u * 4.0, v * 2.0]);
        }
    }
    let at = |c: u32, r: u32| r * (cols + 1) + c;
    for r in 0..rows {
        for c in 0..cols {
            index.extend([at(c, r), at(c, r + 1), at(c + 1, r)]);
            index.extend([at(c + 1, r), at(c, r + 1), at(c + 1, r + 1)]);
        }
    }
    (pos, uv, index)
}

/// A mipmapped, repeating RGBA8 pattern.
fn pattern_texture(size: u32, min_filter: u32, mag_filter: u32) -> SamplerSpec {
    let mut img = Image::new(tex::info(e::RGBA8).unwrap(), size, size, 1).unwrap();
    if let Texels::U8(b) = &mut img.data {
        for y in 0..size {
            for x in 0..size {
                let i = ((y * size + x) * 4) as usize;
                let check = ((x >> 3) + (y >> 3)) & 1;
                b[i] = if check == 1 { 230 } else { 40 };
                b[i + 1] = (x * 255 / size) as u8;
                b[i + 2] = (y * 255 / size) as u8;
                b[i + 3] = 128 + (x ^ y) as u8 % 128;
            }
        }
    }
    let mut levels = vec![Arc::new(img)];
    tex::generate_mipmaps(&mut levels, 0, false, 16);
    SamplerSpec {
        levels,
        dim: Dim::D2,
        min_filter,
        mag_filter,
        wrap: [e::REPEAT; 3],
        min_lod: -1000.0,
        max_lod: 1000.0,
        max_anisotropy: 1.0,
        compare: None,
    }
}

/// Value noise fbm with loops, user functions and transcendental calls.
const NOISE_FS: &str = "precision highp float; varying vec2 uv; uniform float time; \
    float hash(vec2 p) { return fract(sin(dot(p, vec2(12.9898, 78.233))) * 43758.5453); } \
    float noise(vec2 p) { vec2 i = floor(p); vec2 f = fract(p); vec2 u = f * f * (3.0 - 2.0 * f); \
      return mix(mix(hash(i), hash(i + vec2(1.0, 0.0)), u.x), \
                 mix(hash(i + vec2(0.0, 1.0)), hash(i + vec2(1.0, 1.0)), u.x), u.y); } \
    float fbm(vec2 p) { float v = 0.0; float a = 0.5; \
      for (int i = 0; i < 4; i++) { v += a * noise(p); p = p * 2.0 + vec2(1.7, 9.2); a *= 0.5; } return v; } \
    void main() { vec2 p = uv * 6.0; float q = fbm(p + time); float r = fbm(p + q * 2.0); \
      vec3 c = mix(vec3(0.1, 0.3, 0.6), vec3(0.9, 0.7, 0.3), clamp(r * r * 2.0, 0.0, 1.0)); \
      c = pow(c + 0.05 * sin(vec3(p, q) * 3.0), vec3(1.0 / 2.2)); gl_FragColor = vec4(c, 1.0); }";

const LIT_VS: &str = "#version 300 es\n\
    in vec3 position; in vec2 texcoord; uniform mat4 proj; uniform mat4 view; \
    out vec3 vNormal; out vec3 vView; out vec2 vUv; \
    void main() { vec4 p = view * vec4(position, 1.0); vNormal = mat3(view) * position; \
      vView = -p.xyz; vUv = texcoord; gl_Position = proj * p; }";

/// A metallic-roughness material: two lights, a mipmapped albedo map and
/// derivative-based normal perturbation.
const LIT_FS: &str = "#version 300 es\n\
    precision highp float; precision highp int; \
    in vec3 vNormal; in vec3 vView; in vec2 vUv; out vec4 color; \
    uniform sampler2D map; uniform vec3 baseColor; uniform float roughness; uniform float metalness; \
    struct Light { vec3 direction; vec3 color; }; uniform Light lights[2]; uniform vec3 ambient; \
    const float PI = 3.141592653589793; \
    float pow2(float x) { return x * x; } \
    vec3 fresnel(vec3 f0, float dotVH) { float f = exp2((-5.55473 * dotVH - 6.98316) * dotVH); \
      return f0 * (1.0 - f) + f; } \
    float visibility(float a, float nl, float nv) { float a2 = pow2(a); \
      float gv = nl * sqrt(a2 + (1.0 - a2) * pow2(nv)); float gl = nv * sqrt(a2 + (1.0 - a2) * pow2(nl)); \
      return 0.5 / max(gv + gl, 1e-6); } \
    float distribution(float a, float nh) { float a2 = pow2(a); \
      float d = pow2(nh) * (a2 - 1.0) + 1.0; return a2 / (PI * pow2(d)); } \
    vec3 specular(vec3 l, vec3 v, vec3 n, vec3 f0, float a) { vec3 h = normalize(l + v); \
      float nl = clamp(dot(n, l), 0.0, 1.0); float nv = clamp(dot(n, v), 0.0, 1.0); \
      float nh = clamp(dot(n, h), 0.0, 1.0); float vh = clamp(dot(v, h), 0.0, 1.0); \
      return fresnel(f0, vh) * (visibility(a, nl, nv) * distribution(a, nh)); } \
    vec3 bump(vec3 n, vec3 p, float height) { vec3 dx = dFdx(p); vec3 dy = dFdy(p); \
      vec3 r1 = cross(dy, n); vec3 r2 = cross(n, dx); float det = dot(dx, r1); \
      vec3 grad = sign(det) * (dFdx(height) * r1 + dFdy(height) * r2); \
      return normalize(abs(det) * n - grad); } \
    void main() { vec4 texel = texture(map, vUv); vec3 albedo = baseColor * pow(texel.rgb, vec3(2.2)); \
      vec3 n = normalize(vNormal); vec3 v = normalize(vView); \
      n = bump(n, -vView, texel.r * 0.01); \
      float a = max(pow2(roughness), 0.0525); vec3 f0 = mix(vec3(0.04), albedo, metalness); \
      vec3 diffuse = albedo * (1.0 - metalness); vec3 direct = vec3(0.0); vec3 spec = vec3(0.0); \
      for (int i = 0; i < 2; i++) { vec3 l = lights[i].direction; \
        vec3 irradiance = clamp(dot(n, l), 0.0, 1.0) * lights[i].color; \
        direct += irradiance * diffuse / PI; spec += irradiance * specular(l, v, n, f0, a); } \
      vec3 c = direct + spec + ambient * diffuse; \
      if (c.r > 4.0) { c = vec3(1.0); } \
      c = mix(pow(c, vec3(0.41666)) * 1.055 - vec3(0.055), c * 12.92, vec3(lessThanEqual(c, vec3(0.0031308)))); \
      color = vec4(c, 1.0); }";

fn lit_sphere(w: u32, h: u32, cols: u32, rows: u32) -> Scene {
    let (pos, uv, index) = sphere(cols, rows);
    let (proj, view) = camera(w as f32 / h as f32, 2.9, 0.5, 0.4);
    Scene::new(LIT_VS, LIT_FS, w, h)
        .attrib("position", 3, &pos)
        .attrib("texcoord", 2, &uv)
        .indices(&index)
        .uniform("proj", &proj)
        .uniform("view", &view)
        .uniform("baseColor", &[0.9, 0.8, 0.7])
        .uniform("roughness", &[0.45])
        .uniform("metalness", &[0.2])
        .uniform("ambient", &[0.2, 0.22, 0.25])
        .uniform("lights[0].direction", &[0.48, 0.64, 0.6])
        .uniform("lights[0].color", &[3.0, 2.9, 2.7])
        .uniform("lights[1].direction", &[-0.8, 0.0, 0.6])
        .uniform("lights[1].color", &[0.4, 0.6, 1.2])
        .texture(0, pattern_texture(64, e::LINEAR_MIPMAP_LINEAR, e::LINEAR))
        .with(|s| {
            s.depth_test = true;
            s.cull_face = true;
        })
}

/// Sphere tracing with an early exit per fragment.
const MARCH_FS: &str = "precision highp float; varying vec2 uv; uniform float time; \
    float map(vec3 p) { vec3 q = mod(p + 1.0, 2.0) - 1.0; \
      return min(length(q) - 0.55, p.y + 1.2 + 0.1 * sin(p.x * 3.0 + time)); } \
    void main() { vec3 o = vec3(0.3, 0.2, time); vec3 d = normalize(vec3(uv * 2.0 - 1.0, 1.3)); \
      float t = 0.0; float hit = 0.0; \
      for (int i = 0; i < 48; i++) { float s = map(o + d * t); if (s < 0.002) { hit = 1.0; break; } \
        t += s; if (t > 20.0) break; } \
      vec3 p = o + d * t; vec2 e = vec2(0.002, 0.0); \
      vec3 n = normalize(vec3(map(p + e.xyy) - map(p - e.xyy), map(p + e.yxy) - map(p - e.yxy), \
        map(p + e.yyx) - map(p - e.yyx))); \
      vec3 c = hit * (0.2 + 0.8 * max(dot(n, vec3(0.5, 0.7, -0.5)), 0.0)) * exp(-0.15 * t) * vec3(1.0, 0.8, 0.6); \
      gl_FragColor = vec4(c, 1.0); }";

const SPRITE_FS: &str = "precision mediump float; varying vec2 uv; uniform sampler2D map; \
    uniform vec4 tint; void main() { gl_FragColor = texture2D(map, uv * 1.5) * tint; }";

fn sprite(w: u32, h: u32) -> Scene {
    fullscreen(SPRITE_FS, w, h)
        .uniform("tint", &[1.0, 0.8, 0.6, 0.7])
        .texture(0, pattern_texture(256, e::LINEAR, e::LINEAR))
        .with(|s| {
            s.blend = true;
            s.blend_src_rgb = g::SRC_ALPHA;
            s.blend_dst_rgb = g::ONE_MINUS_SRC_ALPHA;
            s.blend_src_alpha = g::ONE;
            s.blend_dst_alpha = g::ONE_MINUS_SRC_ALPHA;
        })
}

/// A map's coastlines: wide lines made of very short segments, drawn
/// through a tile's stencil mask.
fn coastlines(w: u32, h: u32, segments: u32) -> Scene {
    let vs = "#version 300 es\nin vec2 at; in vec2 normal; in float up; uniform mat4 m; uniform float width; \
        uniform vec2 units; out vec2 vWidth; out vec2 vNormal; out float vGamma; \
        void main() { float half_w = width * 0.5 + 0.5; vec2 dist = half_w * normal * up; \
          vec4 e = m * vec4(dist / 32.0, 0.0, 0.0); gl_Position = m * vec4(at + dist / 32.0, 0.0, 1.0) + e * 0.01; \
          vGamma = length(dist) / max(length(e.xy / gl_Position.w * units), 1e-6) * 0.02; \
          vWidth = vec2(half_w, 0.0); vNormal = vec2(0.0, up); }";
    let fs = "#version 300 es\nprecision mediump float; in vec2 vWidth; in vec2 vNormal; in float vGamma; \
        uniform vec4 color; uniform float blur; uniform float opacity; out vec4 o; \
        void main() { float d = length(vNormal) * vWidth.x; float b = (blur + 1.0) * vGamma; \
          float a = clamp(min(d - (vWidth.y - b), vWidth.x - d) / b, 0.0, 1.0); o = color * (a * opacity); }";
    let mut r = Random(5);
    let (mut at, mut normal, mut up, mut index) = (vec![], vec![], vec![], vec![]);
    let (mut p, mut angle) = ([0.5f32, 0.5f32], 0.0f32);
    for i in 0..segments {
        if i % 500 == 0 {
            p = [r.unit() * 1.6 - 0.3, r.unit() * 1.6 - 0.3];
        }
        angle += (r.unit() - 0.5) * 1.5;
        for side in [-1.0, 1.0] {
            at.extend(p);
            normal.extend([-angle.sin(), angle.cos()]);
            up.push(side);
        }
        if i % 500 != 0 {
            let k = 2 * i;
            index.extend([k - 2, k - 1, k, k - 1, k, k + 1]);
        }
        p = [p[0] + angle.cos() * 0.004, p[1] + angle.sin() * 0.004];
    }
    let m = [
        2.0, 0.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -1.0, -1.0, 0.0, 1.0,
    ];
    Scene::new(vs, fs, w, h)
        .attrib("at", 2, &at)
        .attrib("normal", 2, &normal)
        .attrib("up", 1, &up)
        .indices(&index)
        .uniform("m", &m)
        .uniform("width", &[1.0])
        .uniform("units", &[w as f32, h as f32])
        .uniform("color", &[0.3, 0.5, 0.7, 1.0])
        .uniform("opacity", &[1.0])
        .with(|s| {
            s.stencil_test = true;
            for face in &mut s.stencil {
                face.func = g::EQUAL;
            }
            s.depth_test = true;
            s.depth_func = g::LEQUAL;
            s.depth_mask = false;
            s.blend = true;
            s.blend_src_rgb = g::ONE;
            s.blend_dst_rgb = g::ONE_MINUS_SRC_ALPHA;
            s.blend_src_alpha = g::ONE;
            s.blend_dst_alpha = g::ONE_MINUS_SRC_ALPHA;
        })
}

/// three.js' own MeshStandardMaterial shaders when a dump of them exists
/// (`LUMEN_GLSL_DUMP` = directory with `std_vs.glsl`/`std_fs.glsl`).
fn three_standard(w: u32, h: u32) -> Option<Scene> {
    let dir = std::path::PathBuf::from(std::env::var_os("LUMEN_GLSL_DUMP")?);
    let vs = std::fs::read_to_string(dir.join("std_vs.glsl")).ok()?;
    let fs = std::fs::read_to_string(dir.join("std_fs.glsl")).ok()?;
    let (pos, uv, index) = sphere(24, 16);
    let (proj, view) = camera(w as f32 / h as f32, 2.9, 0.5, 0.4);
    let identity: [f32; 9] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
    let normal = [
        view[0], view[1], view[2], view[4], view[5], view[6], view[8], view[9], view[10],
    ];
    let mut scene = Scene::new(&vs, &fs, w, h)
        .attrib("position", 3, &pos)
        .attrib("normal", 3, &pos)
        .attrib("uv", 2, &uv)
        .indices(&index)
        .texture(0, pattern_texture(64, e::LINEAR_MIPMAP_LINEAR, e::LINEAR))
        .with(|s| {
            s.depth_test = true;
            s.cull_face = true;
        });
    for (name, values) in [
        ("projectionMatrix", &proj[..]),
        ("modelViewMatrix", &view[..]),
        ("viewMatrix", &view[..]),
        ("normalMatrix", &normal[..]),
        ("mapTransform", &identity[..]),
        ("diffuse", &[0.9, 0.8, 0.7]),
        ("opacity", &[1.0]),
        ("roughness", &[0.45]),
        ("metalness", &[0.1]),
        ("ambientLightColor", &[0.35, 0.35, 0.35]),
        ("directionalLights[0].direction", &[0.48, 0.64, 0.6]),
        ("directionalLights[0].color", &[2.2, 2.2, 2.2]),
        ("toneMappingExposure", &[1.0]),
    ] {
        if scene.program.uniform_location(name).is_some() {
            scene.set_uniform(name, values);
        }
    }
    Some(scene)
}

/// Draws dumped from MapLibre's world map, when there are some
/// (`LUMEN_MAP_DUMP` = directory with one directory per draw: `vs.glsl`,
/// `fs.glsl`, 16-bit `indices.bin`, the attribute buffers and `desc.txt`,
/// whose lines are a uniform, attribute, constant attribute or the
/// stencil/depth state).
fn map_draws(w: u32, h: u32) -> Vec<Scene> {
    let Some(dir) = std::env::var_os("LUMEN_MAP_DUMP") else {
        return Vec::new();
    };
    let dir = std::path::PathBuf::from(dir);
    let dirs = (0..).map(|i| dir.join(i.to_string()));
    dirs.take_while(|d| d.exists())
        .map(|dir| {
            let text = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
            let bytes = |name: &str| std::fs::read(dir.join(name)).unwrap();
            let mut s = Scene::new(&text("vs.glsl"), &text("fs.glsl"), w, h)
                .texture(0, pattern_texture(64, e::LINEAR, e::LINEAR));
            let data = bytes("indices.bin");
            s.call.count = data.len() as i32 / 2;
            s.call.elements = Some((e::UNSIGNED_SHORT, 0));
            s.vao.element_buffer = 100;
            let buffer = |data, kind| Buffer::new(data, g::STATIC_DRAW, kind);
            s.buffers.insert(100, buffer(data, 1));
            for line in text("desc.txt").lines() {
                let mut words = line.split(' ');
                let (what, rest) = (words.next().unwrap(), words.collect::<Vec<_>>());
                let n = |i: usize| rest[i].parse::<f32>().unwrap();
                let u = |i: usize| n(i) as u32;
                let location = |s: &Scene| {
                    let found = s.program.attributes.iter().find(|a| a.name == rest[0]);
                    found.unwrap().location as usize
                };
                match what {
                    "u" if u(1) == 35678 => {}
                    "u" => {
                        let values: Vec<f32> = (2..rest.len()).map(n).collect();
                        s.set_uniform(rest[0], &values);
                    }
                    "a" => {
                        let (at, id) = (location(&s), s.buffers.len() as u32);
                        s.buffers.insert(id, buffer(bytes(rest[6]), 0));
                        s.vao.enabled[at] = true;
                        s.vao.pointers[at] = Some(AttribPointer {
                            buffer: id,
                            size: u(1),
                            ty: u(2),
                            normalized: u(3) != 0,
                            integer: false,
                            stride: u(4) as i32,
                            offset: i64::from(u(5)),
                        });
                    }
                    "c" => {
                        let at = location(&s);
                        s.state.attrib_values[at] = [n(1), n(2), n(3), n(4)];
                    }
                    _ => {
                        s.state.stencil_test = true;
                        for face in &mut s.state.stencil {
                            face.func = u(0);
                            face.reference = 1;
                            (face.fail, face.zfail, face.zpass) = (u(3), u(4), u(5));
                        }
                        s.state.depth_test = true;
                        s.state.depth_func = u(6);
                        s.state.depth_mask = u(7) != 0;
                        s.state.depth_range = [n(8); 2];
                    }
                }
            }
            s.with(|s| {
                s.blend = true;
                (s.blend_src_rgb, s.blend_dst_rgb) = (g::ONE, g::ONE_MINUS_SRC_ALPHA);
                (s.blend_src_alpha, s.blend_dst_alpha) = (g::ONE, g::ONE_MINUS_SRC_ALPHA);
            })
        })
        .collect()
}

#[test]
#[ignore = "micro-benchmark"]
fn bench_scenes() {
    let runs = std::env::var("RUNS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);
    let only = std::env::var("SCENE").unwrap_or_default();
    let mut table: Vec<(&str, Vec<Scene>, u32, u32)> = vec![
        (
            "noise fullscreen 160x120",
            vec![fullscreen(NOISE_FS, 160, 120).uniform("time", &[0.3])],
            160,
            120,
        ),
        (
            "lit textured sphere 160x120",
            vec![lit_sphere(160, 120, 24, 16)],
            160,
            120,
        ),
        (
            "ray march 160x120",
            vec![fullscreen(MARCH_FS, 160, 120).uniform("time", &[0.3])],
            160,
            120,
        ),
        (
            "blended sprite x4 256x256",
            (0..4).map(|_| sprite(256, 256)).collect(),
            256,
            256,
        ),
        (
            "dense mesh (18k tris) 160x120",
            vec![lit_sphere(160, 120, 120, 76)],
            160,
            120,
        ),
        (
            "small draws x64 (16x16 px)",
            (0..64)
                .map(|i| {
                    lit_sphere(16, 16, 8, 6).with(|s| s.viewport = [i % 8 * 16, i / 8 * 16, 16, 16])
                })
                .collect(),
            128,
            128,
        ),
    ];
    table.push((
        "map lines (60k tris) 480x320",
        vec![coastlines(480, 320, 30_000)],
        480,
        320,
    ));
    if let Some(scene) = three_standard(160, 120) {
        table.push((
            "three.js MeshStandardMaterial 160x120",
            vec![scene],
            160,
            120,
        ));
    }
    for (name, scene) in [
        "map line",
        "map line 2",
        "map line 3",
        "map fill",
        "map outline",
    ]
    .into_iter()
    .zip(map_draws(490, 327))
    {
        table.push((name, vec![scene], 490, 327));
    }
    for threads in [1, usize::MAX] {
        raster::THREADS.store(threads, std::sync::atomic::Ordering::Relaxed);
        println!(
            "{:<42} {:>10} {:>10} {:>8} {:>16}",
            if threads == 1 {
                "one thread"
            } else {
                "all threads"
            },
            "old ms",
            "new ms",
            "ratio",
            "new ns/fragment"
        );
        for (name, scenes, w, h) in table.iter().filter(|t| t.0.contains(&only)) {
            let scenes: Vec<&Scene> = scenes.iter().collect();
            let mut frame = Frame::new(*w, *h);
            if name.starts_with("map ") && *h == 327 {
                // (Within the tile's mask.)
                frame.stencil.fill(1);
            }
            let (old, new) = alternate(&scenes, &frame, runs);
            let mut target = frame.clone();
            let draws = scenes.iter().map(|s| s.draw(&mut target, NEW).samples);
            let samples: u64 = draws.sum();
            println!(
                "{name:<42} {old:>10.3} {new:>10.3} {:>7.1}x {:>16.1}",
                old / new,
                new * 1e6 / samples as f64
            );
        }
    }
}

#[test]
fn window_y_grows_with_dfdy() {
    let scene = fullscreen(
        "#extension GL_OES_standard_derivatives : enable\nprecision highp float; varying vec2 uv; \
         void main() { gl_FragColor = vec4(dFdx(gl_FragCoord.x), dFdy(gl_FragCoord.y), 0.0, 1.0); }",
        8,
        8,
    );
    for (name, draw) in [("new", NEW), ("old", OLD)] {
        let mut frame = Frame::new(8, 8);
        scene.draw(&mut frame, draw);
        assert_eq!(frame.pixel(3, 3), [255, 255, 0, 255], "{name}");
    }
}

// --- old renderer = new renderer --------------------------------------------

/// Largest difference of the planes the two renderers produce.
fn difference(scenes: &[&Scene], frame: &Frame) -> (f32, String) {
    let (mut old, mut new) = (frame.clone(), frame.clone());
    for (i, scene) in scenes.iter().enumerate() {
        let a = scene.draw(&mut old, OLD);
        let b = scene.draw(&mut new, NEW);
        assert_eq!(a.samples, b.samples, "samples of draw {i}");
        assert!(a.samples > 0, "draw {i} covers nothing");
    }
    let mut worst = (0.0f32, String::new());
    let mut check = |plane: &str, i: usize, a: f32, b: f32| {
        let d = if a == b || a.is_nan() && b.is_nan() {
            0.0
        } else {
            let d = (a - b).abs();
            if d.is_nan() { f32::INFINITY } else { d }
        };
        if d > worst.0 {
            let (x, y) = (i as u32 % frame.w, i as u32 / frame.w);
            worst = (d, format!("{plane} at ({x}, {y}): old {a}, new {b}"));
        }
    };
    for (c, (a, b)) in old.colors.iter().zip(&new.colors).enumerate() {
        let n = a.format.channels as usize;
        match (&a.data, &b.data) {
            (Texels::U8(a), Texels::U8(b)) => {
                for (i, (a, b)) in a.iter().zip(b).enumerate() {
                    check(
                        &format!("colour {c}.{}", i % n),
                        i / n,
                        f32::from(*a),
                        f32::from(*b),
                    );
                }
            }
            (Texels::F32(x), Texels::F32(y)) if a.format.is_integer() => {
                for (i, (a, b)) in x.iter().zip(y).enumerate() {
                    if a.to_bits() != b.to_bits() {
                        let (a, b) = (a.to_bits() as f32, b.to_bits() as f32);
                        check(&format!("integer colour {c}.{}", i % n), i / n, a, b - 1.0);
                    }
                }
            }
            (Texels::F32(a), Texels::F32(b)) => {
                for (i, (a, b)) in a.iter().zip(b).enumerate() {
                    check(&format!("colour {c}.{}", i % n), i / n, *a, *b);
                }
            }
            _ => unreachable!(),
        }
    }
    for (i, (a, b)) in old.depth.iter().zip(&new.depth).enumerate() {
        check("depth", i, *a, *b);
    }
    for (i, (a, b)) in old.stencil.iter().zip(&new.stencil).enumerate() {
        check("stencil", i, f32::from(*a), f32::from(*b));
    }
    worst
}

#[track_caller]
fn assert_same(scenes: &[&Scene], frame: &Frame) {
    assert_same_here(scenes, frame);
    assert_alike(scenes, frame);
}

/// The same without the graphics card, where OpenGL leaves the result open.
#[track_caller]
fn assert_same_here(scenes: &[&Scene], frame: &Frame) {
    let (worst, at) = difference(scenes, frame);
    assert!(worst == 0.0, "{at}");
}

// --- software = graphics card -----------------------------------------------

/// The scenes drawn by Direct3D (`LUMEN_TEST_CARD=1`: on the graphics card
/// instead of Windows' own rasterizer).
fn on_card(scenes: &[&Scene], frame: &Frame) -> Frame {
    let software = std::env::var_os("LUMEN_TEST_CARD").is_none();
    let gpu = Gpu::open(software, || {}).expect("Direct3D");
    let (share, _) = Arc::<Tab>::default().join(|| {});
    let options = ContextOptions {
        webgl2: true,
        alpha: true,
        depth: false,
        stencil: false,
        antialias: false,
        premultiplied_alpha: true,
        preserve: true,
    };
    let canvas = Arc::new(lumen_common::fakes::NoCanvas);
    let berth = Box::new(move || Some(gpu));
    let mut ctx = GlContext::new(share, canvas, 0, 1, 1, &options, Some(berth));
    assert!(ctx.gpu.is_none() && ctx.board() && ctx.gpu.is_some());
    ctx.extensions.insert("EXT_color_buffer_float".to_string());
    let upload = |ctx: &GlContext, dim: Dim, levels: &[Arc<Image>]| -> Texture {
        let sizes: Vec<_> = levels.iter().map(|l| [l.w, l.h, l.d]).collect();
        let place = Place::of(ctx, Some(dim));
        let mut room = Room::new(&ctx.share, 0);
        let made = place
            .levels(&mut room, levels[0].format, &sizes, 1)
            .unwrap();
        let mut texture = Texture::new();
        for (i, (mut to, from)) in made.into_iter().zip(levels).enumerate() {
            let all = [0, 0, 0, to.w, to.h, to.d];
            assert!(card::write(&mut to, all, |to, _| {
                *to = (**from).clone();
                true
            }));
            texture.set_level(i as u32, to);
        }
        texture
    };
    let mut target = Framebuffer::new();
    for (i, image) in frame.colors.iter().enumerate() {
        let id = 1000 + i as u32;
        let mut t = upload(&ctx, Dim::D2, &[Arc::new(image.clone())]);
        t.target = g::TEXTURE_2D;
        ctx.textures.insert(id, t);
        target.colors[i] = Some(Attachment::Texture {
            id,
            level: 0,
            layer: 0,
        });
        target.draw_buffers[i] = g::COLOR_ATTACHMENT0 + i as u32;
    }
    let format = tex::info(e::DEPTH32F_STENCIL8).unwrap();
    let mut depth = Image::new(format, frame.w, frame.h, 1).unwrap();
    depth.data = Texels::F32(frame.depth.clone());
    depth.stencil = frame.stencil.clone();
    let t = upload(&ctx, Dim::D2, &[Arc::new(depth)]);
    ctx.textures.insert(999, t);
    let attachment = Attachment::Texture {
        id: 999,
        level: 0,
        layer: 0,
    };
    (target.depth, target.stencil) = (Some(attachment), Some(attachment));
    ctx.framebuffers.insert(1, target);
    for (n, scene) in scenes.iter().enumerate() {
        let n = n as u32 + 1;
        let mut program = Program::new();
        program.vs = scene.program.vs.clone();
        program.fs = scene.program.fs.clone();
        link_program(&mut program);
        program.uniform_values = scene.program.uniform_values.clone();
        ctx.programs.insert(n, program);
        ctx.state = scene.state.clone();
        ctx.state.program = n;
        ctx.state.draw_framebuffer = 1;
        for (slot, spec) in scene.specs.iter().enumerate() {
            let Some(spec) = spec else { continue };
            let mut t = upload(&ctx, spec.dim, &spec.levels);
            t.min_filter = spec.min_filter;
            t.mag_filter = spec.mag_filter;
            t.wrap = spec.wrap;
            (t.min_lod, t.max_lod) = (spec.min_lod, spec.max_lod);
            t.max_anisotropy = spec.max_anisotropy;
            if let Some(func) = spec.compare {
                t.compare_mode = g::COMPARE_REF_TO_TEXTURE;
                t.compare_func = func;
            }
            let id = 10 + slot as u32;
            ctx.textures.insert(id, t);
            ctx.state.texture_bindings[slot / 4][slot % 4] = id;
        }
        ctx.vaos.insert(0, scene.vao.clone());
        ctx.buffers = scene
            .buffers
            .iter()
            .map(|(id, b)| (*id, Buffer::new(b.data.clone(), b.usage, b.kind)))
            .collect();
        super::api::draw(&mut ctx, scene.call.clone());
        assert_eq!(ctx.error, 0, "draw {n}");
        assert!(ctx.gpu.is_some(), "draw {n} left the card: {:?}", ctx.left);
    }
    let mut out = frame.clone();
    let gpu = ctx.gpu.as_ref().unwrap();
    let read = |id: u32| {
        let image = ctx.textures[&id].level(0).unwrap();
        card::read(gpu, image, 0, [0, 0, frame.w, frame.h])
            .unwrap_or_else(|| panic!("the card is gone: {:?}", gpu.card.loss()))
    };
    for (i, image) in out.colors.iter_mut().enumerate() {
        *image = read(1000 + i as u32);
    }
    let depth = read(999);
    if let Texels::F32(d) = depth.data {
        out.depth = d;
    }
    out.stencil = depth.stencil;
    out
}

/// The part of the pixels that differ visibly between the two, and one of
/// them.
fn unlike(a: &Frame, b: &Frame) -> (f32, String) {
    let pixels = (a.w * a.h) as usize;
    let mut bad = vec![false; pixels];
    let mut first = String::new();
    let mut note = |plane: &str, at: usize, x: f32, y: f32| {
        if !std::mem::replace(&mut bad[at], true) && first.len() < 300 {
            let (px, py) = (at as u32 % a.w, at as u32 / a.w);
            first += &format!("{plane} at ({px}, {py}): here {x}, there {y}; ");
        }
    };
    for (c, (x, y)) in a.colors.iter().zip(&b.colors).enumerate() {
        let n = x.format.channels as usize;
        let name = |i: usize| format!("colour {c}.{}", i % n);
        match (&x.data, &y.data) {
            (Texels::U8(x), Texels::U8(y)) => {
                for (i, (x, y)) in x.iter().zip(y).enumerate() {
                    if x.abs_diff(*y) > 3 {
                        note(&name(i), i / n, f32::from(*x), f32::from(*y));
                    }
                }
            }
            (Texels::F32(v), Texels::F32(w)) => {
                for (i, (v, w)) in v.iter().zip(w).enumerate() {
                    let same = if x.format.is_integer() {
                        v.to_bits() == w.to_bits()
                    } else {
                        v == w || (v - w).abs() <= 0.004 * v.abs().max(1.0) || v.is_nan()
                    };
                    if !same {
                        note(&name(i), i / n, *v, *w);
                    }
                }
            }
            _ => unreachable!(),
        }
    }
    for (i, (x, y)) in a.depth.iter().zip(&b.depth).enumerate() {
        if (x - y).abs() > 1e-4 {
            note("depth", i, *x, *y);
        }
    }
    for (i, (x, y)) in a.stencil.iter().zip(&b.stencil).enumerate() {
        if x != y {
            note("stencil", i, f32::from(*x), f32::from(*y));
        }
    }
    let count = bad.iter().filter(|b| **b).count();
    (count as f32 / pixels as f32, first)
}

/// The card's picture is the software's, but for edges.
#[track_caller]
fn assert_alike(scenes: &[&Scene], frame: &Frame) {
    let mut here = frame.clone();
    for scene in scenes {
        scene.draw(&mut here, NEW);
    }
    let there = on_card(scenes, frame);
    let (part, at) = unlike(&here, &there);
    if std::env::var_os("LUMEN_TEST_REPORT").is_some() {
        let caller = std::panic::Location::caller();
        let format = frame.colors[0].format.internal;
        println!(
            "{part:.4} {}:{} {format:x} {at}",
            caller.file(),
            caller.line()
        );
    } else {
        assert!(part < 0.06, "{part}: {at}");
    }
}

/// A fragment shader over the whole of a small float target, so that
/// values compare exactly.
#[track_caller]
fn assert_same_values(fs: &str) {
    let scene = fullscreen(fs, 45, 37);
    assert_same(&[&scene], &Frame::with_formats(45, 37, &[e::RGBA32F]));
}

/// [`assert_same_values`] for an ES 3.00 `main` body with inputs `uv` and
/// helper declarations.
#[track_caller]
fn assert_same_300(declarations: &str, body: &str) {
    let scene = fullscreen300(declarations, body, 45, 37);
    assert_same(&[&scene], &Frame::with_formats(45, 37, &[e::RGBA32F]));
}

/// The same as [`assert_same_here`].
#[track_caller]
fn assert_same_300_here(declarations: &str, body: &str) {
    let scene = fullscreen300(declarations, body, 45, 37);
    assert_same_here(&[&scene], &Frame::with_formats(45, 37, &[e::RGBA32F]));
}

fn fullscreen300(declarations: &str, body: &str, w: u32, h: u32) -> Scene {
    let vs = "#version 300 es\nin vec2 p; out vec2 uv; \
        void main() { uv = p * 0.5 + 0.5; gl_Position = vec4(p, 0.0, 1.0); }";
    let fs = format!(
        "#version 300 es\nprecision highp float; precision highp int; precision highp sampler3D; \
         precision highp sampler2DArray; precision highp sampler2DShadow; \
         precision highp isampler2D; in vec2 uv; out vec4 o;\n{declarations}\nvoid main() {{ {body} }}"
    );
    Scene::new(vs, &fs, w, h).attrib("p", 2, &FULLSCREEN)
}

/// Overlapping random triangles with varyings `v` and `flat` colour `f`.
const CONFETTI_VS: &str = "#version 300 es\nin vec4 p; in vec3 c; out vec3 v; flat out vec3 f; \
    void main() { v = c; f = c; gl_Position = p; }";
const CONFETTI_FS: &str = "#version 300 es\nprecision highp float; in vec3 v; flat in vec3 f; \
    out vec4 o; void main() { o = vec4(v.xy, f.z, v.z); }";

struct Random(u32);

impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }

    fn unit(&mut self) -> f32 {
        (self.next() >> 8) as f32 / (1 << 24) as f32
    }
}

fn confetti(fs: &str, count: u32, size: f32, seed: u32) -> Scene {
    let mut r = Random(seed);
    let (mut p, mut c) = (Vec::new(), Vec::new());
    for _ in 0..count {
        let center = [r.unit() * 2.0 - 1.0, r.unit() * 2.0 - 1.0];
        for _ in 0..3 {
            let w = 0.5 + r.unit() * 2.0;
            let x = center[0] + (r.unit() - 0.5) * size;
            let y = center[1] + (r.unit() - 0.5) * size;
            // Some corners lie beyond the near and far planes.
            p.extend([x * w, y * w, (r.unit() * 2.3 - 1.15) * w, w]);
            c.extend([r.unit(), r.unit(), r.unit()]);
        }
    }
    Scene::new(CONFETTI_VS, fs, 64, 48)
        .attrib("p", 4, &p)
        .attrib("c", 3, &c)
}

#[test]
fn varyings_and_clipping_match() {
    let values = Frame::with_formats(64, 48, &[e::RGBA32F]);
    for (count, size) in [(400, 0.12), (60, 0.8), (6, 30.0)] {
        assert_same(&[&confetti(CONFETTI_FS, count, size, 7)], &values);
    }
    // Several draws, culling, scissor and a viewport off the target.
    let culled = confetti(CONFETTI_FS, 80, 0.6, 9).with(|s| {
        s.cull_face = true;
        s.scissor_test = true;
        s.scissor = [5, 7, 40, 30];
    });
    let shifted = confetti(CONFETTI_FS, 80, 0.6, 11).with(|s| {
        s.cull_face = true;
        s.cull_mode = g::FRONT;
        s.viewport = [-20, 11, 90, 60];
    });
    assert_same(&[&culled, &shifted], &values);
    let built_ins = "#version 300 es\nprecision highp float; in vec3 v; out vec4 o; void main() { \
        o = gl_FragCoord * (gl_FrontFacing ? 1.0 : -1.0) + v.x; }";
    assert_same(&[&confetti(built_ins, 60, 0.7, 3)], &values);
}

#[test]
fn points_and_lines_match() {
    let values = Frame::with_formats(64, 48, &[e::RGBA32F]);
    let vs = "#version 300 es\nin vec4 p; in vec3 c; out vec3 v; flat out vec3 f; \
        void main() { v = c; f = c; gl_Position = p; gl_PointSize = 1.0 + c.x * 9.0; }";
    let fs = "#version 300 es\nprecision highp float; in vec3 v; flat in vec3 f; out vec4 o; \
        void main() { o = vec4(v.xy + gl_PointCoord, f.z, gl_FragCoord.z + dFdx(v.x)); }";
    let base = confetti(CONFETTI_FS, 30, 0.9, 5);
    let floats = |id: u32| -> Vec<f32> {
        base.buffers[&id]
            .data
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect()
    };
    for mode in [g::POINTS, g::LINES, g::LINE_STRIP, g::LINE_LOOP] {
        for (blend, depth) in [(false, true), (true, false)] {
            let scene = Scene::new(vs, fs, 64, 48)
                .attrib("p", 4, &floats(1))
                .attrib("c", 3, &floats(2))
                .mode(mode)
                .with(|s| {
                    s.depth_test = depth;
                    s.blend = blend;
                    s.blend_dst_rgb = g::ONE;
                    s.stencil_test = depth;
                    s.stencil[0].zpass = g::INCR;
                    s.stencil[0].zfail = g::INVERT;
                });
            if mode == g::POINTS {
                assert_same(&[&scene], &values);
            } else {
                // (Which pixels a line takes may differ by one.)
                assert_same_here(&[&scene], &values);
            }
        }
    }
}

#[test]
fn discard_matches() {
    let fs = "#version 300 es\nprecision highp float; in vec3 v; flat in vec3 f; out vec4 o; \
        float cut(float x) { if (x > 0.7) discard; return x * 2.0; } \
        void main() { float a = v.x * 7.0; if (fract(a) < 0.4) discard; \
          if (v.y > 0.5) { a += cut(v.z); } else { a -= f.x; } o = vec4(a, v.y, f.y, 1.0); }";
    let frame = Frame::with_formats(64, 48, &[e::RGBA32F]);
    // Discarded fragments leave depth and stencil alone, also when a
    // failing test would write the stencil buffer.
    let scene = confetti(fs, 90, 0.7, 21).with(|s| {
        s.depth_test = true;
        s.stencil_test = true;
        for face in &mut s.stencil {
            face.zpass = g::INCR;
            face.zfail = g::DECR_WRAP;
        }
    });
    assert_same(&[&scene], &frame);
    let plain = confetti(fs, 90, 0.7, 22).with(|s| s.depth_test = true);
    assert_same(&[&plain], &frame);
}

#[test]
fn derivatives_match() {
    assert_same_300_here(
        "",
        "vec2 q = uv * uv * 9.0; o = vec4(dFdx(q), dFdy(q.x * q.y), fwidth(sin(q.y)));",
    );
    // Neighbours that took another branch or left the loop.
    assert_same_300_here(
        "float slope(float x) { return dFdx(x) + 3.0 * dFdy(x); }",
        "float x = uv.x * uv.y * 40.0; float s = 0.0; \
         if (fract(x) < 0.5) { s = slope(x * x); if (uv.x > 0.4) s += fwidth(x * 2.0); } \
         else { s = dFdy(x * 3.0); } \
         for (int i = 0; i < 9; i++) { if (float(i) > x) break; s += dFdx(x * float(i)); } \
         if (uv.y > 0.8 && fract(uv.x * 11.0) > 0.6) discard; o = vec4(s, x, slope(s), 1.0);",
    );
    // Small triangles: helper lanes outside the primitive.
    let fs = "#version 300 es\nprecision highp float; in vec3 v; flat in vec3 f; out vec4 o; \
        void main() { o = vec4(dFdx(v.x), dFdy(v.y), fwidth(v.z), f.x); }";
    let frame = Frame::with_formats(64, 48, &[e::RGBA32F]);
    assert_same_here(&[&confetti(fs, 300, 0.2, 31)], &frame);
}

#[test]
fn loops_match() {
    assert_same_values(
        "precision highp float; varying vec2 uv; void main() { \
           vec2 z = vec2(0.0); vec2 c = uv * 3.0 - vec2(2.1, 1.5); float n = 0.0; \
           for (int i = 0; i < 40; i++) { z = vec2(z.x * z.x - z.y * z.y, 2.0 * z.x * z.y) + c; \
             if (dot(z, z) > 4.0) break; n += 1.0; } gl_FragColor = vec4(n, z, 1.0); }",
    );
    assert_same_300(
        "float walk(float x) { for (int i = 0; i < 20; i++) { x *= 1.3; if (x > 5.0) return x; \
           if (x < 0.2) { x += 0.05; continue; } x += 0.01; } return -x; }",
        "float a = 0.0; int n = int(uv.x * 12.0); \
         for (int i = 0; i < n; i++) { if (i == 3) continue; for (int j = i; j < 6; ++j) { \
           if (float(j) * uv.y > 3.1) break; a += float(i * j); } } \
         int k = 0; while (float(k) < uv.y * 9.0) { k += 2; if (k == 6) break; a += uv.x; } \
         do { k--; a *= 1.01; if (a > 90.0) continue; a += 0.5; } while (k > 0); \
         o = vec4(a, float(k), walk(uv.x), walk(uv.y));",
    );
    // Values made in a loop and read after lanes left it at different times.
    assert_same_300(
        "",
        "float last = -1.0; vec3 kept = vec3(0.0); float t = uv.x; \
         for (int i = 0; i < 30; i++) { float s = t * t + 0.1; kept = vec3(s, t, float(i)); \
           if (s > uv.y * 4.0) { last = s; break; } t += s * 0.3; } \
         o = vec4(kept, last);",
    );
}

#[test]
fn functions_arrays_and_structs_match() {
    assert_same_300(
        "struct Hit { vec3 p; float t; int id; }; const float K[5] = float[5](0.1, 0.7, 0.3, 0.9, 0.5); \
         uniform vec4 table[4]; vec3 total; \
         void add(inout Hit h, in float d, out float e) { h.t += d; h.p.y = h.t * 2.0; h.id++; e = d * d; \
           total += h.p; } \
         vec3 shade(Hit h) { if (h.id == 2) return h.p.zyx; return h.p * h.t; }",
        "total = vec3(0.25); Hit h = Hit(vec3(uv, 1.0), 0.5, int(uv.x * 4.0)); float e; \
         add(h, uv.y, e); add(h, e, e); int i = int(uv.y * 5.0); float w[6]; \
         for (int k = 0; k < 6; k++) w[k] = float(k) * uv.x; w[i] += K[i]; w[int(uv.x * 6.0)] *= 2.0; \
         mat3 m = mat3(1.0, 2.0, 3.0, uv.x, 5.0, 6.0, 7.0, uv.y, 10.0); m[i % 3][h.id % 3] += 4.0; \
         vec4 v = table[i % 4]; v[i & 3] = e; vec3 r = shade(h) * m + total; \
         switch (i) { case 0: r.x += 1.0; break; case 1: r.y = -r.y; case 2: r.z *= 0.5; break; \
           default: r = r.yzx; } \
         o = vec4(r, w[3] + w[i] + v.x + v[h.id & 3]);",
    );
}

/// Structs next to samplers (three.js' materials).
#[test]
fn structs_and_samplers_match() {
    let scene = fullscreen(
        "precision highp float; varying vec2 uv; struct Light { vec3 color; float power; }; \
         uniform Light light; uniform sampler2D map; void main() { Light l = light; \
         gl_FragColor = vec4(texture2D(map, uv).rgb * l.color * l.power, 1.0); }",
        64,
        64,
    )
    .uniform("light.color", &[0.9, 0.5, 0.2])
    .uniform("light.power", &[0.7])
    .texture(0, pattern_texture(64, e::NEAREST, e::NEAREST));
    assert_same(&[&scene], &Frame::new(64, 64));
}

/// A lookup in a function that a loop without a known end calls (volumes that
/// rays pass through): Windows' compiler cannot unroll it.
#[test]
fn lookups_in_functions_loops_call_match() {
    let scene = fullscreen(
        "precision highp float; varying vec2 uv; uniform sampler2D map; uniform float step; \
         float inner(vec2 p) { return texture2D(map, p).r; } \
         float density(vec2 p) { return inner(p) * 0.1; } \
         void main() { float sum = 0.0; float t = uv.x * 0.2; \
         while (t < 0.9) { sum += density(vec2(uv.x, uv.y)); if (sum > 0.8) break; t += step; } \
         gl_FragColor = vec4(sum, sum * 0.5, 0.0, 1.0); }",
        64,
        64,
    )
    .uniform("step", &[0.05])
    .texture(0, pattern_texture(64, e::NEAREST, e::NEAREST));
    assert_alike(&[&scene], &Frame::new(64, 64));
}

#[test]
fn operators_and_built_ins_match() {
    assert_same_300(
        "",
        "int a = int(uv.x * 90.0) - 45; int b = int(uv.y * 37.0) - 18; uint u = uint(uv.x * 99999.0); \
         uint w = uint(uv.y * 40.0); int c = (a * b) ^ (a << 3) | (b >> 1) & ~a; \
         c += b == 0 ? 7 : a / b + a % b; u = (u << (w & 7u)) - w * 77u; u ^= u >> 5u; \
         o = vec4(float(c), float(u % 1000u), float(-a) + float(min(a, b)) + float(abs(b)), \
           float(clamp(a, -9, b + 60)) + float(u / (w + 1u)));",
    );
    assert_same_300(
        "",
        "vec3 p = vec3(uv * 8.0 - 4.0, uv.x * uv.y); vec3 n = normalize(p); \
         o = vec4(reflect(p, n).x + refract(n, p.yzx, 0.7).y, length(p) + distance(p, n.zxy), \
           dot(cross(p, n), p.zzx) + faceforward(n, p, p.yxz).z, normalize(vec3(0.0)).x); \
         o += vec4(floor(p.x) + ceil(p.y), fract(p.x * 3.7) + round(p.y * 2.0), \
           trunc(p.x) + roundEven(p.y * 2.0), sign(p.x) + mod(p.x, 0.3)); \
         o += vec4(step(0.5, uv), smoothstep(vec2(0.2, 0.9), vec2(0.7, 0.1), uv)) + mix(p.xyzx, o, 0.3); \
         bvec3 l = lessThan(p, n); o.x += any(l) ? 1.0 : 0.0; o.y += all(greaterThanEqual(p, n)) ? 2.0 : 0.0; \
         o.z += float(not(l).x) + float(p == n) + float(p.xy != p.yz); o.w += mix(1.0, 2.0, l.y);",
    );
    assert_same_300(
        "",
        "mat4 m = mat4(uv.x + 2.0, 0.3, uv.y, 0.1, 0.2, 3.0, 0.4, uv.x, 0.5, uv.y, 4.0, 0.7, 0.1, 0.2, 0.3, 1.0); \
         mat3 n = mat3(m); mat2 q = mat2(uv, uv.y, 2.0); \
         o = inverse(m) * vec4(1.0, 2.0, 3.0, 4.0) + vec4(determinant(m), determinant(n), determinant(q), 0.0); \
         o.xyz += transpose(inverse(n)) * vec3(uv, 1.0); o.xy += uv * inverse(q); \
         o += (m * m)[1] + (matrixCompMult(q, q) + q * 2.0 - q)[0].xyxy + outerProduct(uv, uv)[1].xxyy;",
    );
    assert_same_300_here(
        "uniform float zero;",
        "float inf = 1.0 / zero; float nan = zero / zero; \
         o = vec4(isnan(nan + uv.x), isinf(inf * uv.y), min(nan, uv.x), max(uv.y, nan)) \
           + vec4(clamp(nan, 0.0, 1.0), nan > uv.x, nan != uv.x, sqrt(-uv.x) == 0.0);",
    );
    assert_same_300_here(
        "",
        "vec2 p = uv * 12.0 - 5.0; o = vec4(sin(p.x) * cos(p.y), exp(p.x * 0.3) + exp2(p.y), \
           log(uv.x + 0.01) + log2(uv.y * 90.0), pow(uv.x * 3.0, p.y)); \
         o += vec4(tan(p.x), asin(uv.x) + acos(uv.y), atan(p.x) + atan(p.y, p.x), inversesqrt(uv.x)); \
         o += vec4(sinh(p.x), tanh(p.y), cosh(uv.x), asinh(p.x) + acosh(uv.y + 1.0) + atanh(uv.x * 0.9)); \
         o += vec4(pow(0.0, uv.x + 0.1), pow(-2.0, floor(p.x)), radians(p.x), degrees(p.y));",
    );
}

fn filters() -> impl Iterator<Item = (u32, u32)> {
    [
        (e::NEAREST, e::NEAREST),
        (e::LINEAR, e::LINEAR),
        (e::NEAREST_MIPMAP_NEAREST, e::LINEAR),
        (e::LINEAR_MIPMAP_NEAREST, e::NEAREST),
        (e::NEAREST_MIPMAP_LINEAR, e::NEAREST),
        (e::LINEAR_MIPMAP_LINEAR, e::LINEAR),
    ]
    .into_iter()
}

/// [`pattern_texture`] in another format or shape.
fn converted(internal: u32, dim: Dim, layers: u32) -> SamplerSpec {
    let format = tex::info(internal).unwrap();
    let mut img = Image::new(format, 16, 16, layers).unwrap();
    for i in 0..img.texel_count() {
        let v = |k: usize| ((i * (7 + 6 * k) + i / 16) % 31) as f32 / 30.0;
        let alpha = if format.bits[3] == 0 { 1.0 } else { v(3) };
        img.store(i, [v(0), v(1), v(2), alpha], [true; 4]);
    }
    let mut levels = vec![Arc::new(img)];
    tex::generate_mipmaps(&mut levels, 0, dim == Dim::D3, 16);
    SamplerSpec {
        levels,
        dim,
        ..pattern_texture(8, e::LINEAR_MIPMAP_LINEAR, e::LINEAR)
    }
}

#[test]
fn texture_level_of_detail_matches() {
    let frame = Frame::with_formats(45, 37, &[e::RGBA32F]);
    for (min, mag) in filters() {
        for wrap in [e::REPEAT, e::CLAMP_TO_EDGE, e::MIRRORED_REPEAT] {
            let mut spec = pattern_texture(64, min, mag);
            spec.wrap = [wrap, e::REPEAT, wrap];
            let scene = fullscreen300(
                "uniform sampler2D map;",
                "vec2 q = (uv - 0.3) * exp2(uv.x * 7.0 - 4.0); o = texture(map, q) \
                   + 2.0 * texture(map, q * 1.5, uv.y * 4.0 - 2.0) + 4.0 * textureLod(map, q, uv.y * 7.0 - 1.0) \
                   + 8.0 * textureGrad(map, q, dFdx(q) * 2.0, dFdy(q)); \
                 if (fract(uv.x * 9.0) > uv.y) o += textureProj(map, vec3(q, uv.y + 0.5)); \
                 o += textureOffset(map, q, ivec2(3, -2));",
                45,
                37,
            )
            .texture(0, spec);
            // (Where a level ends differs a little on the card.)
            assert_same_here(&[&scene], &frame);
        }
    }
}

/// A footprint 32 texels long and one wide: the filter must not blur
/// across the stripes it runs along.
#[test]
fn anisotropic_filtering_keeps_detail_across_the_footprint() {
    let contrast = |max_anisotropy: f32| {
        let mut spec = pattern_texture(64, e::LINEAR_MIPMAP_LINEAR, e::LINEAR);
        let mut img = (*spec.levels[0]).clone();
        for i in 0..64 * 64 {
            let v = (i % 64 / 8 % 2) as f32;
            img.store(i, [v, v, v, 1.0], [true; 4]);
        }
        spec.levels = vec![Arc::new(img)];
        tex::generate_mipmaps(&mut spec.levels, 0, false, 16);
        spec.max_anisotropy = max_anisotropy;
        let scene = fullscreen300(
            "uniform sampler2D map;",
            "o = texture(map, vec2(uv.x, uv.y * 32.0));",
            64,
            64,
        )
        .texture(0, spec);
        let mut frame = Frame::new(64, 64);
        scene.draw(&mut frame, NEW);
        let row: Vec<u8> = (0..64).map(|x| frame.pixel(x, 31)[0]).collect();
        row.iter().max().unwrap() - row.iter().min().unwrap()
    };
    assert_eq!(contrast(1.0), 0);
    assert!(contrast(16.0) > 120, "{}", contrast(16.0));
}

/// Every attribute format, normalized or not, with strides, offsets and
/// divisors.
#[test]
fn attribute_formats_match() {
    let vs = "#version 300 es\nin vec2 p; in vec4 a; flat out vec4 v; void main() { v = a; \
        gl_Position = vec4(p, 0.0, 1.0); gl_PointSize = 2.0; }";
    let fs = "#version 300 es\nprecision highp float; flat in vec4 v; out vec4 o; void main() { o = v; }";
    let grid: Vec<f32> = (0..200)
        .flat_map(|i| [(i % 20) as f32, (i / 20) as f32].map(|v| v / 10.5 - 0.9))
        .collect();
    let mut r = Random(3);
    let noise: Vec<f32> = (0..2000).map(|_| f32::from_bits(r.next())).collect();
    let frame = Frame::with_formats(64, 48, &[e::RGBA32F]);
    let types = [
        (e::BYTE, 1),
        (e::UNSIGNED_BYTE, 1),
        (e::SHORT, 2),
        (e::UNSIGNED_SHORT, 2),
        (e::INT, 4),
        (e::UNSIGNED_INT, 4),
        (e::FLOAT, 4),
        (e::HALF_FLOAT, 2),
        (e::UNSIGNED_INT_2_10_10_10_REV, 1),
    ];
    for (ty, bytes) in types {
        for case in 0..8u32 {
            let size = if bytes == 1 && ty == e::UNSIGNED_INT_2_10_10_10_REV {
                4
            } else {
                1 + case % 4
            };
            let mut scene = Scene::new(vs, fs, 64, 48)
                .attrib("a", 1, &noise)
                .attrib("p", 2, &grid)
                .mode(g::POINTS);
            let at = scene.program.attributes.iter().find(|a| a.name == "a");
            let at = at.unwrap().location as usize;
            let pointer = scene.vao.pointers[at].as_mut().unwrap();
            pointer.ty = ty;
            pointer.size = size;
            pointer.normalized = case & 1 == 1;
            pointer.offset = i64::from(case / 4 * 4);
            pointer.stride = if case & 2 == 2 { 20 } else { 0 };
            scene.vao.divisors[at] = case / 5;
            scene.call.instances = 2;
            assert_same(&[&scene], &frame);
        }
    }
}

#[test]
fn texture_kinds_match() {
    let frame = Frame::with_formats(45, 37, &[e::RGBA32F]);
    for internal in [
        e::RGBA8,
        e::SRGB8_ALPHA8,
        e::R8,
        e::RG8,
        e::RGB8,
        e::RGBA16F,
        e::RG32F,
        e::R32F,
        e::RGB565,
    ] {
        // (What is fetched outside of a texture is open.)
        for (from, inside) in [("ivec2(uv * 20.0) - 2", false), ("ivec2(uv * 4.0)", true)] {
            let scene = fullscreen300(
                "uniform sampler2D map;",
                &format!(
                    "o = texture(map, uv * 5.0 - 1.0) + texture(map, uv * 0.3); \
                     o += texelFetch(map, {from}, int(uv.x * 3.0)) + vec4(textureSize(map, 1), 0, 0);"
                ),
                45,
                37,
            )
            .texture(0, converted(internal, Dim::D2, 1));
            if inside {
                assert_same(&[&scene], &frame);
            } else {
                assert_same_here(&[&scene], &frame);
            }
        }
    }
    for (kind, dim, layers, coord) in [
        (
            "samplerCube",
            Dim::Cube,
            6,
            "vec3(uv * 4.0 - 2.0, uv.x - 0.5)",
        ),
        ("sampler3D", Dim::D3, 16, "vec3(uv * 3.0, uv.x + uv.y)"),
        (
            "sampler2DArray",
            Dim::Array,
            5,
            "vec3(uv * 3.0, uv.x * 7.0 - 1.0)",
        ),
    ] {
        let scene = fullscreen300(
            &format!("uniform {kind} map;"),
            &format!("vec3 c = {coord}; o = texture(map, c) + textureLod(map, c, 1.3);"),
            45,
            37,
        )
        .texture(0, converted(e::RGBA8, dim, layers));
        if dim == Dim::Cube {
            // (The card filters across the edges of the cube.)
            assert_same_here(&[&scene], &frame);
        } else {
            assert_same(&[&scene], &frame);
        }
    }
    for compare in [e::LEQUAL, e::GREATER] {
        for mag in [e::NEAREST, e::LINEAR] {
            let spec = SamplerSpec {
                compare: Some(compare),
                min_filter: mag,
                mag_filter: mag,
                ..converted(e::DEPTH_COMPONENT24, Dim::D2, 1)
            };
            let scene = fullscreen300(
                "uniform sampler2DShadow map;",
                "o = vec4(texture(map, vec3(uv * 1.3, 0.4)), textureProj(map, vec4(uv, uv.y, 0.8)), 0.0, 1.0);",
                45,
                37,
            )
            .texture(0, spec);
            assert_same(&[&scene], &frame);
        }
    }
    // Two samplers, one without a texture, and lookups by the vertex shader.
    let vs = "#version 300 es\nuniform sampler2D map; in vec2 p; out vec2 uv; void main() { \
        uv = p * 0.5 + textureLod(map, p, 1.0).xy; gl_Position = vec4(p, 0.0, 1.0); }";
    let fs = "#version 300 es\nprecision highp float; uniform sampler2D map; uniform sampler2D none; \
        in vec2 uv; out vec4 o; void main() { o = texture(map, uv) + texture(none, uv) * 3.0; }";
    let scene = Scene::new(vs, fs, 45, 37)
        .attrib("p", 2, &FULLSCREEN)
        .uniform("none", &[from_i32(3)])
        .texture(0, pattern_texture(32, e::LINEAR, e::LINEAR));
    assert_same(&[&scene], &frame);
}

#[test]
fn blending_matches() {
    let factors = [
        g::ZERO,
        g::ONE,
        g::SRC_COLOR,
        g::ONE_MINUS_SRC_COLOR,
        g::SRC_ALPHA,
        g::ONE_MINUS_SRC_ALPHA,
        g::DST_ALPHA,
        g::ONE_MINUS_DST_ALPHA,
        g::DST_COLOR,
        g::ONE_MINUS_DST_COLOR,
        g::CONSTANT_COLOR,
        g::ONE_MINUS_CONSTANT_COLOR,
        g::CONSTANT_ALPHA,
        g::ONE_MINUS_CONSTANT_ALPHA,
        g::SRC_ALPHA_SATURATE,
    ];
    let equations = [
        g::FUNC_ADD,
        g::FUNC_SUBTRACT,
        g::FUNC_REVERSE_SUBTRACT,
        g::MIN,
        g::MAX,
    ];
    let mut r = Random(77);
    let mut pick = |list: &[u32]| list[r.below(list.len() as u32) as usize];
    for format in [
        e::RGBA8,
        e::RGBA16F,
        e::RG8,
        e::RGBA4,
        e::SRGB8_ALPHA8,
        e::RGB10_A2,
        e::RGBA32I,
    ] {
        for round in 0..12 {
            let state = |s: &mut GlState| {
                s.blend = true;
                s.blend_src_rgb = pick(&factors);
                s.blend_dst_rgb = pick(&factors);
                s.blend_src_alpha = pick(&factors);
                s.blend_dst_alpha = pick(&factors);
                s.blend_eq_rgb = pick(&equations);
                s.blend_eq_alpha = pick(&equations);
                s.blend_color = [0.2, 0.9, 0.4, 0.6];
                s.color_mask = [true, round % 4 != 1, round % 5 != 2, true];
            };
            // Overlapping small triangles share batches, large ones do not.
            let size = if round % 2 == 0 { 0.3 } else { 1.5 };
            let base = confetti(CONFETTI_FS, 20, 1.0, 40 + round);
            let scene = confetti(CONFETTI_FS, 60, size, 50 + round).with(state);
            let frame = Frame::with_formats(64, 48, &[format]);
            assert_same_here(&[&base, &scene], &frame);
            // WebGL has no draws with both kinds of constants, and the
            // software keeps other bits of the smallest formats; nor into
            // targets of integers.
            let by = |a, b| {
                let s = &scene.state;
                let used = [s.blend_src_rgb, s.blend_dst_rgb];
                used.contains(&a) || used.contains(&b)
            };
            let mixed = by(g::CONSTANT_COLOR, g::ONE_MINUS_CONSTANT_COLOR)
                && by(g::CONSTANT_ALPHA, g::ONE_MINUS_CONSTANT_ALPHA);
            if !mixed && ![e::RGBA4, e::RGB10_A2, e::RGBA32I].contains(&format) {
                assert_alike(&[&base, &scene], &frame);
            }
        }
    }
}

#[test]
fn depth_and_stencil_match() {
    let funcs = [
        g::NEVER,
        g::LESS,
        g::EQUAL,
        g::LEQUAL,
        g::GREATER,
        g::NOTEQUAL,
        g::GEQUAL,
        g::ALWAYS,
    ];
    let ops = [
        g::KEEP,
        g::ZERO,
        g::REPLACE,
        g::INCR,
        g::DECR,
        g::INVERT,
        g::INCR_WRAP,
        g::DECR_WRAP,
    ];
    let with_depth = "#version 300 es\nprecision highp float; in vec3 v; out vec4 o; void main() { \
        o = vec4(v, 1.0); gl_FragDepth = v.x > 0.5 ? v.y : gl_FragCoord.z; }";
    let sometimes = "#version 300 es\nprecision highp float; in vec3 v; out vec4 o; void main() { \
        o = vec4(v, 1.0); if (v.x > 0.5) gl_FragDepth = v.y; }";
    let mut r = Random(99);
    let mut pick = |list: &[u32]| list[r.below(8) as usize];
    let mut frame = Frame::new(64, 48);
    for (i, d) in frame.depth.iter_mut().enumerate() {
        *d = (i % 17) as f32 / 16.0;
    }
    for (i, s) in frame.stencil.iter_mut().enumerate() {
        *s = [3, 0x13, 0x43, 1][i % 7 % 4];
    }
    for round in 0..40 {
        let fs = [CONFETTI_FS, with_depth, sometimes][round % 3];
        let func = funcs[round % 8];
        let scene = confetti(
            fs,
            70,
            if round % 2 == 0 { 0.25 } else { 1.2 },
            60 + round as u32,
        )
        .with(|s| {
            s.depth_test = round % 5 != 4;
            s.depth_func = func;
            s.depth_mask = round % 7 != 6;
            s.depth_range = [0.1, 0.9];
            s.polygon_offset_fill = round % 3 == 0;
            s.polygon_offset = [1.5, 2.0];
            s.stencil_test = round % 4 != 3;
            for face in &mut s.stencil {
                face.func = if round % 2 == 0 {
                    g::ALWAYS
                } else {
                    pick(&funcs)
                };
                face.reference = 3;
                face.value_mask = 0x0F;
                face.write_mask = 0x3F;
                face.fail = pick(&ops);
                face.zfail = pick(&ops);
                face.zpass = pick(&ops);
                if round % 5 == 1 {
                    // As maps clip their tiles: replacing what is equal.
                    face.func = g::EQUAL;
                    (face.fail, face.zfail, face.zpass) = (g::KEEP, g::KEEP, g::REPLACE);
                    face.value_mask = if round % 2 == 0 { 0x0F } else { 0x3F };
                }
            }
        });
        let (mut old, mut new) = (frame.clone(), frame.clone());
        let (a, b) = (scene.draw(&mut old, OLD), scene.draw(&mut new, NEW));
        assert_eq!(a.samples, b.samples, "round {round}");
        assert_eq!(old.depth, new.depth, "round {round}");
        assert_eq!(old.stencil, new.stencil, "round {round}");
        assert_eq!(old.bytes(), new.bytes(), "round {round}");
    }
}

#[test]
fn draws_split_between_threads_match() {
    // Large enough for several bands and vertex batches.
    let (w, h) = (300, 220);
    // (Its noise comes from the last bits of a sine.)
    let noise = fullscreen(NOISE_FS, w, h).uniform("time", &[0.3]);
    assert_same_here(&[&noise], &Frame::new(w, h));
    for scene in [
        lit_sphere(w, h, 60, 40),
        fullscreen(MARCH_FS, w, h).uniform("time", &[0.3]),
        sprite(w, h),
        coastlines(w, h, 6_000),
    ] {
        assert_same(&[&scene], &Frame::new(w, h));
    }
}

#[test]
fn several_targets_and_instances_match() {
    let vs = "#version 300 es\nin vec2 p; in vec2 at; out vec2 uv; flat out int id; void main() { \
        id = gl_InstanceID * 10 + gl_VertexID; uv = p; gl_Position = vec4(p * 0.4 + at, 0.0, 1.0); }";
    let fs = "#version 300 es\nprecision highp float; in vec2 uv; flat in int id; \
        layout(location = 0) out vec4 a; layout(location = 2) out vec4 b; \
        void main() { a = vec4(uv, float(id) / 40.0, 1.0); b = vec4(float(id)); }";
    let mut scene = Scene::new(vs, fs, 45, 37)
        .attrib("at", 2, &[-0.5, -0.5, 0.5, -0.4, 0.0, 0.5])
        .attrib("p", 2, &[-1.0, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, 1.0])
        .mode(g::TRIANGLE_STRIP);
    let at = scene.program.attributes.iter().find(|a| a.name == "at");
    let at = at.unwrap().location as usize;
    scene.vao.divisors[at] = 1;
    scene.call.instances = 3;
    let frame = Frame::with_formats(45, 37, &[e::RGBA8, e::RGBA8, e::RGBA32F]);
    assert_same(&[&scene], &frame);
}

/// Integer attributes, `flat` varyings, uniforms, textures and targets.
#[test]
fn integer_interfaces_match() {
    let vs = "#version 300 es\nin vec4 p; in ivec4 id; in uint tag; flat out ivec3 i; flat out uint u; \
        void main() { i = id.xyw ^ gl_VertexID; u = tag * 2654435761u + uint(gl_InstanceID); \
          gl_Position = p; }";
    let fs = "#version 300 es\nprecision highp float; precision highp int; precision highp usampler2D; \
        uniform usampler2D map; uniform int k; uniform uvec2 list[2]; flat in ivec3 i; flat in uint u; \
        out uvec4 o; void main() { uvec4 t = texelFetch(map, ivec2(gl_FragCoord.xy) & 15, 0); \
          o = uvec4(u ^ t.x, uint(i.x * k), t.w + list[i.y & 1].y, uint(i.z) >> (t.z & 31u)); }";
    let corners = confetti(CONFETTI_FS, 40, 0.8, 5);
    let floats: Vec<f32> = corners.buffers[&1]
        .data
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
        .collect();
    let mut r = Random(17);
    let mut random = |n: usize| -> Vec<f32> { (0..n).map(|_| f32::from_bits(r.next())).collect() };
    let mut map = converted(e::RGBA32UI, Dim::D2, 1);
    map.levels.truncate(1);
    map.min_filter = e::NEAREST;
    map.mag_filter = e::NEAREST;
    Arc::make_mut(&mut map.levels[0]).data = Texels::F32(random(16 * 16 * 4));
    let mut scene = Scene::new(vs, fs, 64, 48)
        .attrib("id", 3, &random(120 * 3))
        .attrib("tag", 1, &random(120))
        .attrib("p", 4, &floats)
        .uniform("k", &[from_i32(-1_640_531_527)])
        .uniform("list", &random(4))
        .texture(0, map);
    for (name, ty) in [("id", e::INT), ("tag", e::UNSIGNED_INT)] {
        let at = scene.program.attributes.iter().find(|a| a.name == name);
        let pointer = scene.vao.pointers[at.unwrap().location as usize]
            .as_mut()
            .unwrap();
        pointer.integer = true;
        pointer.ty = ty;
    }
    for format in [e::RGBA32UI, e::RGBA8UI, e::RGBA32I, e::RG16I] {
        let frame = Frame::with_formats(64, 48, &[format]);
        for mode in [g::TRIANGLES, g::LINES, g::POINTS] {
            scene.call.mode = mode;
            assert_same(&[&scene], &frame);
        }
    }
}

/// Random integer expressions, compared bit by bit.
#[test]
fn random_integer_expressions_match() {
    fn value(r: &mut Random, unsigned: bool, depth: u32) -> String {
        if depth == 0 || r.below(5) == 0 {
            return match (r.below(4), unsigned) {
                (0, true) => format!("{}u", r.next()),
                (0, false) => format!("{}", r.below(70)),
                (1, true) => "u".to_string(),
                (1, false) => "i".to_string(),
                (_, true) => "(u * 40503u + 7u)".to_string(),
                (_, false) => "(i - 100)".to_string(),
            };
        }
        let (x, y) = (value(r, unsigned, depth - 1), value(r, unsigned, depth - 1));
        match r.below(17) {
            0 => {
                let other = value(r, !unsigned, depth - 1);
                format!("{}({other})", if unsigned { "uint" } else { "int" })
            }
            1 => format!("(-{x})"),
            2 => format!("(~{x})"),
            3 => format!("min({x}, {y})"),
            4 => format!("max({x}, {y})"),
            5 => format!("clamp({x}, {y}, {x})"),
            6 => format!("({x} < {y} ? {y} : {x})"),
            7 => format!("({x} >= {y} || {x} == {y} ? {y} / {x} : {x})"),
            8 if !unsigned => format!("abs({x}) * sign({y})"),
            8 | 9 => format!("({x} << ({y} & {}))", if unsigned { "31u" } else { "31" }),
            10 => format!("({x} >> ({y} & {}))", if unsigned { "31u" } else { "31" }),
            n => {
                let op = ["+", "-", "*", "/", "%", "^"][n as usize - 11];
                format!("({x} {op} {y})")
            }
        }
    }
    let frame = Frame::with_formats(45, 37, &[e::RGBA32UI]);
    for seed in 1..=120 {
        let mut r = Random(seed * 104_729);
        let v: [String; 4] = std::array::from_fn(|k| value(&mut r, k % 2 == 0, 4));
        let fs = format!(
            "#version 300 es\nprecision highp float; precision highp int; in vec2 uv; out uvec4 o; \
             void main() {{ ivec2 at = ivec2(gl_FragCoord.xy); int i = at.x * at.y * 7919 - 9000000; \
               uint u = uint(i) * 2654435761u ^ uint(at.x) * 93206755u; \
               o = uvec4({}, uint({}), {}, uint({})); }}",
            v[0], v[1], v[2], v[3]
        );
        let vs = "#version 300 es\nin vec2 p; out vec2 uv; \
            void main() { uv = p * 0.5 + 0.5; gl_Position = vec4(p, 0.0, 1.0); }";
        let scene = Scene::new(vs, &fs, 45, 37).attrib("p", 2, &FULLSCREEN);
        let (worst, at) = difference(&[&scene], &frame);
        assert!(worst == 0.0, "seed {seed}: {at}\n{fs}");
        // (What a division by zero gives is open.)
        if seed % 4 == 0 && !v.iter().any(|v| v.contains(['/', '%'])) {
            assert_alike(&[&scene], &frame);
        }
    }
}

/// Random structured programs: nested branches, loops with `break` and
/// `continue`, early returns and shared variables.
#[test]
fn random_programs_match() {
    struct Writer {
        r: Random,
        out: String,
        loops: u32,
        names: u32,
    }
    impl Writer {
        fn value(&mut self, depth: u32) -> String {
            let vars = ["a", "b", "c", "d", "uv.x", "uv.y", "v.x", "v.y", "v.z", "u"];
            if depth == 0 || self.r.below(3) == 0 {
                return if self.r.below(4) == 0 {
                    format!("{:.2}", self.r.unit() * 3.0)
                } else {
                    vars[self.r.below(vars.len() as u32) as usize].to_string()
                };
            }
            let (x, y) = (self.value(depth - 1), self.value(depth - 1));
            match self.r.below(9) {
                0 | 1 => format!("({x} + {y})"),
                2 => format!("({x} - {y})"),
                3 | 4 => format!("({x} * {y})"),
                5 => format!("min({x}, {y})"),
                6 => format!("fract({x})"),
                7 => format!("({x} > {y} ? {y} : {x})"),
                _ => format!("clamp({x}, -4.0, 4.0)"),
            }
        }

        fn condition(&mut self) -> String {
            let (x, y) = (self.value(1), self.value(1));
            format!(
                "{x} {} {y}",
                ["<", ">", "<=", ">="][self.r.below(4) as usize]
            )
        }

        fn block(&mut self, depth: u32) {
            for _ in 0..1 + self.r.below(4) {
                match self.r.below(if depth == 0 { 4 } else { 9 }) {
                    0..=2 => {
                        let target = ["a", "b", "c", "d"][self.r.below(4) as usize];
                        let value = self.value(2);
                        self.out += &format!("{target} = clamp({value}, -9.0, 9.0); ");
                    }
                    3 => {
                        let (component, value) = (self.r.below(3), self.value(2));
                        let name = ["x", "y", "z"][component as usize];
                        self.out += &format!("v.{name} = fract({value}); ");
                    }
                    4 | 5 => {
                        let c = self.condition();
                        self.out += &format!("if ({c}) {{ ");
                        self.block(depth - 1);
                        if self.r.below(2) == 0 {
                            self.out += "} else { ";
                            self.block(depth - 1);
                        }
                        self.out += "} ";
                    }
                    6 => {
                        let i = self.names;
                        self.names += 1;
                        let trips = 2 + self.r.below(12);
                        self.out += &format!("for (int i{i} = 0; i{i} < {trips}; i{i}++) {{ ");
                        self.loops += 1;
                        self.block(depth - 1);
                        self.out += &format!("a += float(i{i}) * 0.125; ");
                        self.loops -= 1;
                        self.out += "} ";
                    }
                    7 => {
                        let c = self.condition();
                        let exit = match self.r.below(if self.loops > 0 { 6 } else { 2 }) {
                            0 => "return b * 0.5;",
                            1 => "d += 1.0;",
                            2 | 3 => "break;",
                            _ => "continue;",
                        };
                        self.out += &format!("if ({c}) {{ {exit} }} ");
                    }
                    _ => {
                        let x = self.value(1);
                        self.out += &format!("c += dFdx({x}); ");
                    }
                }
            }
        }
    }
    let frame = Frame::with_formats(45, 37, &[e::RGBA32F]);
    for seed in 1..=250 {
        let mut w = Writer {
            r: Random(seed * 7919),
            out: String::new(),
            loops: 0,
            names: 0,
        };
        w.block(4);
        let body = w.out;
        let declarations = format!(
            "uniform float u; float a, b, c, d; vec3 v; float work() {{ {body} return a; }}"
        );
        let scene = fullscreen300(
            &declarations,
            "a = uv.x * 2.0; b = uv.y; c = uv.x - uv.y; d = 0.0; v = vec3(uv, 0.5); \
             float r = work(); if (r > 1.0) r += work(); o = vec4(r, b, c + d, dot(v, vec3(1.0, 2.0, 3.0)));",
            45,
            37,
        )
        .uniform("u", &[0.4]);
        let (worst, at) = difference(&[&scene], &frame);
        assert!(worst == 0.0, "seed {seed}: {at}\n{body}");
        if seed % 8 == 0 && !scene.program.fs.as_ref().unwrap().derivatives {
            assert_alike(&[&scene], &frame);
        }
    }
}
