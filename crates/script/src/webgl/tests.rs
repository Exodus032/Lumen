//! Direct unit tests of the GLSL ES compiler and compiled shaders (the
//! JS-level end-to-end tests live in `tests/webgl.rs`).

use super::exec::{LaneProgram, Machine};
use super::glsl;
use super::lanes::{ALL, N};
use super::lower::{Input, Wiring};
use super::tex::{self, Image, Texels};
use super::vm::{Base, Compiled, Dim, Sampler, SamplerKind, Stage};

fn compile(src: &str, stage: Stage) -> super::vm::Compiled {
    glsl::compile(src, stage).unwrap_or_else(|e| panic!("compile failed: {e}\n{src}"))
}

fn lane_program(compiled: &Compiled) -> LaneProgram {
    let identity: Vec<u32> = (0..compiled.uniform_slots.max(16)).collect();
    let wiring = Wiring {
        uniforms: &identity,
        attribs: &identity,
        varyings: vec![true; compiled.varying_slots as usize],
    };
    LaneProgram::compile(compiled, &wiring).unwrap()
}

/// Output 0 of a fragment shader whose lanes all see the same.
fn shade_with(compiled: &Compiled, uniforms: &[f32], samplers: &[Option<Sampler<'_>>]) -> [f32; 4] {
    let program = lane_program(compiled);
    let values = program.uniform_values(uniforms, [1.0; 2], 0);
    let mut machine = Machine::new(&program, uniforms, &values, samplers, true);
    assert_eq!(machine.run(ALL), ALL);
    let (location, regs) = program.colors[0];
    assert_eq!(location, 0);
    regs.map(|r| {
        let lanes = machine.reg(r);
        let same = |l: usize| lanes.get(l).to_bits() == lanes.get(0).to_bits();
        assert!((1..N).all(same));
        lanes.get(0)
    })
}

fn shade(compiled: &Compiled) -> [f32; 4] {
    shade_with(compiled, &vec![0.0; compiled.uniform_slots as usize], &[])
}

/// Position, point size and varyings of a vertex with the attribute value
/// `attrib` at location 0.
fn vertex(compiled: &Compiled, uniforms: &[f32], attrib: [f32; 4]) -> ([f32; 4], f32, Vec<f32>) {
    let program = lane_program(compiled);
    let values = program.uniform_values(uniforms, [1.0; 2], 0);
    let mut machine = Machine::new(&program, uniforms, &values, &[], false);
    for (input, reg) in &program.inputs {
        if let Input::Attrib(0, component) = input {
            machine.regs[*reg as usize].set(0, attrib[usize::from(*component)]);
        }
    }
    assert_eq!(machine.run(1), 1);
    let (position, size) = program.position.unwrap();
    let mut varyings = vec![0.0; compiled.varying_slots as usize];
    for (slot, reg) in &program.varyings {
        varyings[*slot as usize] = machine.reg(*reg).get(0);
    }
    (
        position.map(|r| machine.reg(r).get(0)),
        machine.reg(size).get(0),
        varyings,
    )
}

#[test]
fn attributes_uniforms_and_varyings_are_collected() {
    let vs = compile(
        "attribute vec2 position; attribute vec2 uv; uniform mat4 m; varying vec2 v; \
         void main() { v = uv; gl_Position = m * vec4(position, 0.0, 1.0); }",
        Stage::Vertex,
    );
    assert_eq!(vs.uniforms.len(), 1);
    assert_eq!(vs.uniforms[0].name, "m");
    assert_eq!(vs.uniforms[0].ty.base, Base::Mat4);
    assert_eq!(vs.attributes.len(), 2);
    assert_eq!(vs.attributes[0].name, "position");
    assert_eq!(vs.attributes[1].off, 1);
    assert_eq!(vs.varyings.len(), 1);
    assert_eq!(vs.varyings[0].ty.base, Base::Vec2);

    let fs = compile(
        "precision mediump float; uniform sampler2D tex; varying vec2 v; \
         void main() { gl_FragColor = texture2D(tex, v); }",
        Stage::Fragment,
    );
    assert_eq!(fs.uniforms[0].ty.base, Base::Sampler(SamplerKind::D2));
    assert_eq!(fs.varyings[0].name, "v");
}

#[test]
fn preprocessor_defines_ifdef_and_loops_compile() {
    let src = "precision highp float;\n\
        #define OCTAVES 4\n\
        #ifdef OCTAVES\n\
        float sum_it(float x) { float v = 0.0; \
          for (int i = 0; i < OCTAVES; i++) { v += x * float(i); } return v; }\n\
        #else\n\
        float sum_it(float x) { return x; }\n\
        #endif\n\
        void main() { gl_FragColor = vec4(sum_it(0.1), 0.0, 0.0, 1.0); }";
    let compiled = compile(src, Stage::Fragment);
    assert_eq!(compiled.stage, Stage::Fragment);
}

#[test]
fn type_errors_are_reported() {
    let err = glsl::compile(
        "precision mediump float; void main() { vec2 a = vec2(1.0); vec3 b = vec3(1.0); \
         gl_FragColor = vec4(a + b, 0.0, 1.0); }",
        Stage::Fragment,
    )
    .unwrap_err();
    assert!(err.contains("mismatch"), "{err}");
    let err = glsl::compile(
        "attribute vec2 p; void main() { gl_Position = vec4(p, 0.0, 1.0); }",
        Stage::Fragment,
    )
    .unwrap_err();
    assert!(err.contains("attribute"), "{err}");
    let err = glsl::compile("void other() {}", Stage::Vertex).unwrap_err();
    assert!(err.contains("main"), "{err}");
    let err = glsl::compile("void main() { this is not glsl", Stage::Fragment).unwrap_err();
    assert!(!err.is_empty());
}

#[test]
fn fragment_shader_runs_functions_loops_and_builtins() {
    let compiled = compile(
        "precision highp float; \
         float wave(float x) { float v = 0.0; for (int i = 1; i <= 4; i++) { v += 0.1; } \
            return v + sin(x) * 0.0; } \
         void main() { float v = wave(0.0); \
           gl_FragColor = vec4(v, clamp(v * 2.0, 0.0, 1.0), smoothstep(0.0, 1.0, v), 1.0); }",
        Stage::Fragment,
    );
    let color = shade(&compiled);
    assert!((color[0] - 0.4).abs() < 1e-5, "{color:?}");
    assert!((color[1] - 0.8).abs() < 1e-5, "{color:?}");
    assert!((color[2] - 0.352).abs() < 1e-3, "{color:?}");
    assert_eq!(color[3], 1.0);
}

/// Plain globals (three.js / GitHub's globe: `vec3 center;`) are
/// per-invocation storage: initialized from uniforms in `main`'s prologue,
/// written by helper functions, reset for every invocation.
#[test]
fn plain_globals_are_per_invocation_storage() {
    let compiled = compile(
        "precision highp float; uniform float k; float scale = k * 2.0; vec3 center; \
         float hits[2]; \
         void bump() { center.y += 0.25; hits[1] = scale; } \
         void main() { center.x = scale; bump(); bump(); \
           gl_FragColor = vec4(center.x, center.y, hits[1], hits[0]); }",
        Stage::Fragment,
    );
    assert_eq!(shade_with(&compiled, &[0.125], &[]), [0.25, 0.5, 0.25, 0.0]);
}

#[test]
fn vertex_shader_transforms_attributes_with_a_matrix_uniform() {
    let compiled = compile(
        "attribute vec3 pos; uniform mat4 m; void main() { \
           gl_Position = m * vec4(pos, 1.0); gl_PointSize = 4.0; }",
        Stage::Vertex,
    );
    // Identity with a translation of (5, 6, 7), column-major.
    let mut uniforms = vec![0.0f32; compiled.uniform_slots as usize];
    uniforms[0] = 1.0;
    uniforms[5] = 1.0;
    uniforms[10] = 1.0;
    uniforms[15] = 1.0;
    uniforms[12] = 5.0;
    uniforms[13] = 6.0;
    uniforms[14] = 7.0;
    let (position, size, _) = vertex(&compiled, &uniforms, [1.0, 2.0, 3.0, 1.0]);
    assert_eq!(position, [6.0, 8.0, 10.0, 1.0]);
    assert_eq!(size, 4.0);
}

#[test]
fn structs_construct_and_fields_assign() {
    let compiled = compile(
        "precision highp float; \
         struct Light { vec3 color; vec3 direction; bool visible; }; \
         struct Reflected { vec3 direct; vec3 indirect; }; \
         Reflected make() { return Reflected(vec3(0.0), vec3(0.0)); } \
         void main() { Reflected r = make(); \
           Light l = Light(vec3(1.0, 0.0, 0.0), vec3(0.0, 1.0, 0.0), true); \
           r.direct += l.color * float(l.visible); \
           r.indirect = l.direction * 0.5; \
           gl_FragColor = vec4(r.direct + r.indirect, 1.0); }",
        Stage::Fragment,
    );
    assert_eq!(shade(&compiled), [1.0, 0.5, 0.0, 1.0]);
}

#[test]
fn compound_swizzle_assignment_writes_through() {
    let compiled = compile(
        "precision mediump float; \
         void main() { vec4 c = vec4(0.2, 0.2, 0.2, 1.0); c.rgb *= c.a; \
           c.xy += vec2(0.1, 0.2); \
           gl_FragColor = c; }",
        Stage::Fragment,
    );
    let color = shade(&compiled);
    assert!((color[0] - 0.3).abs() < 1e-5, "{color:?}");
    assert!((color[1] - 0.4).abs() < 1e-5, "{color:?}");
    assert!((color[2] - 0.2).abs() < 1e-5, "{color:?}");
    assert_eq!(color[3], 1.0);
}

#[test]
fn texture_sampling_reads_the_bound_level() {
    let compiled = compile(
        "precision mediump float; uniform sampler2D t; \
         void main() { gl_FragColor = texture2D(t, vec2(0.25, 0.75)); }",
        Stage::Fragment,
    );
    let pixels = vec![
        255, 0, 0, 255, 0, 255, 0, 255, // row 0
        0, 0, 255, 255, 255, 255, 0, 255, // row 1
    ];
    let mut image = Image::new(tex::info(tex::e::RGBA8).unwrap(), 2, 2, 1).unwrap();
    image.data = Texels::U8(pixels);
    let sampler = Sampler {
        levels: vec![&image],
        dim: Dim::D2,
        min_filter: tex::e::NEAREST,
        mag_filter: tex::e::NEAREST,
        wrap: [tex::e::CLAMP_TO_EDGE; 3],
        min_lod: -1000.0,
        max_lod: 1000.0,
        max_anisotropy: 1.0,
        compare: None,
    };
    let samplers = vec![Some(sampler), None, None, None];
    assert_eq!(
        shade_with(&compiled, &[0.0], &samplers),
        [0.0, 0.0, 1.0, 1.0]
    );
}

#[test]
fn glsl300_interfaces_locations_and_std140_blocks() {
    let vs = compile(
        "#version 300 es\n\
         layout(location = 3) in vec3 position; in vec2 uv;\n\
         layout(std140) uniform Scene { float a; vec3 b; mat4 m; float c[2]; } scene;\n\
         uniform Light { vec4 color; };\n\
         out vec2 vUv; flat out int vId;\n\
         void main() { vUv = uv * scene.a; vId = gl_VertexID + gl_InstanceID;\n\
           gl_Position = scene.m * vec4(position + scene.b, 1.0) + color * scene.c[1]; }",
        Stage::Vertex,
    );
    assert_eq!(vs.version, 300);
    assert_eq!(vs.attributes[0].name, "position");
    assert_eq!(vs.attributes[0].location, Some(3));
    assert_eq!(vs.attributes[1].location, None);
    assert!(!vs.varyings[0].flat);
    assert!(vs.varyings[1].flat, "int varyings are flat");
    assert_eq!(vs.uniform_blocks.len(), 2);
    let scene = &vs.uniform_blocks[0];
    assert_eq!(scene.name, "Scene");
    // std140: a@0, b@16, m@32 (4 columns of 16), c@96 (stride 16), size 128.
    let offsets: Vec<(String, u32, u32)> = scene
        .members
        .iter()
        .map(|m| (m.name.clone(), m.offset, m.array_stride))
        .collect();
    assert_eq!(
        offsets,
        vec![
            ("Scene.a".to_string(), 0, 0),
            ("Scene.b".to_string(), 16, 0),
            ("Scene.m".to_string(), 32, 0),
            ("Scene.c[0]".to_string(), 96, 16),
        ]
    );
    assert_eq!(scene.size, 128);
    assert_eq!(vs.uniform_blocks[1].members[0].name, "color");
    assert_eq!(vs.uniform_blocks[1].size, 16);

    let fs = compile(
        "#version 300 es\nprecision highp float;\n\
         layout(location = 0) out vec4 color0; layout(location = 1) out vec4 color1;\n\
         void main() { color0 = vec4(1.0); color1 = vec4(0.5); }",
        Stage::Fragment,
    );
    let locs: Vec<u32> = fs.frag_outputs.iter().map(|(_, o)| o.location).collect();
    assert_eq!(locs, vec![0, 1]);
    let err = glsl::compile(
        "#version 300 es\nprecision highp float; out vec4 a; out vec4 b; void main() {}",
        Stage::Fragment,
    )
    .unwrap_err();
    assert!(err.contains("location"), "{err}");
}

#[test]
fn glsl300_integers_switch_arrays_and_matrix_functions() {
    let compiled = compile(
        "#version 300 es\nprecision highp float; precision highp int;\n\
         out vec4 fragColor;\n\
         int pick(int k) { int r = 0; switch (k) { case 0: r = 10; break; \
           case 1: r = 20; case 2: r += 5; break; default: r = -1; } return r; }\n\
         void main() {\n\
           uint u = 7u; u = (u << 3u) | 1u; u ^= 0x0Fu;\n\
           int i = -7 / 2; int m = -7 % 3;\n\
           float w[3] = float[3](1.0, 2.0, 4.0);\n\
           float sum = 0.0; for (int k = 0; k < w.length(); ++k) sum += w[k];\n\
           mat2 inv = inverse(mat2(2.0, 0.0, 0.0, 4.0));\n\
           mat2x3 n = mat2x3(1.0, 2.0, 3.0, 4.0, 5.0, 6.0);\n\
           vec3 col = n * vec2(1.0, 1.0);\n\
           ivec2 t = ivec2(vec2(2.7, -2.7));\n\
           fragColor = vec4(float(u), float(i * 100 + m), sum + inv[1][1], \
             float(pick(0) + pick(1) + pick(3)) + col.z + float(t.x + t.y) + determinant(mat3(2.0)));\n\
         }",
        Stage::Fragment,
    );
    let c = shade(&compiled);
    // u = ((7 << 3) | 1) ^ 15 = 57 ^ 15 = 54.
    assert_eq!(c[0], 54.0);
    // -7 / 2 = -3 (truncation), -7 % 3 = -1.
    assert_eq!(c[1], -301.0);
    assert_eq!(c[2], 7.25);
    // pick: 10 + (20 + 5 fallthrough) + -1 = 34; col.z = 3 + 6 = 9;
    // ivec2(2.7, -2.7) = (2, -2); det(mat3(2)) = 8.
    assert_eq!(c[3], 34.0 + 9.0 + 0.0 + 8.0);
}

#[test]
fn quads_give_screen_space_derivatives() {
    let compiled = compile(
        "#version 300 es\nprecision highp float; in vec2 v; out vec4 o;\n\
         void main() { o = vec4(dFdx(v.x), dFdy(v.y), fwidth(v.x * 3.0), 0.0); }",
        Stage::Fragment,
    );
    assert!(compiled.derivatives);
    let program = lane_program(&compiled);
    let values = program.uniform_values(&[], [1.0; 2], 0);
    let mut machine = Machine::new(&program, &[], &values, &[], true);
    // v = (0.5 * x, 0.25 * window y); lanes 2 and 3 are one row higher.
    for (input, reg) in &program.inputs {
        for l in 0..N {
            let (x, y) = ((l & 1) as f32, (l >> 1 & 1) as f32);
            let v = match input {
                Input::Varying(0) => 0.5 * x,
                _ => 0.25 * (10.0 + y),
            };
            machine.regs[*reg as usize].set(l, v);
        }
    }
    machine.run(ALL);
    for l in 0..N {
        let color = program.colors[0].1.map(|r| machine.reg(r).get(l));
        assert_eq!(color, [0.5, 0.25, 1.5, 0.0]);
    }
}

/// Processors without AVX2 give the same bits.
#[test]
fn vector_width_changes_no_result() {
    let compiled = compile(
        "#version 300 es\nprecision highp float; in vec2 v; out vec4 o;\n\
         void main() { vec4 s = vec4(v, v.yx * 1.7); if (v.x > 3.0) s = -s;\n\
         for (int i = 0; i < 5; i++) s = sin(s * 1.3) + pow(abs(s), s.yzwx) * exp(-s) - fract(s / v.y) * float(i);\n\
         o = s + inversesqrt(abs(s)) + log(abs(s) + 0.1) + vec4(ivec4(s * 100.0) % 7) + dFdx(s); }",
        Stage::Fragment,
    );
    let program = lane_program(&compiled);
    let values = program.uniform_values(&[], [1.0; 2], 0);
    let run = |wide: bool| {
        let mut machine = Machine::new(&program, &[], &values, &[], true);
        for (k, (_, reg)) in program.inputs.iter().enumerate() {
            for l in 0..N {
                machine.regs[*reg as usize].set(l, (l * 7 % N) as f32 * 0.37 - k as f32);
            }
        }
        let alive = if wide {
            machine.run(ALL)
        } else {
            machine.run_blocks(ALL)
        };
        assert_eq!(alive, ALL);
        program.colors[0].1.map(|r| {
            machine
                .reg(r)
                .as_flat()
                .iter()
                .map(|v| v.to_bits())
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(run(true), run(false));
}

/// `out` and `inout` parameters (three.js lighting passes `inout
/// ReflectedLight` and `out IncidentLight`) are copied back to the caller.
#[test]
fn out_and_inout_parameters_write_back() {
    let compiled = compile(
        "#version 300 es\nprecision highp float; out vec4 o;\n\
         struct Light { vec3 color; vec3 dir; }; struct Acc { vec3 diffuse; vec3 spec; };\n\
         void getLight(const in vec3 c, out Light light) { light.color = c; light.dir = vec3(0.0, 1.0, 0.0); }\n\
         void accumulate(const in Light l, inout Acc acc) { acc.diffuse += l.color * 0.5; acc.spec.y += l.dir.y; }\n\
         float split(float x, out float whole) { whole = floor(x); return x - whole; }\n\
         void main() { Acc acc = Acc(vec3(0.0), vec3(0.0)); Light l;\n\
           for (int i = 0; i < 2; i++) { getLight(vec3(0.2, 0.4, 0.6), l); accumulate(l, acc); }\n\
           vec2 w; float f = split(2.75, w.y); float m = modf(1.5, w.x);\n\
           o = vec4(acc.diffuse.x + acc.spec.y, acc.diffuse.z, f + w.y + m + w.x, 1.0); }",
        Stage::Fragment,
    );
    let c = shade(&compiled);
    assert!((c[0] - 2.2).abs() < 1e-5, "{c:?}");
    assert!((c[1] - 0.6).abs() < 1e-5, "{c:?}");
    assert!((c[2] - (0.75 + 2.0 + 0.5 + 1.0)).abs() < 1e-5, "{c:?}");
}

/// `#if (N > 0) && defined(X)` (three.js light loops): `&&` is not a
/// bitwise `&` followed by garbage.
#[test]
fn preprocessor_logical_operators_with_defined() {
    let compiled = compile(
        "precision highp float;\n#define N 1\n#define RE_Direct f\n\
         #if ( N > 0 ) && defined( RE_Direct )\nconst float a = 1.0;\n#else\nconst float a = 0.0;\n#endif\n\
         #if ( N > 1 ) || defined( NOPE ) || ( 3 & 1 ) == 0\nconst float b = 0.0;\n#else\nconst float b = 1.0;\n#endif\n\
         void main() { gl_FragColor = vec4(a, b, 0.0, 1.0); }",
        Stage::Fragment,
    );
    assert_eq!(shade(&compiled), [1.0, 1.0, 0.0, 1.0]);
}

/// A vertex shader reads back its own outputs (three.js Sky computes
/// `vSunE` from `vSunDirection`), including after component-wise writes.
#[test]
fn vertex_shader_reads_back_its_outputs() {
    let compiled = compile(
        "attribute vec4 p; varying vec3 vDir; varying float vE; varying vec2 vUv;\n\
         void main() { vDir = normalize(vec3(0.0, 3.0, 4.0)); vE = vDir.y * 10.0;\n\
           vUv.x = 0.25; vUv.y = vUv.x + 0.5; gl_Position = p; }",
        Stage::Vertex,
    );
    let (_, _, v) = vertex(&compiled, &[], [0.0; 4]);
    let at = |name: &str| {
        compiled
            .varyings
            .iter()
            .find(|d| d.name == name)
            .unwrap()
            .off as usize
    };
    assert!((v[at("vE")] - 6.0).abs() < 1e-5, "{v:?}");
    assert_eq!(&v[at("vUv")..at("vUv") + 2], &[0.25, 0.75]);
}

/// 32-bit integers are exact: hashes, shifts into the sign bit, unsigned
/// comparison and bit casts.
#[test]
fn integers_keep_all_32_bits() {
    let bits = |body: &str| {
        let compiled = compile(
            &format!(
                "#version 300 es\nprecision highp float; precision highp int; out uvec4 o;\n\
                 const uint PRIME = 16777619u; const int BIG = 0x7fffffff;\n\
                 uint pcg(uint v) {{ uint s = v * 747796405u + 2891336453u; \
                   uint w = ((s >> ((s >> 28u) + 4u)) ^ s) * 277803737u; return (w >> 22u) ^ w; }}\n\
                 void main() {{ {body} }}"
            ),
            Stage::Fragment,
        );
        shade(&compiled).map(f32::to_bits)
    };
    let pcg = |v: u32| {
        let s = v.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
        let w = ((s >> ((s >> 28) + 4)) ^ s).wrapping_mul(277_803_737);
        (w >> 22) ^ w
    };
    assert_eq!(
        bits("o = uvec4(pcg(0u), pcg(12345u), pcg(pcg(7u)), PRIME * PRIME);"),
        [
            pcg(0),
            pcg(12345),
            pcg(pcg(7)),
            16_777_619u32.wrapping_mul(16_777_619)
        ]
    );
    assert_eq!(
        bits(
            "int m = BIG; m++; o = uvec4(uint(m), uint(-m), uint(m >> 31), \
             (uint(m) > 5u && m < 5 && bool(m)) ? 1u : 0u);"
        ),
        [0x8000_0000, 0x8000_0000, u32::MAX, 1]
    );
    assert_eq!(
        bits(
            "float x = 3.1415927; int i = floatBitsToInt(x); uint u = floatBitsToUint(-x); \
             i = 0x5f3759df - (i >> 1); \
             o = uvec4(uint(i), u, floatBitsToUint(uintBitsToFloat(0x7fc01234u)), 4294967295u / 3u);"
        ),
        [
            0x5f37_59df - (0x4049_0fdb >> 1),
            0xC049_0FDB,
            0x7fc0_1234,
            0x5555_5555
        ]
    );
    assert_eq!(
        bits(
            "o = uvec4(packHalf2x16(vec2(1.0, -2.0)), packUnorm2x16(vec2(1.0, 0.5)), \
               packSnorm2x16(vec2(-1.0, 0.5)), 0u); \
             o.w = uint(unpackHalf2x16(o.x).y * -8.0 + unpackUnorm2x16(o.y).x \
               - unpackSnorm2x16(o.z).x * 2.0);"
        ),
        [0xC000_3C00, 0x8000_FFFF, 0x4000_8001, 16 + 1 + 2]
    );
}

// --- limits: small sources must not exhaust memory or the stack --------------

/// Compile on a stack of the size tabs have.
fn compile_error(src: String) -> String {
    let compile = move || glsl::compile(&src, Stage::Fragment).err();
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(compile)
        .unwrap()
        .join()
        .unwrap()
        .expect("the shader compiles")
}

fn assert_compiles(src: String) {
    let compile = move || {
        let compiled = compile(&src, Stage::Fragment);
        lane_program(&compiled);
    };
    let thread = std::thread::Builder::new().stack_size(16 << 20);
    thread.spawn(compile).unwrap().join().unwrap();
}

const ES3: &str = "#version 300 es\nprecision highp float; out vec4 o;\n";

#[test]
fn huge_arrays_are_compile_errors() {
    for declaration in [
        "const float a[2000000000] = float[2000000000](1.0);",
        "float a[2000000000];",
        "uniform mat4 a[4000];",
        "struct S { vec4 v[4096]; float w; };",
        "void f(float a[70000]) {}",
        "vec4 a[4096]; vec4 b[4096];",
    ] {
        let err = compile_error(format!(
            "{ES3}{declaration} void main() {{ o = vec4(1.0); }}"
        ));
        assert!(err.contains("large"), "{declaration}: {err}");
    }
    let err = compile_error(format!("{ES3}void main() {{ vec4 a[1000000]; o = a[0]; }}"));
    assert!(err.contains("large"), "{err}");
    let err = compile_error(format!(
        "{ES3}void f(float a[]) {{}} void main() {{ o = vec4(1.0); }}"
    ));
    assert!(err.contains("size"), "{err}");
    assert_compiles(format!(
        "{ES3}uniform vec4 a[1024]; uniform int i; void main() {{ o = a[i]; }}"
    ));
}

#[test]
fn doubling_macros_are_compile_errors() {
    let mut src = format!("{ES3}#define M0 1.0\n#define F0(x) x\n");
    for i in 1..32 {
        src += &format!(
            "#define M{i} M{0} + M{0}\n#define F{i}(x) F{0}(x) + F{0}(x)\n",
            i - 1
        );
    }
    for value in ["M31", "F31(2.0)"] {
        let err = compile_error(format!("{src}void main() {{ o = vec4({value}); }}"));
        assert!(err.contains("macro"), "{err}");
    }
    let err = compile_error(format!("{src}#if M31 > 3\n#endif\nvoid main() {{}}"));
    assert!(err.contains("preprocessor"), "{err}");
    let err = compile_error(format!("{ES3}#define A A\n#if A\n#endif\nvoid main() {{}}"));
    assert!(err.contains("preprocessor"), "{err}");
    assert_compiles(format!("{src}void main() {{ o = vec4(M5 + F4(0.5)); }}"));
}

#[test]
fn deep_nesting_is_a_compile_error() {
    let deep = |open: &str, middle: &str, close: &str, n: usize| {
        format!("{}{middle}{}", open.repeat(n), close.repeat(n))
    };
    let cases = |n: usize| {
        [
            format!("o = vec4({});", deep("(", "1.0", ")", n)),
            format!("o = vec4({});", deep("- ", "1.0", "", n)),
            format!("o = vec4({}1.0);", "1.0 + ".repeat(n)),
            format!("o = vec4({});", deep("abs(", "1.0", ")", n)),
            deep("{", "o = vec4(1.0);", "}", n),
            deep("if (o.x > 0.0) ", "o = vec4(1.0);", "", n),
            format!("#if {}\n#endif\no = vec4(1.0);", deep("(", "1", ")", n)),
            format!("#if {}1\n#endif\no = vec4(1.0);", "!".repeat(n)),
        ]
    };
    for body in cases(100_000) {
        let err = compile_error(format!("{ES3}void main() {{\n{body} }}"));
        assert!(err.contains("nested") || err.contains("complex"), "{err}");
    }
    for body in cases(120) {
        assert_compiles(format!("{ES3}void main() {{\n{body} }}"));
    }
}

#[test]
fn deep_calls_and_structs_are_compile_errors() {
    let mut calls = String::from("float f0(float x) { return x * 1.5; }\n");
    for i in 1..5000 {
        calls += &format!("float f{i}(float x) {{ return f{}(x); }}\n", i - 1);
    }
    let err = compile_error(format!(
        "{ES3}{calls}void main() {{ o = vec4(f4999(1.0)); }}"
    ));
    assert!(err.contains("function"), "{err}");
    let mut doubling = String::from("float f0(float x) { return x * 1.5; }\n");
    for i in 1..60 {
        doubling += &format!(
            "float f{i}(float x) {{ return f{0}(x) + f{0}(-x); }}\n",
            i - 1
        );
    }
    let err = compile_error(format!(
        "{ES3}{doubling}void main() {{ o = vec4(f59(1.0)); }}"
    ));
    assert!(err.contains("complex"), "{err}");
    let mut structs = String::from("struct S0 { float x; };\n");
    for i in 1..10 {
        structs += &format!("struct S{i} {{ S{} a[2]; }};\n", i - 1);
    }
    let err = compile_error(format!("{ES3}{structs}void main() {{ o = vec4(1.0); }}"));
    assert!(err.contains("nested"), "{err}");
}

/// Shaders that only blow up once every call and branch is expanded.
#[test]
fn oversized_lane_programs_are_link_errors() {
    let body = "if (uv.x > a[i]) a[i] = uv.y; else a[i + 1] = uv.x; ".repeat(400);
    let src = format!(
        "{ES3}in vec2 uv; uniform int i; float a[8192]; void main() {{ {body} o = vec4(a[3]); }}"
    );
    let compiled = compile(&src, Stage::Fragment);
    let identity: Vec<u32> = (0..16).collect();
    let wiring = Wiring {
        uniforms: &identity,
        attribs: &[],
        varyings: vec![true; 2],
    };
    let err = LaneProgram::compile(&compiled, &wiring).err();
    assert!(err.is_some_and(|e| e.contains("complex")));
}
