//! Software WebGL 1.0: context creation, shader compilation errors, the
//! GLSL compiler/interpreter and the CPU rasterizer (via `readPixels`).

mod support;

use support::*;

fn jstr(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn ctx_setup(width: u32, height: u32) -> Fixture {
    let mut f = fixture();
    f.run(&format!(
        "globalThis.c = document.createElement('canvas'); \
         c.width = {width}; c.height = {height}; \
         globalThis.gl = c.getContext('webgl');"
    ));
    f
}

fn make_program(f: &mut Fixture, vs: &str, fs: &str) -> bool {
    let vs_json = jstr(vs);
    let fs_json = jstr(fs);
    f.run(&format!(
        "globalThis.p = gl.createProgram(); \
         globalThis.vs = gl.createShader(gl.VERTEX_SHADER); \
         gl.shaderSource(vs, {vs_json}); gl.compileShader(vs); \
         globalThis.fs = gl.createShader(gl.FRAGMENT_SHADER); \
         gl.shaderSource(fs, {fs_json}); gl.compileShader(fs); \
         gl.attachShader(p, vs); gl.attachShader(p, fs); gl.linkProgram(p); \
         gl.useProgram(p);"
    ));
    f.eval("!!gl.getProgramParameter(p, gl.LINK_STATUS)") == "true"
}

fn pixel(f: &mut Fixture, x: i32, y: i32) -> String {
    f.eval(&format!(
        "(() => {{ const o = new Uint8Array(4); \
           gl.readPixels({x}, c.height - 1 - {y}, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, o); \
           return o[0] + ',' + o[1] + ',' + o[2] + ',' + o[3]; }})()"
    ))
}

#[test]
fn context_creation_and_constants() {
    let mut f = ctx_setup(32, 32);
    assert_eq!(
        f.eval(
            "(() => { const d = document.createElement('canvas'); \
               const g = d.getContext('webgl'); \
               return [!!g, g === d.getContext('webgl'), \
                 d.getContext('2d'), typeof g.getParameter, \
                 WebGLRenderingContext.TRIANGLES, g.COLOR_BUFFER_BIT].join(','); })()"
        ),
        "true,true,,function,4,16384"
    );
    assert_eq!(
        f.eval("(() => { try { return [!!gl, gl.MAX_TEXTURE_SIZE, String(gl.getParameter(gl.MAX_TEXTURE_SIZE))].join('|'); } catch (e) { return 'ERR ' + e; } })()"),
        "true|3379|8192"
    );
    assert_eq!(f.eval("gl.getError()"), "0");
    // Chrome's precision formats: highp floats (three.js picks its precision
    // from them), 32-bit ints, INVALID_ENUM for other enums.
    assert_eq!(
        f.eval(
            "(() => { const h = gl.getShaderPrecisionFormat(gl.FRAGMENT_SHADER, gl.HIGH_FLOAT), \
               i = gl.getShaderPrecisionFormat(gl.VERTEX_SHADER, gl.LOW_INT); \
               return [h.rangeMin, h.rangeMax, h.precision, i.rangeMax, i.precision, \
                 gl.getShaderPrecisionFormat(1, 2), gl.getError()].join(','); })()"
        ),
        "127,127,23,30,0,,1280"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn shader_compile_errors_reach_the_info_log() {
    let mut f = ctx_setup(16, 16);
    f.run(
        "globalThis.s = gl.createShader(gl.FRAGMENT_SHADER); \
         gl.shaderSource(s, 'void main() { gl_FragColor = vec4(oops); }'); \
         gl.compileShader(s);",
    );
    assert_eq!(
        f.eval("gl.getShaderParameter(s, gl.COMPILE_STATUS)"),
        "false"
    );
    assert_eq!(
        f.eval("gl.getShaderInfoLog(s).length > 0"),
        "true",
        "info log should not be empty, got {:?}",
        f.eval("gl.getShaderInfoLog(s)")
    );
}

#[test]
fn clears_to_the_clear_color() {
    let mut f = ctx_setup(16, 16);
    f.run("gl.clearColor(0.2, 0.4, 0.6, 1.0); gl.clear(gl.COLOR_BUFFER_BIT);");
    assert_eq!(pixel(&mut f, 8, 8), "51,102,153,255");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn triangle_rasterizes_with_a_vertex_shader() {
    let mut f = ctx_setup(64, 64);
    assert!(
        make_program(
            &mut f,
            "attribute vec2 pos; void main() { gl_Position = vec4(pos, 0.0, 1.0); }",
            "precision mediump float; void main() { gl_FragColor = vec4(0.0, 1.0, 0.0, 1.0); }"
        ),
        "link failed: {}",
        f.eval("gl.getProgramInfoLog(p)")
    );
    f.run(
        "globalThis.buf = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, buf); \
         gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1,-1, 1,-1, -1,1]), gl.STATIC_DRAW); \
         const loc = gl.getAttribLocation(p, 'pos'); \
         gl.enableVertexAttribArray(loc); \
         gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0); \
         gl.clearColor(0, 0, 1, 1); gl.clear(gl.COLOR_BUFFER_BIT); \
         gl.drawArrays(gl.TRIANGLES, 0, 3);",
    );
    // Inside the lower-left triangle half; outside to the right of x = y.
    assert_eq!(pixel(&mut f, 16, 40), "0,255,0,255");
    assert_eq!(pixel(&mut f, 50, 10), "0,0,255,255");
    assert_eq!(pixel(&mut f, 60, 4), "0,0,255,255");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// An indexed mesh large enough to shade its vertices once each and its
/// fragments in row bands on several threads; a 20-slot uniform array and a
/// plain global feed the color.
#[test]
fn indexed_mesh_shades_shared_vertices() {
    let mut f = ctx_setup(128, 128);
    assert!(
        make_program(
            &mut f,
            "attribute vec2 pos; uniform vec4 tint[5]; varying vec4 col; vec2 uv; \
             void main() { uv = pos * 0.5 + 0.5; col = vec4(uv, 0.0, 1.0) + tint[4]; \
               gl_Position = vec4(pos, 0.0, 1.0); }",
            "precision mediump float; varying vec4 col; void main() { gl_FragColor = col; }"
        ),
        "link failed: {}",
        f.eval("gl.getProgramInfoLog(p)")
    );
    f.run(
        "const n = 40, v = [], idx = []; \
         for (let y = 0; y <= n; y++) for (let x = 0; x <= n; x++) v.push(x / n * 2 - 1, y / n * 2 - 1); \
         for (let y = 0; y < n; y++) for (let x = 0; x < n; x++) { const a = y * (n + 1) + x; idx.push(a, a + 1, a + n + 1, a + 1, a + n + 2, a + n + 1); } \
         gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer()); \
         gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(v), gl.STATIC_DRAW); \
         gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, gl.createBuffer()); \
         gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, new Uint16Array(idx), gl.STATIC_DRAW); \
         const loc = gl.getAttribLocation(p, 'pos'); \
         gl.enableVertexAttribArray(loc); \
         gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0); \
         const t = new Float32Array(20); t[18] = 0.5; \
         gl.uniform4fv(gl.getUniformLocation(p, 'tint'), t); \
         gl.drawElements(gl.TRIANGLES, idx.length, gl.UNSIGNED_SHORT, 0);",
    );
    // Pixel (32, 80) from the top: uv ≈ (0.254, 0.371), blue 0.5 from the tint.
    let px: Vec<i32> = pixel(&mut f, 32, 80)
        .split(',')
        .map(|v| v.parse().unwrap())
        .collect();
    assert!(
        (px[0] - 65).abs() <= 2 && (px[1] - 95).abs() <= 2 && (px[2] - 128).abs() <= 1,
        "{px:?}"
    );
    assert_eq!(px[3], 255);
    // Another band: (100, 120) → uv ≈ (0.785, 0.059).
    let px: Vec<i32> = pixel(&mut f, 100, 120)
        .split(',')
        .map(|v| v.parse().unwrap())
        .collect();
    assert!(
        (px[0] - 200).abs() <= 2 && (px[1] - 15).abs() <= 2 && (px[2] - 128).abs() <= 1,
        "{px:?}"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn textured_quad_samples_rgba_textures() {
    let mut f = ctx_setup(64, 64);
    assert!(
        make_program(
            &mut f,
            "attribute vec2 pos; attribute vec2 uv; varying vec2 vuv; \
             void main() { vuv = uv; gl_Position = vec4(pos, 0.0, 1.0); }",
            "precision mediump float; uniform sampler2D tex; varying vec2 vuv; \
             void main() { gl_FragColor = texture2D(tex, vuv); }"
        ),
        "link failed: {}",
        f.eval("gl.getProgramInfoLog(p)")
    );
    f.run(
        "globalThis.buf = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, buf); \
         gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([ \
           -1,-1, 0,0,  1,-1, 1,0,  -1,1, 0,1,  1,1, 1,1 ]), gl.STATIC_DRAW); \
         const pl = gl.getAttribLocation(p, 'pos'); \
         gl.enableVertexAttribArray(pl); gl.vertexAttribPointer(pl, 2, gl.FLOAT, false, 16, 0); \
         const ul = gl.getAttribLocation(p, 'uv'); \
         gl.enableVertexAttribArray(ul); gl.vertexAttribPointer(ul, 2, gl.FLOAT, false, 16, 8); \
         globalThis.tex = gl.createTexture(); gl.bindTexture(gl.TEXTURE_2D, tex); \
         gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, 2, 2, 0, gl.RGBA, gl.UNSIGNED_BYTE, \
           new Uint8Array([255,0,0,255, 0,255,0,255, 0,0,255,255, 255,255,0,255])); \
         gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST); \
         gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST); \
         gl.uniform1i(gl.getUniformLocation(p, 'tex'), 0); \
         gl.clearColor(0, 0, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT); \
         gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);",
    );
    let bottom_left = pixel(&mut f, 4, 60);
    let bottom_right = pixel(&mut f, 60, 60);
    assert_eq!(bottom_left, "255,0,0,255");
    assert_eq!(bottom_right, "0,255,0,255");
    let top_left = pixel(&mut f, 4, 4);
    let top_right = pixel(&mut f, 60, 4);
    assert_eq!(top_left, "0,0,255,255");
    assert_eq!(top_right, "255,255,0,255");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn functions_loops_and_builtins_run_per_fragment() {
    let mut f = ctx_setup(32, 32);
    assert!(
        make_program(
            &mut f,
            "attribute vec2 pos; void main() { gl_Position = vec4(pos, 0.0, 1.0); }",
            "precision highp float; \
             float wave(float x) { float v = 0.0; for (int i = 0; i < 4; i++) { \
                 v += sin(x * float(i) + 1.0) * 0.25; } return v; } \
             void main() { float w = clamp(wave(gl_FragCoord.x * 0.1), -1.0, 1.0); \
                 gl_FragColor = vec4(w * 0.5 + 0.5, 0.25, 0.75, 1.0); }"
        ),
        "link failed: {}",
        f.eval("gl.getProgramInfoLog(p)")
    );
    f.run(
        "globalThis.buf = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, buf); \
         gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1,-1, 3,-1, -1,3]), gl.STATIC_DRAW); \
         const loc = gl.getAttribLocation(p, 'pos'); \
         gl.enableVertexAttribArray(loc); gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0); \
         gl.drawArrays(gl.TRIANGLES, 0, 3);",
    );
    let a = pixel(&mut f, 4, 16);
    let b = pixel(&mut f, 20, 16);
    assert_ne!(a, b, "the fragment shader should vary across x");
    assert_eq!(a.split(',').nth(1), Some("64"));
    assert_eq!(a.split(',').nth(2), Some("191"));
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn points_use_gl_point_size_and_point_coord() {
    let mut f = ctx_setup(32, 32);
    assert!(
        make_program(
            &mut f,
            "attribute vec2 pos; void main() { gl_PointSize = 8.0; \
             gl_Position = vec4(pos, 0.0, 1.0); }",
            "precision mediump float; void main() { \
               float r = length(gl_PointCoord - vec2(0.5)); \
               gl_FragColor = vec4(0.0, r * 2.0, 0.0, 1.0); }"
        ),
        "link failed: {}",
        f.eval("gl.getProgramInfoLog(p)")
    );
    f.run(
        "globalThis.buf = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, buf); \
         gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([0, 0]), gl.STATIC_DRAW); \
         const loc = gl.getAttribLocation(p, 'pos'); \
         gl.enableVertexAttribArray(loc); gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0); \
         gl.clearColor(0, 0, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT); \
         gl.drawArrays(gl.POINTS, 0, 1);",
    );
    // The centre of the 8px point is nearly black, the edge brighter green.
    let center = pixel(&mut f, 16, 16);
    let edge = pixel(&mut f, 13, 13);
    assert_eq!(center.split(',').next(), Some("0"));
    assert_ne!(center, edge);
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

#[test]
fn uniform_matrices_and_swizzles() {
    let mut f = ctx_setup(48, 48);
    assert!(
        make_program(
            &mut f,
            "attribute vec2 pos; uniform mat4 m; varying vec2 vv; \
             void main() { vec4 p = m * vec4(pos, 0.0, 1.0); vv = p.xy; \
             gl_Position = vec4(p.xy, 0.0, 1.0); }",
            "precision mediump float; varying vec2 vv; \
             void main() { gl_FragColor = vec4(vv.x * 0.5 + 0.5, vv.y * 0.5 + 0.5, 0.3, 1.0); }"
        ),
        "link failed: {}",
        f.eval("gl.getProgramInfoLog(p)")
    );
    f.run(
        "globalThis.buf = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, buf); \
         gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1,-1, 3,-1, -1,3]), gl.STATIC_DRAW); \
         const loc = gl.getAttribLocation(p, 'pos'); \
         gl.enableVertexAttribArray(loc); gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0); \
         const ml = gl.getUniformLocation(p, 'm'); \
         gl.uniformMatrix4fv(ml, false, new Float32Array([ \
           1,0,0,0, 0,1,0,0, 0,0,1,0, 0.5,0,0,1 ])); \
         gl.drawArrays(gl.TRIANGLES, 0, 3);",
    );
    let left = pixel(&mut f, 6, 24);
    let right = pixel(&mut f, 42, 24);
    assert_ne!(left, right);
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

fn ctx2_setup(width: u32, height: u32) -> Fixture {
    let mut f = fixture();
    f.run(&format!(
        "globalThis.c = document.createElement('canvas'); \
         c.width = {width}; c.height = {height}; \
         globalThis.gl = c.getContext('webgl2');"
    ));
    f
}

/// `#version 300 es` with `in`/`out`, `layout(location)`, a vertex array
/// object and a std140 uniform block fed by `bindBufferBase`.
#[test]
fn webgl2_triangle_with_vao_and_uniform_block() {
    let mut f = ctx2_setup(64, 64);
    assert_eq!(
        f.eval(
            "[gl instanceof WebGL2RenderingContext, gl instanceof WebGLRenderingContext, \
              gl.getParameter(gl.VERSION), gl.getParameter(gl.SHADING_LANGUAGE_VERSION), \
              gl.getParameter(gl.MAX_DRAW_BUFFERS), gl.getParameter(gl.MAX_UNIFORM_BUFFER_BINDINGS), \
              gl.getParameter(gl.UNIFORM_BUFFER_OFFSET_ALIGNMENT), c.getContext('webgl'), \
              gl.getSupportedExtensions().includes('EXT_color_buffer_float')].join('|')"
        ),
        "true|false|WebGL 2.0 (OpenGL ES 3.0 Chromium)|WebGL GLSL ES 3.00 (OpenGL ES GLSL ES 3.0 Chromium)|8|24|256||true"
    );
    assert!(
        make_program(
            &mut f,
            "#version 300 es\nlayout(location = 2) in vec2 pos;\n\
             layout(std140) uniform Style { vec4 tint; float scale; vec2 offset; } style;\n\
             void main() { gl_Position = vec4(pos * style.scale + style.offset, 0.0, 1.0); }",
            "#version 300 es\nprecision highp float;\n\
             layout(std140) uniform Style { vec4 tint; float scale; vec2 offset; } style;\n\
             out vec4 color; void main() { color = style.tint; }"
        ),
        "link failed: {}",
        f.eval("gl.getProgramInfoLog(p)")
    );
    f.run(
        "globalThis.vao = gl.createVertexArray(); gl.bindVertexArray(vao); \
         gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer()); \
         gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1,-1, 1,-1, -1,1]), gl.STATIC_DRAW); \
         gl.enableVertexAttribArray(2); gl.vertexAttribPointer(2, 2, gl.FLOAT, false, 0, 0); \
         gl.bindVertexArray(null); \
         globalThis.bi = gl.getUniformBlockIndex(p, 'Style'); \
         gl.uniformBlockBinding(p, bi, 3); \
         const ubo = gl.createBuffer(); gl.bindBuffer(gl.UNIFORM_BUFFER, ubo); \
         gl.bufferData(gl.UNIFORM_BUFFER, new Float32Array([1, 0.5, 0, 1,  1, 0, 0, 0]), gl.DYNAMIC_DRAW); \
         gl.bindBufferBase(gl.UNIFORM_BUFFER, 3, ubo); \
         gl.clearColor(0, 0, 1, 1); gl.clear(gl.COLOR_BUFFER_BIT); \
         gl.bindVertexArray(vao); gl.drawArrays(gl.TRIANGLES, 0, 3);",
    );
    assert_eq!(pixel(&mut f, 16, 40), "255,128,0,255");
    assert_eq!(pixel(&mut f, 50, 10), "0,0,255,255");
    assert_eq!(
        f.eval(
            "(() => { const idx = gl.getUniformIndices(p, ['Style.scale', 'Style.offset']); \
             return [bi, gl.getActiveUniformBlockParameter(p, bi, gl.UNIFORM_BLOCK_DATA_SIZE), \
              gl.getActiveUniformBlockParameter(p, bi, gl.UNIFORM_BLOCK_BINDING), \
              gl.getActiveUniforms(p, idx, gl.UNIFORM_OFFSET).join(','), \
              gl.getParameter(gl.VERTEX_ARRAY_BINDING) === vao, gl.getError()].join('|'); })()"
        ),
        "0|32|3|16,24|true|0"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// `drawArraysInstanced` with a per-instance offset/colour attribute
/// (`vertexAttribDivisor`) and `gl_InstanceID`.
#[test]
fn webgl2_instanced_quads() {
    let mut f = ctx2_setup(64, 64);
    assert!(
        make_program(
            &mut f,
            "#version 300 es\nin vec2 pos; in vec2 offset; in vec3 tint; flat out vec3 vTint; flat out int vId;\n\
             void main() { vTint = tint; vId = gl_InstanceID; gl_Position = vec4(pos * 0.25 + offset, 0.0, 1.0); }",
            "#version 300 es\nprecision highp float; flat in vec3 vTint; flat in int vId; out vec4 o;\n\
             void main() { o = vec4(vTint, float(vId) / 3.0); }"
        ),
        "link failed: {}",
        f.eval("gl.getProgramInfoLog(p)")
    );
    f.run(
        "const quad = new Float32Array([-1,-1, 1,-1, -1,1, -1,1, 1,-1, 1,1]); \
         const inst = new Float32Array([-0.5,-0.5, 1,0,0,  0.5,-0.5, 0,1,0,  -0.5,0.5, 0,0,1,  0.5,0.5, 1,1,1]); \
         gl.bindVertexArray(gl.createVertexArray()); \
         gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer()); gl.bufferData(gl.ARRAY_BUFFER, quad, gl.STATIC_DRAW); \
         const lp = gl.getAttribLocation(p, 'pos'), lo = gl.getAttribLocation(p, 'offset'), lt = gl.getAttribLocation(p, 'tint'); \
         gl.enableVertexAttribArray(lp); gl.vertexAttribPointer(lp, 2, gl.FLOAT, false, 0, 0); \
         gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer()); gl.bufferData(gl.ARRAY_BUFFER, inst, gl.STATIC_DRAW); \
         gl.enableVertexAttribArray(lo); gl.vertexAttribPointer(lo, 2, gl.FLOAT, false, 20, 0); gl.vertexAttribDivisor(lo, 1); \
         gl.enableVertexAttribArray(lt); gl.vertexAttribPointer(lt, 3, gl.FLOAT, false, 20, 8); gl.vertexAttribDivisor(lt, 1); \
         gl.clearColor(0, 0, 0, 0); gl.clear(gl.COLOR_BUFFER_BIT); \
         gl.drawArraysInstanced(gl.TRIANGLES, 0, 6, 4);",
    );
    // Instance centres (GL y up): bottom-left red, bottom-right green,
    // top-left blue, top-right white; pixel rows count from the top.
    assert_eq!(pixel(&mut f, 16, 48), "255,0,0,0");
    assert_eq!(pixel(&mut f, 48, 48), "0,255,0,85");
    assert_eq!(pixel(&mut f, 16, 16), "0,0,255,170");
    assert_eq!(pixel(&mut f, 48, 16), "255,255,255,255");
    assert_eq!(pixel(&mut f, 32, 32), "0,0,0,0");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Two colour attachments (RGBA8 and RGBA32F with EXT_color_buffer_float)
/// written by one draw through `drawBuffers`, read back per `readBuffer`;
/// then `blitFramebuffer` copies attachment 0 to the canvas (possible as
/// that one has no antialiasing).
#[test]
fn webgl2_mrt_float_targets_readpixels_and_blit() {
    let mut f = fixture();
    f.run(
        "globalThis.c = document.createElement('canvas'); c.width = c.height = 32; \
         globalThis.gl = c.getContext('webgl2', { antialias: false });",
    );
    assert!(
        make_program(
            &mut f,
            "#version 300 es\nin vec2 pos; out vec2 uv; void main() { uv = pos * 0.5 + 0.5; gl_Position = vec4(pos, 0.0, 1.0); }",
            "#version 300 es\nprecision highp float; in vec2 uv;\n\
             layout(location = 0) out vec4 c0; layout(location = 1) out vec4 c1;\n\
             void main() { c0 = vec4(0.25, 0.5, 1.0, 1.0); c1 = vec4(uv, -2.5, 1000.0); }"
        ),
        "link failed: {}",
        f.eval("gl.getProgramInfoLog(p)")
    );
    f.run(
        "gl.getExtension('EXT_color_buffer_float'); \
         globalThis.fb = gl.createFramebuffer(); gl.bindFramebuffer(gl.FRAMEBUFFER, fb); \
         const t0 = gl.createTexture(); gl.bindTexture(gl.TEXTURE_2D, t0); \
         gl.texStorage2D(gl.TEXTURE_2D, 1, gl.RGBA8, 16, 16); \
         const t1 = gl.createTexture(); gl.bindTexture(gl.TEXTURE_2D, t1); \
         gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA32F, 16, 16, 0, gl.RGBA, gl.FLOAT, null); \
         gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, t0, 0); \
         gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT1, gl.TEXTURE_2D, t1, 0); \
         globalThis.fbStatus = gl.checkFramebufferStatus(gl.FRAMEBUFFER); \
         gl.drawBuffers([gl.COLOR_ATTACHMENT0, gl.COLOR_ATTACHMENT1]); \
         gl.viewport(0, 0, 16, 16); \
         gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer()); \
         gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1,-1, 3,-1, -1,3]), gl.STATIC_DRAW); \
         gl.enableVertexAttribArray(0); gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0); \
         gl.drawArrays(gl.TRIANGLES, 0, 3);",
    );
    assert_eq!(f.eval("fbStatus"), "36053", "{:?}", f.errors());
    assert_eq!(
        f.eval(
            "(() => { const b = new Uint8Array(4); gl.readBuffer(gl.COLOR_ATTACHMENT0); \
             gl.readPixels(3, 3, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, b); \
             const fl = new Float32Array(4); gl.readBuffer(gl.COLOR_ATTACHMENT1); \
             gl.readPixels(12, 4, 1, 1, gl.RGBA, gl.FLOAT, fl); \
             return [Array.from(b).join(','), Array.from(fl).join(','), gl.getError()].join('|'); })()"
        ),
        "64,128,255,255|0.78125,0.28125,-2.5,1000|0"
    );
    // Float targets are incomplete without the extension in a fresh context.
    assert_eq!(
        f.eval(
            "(() => { const g = document.createElement('canvas').getContext('webgl2'); \
               const t = g.createTexture(); g.bindTexture(g.TEXTURE_2D, t); \
               g.texStorage2D(g.TEXTURE_2D, 1, g.RGBA32F, 4, 4); \
               g.bindFramebuffer(g.FRAMEBUFFER, g.createFramebuffer()); \
               g.framebufferTexture2D(g.FRAMEBUFFER, g.COLOR_ATTACHMENT0, g.TEXTURE_2D, t, 0); \
               return g.checkFramebufferStatus(g.FRAMEBUFFER) === g.FRAMEBUFFER_INCOMPLETE_ATTACHMENT; })()"
        ),
        "true"
    );
    f.run(
        "gl.readBuffer(gl.COLOR_ATTACHMENT0); gl.bindFramebuffer(gl.DRAW_FRAMEBUFFER, null); \
         gl.blitFramebuffer(0, 0, 16, 16, 0, 0, 32, 32, gl.COLOR_BUFFER_BIT, gl.NEAREST); \
         gl.bindFramebuffer(gl.FRAMEBUFFER, null);",
    );
    assert_eq!(pixel(&mut f, 20, 7), "64,128,255,255");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Integer, single-channel, 3D and array textures (`texelFetch`,
/// `textureSize`, `texture` on sampler3D/sampler2DArray), buffer copies
/// and readbacks.
#[test]
fn webgl2_texture_formats_and_buffer_copies() {
    let mut f = ctx2_setup(16, 16);
    assert!(
        make_program(
            &mut f,
            "#version 300 es\nin vec2 pos; void main() { gl_Position = vec4(pos, 0.0, 1.0); }",
            "#version 300 es\nprecision highp float; precision highp usampler2D; precision highp sampler3D; precision highp sampler2DArray;\n\
             uniform usampler2D ids; uniform sampler2D red; uniform sampler3D vol; uniform sampler2DArray layers; out vec4 o;\n\
             void main() { uint id = texelFetch(ids, ivec2(1, 0), 0).r; ivec2 sz = textureSize(red, 0);\n\
               float r = texture(red, vec2(0.75, 0.25)).r;\n\
               float v = texture(vol, vec3(0.5, 0.5, 0.75)).g;\n\
               float l = texture(layers, vec3(0.5, 0.5, 1.0)).b;\n\
               o = vec4(float(id) / 255.0, r * float(sz.x) / 4.0, v, l); }"
        ),
        "link failed: {}",
        f.eval("gl.getProgramInfoLog(p)")
    );
    f.run(
        "gl.pixelStorei(gl.UNPACK_ALIGNMENT, 1); \
         gl.activeTexture(gl.TEXTURE0); gl.bindTexture(gl.TEXTURE_2D, gl.createTexture()); \
         gl.texImage2D(gl.TEXTURE_2D, 0, gl.R32UI, 2, 1, 0, gl.RED_INTEGER, gl.UNSIGNED_INT, new Uint32Array([7, 51])); \
         gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST); gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST); \
         gl.activeTexture(gl.TEXTURE1); gl.bindTexture(gl.TEXTURE_2D, gl.createTexture()); \
         gl.texImage2D(gl.TEXTURE_2D, 0, gl.R8, 2, 2, 0, gl.RED, gl.UNSIGNED_BYTE, new Uint8Array([0, 204, 0, 0])); \
         gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST); gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST); \
         gl.activeTexture(gl.TEXTURE2); gl.bindTexture(gl.TEXTURE_3D, gl.createTexture()); \
         gl.texStorage3D(gl.TEXTURE_3D, 1, gl.RGBA8, 1, 1, 2); \
         gl.texSubImage3D(gl.TEXTURE_3D, 0, 0, 0, 0, 1, 1, 2, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array([0,0,0,255, 0,153,0,255])); \
         gl.texParameteri(gl.TEXTURE_3D, gl.TEXTURE_MIN_FILTER, gl.NEAREST); \
         gl.activeTexture(gl.TEXTURE3); gl.bindTexture(gl.TEXTURE_2D_ARRAY, gl.createTexture()); \
         gl.texImage3D(gl.TEXTURE_2D_ARRAY, 0, gl.RGBA8, 1, 1, 2, 0, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array([0,0,0,255, 0,0,102,255])); \
         gl.texParameteri(gl.TEXTURE_2D_ARRAY, gl.TEXTURE_MIN_FILTER, gl.NEAREST); \
         gl.uniform1i(gl.getUniformLocation(p, 'ids'), 0); gl.uniform1i(gl.getUniformLocation(p, 'red'), 1); \
         gl.uniform1i(gl.getUniformLocation(p, 'vol'), 2); gl.uniform1i(gl.getUniformLocation(p, 'layers'), 3); \
         gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer()); \
         gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1,-1, 3,-1, -1,3]), gl.STATIC_DRAW); \
         gl.enableVertexAttribArray(0); gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0); \
         gl.drawArrays(gl.TRIANGLES, 0, 3);",
    );
    assert_eq!(pixel(&mut f, 8, 8), "51,102,153,102");
    assert_eq!(
        f.eval(
            "(() => { const a = gl.createBuffer(), b = gl.createBuffer(); \
             gl.bindBuffer(gl.COPY_READ_BUFFER, a); gl.bufferData(gl.COPY_READ_BUFFER, new Uint8Array([1,2,3,4,5,6]), gl.STATIC_DRAW); \
             gl.bindBuffer(gl.COPY_WRITE_BUFFER, b); gl.bufferData(gl.COPY_WRITE_BUFFER, 8, gl.STATIC_DRAW); \
             gl.copyBufferSubData(gl.COPY_READ_BUFFER, gl.COPY_WRITE_BUFFER, 2, 4, 3); \
             const out = new Uint8Array(8); gl.getBufferSubData(gl.COPY_WRITE_BUFFER, 0, out); \
             return [Array.from(out).join(','), gl.getError()].join('|'); })()"
        ),
        "0,0,0,0,3,4,5,0|0"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Programs compiled to WebAssembly hand over all of their memory from the
/// picture on: only the picture is read, however it lies there.
#[test]
fn uploads_read_no_more_than_the_picture() {
    let mut f = ctx2_setup(4, 4);
    let out = f.eval(
        "(() => { const heap = new Uint8Array(64 << 20); \
         heap.set([9,9,9,9, 10,20,30,255, 9,9,9,9, 9,9,9,9, 40,50,60,255], 4096); \
         gl.bindTexture(gl.TEXTURE_2D, gl.createTexture()); \
         gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, 1, 2, 0, gl.RGBA, gl.UNSIGNED_BYTE, null); \
         gl.pixelStorei(gl.UNPACK_ROW_LENGTH, 3); gl.pixelStorei(gl.UNPACK_SKIP_PIXELS, 1); \
         const start = Date.now(); \
         for (let i = 0; i < 400; i++) \
           gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, 1, 2, gl.RGBA, gl.UNSIGNED_BYTE, heap, 4096); \
         const quick = Date.now() - start < 2000; \
         gl.bindFramebuffer(gl.FRAMEBUFFER, gl.createFramebuffer()); \
         gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, gl.getParameter(gl.TEXTURE_BINDING_2D), 0); \
         const o = new Uint8Array(8); gl.readPixels(0, 0, 1, 2, gl.RGBA, gl.UNSIGNED_BYTE, o); \
         const fine = gl.getError(); \
         gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, 1, 2, gl.RGBA, gl.UNSIGNED_BYTE, heap, heap.length - 16); \
         return [o.join(','), fine, gl.getError(), quick].join('|'); })()",
    );
    assert_eq!(out, "10,20,30,255,40,50,60,255|0|1282|true");
}

/// Integer uniforms, attributes, textures, targets and transform feedback
/// keep all 32 bits, and calls of the wrong type or size fail; the expected
/// text is Chrome's.
#[test]
fn webgl2_integers_and_transform_feedback_match_chrome() {
    let mut f = fixture();
    let got = f.eval(
        r#"(() => {
            const gl = document.createElement('canvas').getContext('webgl2');
            const program = (vs, fs, feedback, mode) => {
              const p = gl.createProgram();
              for (const [type, src] of [[gl.VERTEX_SHADER, vs], [gl.FRAGMENT_SHADER, fs]]) {
                const s = gl.createShader(type); gl.shaderSource(s, '#version 300 es\n' + src); gl.compileShader(s);
                if (!gl.getShaderParameter(s, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(s));
                gl.attachShader(p, s);
              }
              if (feedback) gl.transformFeedbackVaryings(p, feedback, mode);
              gl.linkProgram(p);
              if (!gl.getProgramParameter(p, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(p));
              gl.useProgram(p);
              return p;
            };
            const out = [];
            const p = program(
              `in vec2 pos; in uvec2 key; in int bias; flat out uvec2 vKey; flat out int vBias;
               void main() { vKey = key; vBias = bias; gl_Position = vec4(pos, 0.0, 1.0); }`,
              `precision highp float; precision highp int; precision highp usampler2D;
               uniform uint seed; uniform ivec2 pair; uniform usampler2D map; uniform float f; uniform bool b;
               flat in uvec2 vKey; flat in int vBias; out uvec4 o;
               uint hash(uint x) { x ^= x >> 16u; x *= 0x85ebca6bu; x ^= x >> 13u; x *= 0xc2b2ae35u; return x ^ (x >> 16u); }
               void main() { uvec4 t = texelFetch(map, ivec2(0), 0);
                 o = uvec4(hash(seed ^ vKey.x), uint(vBias) + t.x, uint(pair.x) * vKey.y, floatBitsToUint(f) + (b ? 1u : 0u)); }`);
            const at = n => gl.getUniformLocation(p, n);
            gl.uniform1ui(at('seed'), 4000000001); gl.uniform2iv(at('pair'), [-2147483648, -7]);
            gl.uniform1f(at('f'), 1.1); gl.uniform1i(at('b'), 5);
            out.push(gl.getUniform(p, at('seed')), Array.from(gl.getUniform(p, at('pair'))), gl.getUniform(p, at('b')), gl.getError());
            gl.uniform1f(at('seed'), 1); out.push(gl.getError());
            gl.uniform1i(at('f'), 1); out.push(gl.getError());
            gl.uniform1ui(at('map'), 0); out.push(gl.getError());
            const tex = (format, w, h, data) => {
              gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
              gl.texImage2D(gl.TEXTURE_2D, 0, format, w, h, 0, gl.RGBA_INTEGER, gl.UNSIGNED_INT, data);
              gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
              gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
            };
            tex(gl.RGBA32UI, 4, 4, null);
            gl.bindFramebuffer(gl.FRAMEBUFFER, gl.createFramebuffer());
            gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, gl.getParameter(gl.TEXTURE_BINDING_2D), 0);
            gl.clearBufferuiv(gl.COLOR, 0, [4294967295, 16777217, 0, 3]);
            const read = () => { const v = new Uint32Array(4); gl.readPixels(1, 1, 1, 1, gl.RGBA_INTEGER, gl.UNSIGNED_INT, v); return Array.from(v); };
            out.push(read());
            tex(gl.RGBA32UI, 1, 1, new Uint32Array([4294967290, 0, 0, 0]));
            const buffer = data => { const b = gl.createBuffer(); gl.bindBuffer(gl.ARRAY_BUFFER, b); gl.bufferData(gl.ARRAY_BUFFER, data, gl.STATIC_DRAW); return b; };
            const loc = n => gl.getAttribLocation(p, n);
            buffer(new Float32Array([-1, -1, 3, -1, -1, 3])); gl.enableVertexAttribArray(loc('pos')); gl.vertexAttribPointer(loc('pos'), 2, gl.FLOAT, false, 0, 0);
            const key = 3735928559; buffer(new Uint32Array([key, 5, key, 5, key, 3])); gl.enableVertexAttribArray(loc('key')); gl.vertexAttribIPointer(loc('key'), 2, gl.UNSIGNED_INT, 0, 0);
            gl.vertexAttribI4i(loc('bias'), -2147483647, 0, 0, 1);
            out.push(Array.from(gl.getVertexAttrib(loc('bias'), gl.CURRENT_VERTEX_ATTRIB)));
            gl.viewport(0, 0, 4, 4); gl.drawArrays(gl.TRIANGLES, 0, 3); out.push(read(), gl.getError());
            gl.bindFramebuffer(gl.FRAMEBUFFER, null);

            const q = program(
              `in uint id; flat out uint hashed; out vec3 v; flat out int back;
               void main() { hashed = id * 2654435761u; v = vec3(0.5, float(id), -1.0); back = -int(id);
                 gl_Position = vec4(float(id), 0.0, 0.0, 1.0); gl_PointSize = float(id) + 0.5; }`,
              `precision highp float; out vec4 o; void main() { o = vec4(1.0); }`,
              ['hashed', 'v', 'back', 'gl_PointSize'], gl.INTERLEAVED_ATTRIBS);
            gl.bindVertexArray(gl.createVertexArray());
            buffer(new Uint32Array([1, 2, 77777, 4])); gl.enableVertexAttribArray(0); gl.vertexAttribIPointer(0, 1, gl.UNSIGNED_INT, 0, 0);
            gl.bindBuffer(gl.ARRAY_BUFFER, null);
            const result = gl.createBuffer(); gl.bindBuffer(gl.TRANSFORM_FEEDBACK_BUFFER, result);
            gl.bufferData(gl.TRANSFORM_FEEDBACK_BUFFER, 3 * 24 + 8, gl.STATIC_READ);
            gl.bindBufferBase(gl.TRANSFORM_FEEDBACK_BUFFER, 0, result);
            const query = gl.createQuery(); gl.beginQuery(gl.TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN, query);
            gl.enable(gl.RASTERIZER_DISCARD); gl.beginTransformFeedback(gl.POINTS);
            gl.drawArrays(gl.TRIANGLES, 0, 3); out.push(gl.getError());
            gl.drawArrays(gl.POINTS, 0, 4); out.push(gl.getError());
            gl.drawArrays(gl.POINTS, 0, 2); gl.drawArrays(gl.POINTS, 2, 1); out.push(gl.getError());
            gl.drawArrays(gl.POINTS, 0, 1); out.push(gl.getError());
            gl.endTransformFeedback(); gl.disable(gl.RASTERIZER_DISCARD); gl.endQuery(gl.TRANSFORM_FEEDBACK_PRIMITIVES_WRITTEN);
            const got = new ArrayBuffer(72); gl.getBufferSubData(gl.TRANSFORM_FEEDBACK_BUFFER, 0, new Uint8Array(got));
            const u = new Uint32Array(got), i = new Int32Array(got), f = new Float32Array(got);
            for (let k = 0; k < 3; k++) out.push([u[6 * k], f[6 * k + 1], f[6 * k + 2], f[6 * k + 3], i[6 * k + 4], f[6 * k + 5]]);
            const info = gl.getTransformFeedbackVarying(q, 1); out.push([info.name, info.size, info.type], gl.getError());
            return JSON.stringify(out);
            })()"#,
    );
    assert_eq!(
        got,
        "[4000000001,[-2147483648,-7],true,0,1282,1282,1282,[4294967295,16777217,0,3],[-2147483647,0,0,1],[1368192620,2147483643,2147483648,1066192078],0,1282,1282,0,1282,[2654435761,0.5,1,-1,-1,1.5],[1013904226,0.5,2,-1,-2,2.5],[3562199169,0.5,77777,-1,-77777,77777.5],[\"v\",1,35665],0]"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Textures, renderbuffers and buffers of a context share a memory limit;
/// draws whose vertices would not fit are refused.
#[test]
fn webgl2_memory_is_limited() {
    let mut f = ctx2_setup(16, 16);
    let storage = "gl.texStorage2D(gl.TEXTURE_2D, 1, gl.RGBA32F, 4096, 4096)";
    f.run(&format!(
        "globalThis.make = () => {{ const t = gl.createTexture(); gl.bindTexture(gl.TEXTURE_2D, t); {storage}; return t; }}; \
         globalThis.list = [];"
    ));
    // 256 MiB each.
    assert_eq!(
        f.eval("(() => { const e = []; for (let i = 0; i < 5; i++) { list.push(make()); e.push(gl.getError()); } return e.join(); })()"),
        "0,0,0,0,1285"
    );
    assert_eq!(
        f.eval(
            "(() => { const e = []; \
             gl.bindRenderbuffer(gl.RENDERBUFFER, gl.createRenderbuffer()); \
             gl.renderbufferStorage(gl.RENDERBUFFER, gl.RGBA32UI, 4096, 4096); e.push(gl.getError()); \
             gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer()); \
             gl.bufferData(gl.ARRAY_BUFFER, 2e9, gl.STATIC_DRAW); e.push(gl.getError()); \
             gl.bindTexture(gl.TEXTURE_2D, gl.createTexture()); \
             gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA32F, 4096, 4096, 0, gl.RGBA, gl.FLOAT, null); e.push(gl.getError()); \
             gl.readPixels(0, 0, 60000, 60000, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array(4)); e.push(gl.getError() !== 0); \
             for (const t of list) gl.deleteTexture(t); make(); e.push(gl.getError()); return e.join(); })()"
        ),
        "1285,1285,1285,true,0"
    );
    assert!(make_program(
        &mut f,
        "#version 300 es\nout vec4 a, b, d, e; void main() { a = b = d = e = vec4(gl_VertexID); gl_Position = vec4(2.0); }",
        "#version 300 es\nprecision highp float; in vec4 a, b, d, e; out vec4 o; void main() { o = a + b + d + e; }"
    ));
    assert_eq!(
        f.eval("(gl.drawArrays(gl.POINTS, 0, 16000000), gl.getError())"),
        "1285"
    );
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}

/// Linear filtering of cube maps crosses the edges and corners of the
/// faces: a diagonal through three faces, compared with Chrome's (Direct3D
/// 11) values.
#[test]
fn cube_map_filtering_is_seamless() {
    let mut f = fixture();
    let got = f.eval(
        r#"(kind => {
          const c = document.createElement('canvas'); c.width = c.height = 32;
          const gl = c.getContext(kind, { antialias: false, preserveDrawingBuffer: true });
          const p = gl.createProgram();
          for (const [t, s] of [[gl.VERTEX_SHADER, 'attribute vec2 p; varying vec2 uv; void main() { uv = p; gl_Position = vec4(p, 0.0, 1.0); }'],
            [gl.FRAGMENT_SHADER, 'precision highp float; varying vec2 uv; uniform samplerCube map; uniform mat3 m; void main() { gl_FragColor = vec4(textureCube(map, m * vec3(uv * 1.6, 1.0)).rgb, 1.0); }']]) {
            const o = gl.createShader(t); gl.shaderSource(o, s); gl.compileShader(o); gl.attachShader(p, o);
          }
          gl.linkProgram(p); gl.useProgram(p);
          gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer()); gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), gl.STATIC_DRAW);
          gl.enableVertexAttribArray(0); gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);
          gl.bindTexture(gl.TEXTURE_CUBE_MAP, gl.createTexture());
          for (let f = 0; f < 6; f++) {
            const d = new Uint8Array(4 * 4 * 4);
            for (let i = 0; i < 16; i++) d.set([f * 40 + 20, (i % 4) * 80, (i >> 2) * 80, 255], i * 4);
            gl.texImage2D(gl.TEXTURE_CUBE_MAP_POSITIVE_X + f, 0, gl.RGBA, 4, 4, 0, gl.RGBA, gl.UNSIGNED_BYTE, d);
          }
          gl.texParameteri(gl.TEXTURE_CUBE_MAP, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
          gl.texParameteri(gl.TEXTURE_CUBE_MAP, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE); gl.texParameteri(gl.TEXTURE_CUBE_MAP, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
          const out = [];
          for (const m of [[0.7,0.1,-0.7,-0.5,0.7,-0.5,0.5,0.7,0.5]]) {
            gl.uniformMatrix3fv(gl.getUniformLocation(p, 'm'), false, m);
            gl.drawArrays(gl.TRIANGLES, 0, 3);
            const px = new Uint8Array(32 * 32 * 4); gl.readPixels(0, 0, 32, 32, gl.RGBA, gl.UNSIGNED_BYTE, px);
            for (let i = 0; i < 32; i++) out.push(...px.slice(i * 33 * 4, i * 33 * 4 + 3));
          }
          return gl.getError() + ':' + out.join();
        })('webgl')"#,
    );
    #[rustfmt::skip]
    let chrome = [
        180, 133, 157, 180, 135, 153, 180, 137, 149, 180, 140, 144,
        180, 143, 139, 180, 146, 133, 180, 150, 126, 180, 155, 118,
        180, 160, 108, 180, 166, 97, 180, 174, 84, 180, 183, 68,
        180, 195, 47, 180, 210, 20, 163, 231, 50, 116, 239, 193,
        100, 230, 215, 100, 223, 182, 100, 218, 156, 100, 213, 133,
        100, 209, 114, 100, 206, 97, 100, 202, 83, 100, 200, 71,
        100, 198, 60, 100, 196, 50, 100, 194, 41, 100, 192, 33,
        100, 191, 26, 100, 189, 19, 100, 188, 13, 100, 187, 8,
    ];
    let got: Vec<i32> = got
        .strip_prefix("0:")
        .unwrap_or_else(|| panic!("{got}"))
        .split(',')
        .map(|v| v.parse().unwrap())
        .collect();
    assert_eq!(got.len(), chrome.len());
    for (i, (a, b)) in got.iter().zip(&chrome).enumerate() {
        assert!((a - b).abs() <= 1, "pixel {}: {a} instead of {b}", i / 3);
    }
}

/// A tab has at most 16 contexts: a new one takes the oldest away, as in
/// Chrome (what the lost one answers is Chromium's).
#[test]
fn the_seventeenth_context_loses_the_oldest() {
    let mut f = fixture();
    f.run(
        r#"globalThis.log = []; globalThis.all = [];
        globalThis.add = i => {
          const c = document.createElement('canvas'); c.width = c.height = 4;
          const gl = c.getContext(i % 2 ? 'webgl' : 'webgl2', { preserveDrawingBuffer: true });
          c.addEventListener('webglcontextlost', e => log.push([i, e.constructor.name, e.type, e.statusMessage, e.bubbles, e.cancelable, e.isTrusted, gl.isContextLost()].join(' ')));
          gl.clearColor(1, 0, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT);
          all.push(gl);
        };
        globalThis.lost = () => all.map((g, i) => g.isContextLost() ? i : '').join('');
        globalThis.drawn = g => { const p = new Uint8Array(4); g.readPixels(0, 0, 1, 1, g.RGBA, g.UNSIGNED_BYTE, p); return p.join(); };
        for (let i = 0; i < 16; i++) add(i);"#,
    );
    assert_eq!(f.eval("lost()"), "");
    f.run("globalThis.buffer = all[0].createBuffer(); all[0].bindBuffer(all[0].ARRAY_BUFFER, buffer); add(16);");
    assert_eq!(f.eval("lost()"), "0");
    f.run("add(17);");
    assert_eq!(f.eval("lost()"), "01");
    f.run("setTimeout(() => { globalThis.done = true; }, 0)");
    while f.eval("globalThis.done") != "true" {
        f.ctx.run_pending(std::time::Instant::now());
    }
    let event = "WebGLContextEvent webglcontextlost  false true true true";
    assert_eq!(f.eval("log.join('|')"), format!("0 {event}|1 {event}"));
    assert_eq!(f.eval("drawn(all[2])"), "255,0,0,255");
    assert_eq!(
        f.eval(
            "(g => [g.getError(), g.getError(), g.createTexture() instanceof WebGLTexture, g.createShader(g.VERTEX_SHADER) instanceof WebGLShader, \
             g.getParameter(g.MAX_TEXTURE_SIZE), g.getContextAttributes(), g.getExtension('WEBGL_multi_draw'), \
             g.getSupportedExtensions(), g.checkFramebufferStatus(g.FRAMEBUFFER), g.clear(g.COLOR_BUFFER_BIT), \
             g.isBuffer(buffer), g.drawingBufferWidth, g.fenceSync(g.SYNC_GPU_COMMANDS_COMPLETE, 0) instanceof WebGLSync, g.isEnabled(g.BLEND), \
             g.getShaderPrecisionFormat(g.VERTEX_SHADER, g.HIGH_FLOAT), g.canvas.getContext('webgl2') === g, \
             (g.canvas.width = 8, g.isContextLost()), drawn(g)].map(String).join(' '))(all[0])"
        ),
        "37442 0 true true null null null null 36061 undefined false 0 true false null true true 0,0,0,0"
    );
    let warnings = f.host.borrow().console();
    let warnings = warnings
        .iter()
        .filter(|(_, t)| t.contains("Too many active WebGL contexts"));
    assert_eq!(warnings.count(), 2);
}

/// The contexts of a tab share one memory budget, and one the page can no
/// longer reach returns its part and its place.
#[test]
fn contexts_share_the_memory_of_the_tab() {
    let mut f = fixture();
    f.run(
        "globalThis.make = () => document.createElement('canvas').getContext('webgl'); \
         globalThis.fill = (g, size) => { g.bindBuffer(g.ARRAY_BUFFER, g.createBuffer()); g.bufferData(g.ARRAY_BUFFER, size, g.STATIC_DRAW); return g.getError(); }; \
         globalThis.a = make(); globalThis.b = make(); globalThis.all = Array.from({ length: 14 }, make);",
    );
    assert_eq!(
        f.eval("[fill(a, 6e8), fill(b, 6e8), fill(b, 4e8), fill(all[0], 1e8)]"),
        "0,1285,0,1285"
    );
    f.run("a = null;");
    f.ctx.collect_garbage();
    f.ctx.run_pending(std::time::Instant::now());
    assert_eq!(f.eval("fill(b, 6e8)"), "0");
    f.run("a = make();");
    assert_eq!(
        f.eval("[b, ...all].filter(g => g.isContextLost()).length"),
        "0"
    );
}

/// The errors and defaults of Chromium.
#[test]
fn state_errors_match_chromium() {
    let mut f = fixture();
    f.run(
        r#"globalThis.g = document.createElement('canvas').getContext('webgl');
        globalThis.why = f => { try { f(); return g.getError(); } catch (e) { return e.name + ': ' + e.message; } };
        globalThis.errors = [() => g.lineWidth(0), () => g.lineWidth(5), () => g.clearColor(2, NaN, -1, 1), () => g.blendFunc(g.CONSTANT_COLOR, g.CONSTANT_ALPHA),
          () => g.blendFunc(5, 1), () => g.stencilFunc(1, 2, 3), () => g.stencilOp(1, 2, 3), () => g.cullFace(1), () => g.frontFace(1), () => g.depthFunc(1), () => g.depthRange(1, 0),
          () => g.hint(1, 2), () => g.uniform1f(null, 1), () => g.getParameter(0x9245)].map(why).join();"#,
    );
    assert_eq!(
        f.eval("errors"),
        "1281,0,0,1282,1280,1280,1280,1280,1280,1280,1282,1280,0,1280"
    );
    for (js, want) in [
        (
            "[...g.getParameter(g.COLOR_CLEAR_VALUE)].join()",
            "2,0,-1,1",
        ),
        (
            "[g.getParameter(g.IMPLEMENTATION_COLOR_READ_FORMAT) === g.RGBA, g.getParameter(g.IMPLEMENTATION_COLOR_READ_TYPE) === g.UNSIGNED_BYTE].join()",
            "true,true",
        ),
        (
            "(e => [Object.getOwnPropertyNames(e).length, String(e), e === g.getExtension('WEBGL_DEBUG_RENDERER_INFO'), typeof g.getParameter(e.UNMASKED_RENDERER_WEBGL)].join())(g.getExtension('WEBGL_debug_renderer_info'))",
            "0,[object WebGLDebugRendererInfo],true,string",
        ),
        (
            "why(() => g.shaderSource(null, ''))",
            "TypeError: Failed to execute 'shaderSource' on 'WebGLRenderingContext': parameter 1 is not of type 'WebGLShader'.",
        ),
        (
            "why(() => g.bindBuffer(g.ARRAY_BUFFER, {}))",
            "TypeError: Failed to execute 'bindBuffer' on 'WebGLRenderingContext': parameter 2 is not of type 'WebGLBuffer'.",
        ),
        (
            "why(() => g.enable())",
            "TypeError: Failed to execute 'enable' on 'WebGLRenderingContext': 1 argument required, but only 0 present.",
        ),
        (
            "why(() => WebGLRenderingContext.prototype.getError())",
            "TypeError: Illegal invocation",
        ),
        // An object of another context, and a deleted one.
        (
            "why(() => g.bindTexture(g.TEXTURE_2D, document.createElement('canvas').getContext('webgl').createTexture()))",
            "1282",
        ),
        (
            "why(() => { const b = g.createBuffer(); g.deleteBuffer(b); g.bindBuffer(g.ARRAY_BUFFER, b); })",
            "1282",
        ),
        (
            "document.createElement('canvas').getContext('WebGL')",
            "null",
        ),
        (
            "why(() => document.createElement('canvas').getContext('webgl', { powerPreference: 'x' }))",
            "TypeError: Failed to execute 'getContext' on 'HTMLCanvasElement': Failed to read the 'powerPreference' property from 'CanvasContextCreationAttributesModule': The provided value 'x' is not a valid enum value of type CanvasPowerPreference.",
        ),
    ] {
        assert_eq!(f.eval(js), want, "{js}");
    }
}

/// `drawingBufferStorage()` changes the drawing buffer, not the canvas; a new
/// canvas size leaves viewport and scissor box alone (as in Chromium).
#[test]
fn drawing_buffer_has_its_own_storage() {
    let mut f = fixture();
    f.run(
        r#"globalThis.make = (type, o, w = 30, h = 20) => { const c = document.createElement('canvas'); c.width = w; c.height = h; return c.getContext(type, o); };
        globalThis.size = g => [g.getError(), g.drawingBufferWidth, g.drawingBufferHeight, g.canvas.width, g.drawingBufferFormat].join();
        globalThis.g = make('webgl2');"#,
    );
    for (js, want) in [
        ("size(g)", "0,30,20,30,32856"),
        (
            "make('webgl', { alpha: false }).drawingBufferFormat",
            "32849",
        ),
        ("size(make('webgl', {}, 0, 0))", "0,1,1,0,32856"),
        (
            "(g.canvas.width = 50, [...g.getParameter(g.VIEWPORT), ...g.getParameter(g.SCISSOR_BOX)].join())",
            "0,0,30,20,0,0,30,20",
        ),
        (
            "(g.drawingBufferStorage(g.RGBA8, 10, 12), size(g))",
            "0,10,12,50,32856",
        ),
        (
            "(g.drawingBufferStorage(5, 1, 1), size(g))",
            "1280,10,12,50,32856",
        ),
        (
            "(g.drawingBufferStorage(g.RGBA8, 0, 1), size(g))",
            "1281,10,12,50,32856",
        ),
        (
            "(g.drawingBufferStorage(g.RGBA16F, 4, 4), size(g))",
            "1280,10,12,50,32856",
        ),
        (
            "(g.getExtension('EXT_color_buffer_float'), g.drawingBufferStorage(g.RGBA16F, 4, 4), size(g))",
            "0,4,4,50,34842",
        ),
        // It holds what a byte cannot.
        (
            "(g.clearColor(2.5, 0, 0, 1), g.clear(g.COLOR_BUFFER_BIT), (p => (g.readPixels(3, 3, 1, 1, g.RGBA, g.FLOAT, p), p[0]))(new Float32Array(4)))",
            "2.5",
        ),
        ("(g.canvas.height = 8, size(g))", "0,50,8,50,34842"),
    ] {
        assert_eq!(f.eval(js), want, "{js}");
    }
}

/// `WEBGL_lose_context`: the errors, events and the fresh state of Chromium.
#[test]
fn a_page_can_lose_and_restore_its_context() {
    let mut f = fixture();
    f.run(
        r#"globalThis.g = document.createElement('canvas').getContext('webgl'); globalThis.log = [];
        g.canvas.addEventListener('webglcontextlost', e => { log.push(e.type); if (globalThis.want) e.preventDefault(); });
        g.canvas.addEventListener('webglcontextrestored', e => log.push(e.type, g.isContextLost()));
        globalThis.x = g.getExtension('WEBGL_lose_context');
        globalThis.old = g.createBuffer(); g.enable(g.BLEND);
        x.restoreContext(); log.push(g.getError());
        want = true; x.loseContext(); x.loseContext(); log.push(g.isContextLost(), g.getError(), g.getError(), g.getError(), g.drawingBufferWidth, g.getContextAttributes());
        setTimeout(() => x.restoreContext(), 5); setTimeout(() => { console.log('done'); }, 60);"#,
    );
    f.pump_until(std::time::Duration::from_secs(5), |f| {
        f.host.borrow().logs().len() == 1
    });
    assert_eq!(
        f.eval("log.map(String).join()"),
        "1282,true,37442,1282,0,0,null,webglcontextlost,webglcontextrestored,false"
    );
    assert_eq!(
        f.eval("[g.drawingBufferWidth, g.isEnabled(g.BLEND), g.isBuffer(old), (g.bindBuffer(g.ARRAY_BUFFER, old), g.getError()), g.isBuffer(g.createBuffer())].join()"),
        "300,false,false,1282,false"
    );
    // Without `preventDefault()` it stays lost.
    f.run("want = false; x.loseContext(); setTimeout(() => { g.getError(); x.restoreContext(); log = [g.getError(), g.isContextLost()]; console.log('done'); }, 20);");
    f.pump_until(std::time::Duration::from_secs(5), |f| {
        f.host.borrow().logs().len() == 2
    });
    assert_eq!(f.eval("log.join()"), "1282,true");
    assert!(f.errors().is_empty(), "{:?}", f.errors());
}
