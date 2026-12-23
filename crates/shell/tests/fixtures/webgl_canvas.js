// Pages with WebGL canvases, run by webgl_canvas.rs. Every case returns
// '[name, value]' pairs; the expected ones were read in Chromium.
const frames = async n => { while (n--) await new Promise(requestAnimationFrame); };
const canvas = (size, attach) => {
  const c = document.createElement('canvas');
  c.width = c.height = size;
  if (attach) document.body.append(c);
  return c;
};
// The pixel of an image source at (x, y), from the top left.
const px = (source, x = 0, y = 0) => {
  const d = canvas(16).getContext('2d');
  d.drawImage(source, 0, 0);
  return [...d.getImageData(x, y, 1, 1).data].join();
};
const read = (g, x = 0, y = 0) => {
  const b = new Uint8Array(4);
  g.readPixels(x, y, 1, 1, g.RGBA, g.UNSIGNED_BYTE, b);
  return [...b].join();
};
const paint = (g, ...color) => { g.clearColor(...color); g.clear(g.COLOR_BUFFER_BIT); };
const error = f => { try { return String(f()); } catch (e) { return e.name; } };
const program = (g, vs, fs) => {
  const p = g.createProgram();
  for (const [type, source] of [[g.VERTEX_SHADER, vs], [g.FRAGMENT_SHADER, fs]]) {
    const s = g.createShader(type);
    g.shaderSource(s, source);
    g.compileShader(s);
    g.attachShader(p, s);
  }
  g.linkProgram(p);
  g.useProgram(p);
  return p;
};
// Draws clip-space triangles (or lines, points) in one colour.
const drawer = g => {
  const p = program(g, 'attribute vec2 a; void main() { gl_Position = vec4(a, 0, 1); gl_PointSize = 3.5; }',
    'precision mediump float; uniform vec4 c; void main() { gl_FragColor = c; }');
  g.bindBuffer(g.ARRAY_BUFFER, g.createBuffer());
  g.enableVertexAttribArray(0);
  g.vertexAttribPointer(0, 2, g.FLOAT, false, 0, 0);
  return (points, color = [1, 1, 1, 1], mode = g.TRIANGLES) => {
    g.uniform4f(g.getUniformLocation(p, 'c'), ...color);
    g.bufferData(g.ARRAY_BUFFER, new Float32Array(points), g.STATIC_DRAW);
    g.drawArrays(mode, 0, points.length / 2);
  };
};
const LOWER_LEFT = [-1, -1, 1, -1, -1, 1];
const EDGES = [-.83, -.71, .77, -.31, -.17, .89];
// The red channel of the whole drawing buffer, bottom row first.
const reds = (g, n) => {
  const b = new Uint8Array(n * n * 4);
  g.readPixels(0, 0, n, n, g.RGBA, g.UNSIGNED_BYTE, b);
  return b.filter((_, i) => i % 4 === 0).join();
};
// What a texture made of 'source' holds at (x, y), from its first row.
const texel = (source, x, y, unpack = {}) => {
  const g = canvas(4).getContext('webgl');
  g.bindTexture(g.TEXTURE_2D, g.createTexture());
  for (const k in unpack) g.pixelStorei(g[k], unpack[k]);
  g.texImage2D(g.TEXTURE_2D, 0, g.RGBA, g.RGBA, g.UNSIGNED_BYTE, source);
  g.bindFramebuffer(g.FRAMEBUFFER, g.createFramebuffer());
  g.framebufferTexture2D(g.FRAMEBUFFER, g.COLOR_ATTACHMENT0, g.TEXTURE_2D, g.getParameter(g.TEXTURE_BINDING_2D), 0);
  return read(g, x, y);
};

const cases = {
  // The drawing buffer of a canvas on the page is discarded once shown.
  async presented() {
    const out = [];
    for (const attach of [true, false]) for (const preserveDrawingBuffer of [false, true]) {
      const c = canvas(4, attach), g = c.getContext('webgl', { preserveDrawingBuffer });
      paint(g, .2, .4, 0, .6);
      out.push(['same task', px(c)]);
      await frames(4);
      out.push(['later', px(c)], ['read', read(g)], ['texture', texel(c, 0, 0)]);
      out.push(['bitmap', px(await createImageBitmap(c))]);
      c.remove();
    }
    return out;
  },
  // Alpha: premultiplied, straight and none; rows run upwards in GL.
  async sources() {
    const out = [];
    for (const attributes of [{}, { premultipliedAlpha: false }, { alpha: false }]) {
      const c = canvas(8), g = c.getContext('webgl', attributes);
      paint(g, 0, 0, .4, .4);
      drawer(g)(LOWER_LEFT, [.4, 0, 0, .4]);
      out.push(['image', px(c, 1, 6), px(c, 6, 1)]);
      const i = new Image();
      i.src = c.toDataURL();
      await i.decode();
      out.push(['data url', px(i, 1, 6), px(i, 6, 1)]);
      out.push(['blob', px(await createImageBitmap(await new Promise(r => c.toBlob(r))), 1, 6)]);
      const d = canvas(8).getContext('2d');
      const pattern = d.createPattern(c, 'repeat');
      paint(g, 0, 1, 0, 1);
      d.fillStyle = pattern;
      d.fillRect(0, 0, 8, 8);
      out.push(['pattern', px(d.canvas, 1, 6), px(d.canvas, 6, 1)]);
      paint(g, 0, 0, .4, .4);
      drawer(g)(LOWER_LEFT, [.4, 0, 0, .4]);
      out.push(['texture', texel(c, 1, 6), texel(c, 1, 1)]);
      out.push(['flipped texture', texel(c, 1, 1, { UNPACK_FLIP_Y_WEBGL: 1 })]);
      out.push(['premultiplied texture', texel(c, 1, 6, { UNPACK_PREMULTIPLY_ALPHA_WEBGL: 1 })]);
    }
    return out;
  },
  async bitmaps() {
    const c = canvas(8), g = c.getContext('webgl'), out = [];
    paint(g, 0, 0, 1, 1);
    drawer(g)(LOWER_LEFT, [1, 0, 0, 1]);
    const flipped = await createImageBitmap(c, { imageOrientation: 'flipY' });
    out.push(['flipped', px(flipped, 1, 1), px(flipped, 6, 6)]);
    const cut = await createImageBitmap(c, 4, 2, 8, 4);
    out.push(['cut', cut.width, cut.height, px(cut, 3, 0), px(cut, 0, 3), px(cut, 5, 1)]);
    // The 2D canvas they are drawn to: pixel for pixel unless scaled.
    const ramp = canvas(8).getContext('2d');
    for (let i = 0; i < 8; i++) { ramp.fillStyle = 'rgb(' + i * 30 + ',0,0)'; ramp.fillRect(i, 0, 1, 8); }
    for (const [smooth, ...rect] of [[1, 0, 0, 8, 8, 0, 0, 8, 8], [1, 2, 2, 5, 3, 1, 0, 5, 3], [1, 2, 2, 3, 3, 0, 0, 9, 9],
      [0, 2, 2, 3, 3, 0, 0, 9, 9], [1, -2, 0, 8, 8, 0, 0, 8, 8], [1, 6, 0, 4, 4, 0, 0, 8, 8]]) {
      const t = canvas(9).getContext('2d');
      t.imageSmoothingEnabled = !!smooth;
      t.drawImage(ramp.canvas, ...rect);
      out.push(['drawImage', t.getImageData(0, 1, 9, 1).data.filter((_, i) => i % 4 === 0).join()]);
    }
    const d = canvas(2).getContext('2d');
    d.putImageData(new ImageData(new Uint8ClampedArray([200, 100, 50, 51].concat(Array(12).fill(0))), 2), 0, 0);
    for (const premultiplyAlpha of ['none', 'premultiply']) {
      const b = await createImageBitmap(d.canvas, { premultiplyAlpha });
      out.push([premultiplyAlpha, texel(b, 0, 0), texel(b, 0, 1, { UNPACK_FLIP_Y_WEBGL: 1 })]);
    }
    return out;
  },
  async offscreen() {
    const out = [], o = new OffscreenCanvas(8, 8), g = o.getContext('webgl2');
    out.push(['context', g instanceof WebGL2RenderingContext, g.canvas === o, o.getContext('webgl2') === g,
      o.getContext('2d'), error(() => o.getContext('nothing'))]);
    paint(g, 0, .6, 0, 1);
    await frames(2);
    out.push(['keeps', px(o)]);
    const b = o.transferToImageBitmap();
    out.push(['bitmap', b.width, px(b), px(o), read(g)]);
    out.push(['empty bitmap', px(o.transferToImageBitmap())]);
    paint(g, 0, 0, .6, 1);
    out.push(['blob', px(await createImageBitmap(await o.convertToBlob()))]);
    o.width = 5;
    out.push(['resized', g.drawingBufferWidth, g.drawingBufferHeight, read(g)]);
    out.push(['transfer', error(() => structuredClone(o, { transfer: [o] }))]);
    // A page's canvas, drawn to through its offscreen one.
    const c = canvas(4, true), t = c.transferControlToOffscreen(), h = t.getContext('webgl');
    paint(h, .2, 0, 0, 1);
    await frames(4);
    out.push(['placeholder', px(c), error(() => { c.width = 9; }), error(() => c.getContext('webgl'))]);
    c.remove();
    return out;
  },
  async worker() {
    const source = [read, paint, program, drawer].map((f, i) =>
      'const ' + ['read', 'paint', 'program', 'drawer'][i] + ' = ' + f).join(';\n') + ';' + (async function () {
      onmessage = async ({ data }) => {
        const out = [], g = data.getContext('webgl2'), own = new OffscreenCanvas(8, 8), h = own.getContext('webgl');
        out.push(['samples', g.getParameter(g.SAMPLES), h.getContextAttributes().antialias]);
        for (const c of [g, h]) {
          paint(c, 0, 0, 1, 1);
          drawer(c)([-1, -1, 1, -1, -1, 1], [1, .4, 0, 1]);
          out.push(['drawn', read(c, 1, 1), read(c, 6, 6)]);
        }
        const bitmap = own.transferToImageBitmap();
        await new Promise(requestAnimationFrame);
        postMessage([out, bitmap], [bitmap]);
      };
    }).toString().replace(/^[^{]*\{/, '').replace(/\}$/, '');
    const w = new Worker(URL.createObjectURL(new Blob([source])));
    const c = canvas(8, true), o = c.transferControlToOffscreen();
    w.postMessage(o, [o]);
    const [out, bitmap] = await new Promise((done, fail) => {
      w.onmessage = e => done(e.data);
      w.onerror = e => fail(new Error(e.message));
    });
    out.push(['bitmap', px(bitmap, 1, 6), px(bitmap, 6, 1)]);
    // The page shows the worker's frame, bottom row last.
    for (let i = 0; i < 300 && px(c) === '0,0,0,0'; i++) await frames(1);
    out.push(['page', px(c, 1, 6), px(c, 6, 1)]);
    c.remove();
    w.terminate();
    return out;
  },
  // Antialiased edges: the red channel of 8x8 pixels.
  multisampling() {
    const out = [];
    const context = (attributes, type = 'webgl2') => canvas(8).getContext(type, attributes);
    for (const antialias of [true, false]) {
      const g = context({ antialias });
      out.push(['samples', g.getParameter(g.SAMPLES), g.getParameter(g.SAMPLE_BUFFERS), g.getParameter(g.MAX_SAMPLES)]);
      paint(g, 0, 0, 0, 1);
      drawer(g)(EDGES);
      out.push(['triangle', reds(g, 8)]);
    }
    { const g = context(), draw = drawer(g);
      draw([-.9, -.8, .9, .7, -.9, .33, .8, .33], undefined, g.LINES);
      out.push(['lines', reds(g, 8)]);
      paint(g, 0, 0, 0, 0);
      draw([-.4, -.3, .45, .6], undefined, g.POINTS);
      out.push(['points', reds(g, 8)]); }
    { const g = context(), draw = drawer(g);
      g.enable(g.SAMPLE_ALPHA_TO_COVERAGE);
      for (let i = 0; i < 8; i++) draw([i / 4 - 1, -1, i / 4 - .75, -1, i / 4 - 1, 3], [1, 1, 1, i / 7]);
      g.disable(g.SAMPLE_ALPHA_TO_COVERAGE);
      out.push(['alpha to coverage', reds(g, 8)]);
      paint(g, 0, 0, 0, 0);
      g.enable(g.SAMPLE_COVERAGE);
      [[.25, 0], [.5, 0], [.5, 1], [.75, 0]].forEach(([v, invert], i) => {
        g.sampleCoverage(v, !!invert);
        draw([-3, i / 2 - 1, 1, i / 2 - 1, 1, i / 2 - .5, -3, i / 2 - 1, 1, i / 2 - .5, -3, i / 2 - .5]);
      });
      out.push(['sample coverage', reds(g, 8)]); }
    { // Two crossing triangles: depth is tested per sample.
      const g = context();
      program(g, 'attribute vec3 a; varying float v; void main() { v = a.z; gl_Position = vec4(a, 1); }',
        'precision mediump float; varying float v; uniform float c; void main() { gl_FragColor = vec4(c, 0, 0, 1); }');
      const p = g.getParameter(g.CURRENT_PROGRAM);
      g.bindBuffer(g.ARRAY_BUFFER, g.createBuffer());
      g.enableVertexAttribArray(0);
      g.vertexAttribPointer(0, 3, g.FLOAT, false, 0, 0);
      g.enable(g.DEPTH_TEST);
      for (const [c, points] of [[1, [-.9, -.9, -.5, .9, -.9, .5, 0, .9, 0]], [.4, [-.9, .8, .5, .9, .7, -.5, 0, -.9, 0]]]) {
        g.uniform1f(g.getUniformLocation(p, 'c'), c);
        g.bufferData(g.ARRAY_BUFFER, new Float32Array(points), g.STATIC_DRAW);
        g.drawArrays(g.TRIANGLES, 0, 3);
      }
      out.push(['crossing', reds(g, 8)]); }
    { // Renderbuffers and the blits that resolve them.
      const g = context({ antialias: false }), draw = drawer(g), F = g.FRAMEBUFFER;
      const attach = (samples, format = g.RGBA8, size = 8) => {
        const f = g.createFramebuffer(), r = g.createRenderbuffer();
        g.bindFramebuffer(F, f);
        g.bindRenderbuffer(g.RENDERBUFFER, r);
        g.renderbufferStorageMultisample(g.RENDERBUFFER, samples, format, size, size);
        g.framebufferRenderbuffer(F, g.COLOR_ATTACHMENT0, g.RENDERBUFFER, r);
        return f;
      };
      for (const samples of [0, 2, 3, 8]) {
        const f = attach(samples);
        paint(g, 0, 0, 0, 1);
        draw(EDGES);
        out.push([samples, g.getRenderbufferParameter(g.RENDERBUFFER, g.RENDERBUFFER_SAMPLES), g.getError()]);
        if (samples) { g.readPixels(0, 0, 1, 1, g.RGBA, g.UNSIGNED_BYTE, new Uint8Array(4)); out.push(['read', g.getError()]); }
        g.bindFramebuffer(g.DRAW_FRAMEBUFFER, null);
        g.blitFramebuffer(0, 0, 8, 8, 0, 0, 8, 8, g.COLOR_BUFFER_BIT, g.NEAREST);
        g.bindFramebuffer(F, null);
        out.push(['resolved', g.getError(), reds(g, 8)]);
        g.bindFramebuffer(g.READ_FRAMEBUFFER, f);
        g.blitFramebuffer(0, 0, 4, 4, 0, 0, 8, 8, g.COLOR_BUFFER_BIT, g.NEAREST);
        out.push(['scaled', g.getError()]);
      }
      const f = attach(4);
      g.bindFramebuffer(g.READ_FRAMEBUFFER, null);
      g.blitFramebuffer(0, 0, 8, 8, 0, 0, 8, 8, g.COLOR_BUFFER_BIT, g.NEAREST);
      out.push(['into samples', g.getError()]);
      g.renderbufferStorageMultisample(g.RENDERBUFFER, 9, g.RGBA8, 8, 8);
      out.push(['too many', g.getError()]);
      g.bindFramebuffer(F, f);
      const other = g.createRenderbuffer();
      g.bindRenderbuffer(g.RENDERBUFFER, other);
      g.renderbufferStorage(g.RENDERBUFFER, g.DEPTH_COMPONENT16, 8, 8);
      g.framebufferRenderbuffer(F, g.DEPTH_ATTACHMENT, g.RENDERBUFFER, other);
      out.push(['mixed', g.checkFramebufferStatus(F) === g.FRAMEBUFFER_INCOMPLETE_MULTISAMPLE]); }
    return out;
  },
  compressed() {
    const g = canvas(16).getContext('webgl2', { antialias: false }), out = [], T = g.TEXTURE_2D;
    const names = ['WEBGL_compressed_texture_s3tc', 'WEBGL_compressed_texture_s3tc_srgb', 'EXT_texture_compression_bptc', 'EXT_texture_compression_rgtc'];
    out.push(['before', g.getParameter(g.COMPRESSED_TEXTURE_FORMATS).length]);
    g.bindTexture(T, g.createTexture());
    g.compressedTexImage2D(T, 0, 0x83F1, 4, 4, 0, new Uint8Array(8));
    out.push(['not enabled', g.getError()]);
    g.getExtension('EXT_color_buffer_float');
    const E = Object.assign({}, ...names.map(n => { const e = g.getExtension(n), o = {}; for (const k in e) if (k === k.toUpperCase()) o[k] = e[k]; return o; }));
    out.push(['formats', Object.values(E).sort((a, b) => a - b).join(), [...g.getParameter(g.COMPRESSED_TEXTURE_FORMATS)].sort((a, b) => a - b).join()]);
    program(g, '#version 300 es\nin vec2 a; void main() { gl_Position = vec4(a, 0, 1); }',
      '#version 300 es\nprecision highp float; uniform sampler2D t; out vec4 c; void main() { c = texelFetch(t, ivec2(gl_FragCoord.xy), 0); }');
    g.bindBuffer(g.ARRAY_BUFFER, g.createBuffer());
    g.bufferData(g.ARRAY_BUFFER, new Float32Array([-1, -1, 3, -1, -1, 3]), g.STATIC_DRAW);
    g.enableVertexAttribArray(0);
    g.vertexAttribPointer(0, 2, g.FLOAT, false, 0, 0);
    const frame = g.createFramebuffer(), target = g.createTexture();
    g.bindTexture(T, target);
    g.texStorage2D(T, 1, g.RGBA32F, 16, 16);
    g.bindFramebuffer(g.FRAMEBUFFER, frame);
    g.framebufferTexture2D(g.FRAMEBUFFER, g.COLOR_ATTACHMENT0, T, target, 0);
    const texels = (format, data, w, h) => {
      g.bindTexture(T, g.createTexture());
      g.texParameteri(T, g.TEXTURE_MIN_FILTER, g.NEAREST);
      g.compressedTexImage2D(T, 0, format, w, h, 0, data);
      g.drawArrays(g.TRIANGLES, 0, 3);
      const b = new Float32Array(w * h * 4);
      g.readPixels(0, 0, w, h, g.RGBA, g.FLOAT, b);
      return b;
    };
    // Blocks that use the end colours only.
    const ends = [0x00, 0xF8, 0xE0, 0x07, 0x44, 0x11, 0x50, 0x05], alpha = [200, 40, 0x48, 0x90, 0x01, 0x08, 0x02, 0x41];
    for (const [name, data] of [['COMPRESSED_RGBA_S3TC_DXT1_EXT', ends], ['COMPRESSED_RGBA_S3TC_DXT3_EXT', [0x10, 0x32, 0x54, 0x76, 0x98, 0xBA, 0xDC, 0xFE, ...ends]],
      ['COMPRESSED_RGBA_S3TC_DXT5_EXT', [...alpha, ...ends]], ['COMPRESSED_SRGB_S3TC_DXT1_EXT', ends], ['COMPRESSED_RED_RGTC1_EXT', alpha], ['COMPRESSED_RED_GREEN_RGTC2_EXT', [...alpha, ...alpha]]])
      out.push([name, [...texels(E[name], new Uint8Array(data), 4, 4)].map(v => Math.round(v * 255)).join()]);
    out.push(['sRGB', [...texels(E.COMPRESSED_SRGB_ALPHA_BPTC_UNORM_EXT, Uint8Array.of(64, 200, 17, 93, 250, 31, 7, 180, 99, 54, 211, 160, 3, 77, 128, 240), 4, 4)].map(v => Math.round(v * 255)).join()]);
    // BPTC is exact: a hash of 16 blocks of noise in every mode.
    let seed = 7;
    const noise = () => (seed = Math.imul(seed, 1103515245) + 12345 >>> 0, seed >>> 16 & 255);
    for (const name of ['COMPRESSED_RGBA_BPTC_UNORM_EXT', 'COMPRESSED_RGB_BPTC_SIGNED_FLOAT_EXT', 'COMPRESSED_RGB_BPTC_UNSIGNED_FLOAT_EXT']) {
      let hash = 0x811C9DC5;
      const float = name.includes('FLOAT');
      for (let mode = 0; mode < (float ? 32 : 8); mode++) {
        const data = Uint8Array.from({ length: 256 }, noise);
        for (let b = 0; b < 256; b += 16) data[b] = float ? data[b] & 0xE0 | mode : data[b] << mode + 1 | 1 << mode;
        for (const v of texels(E[name], data, 16, 16)) hash = Math.imul(hash ^ Math.round(v * 4096), 0x01000193) >>> 0;
      }
      out.push([name, hash]);
    }
    const S = E.COMPRESSED_RGBA_S3TC_DXT5_EXT, D = E.COMPRESSED_RGBA_S3TC_DXT1_EXT;
    const rule = (name, f) => { g.bindTexture(T, g.createTexture()); f(); out.push([name, g.getError()]); };
    rule('short data', () => g.compressedTexImage2D(T, 0, S, 8, 8, 0, new Uint8Array(63)));
    rule('long data', () => g.compressedTexImage2D(T, 0, S, 8, 8, 0, new Uint8Array(65)));
    rule('odd size', () => g.compressedTexImage2D(T, 0, S, 5, 5, 0, new Uint8Array(64)));
    rule('small level', () => g.compressedTexImage2D(T, 1, D, 2, 2, 0, new Uint8Array(8)));
    rule('border', () => g.compressedTexImage2D(T, 0, D, 4, 4, 1, new Uint8Array(8)));
    rule('negative', () => g.compressedTexImage2D(T, 0, D, -4, 4, 0, new Uint8Array(8)));
    rule('huge', () => g.compressedTexImage2D(T, 0, D, 1 << 20, 4, 0, new Uint8Array(8)));
    rule('part', () => { g.texStorage2D(T, 1, D, 8, 8); g.compressedTexSubImage2D(T, 0, 4, 4, 4, 4, D, new Uint8Array(8)); });
    rule('unaligned part', () => { g.texStorage2D(T, 1, D, 8, 8); g.compressedTexSubImage2D(T, 0, 2, 0, 4, 4, D, new Uint8Array(8)); });
    rule('outside', () => { g.texStorage2D(T, 1, D, 8, 8); g.compressedTexSubImage2D(T, 0, 8, 4, 4, 4, D, new Uint8Array(8)); });
    rule('other format', () => { g.texStorage2D(T, 1, D, 8, 8); g.compressedTexSubImage2D(T, 0, 0, 0, 4, 4, S, new Uint8Array(16)); });
    rule('plain part', () => { g.texStorage2D(T, 1, D, 8, 8); g.texSubImage2D(T, 0, 0, 0, 4, 4, g.RGBA, g.UNSIGNED_BYTE, new Uint8Array(64)); });
    return out;
  },
};
