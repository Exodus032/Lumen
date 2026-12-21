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
        "true|3379|4096"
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
/// then `blitFramebuffer` copies attachment 0 to the canvas.
#[test]
fn webgl2_mrt_float_targets_readpixels_and_blit() {
    let mut f = ctx2_setup(32, 32);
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
