// 2D canvas drawing, run by webgl_canvas.rs like the cases of
// webgl_canvas.js: '[name, value]' pairs, expected as Chromium has them.
const N = 12;
const make = (w = N, h = w) => Object.assign(document.createElement('canvas'), { width: w, height: h });
// Four coloured quarters (one half transparent) and a white dot.
const picture = (w = 8, h = w) => {
  const c = make(w, h), x = c.getContext('2d');
  [['#ff0000', 0, 0], ['#00ff00', 1, 0], ['#0000ff', 0, 1], ['rgba(255,255,0,.4)', 1, 1]].forEach(([color, i, j]) => {
    x.fillStyle = color;
    x.fillRect(i * w / 2, j * h / 2, w / 2, h / 2);
  });
  x.fillStyle = '#fff';
  x.fillRect(1, 1, 1, 1);
  return c;
};
const image = async c => { const i = new Image(); i.src = c.toDataURL(); await i.decode(); return i; };
// All pixels, premultiplied and in steps of 1/255.
const all = x => {
  const d = x.getImageData(0, 0, x.canvas.width, x.canvas.height).data, out = [];
  for (let i = 0; i < d.length; i += 4) out.push(Math.round(d[i] * d[i + 3] / 255), Math.round(d[i + 1] * d[i + 3] / 255), Math.round(d[i + 2] * d[i + 3] / 255), d[i + 3]);
  return out.join();
};
const at = (x, i = 1, j = 1) => [...x.getImageData(i, j, 1, 1).data].join();
const solid = (color, size = 4) => { const c = make(size), x = c.getContext('2d'); x.fillStyle = color; x.fillRect(0, 0, size, size); return c; };
const glSolid = (...color) => { const g = make(4).getContext('webgl'); g.clearColor(...color); g.clear(g.COLOR_BUFFER_BIT); return g; };

const cases = {
  // A draw takes its source as it is then, whatever becomes of that.
  async lifetimes() {
    const out = [], target = () => make(4).getContext('2d');
    const bitmap = () => createImageBitmap(solid('#f00'));
    for (const mode of ['source-over', 'copy']) {
      const x = target(), b = await bitmap();
      x.globalCompositeOperation = mode;
      x.drawImage(b, 0, 0);
      b.close();
      out.push(['closed ' + mode, at(x)]);
    }
    { const x = target(), b = await bitmap();
      x.drawImage(b, 0, 0);
      const copy = structuredClone(b, { transfer: [b] });
      copy.close();
      out.push(['transferred', at(x)]); }
    { const o = new OffscreenCanvas(4, 4), y = o.getContext('2d'), x = target();
      y.fillStyle = '#f00';
      y.fillRect(0, 0, 4, 4);
      x.drawImage(o, 0, 0);
      o.width = 2;
      out.push(['offscreen resized', at(x)]);
      y.fillStyle = '#0f0';
      y.fillRect(0, 0, 4, 4);
      x.drawImage(o, 0, 0);
      const b = o.transferToImageBitmap();
      out.push(['offscreen taken', at(x)]);
      x.drawImage(b, 0, 0);
      b.close();
      out.push(['taken closed', at(x)]); }
    { const c = solid('#f00'), y = c.getContext('2d'), x = target();
      x.drawImage(c, 0, 0);
      c.height = 3;
      out.push(['canvas resized', at(x)]);
      y.fillStyle = '#0f0';
      y.fillRect(0, 0, 4, 4);
      x.drawImage(c, 0, 0);
      y.fillStyle = '#00f';
      y.fillRect(0, 0, 4, 4);
      out.push(['canvas painted', at(x)]);
      x.drawImage(c, 0, 0);
      y.reset();
      out.push(['canvas reset', at(x)]); }
    { const g = glSolid(1, 0, 0, 1), x = target();
      x.drawImage(g.canvas, 0, 0, 2, 4);
      g.clearColor(0, 1, 0, 1);
      g.clear(g.COLOR_BUFFER_BIT);
      x.drawImage(g.canvas, 2, 0, 2, 4);
      g.canvas.width = 5;
      out.push(['webgl', at(x), at(x, 3)]); }
    { const i = await image(solid('#f00')), x = target();
      x.drawImage(i, 0, 0);
      i.src = solid('#0f0').toDataURL();
      out.push(['image replaced', at(x)]); }
    { const x = target(), c = x.canvas;
      x.fillStyle = '#f00';
      x.fillRect(0, 0, 2, 4);
      x.drawImage(c, 2, 0);
      out.push(['itself', all(x)]); }
    { // As a frame arrives from a worker each time.
      const x = target();
      for (const color of ['#f00', '#00f']) {
        const b = await createImageBitmap(solid(color, 8));
        x.canvas.width = 4;
        x.globalCompositeOperation = 'copy';
        x.drawImage(b, -2, -2, 8, 8);
        b.close();
      }
      await new Promise(requestAnimationFrame);
      out.push(['frames', at(x)]); }
    { const x = target(), b = await bitmap(), error = f => { try { return String(f()); } catch (e) { return e.name; } };
      b.close();
      for (const source of [b, make(0, 4), new OffscreenCanvas(4, 0), new Image()])
        out.push(['unusable', error(() => x.drawImage(source, 0, 0)), error(() => x.createPattern(source, 'repeat'))]); }
    return out;
  },
  // Every kind of source, whole, scaled and in part.
  async sources() {
    const c = picture(), out = [], gl = make(8).getContext('webgl');
    gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
    const o = new OffscreenCanvas(8, 8);
    o.getContext('2d').drawImage(c, 0, 0);
    const list = { canvas: c, offscreen: o, bitmap: await createImageBitmap(c), image: await image(c) };
    const rects = { whole: [0, 0], moved: [3, -2], half: [0, 0, 4, 4], third: [0, 0, 24, 24], flat: [1, 1, 8, 2],
      part: [2, 2, 4, 4, 1, 1, 4, 4], 'part scaled': [2, 2, 4, 4, 0, 0, 12, 12], pixel: [1, 1, 1, 1, 0, 0, 12, 12],
      'beside left': [-4, -4, 8, 8, 0, 0, 8, 8], 'beside right': [4, 4, 8, 8, 0, 0, 12, 12], mirrored: [0, 0, 8, 8, 8, 0, -8, 8], turned: [0, 0, 8, 8, 8, 8, -8, -8] };
    for (const source in list) for (const smooth of [true, false]) for (const rect in rects) {
      const x = make().getContext('2d');
      x.imageSmoothingEnabled = smooth;
      x.drawImage(list[source], ...rects[rect]);
      out.push([source, smooth, rect.replace(' ', '-'), all(x)]);
    }
    // Large and very small ones, whose parts lie far outside.
    const big = picture(64);
    for (const smooth of [true, false]) for (const [name, source, ...rect] of [['shrunk', big, 0, 0, 12, 12], ['tiny', big, 5, 5, 2, 2],
      ['dot', big, 5, 5, 1, 1], ['huge', c, -4000, -4000, 8016, 8016], ['line', make(1), 0, 0, 12, 12],
      ['wide', picture(8, 2), 0, 0, 16, 6], ['backwards', c, 8, 8, -6, -6, 0, 0, 6, 6], ['nothing', c, 0, 0, 0, 4], ['zero-part', c, 1, 1, 0, 4, 0, 0, 4, 4]]) {
      const x = make().getContext('2d');
      x.imageSmoothingEnabled = smooth;
      x.drawImage(source, ...rect);
      out.push([name, smooth, all(x)]);
    }
    return out;
  },
  // Transforms, clips, alpha and shadows.
  states() {
    const c = picture(), out = [];
    const state = {
      enlarged: x => { x.beginPath(); x.rect(0, 0, 11, 11); x.clip(); x.scale(1.4, 1.4); },
      // (GPUs treat the edges of moved images differently: clip them.)
      fraction: x => { x.beginPath(); x.rect(2, 2, 5, 5); x.clip(); x.translate(.4, .25); },
      halved: x => x.scale(.5, .5),
      mirrored: x => { x.translate(12, 0); x.scale(-1, 1); },
      quarter: x => { x.translate(10, 0); x.rotate(Math.PI / 2); },
      'clip-rect': x => { x.beginPath(); x.rect(2, 3, 5, 4); x.clip(); },
      'clip-twice': x => { x.beginPath(); x.rect(0, 0, 6, 12); x.clip(); x.beginPath(); x.rect(3, 0, 9, 5); x.clip(); },
      'clip-moved': x => { x.translate(2, 2); x.beginPath(); x.rect(0, 0, 4, 4); x.clip(); },
      restored: x => { x.save(); x.beginPath(); x.rect(0, 0, 1, 1); x.clip(); x.globalAlpha = .1; x.restore(); },
      alpha: x => { x.globalAlpha = .4; },
      shadow: x => { x.shadowColor = '#0f0f0f'; x.shadowOffsetX = 3; x.shadowOffsetY = 2; },
    };
    for (const smooth of [true, false]) for (const name in state) {
      const x = make().getContext('2d');
      x.imageSmoothingEnabled = smooth;
      state[name](x);
      x.drawImage(c, 0, 0);
      out.push([name, smooth, all(x)]);
    }
    { // Without alpha every pixel stays opaque.
      const x = make(6).getContext('2d', { alpha: false });
      x.fillStyle = '#f00';
      x.fillRect(0, 0, 6, 6);
      x.clearRect(0, 0, 3, 3);
      out.push(['opaque clearRect', all(x)]);
      x.globalCompositeOperation = 'copy';
      x.globalAlpha = .4;
      x.drawImage(picture(4), 0, 0);
      out.push(['opaque copy', all(x)]);
      x.globalCompositeOperation = 'destination-in';
      x.fillRect(1, 1, 2, 2);
      out.push(['opaque destination-in', all(x)]); }
    { const x = make(6).getContext('2d');
      x.fillStyle = '#f00';
      x.fillRect(0, 0, 6, 6);
      x.clearRect(1, 1, 2, 2);
      x.clearRect(5, 5, -1, -1);
      out.push(['clearRect', all(x)]);
      x.globalCompositeOperation = 'copy';
      x.drawImage(x.canvas, 2, 1);
      out.push(['copy itself', all(x)]);
      x.globalCompositeOperation = 'source-in';
      x.fillStyle = x.createPattern(picture(4), 'repeat');
      x.fillRect(0, 0, 4, 6);
      out.push(['pattern source-in', all(x)]); }
    return out;
  },
  // Every composite mode: drawn images and filled shapes over a half.
  composites() {
    const out = [], c = picture(6);
    // ('color' and 'exclusion' round up to 14 and 2 levels off.)
    for (const mode of ['source-over', 'source-in', 'source-out', 'source-atop', 'destination-over', 'destination-in', 'destination-out',
      'destination-atop', 'lighter', 'copy', 'xor', 'multiply', 'screen', 'overlay', 'darken', 'lighten', 'color-dodge', 'color-burn',
      'hard-light', 'soft-light', 'difference', 'hue', 'saturation', 'luminosity']) {
      for (const what of ['image', 'rect', 'path', 'clipped']) {
        const x = make(8).getContext('2d');
        x.fillStyle = 'rgba(200,100,51,.8)';
        x.fillRect(0, 0, 8, 4);
        if (what === 'clipped') { x.beginPath(); x.rect(0, 0, 8, 6); x.clip(); }
        x.globalCompositeOperation = mode;
        x.fillStyle = 'rgba(0,102,204,.6)';
        if (what === 'rect') x.fillRect(1, 1, 6, 6);
        else if (what === 'path') { x.beginPath(); x.rect(1, 1, 6, 6); x.fill(); }
        else x.drawImage(c, 1, 1);
        out.push([mode, what, all(x)]);
      }
    }
    return out;
  },
};
