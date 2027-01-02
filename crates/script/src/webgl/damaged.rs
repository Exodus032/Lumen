//! Shaders and compressed texture blocks, damaged.

use lumen_damage::Check;

use super::exec::{LaneProgram, Machine};
use super::lanes::ALL;
use super::lower::Wiring;
use super::vm::Stage;
use super::{bc, glsl, tex};
use crate::worker::WORKER_STACK_SIZE;

const VERTEX: &str = "attribute vec4 p; attribute vec2 t; uniform mat4 m; varying vec2 v; varying float w[2];\n\
#define SCALE(x) ((x) * 2.0)\n#if defined(GL_ES) && __VERSION__ >= 100\nprecision highp float;\n#else\n#error no\n#endif\n\
struct L { vec3 d; float s; }; uniform L l[2];\n\
void main() { v = t.yx; for (int i = 0; i < 2; i++) { w[i] = dot(l[i].d, p.xyz) * SCALE(l[i].s); }\n\
gl_PointSize = 2.0; gl_Position = m * p; }";

const FRAGMENT: &str = "#version 300 es\nprecision mediump float; in vec2 v; flat in int k; uniform sampler2D s; uniform samplerCube c;\n\
layout(std140) uniform B { mat3 a; vec4 b[3]; float f; } u; layout(location = 0) out vec4 o; const int N = 1 << 2;\n\
float g(inout float x, vec2 y) { x += y.x; return x > 1. ? x / 3. : -x; }\n\
void main() { float a[N]; int i = 0; do { a[i] = float(i % 3); i++; } while (i < N); vec3 q = u.a * vec3(v, 1);\n\
switch (k) { case 1: q.xy *= 2.; break; default: q = cross(q, u.b[k & 1].xyz); }\n\
if (q.x < 0.0 || !(q.y != q.y)) discard; o = texture(s, v) + textureLod(c, q, 1.0) * g(a[1], dFdx(v)); o.w = uintBitsToFloat(7u); }";

fn compile(source: &str, stage: Stage) {
    let Ok(shader) = glsl::compile(source, stage) else {
        return;
    };
    let identity: Vec<u32> = (0..shader.uniform_slots.max(16)).collect();
    let wiring = Wiring {
        uniforms: &identity,
        attribs: &identity,
        varyings: vec![true; shader.varying_slots as usize],
    };
    let Ok(program) = LaneProgram::compile(&shader, &wiring) else {
        return;
    };
    let uniforms = vec![1.0; shader.uniform_slots as usize];
    let values = program.uniform_values(&uniforms, [1.0; 2], 0);
    let mut machine = Machine::new(&program, &uniforms, &values, &[], stage == Stage::Fragment);
    machine.limit = 1000;
    machine.run(ALL);
}

/// Branches that each keep a copy of many variables.
fn branches() -> String {
    let returns: String = (1..3000)
        .map(|i| format!("if (u == {i}.) return;"))
        .collect();
    let locals = "float a[16000], b[16000], c[16000], d[16000];";
    format!(
        "precision highp float; float u; void main() {{ {locals} u = gl_FragCoord.x; {returns} }}"
    )
}

const WORDS: [&str; 28] = [
    "(",
    ")",
    "{",
    "}",
    "[",
    "]",
    ";",
    ",",
    "?",
    ":",
    "=",
    "+",
    "-",
    "!",
    "<<",
    "%",
    "0",
    "2147483647",
    "vec3(",
    "mat2x3",
    "float ",
    "int ",
    "const ",
    "for(;;)",
    "return ",
    "\n#define A A\n",
    "\n#if 1/0\n",
    "v.xyxy",
];

lumen_damage::checks! {
    glsl_vertex => Check::texts(&[VERTEX])
        .words(&WORDS)
        .stack(WORKER_STACK_SIZE >> 10)
        .memory(256)
        .time(3000)
        .quick(1000)
        .run_text(|text| compile(text, Stage::Vertex));
    glsl_fragment => Check::texts(&[FRAGMENT])
        .words(&WORDS)
        .stack(WORKER_STACK_SIZE >> 10)
        .memory(256)
        .time(3000)
        .quick(1000)
        .run_text(|text| compile(text, Stage::Fragment));
    glsl_branches => Check::texts(&[&branches()])
        .stack(WORKER_STACK_SIZE >> 10)
        .memory(256)
        .time(3000)
        .quick(1)
        .run_text(|text| compile(text, Stage::Fragment));
    // Two bytes choose format and size, the rest are blocks.
    texture_blocks => Check::new([(0..=255).collect::<Vec<u8>>()])
        .memory(4)
        .quick(4000)
        .run(|data| {
            let [kind, side, blocks @ ..] = data else { return };
            let formats: Vec<u32> = bc::EXTENSIONS.iter().flat_map(|e| e.1).copied().collect();
            let format = formats[usize::from(*kind) % formats.len()];
            let (w, h) = (1 + u32::from(side & 15), 1 + u32::from(side >> 4));
            let info = bc::info(format).expect("a format");
            let mut image = tex::Image::new(info, w, h, 1).expect("small");
            bc::decode(&mut image, [0, 0, 0, w, h, 1], blocks);
        });
}
