//! Direct unit tests of the GLSL ES compiler and the shader VM (the JS-level
//! end-to-end tests live in `tests/webgl.rs`).

use super::glsl;
use super::tex::{self, Image, Texels};
use super::vm::{Base, Dim, FragInputs, Sampler, SamplerKind, Stage, Vm};

fn compile(src: &str, stage: Stage) -> super::vm::Compiled {
    glsl::compile(src, stage).unwrap_or_else(|e| panic!("compile failed: {e}\n{src}"))
}

fn identity_map(n: u32) -> Vec<u32> {
    (0..n).collect()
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
    let uniforms: Vec<f32> = vec![0.0; compiled.uniform_slots as usize];
    let map = identity_map(compiled.uniform_slots);
    let mut vm = Vm::new(&compiled, &uniforms, &map, &compiled.consts, &[], &[]);
    vm.frag = FragInputs {
        coord: [1.0, 2.0, 0.5, 1.0],
        ..FragInputs::default()
    };
    let out = vm.run();
    assert!(!out.discarded);
    let color = vm.frag_color(0).unwrap();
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
    let uniforms = vec![0.125f32; compiled.uniform_slots as usize];
    let map = identity_map(compiled.uniform_slots);
    let mut vm = Vm::new(&compiled, &uniforms, &map, &compiled.consts, &[], &[]);
    for _ in 0..2 {
        vm.run();
        assert_eq!(vm.frag_color(0).unwrap(), [0.25, 0.5, 0.25, 0.0]);
    }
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
    let map = identity_map(compiled.uniform_slots);
    let attrib_map = vec![0u32];
    let mut vm = Vm::new(
        &compiled,
        &uniforms,
        &map,
        &compiled.consts,
        &attrib_map,
        &[],
    );
    let mut attribs = vec![[0.0f32; 4]; 16];
    attribs[0] = [1.0, 2.0, 3.0, 1.0];
    vm.attribs = attribs;
    let out = vm.run();
    assert_eq!(out.position, [6.0, 8.0, 10.0, 1.0]);
    assert_eq!(out.point_size, 4.0);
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
    let uniforms: Vec<f32> = vec![0.0; compiled.uniform_slots as usize];
    let map = identity_map(compiled.uniform_slots);
    let mut vm = Vm::new(&compiled, &uniforms, &map, &compiled.consts, &[], &[]);
    vm.run();
    assert_eq!(vm.frag_color(0).unwrap(), [1.0, 0.5, 0.0, 1.0]);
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
    let uniforms: Vec<f32> = Vec::new();
    let map = Vec::new();
    let mut vm = Vm::new(&compiled, &uniforms, &map, &compiled.consts, &[], &[]);
    vm.run();
    let color = vm.frag_color(0).unwrap();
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
    let uniforms = vec![0.0f32];
    let map = identity_map(1);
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
        compare: None,
    };
    let samplers = vec![Some(sampler), None, None, None];
    let mut vm = Vm::new(&compiled, &uniforms, &map, &compiled.consts, &[], &samplers);
    vm.run();
    assert_eq!(vm.frag_color(0).unwrap(), [0.0, 0.0, 1.0, 1.0]);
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
    let uniforms: Vec<f32> = Vec::new();
    let map = Vec::new();
    let mut vm = Vm::new(&compiled, &uniforms, &map, &compiled.consts, &[], &[]);
    vm.run();
    let c = vm.frag_color(0).unwrap();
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
    let uniforms: Vec<f32> = Vec::new();
    let map = Vec::new();
    let make = || Vm::new(&compiled, &uniforms, &map, &compiled.consts, &[], &[]);
    let mut lanes = [make(), make(), make(), make()];
    // v = (0.5 * x, 0.25 * window y); lanes 2 and 3 are one row lower.
    for (l, lane) in lanes.iter_mut().enumerate() {
        let (x, row) = ((l & 1) as f32, (l >> 1) as f32);
        lane.varyings_in = vec![0.5 * x, 0.25 * (10.0 - row)];
    }
    super::vm::run_quad(&mut lanes);
    for lane in &lanes {
        assert_eq!(lane.frag_color(0).unwrap(), [0.5, 0.25, 1.5, 0.0]);
    }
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
    let uniforms: Vec<f32> = Vec::new();
    let map = Vec::new();
    let mut vm = Vm::new(&compiled, &uniforms, &map, &compiled.consts, &[], &[]);
    vm.run();
    let c = vm.frag_color(0).unwrap();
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
    let uniforms: Vec<f32> = Vec::new();
    let map = Vec::new();
    let mut vm = Vm::new(&compiled, &uniforms, &map, &compiled.consts, &[], &[]);
    vm.run();
    assert_eq!(vm.frag_color(0).unwrap(), [1.0, 1.0, 0.0, 1.0]);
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
    let uniforms: Vec<f32> = Vec::new();
    let map = Vec::new();
    let attribs = identity_map(1);
    let mut vm = Vm::new(&compiled, &uniforms, &map, &compiled.consts, &attribs, &[]);
    vm.run();
    let v = &vm.varyings_out;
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
