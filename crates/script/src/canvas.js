//# chunk canvas
'use strict';
{
const { I, N } = this;
I.loadChunk('dom');
const G = globalThis;
const { ID, KEY, domErr, defineProps, getters, illegal, nid } = I;
const C = I.CV || (I.CV = N.canvas());
const TAU = Math.PI * 2;
const STATES = new WeakMap();
// Canvases whose control moved to an `OffscreenCanvas` (the element's
// placeholder bitmap is owned by the OffscreenCanvas from then on).
const TRANSFERRED = new WeakSet();
const dirtyStates = new Set();
let scheduled = false;

const toULong = v => Math.trunc(Number(v)) >>> 0;
const later = G.setTimeout;
// --- Web IDL ------------------------------------------------------------------
const execute = (m, iface) => `Failed to execute '${m}' on '${iface}': `;
const count = (got, n, what) => { if (got < n) throw new TypeError(`${what}${n} argument${n > 1 ? 's' : ''} required, but only ${got} present.`); };
// `[EnforceRange] long` and `unsigned long`.
const enforce = (v, what, type = 'long', lo = -0x80000000, hi = 0x7fffffff) => {
  v = Number(v);
  const why = v !== v ? 'not' : v === Infinity || v === -Infinity ? 'infinite and not' : null;
  if (why) throw new TypeError(`${what}Value is ${why} of type '${type}'.`);
  v = Math.trunc(v) + 0;
  if (v < lo || v > hi) throw new TypeError(`${what}Value is outside the '${type}' value range.`);
  return v;
};
const enforceSize = (v, what) => enforce(v, what, 'unsigned long', 0, 0xffffffff);
// Member `name` of an options object, one of `values`.
const member = (o, name, values, fallback, what, dictionary, type) => {
  if (o[name] === undefined) return fallback;
  const v = String(o[name]);
  if (!values.includes(v)) throw new TypeError(`${what}Failed to read the '${name}' property from '${dictionary}': The provided value '${v}' is not a valid enum value of type ${type}.`);
  return v;
};
const isObject = v => (typeof v === 'object' && v !== null) || typeof v === 'function';
const COLOR_SPACES = ['srgb', 'display-p3'];
// The attributes of a new context, checked for every kind of context.
I.contextAttributes = (opts, iface) => {
  const o = isObject(opts) ? opts : {}, what = execute('getContext', iface), dictionary = 'CanvasContextCreationAttributesModule';
  member(o, 'colorSpace', COLOR_SPACES, 0, what, dictionary, 'PredefinedColorSpace');
  member(o, 'colorType', ['unorm8', 'float16'], 0, what, dictionary, 'CanvasPixelFormat');
  member(o, 'powerPreference', ['default', 'low-power', 'high-performance'], 0, what, dictionary, 'CanvasPowerPreference');
  return o;
};

// --- colors -----------------------------------------------------------------
// By text: `[canonical text, r, g, b, a]` (bytes), null for what is no color.
const COLORS = new Map();
function parseColor(value, canvas) {
  value = String(value);
  let c = COLORS.get(value);
  if (c !== undefined) return c;
  if (value.length > 11 && value.toLowerCase().includes('currentcolor')) return C.color(value, elementValue(canvas, 'color'));
  c = C.color(value, null);
  if (COLORS.size >= 512) COLORS.clear();
  COLORS.set(value, c);
  return c;
}
// A computed value of a canvas element (null: of no element).
const elementValue = (canvas, property) => canvas && canvas[ID] !== undefined && N.cs ? N.cs(nid(canvas), null, property) || null : null;
function colorBytes(w, c) {
  w.u8(c[1]);
  w.u8(c[2]);
  w.u8(c[3]);
  w.u8(c[4]);
}

// --- command writer ----------------------------------------------------------
class Writer {
  constructor() { this.b = new Uint8Array(512); this.n = 0; this.v = new DataView(this.b.buffer); }
  reset() { this.n = 0; }
  grow(k) {
    if (this.n + k <= this.b.length) return;
    let c = this.b.length * 2;
    while (c < this.n + k) c *= 2;
    const b = new Uint8Array(c);
    b.set(this.b.subarray(0, this.n));
    this.b = b;
    this.v = new DataView(b.buffer);
  }
  u8(x) { this.grow(1); this.b[this.n++] = x & 255; }
  u32(x) { this.grow(4); this.v.setUint32(this.n, x >>> 0, true); this.n += 4; }
  i32(x) { this.grow(4); this.v.setInt32(this.n, x | 0, true); this.n += 4; }
  f32(x) { this.grow(4); this.v.setFloat32(this.n, x, true); this.n += 4; }
  raw(bytes) { this.grow(bytes.length); this.b.set(bytes, this.n); this.n += bytes.length; }
  bytes() { return this.b.subarray(0, this.n); }
}

function scheduleFlush() {
  if (!scheduled) { scheduled = true; Promise.resolve().then(flushAll); }
}
function flushOne(k) {
  if (!k.dirty) return;
  k.dirty = false;
  if (k.handle && k.w.n) C.dispatch(k.handle, k.w.bytes(), k.strings);
  k.w.reset();
  k.strings = [];
  k.strMap = new Map();
}
function flushAll() {
  scheduled = false;
  if (!dirtyStates.size) return;
  const list = [...dirtyStates];
  dirtyStates.clear();
  for (const k of list) flushOne(k);
}
function mark(k) {
  if (!k.handle) return;
  k.dirty = true;
  dirtyStates.add(k);
  scheduleFlush();
}
function discardOps(k) {
  dirtyStates.delete(k);
  k.dirty = false;
  k.w.reset();
  k.strings = [];
  k.strMap = new Map();
}
function str(k, s) {
  let i = k.strMap.get(s);
  if (i === undefined) { i = k.strings.length; k.strings.push(s); k.strMap.set(s, i); }
  return i;
}

// --- paths -------------------------------------------------------------------
// Coordinates are in the user space `m` was the transform of when they were
// added (the current path; a `Path2D` has none).
function newPath(m = null) { return { segs: [], cache: null, m, x: 0, y: 0, sx: 0, sy: 0, has: false, open: false }; }
function pMove(p, x, y) { p.segs.push(1, x, y); p.cache = null; p.x = x; p.y = y; p.sx = x; p.sy = y; p.has = true; p.open = true; }
function pLine(p, x, y) { p.segs.push(2, x, y); p.cache = null; p.x = x; p.y = y; }
function pQuad(p, cx, cy, x, y) { pEnsure(p, cx, cy); p.segs.push(3, cx, cy, x, y); p.cache = null; p.x = x; p.y = y; }
function pCubic(p, c1x, c1y, c2x, c2y, x, y) { p.segs.push(4, c1x, c1y, c2x, c2y, x, y); p.cache = null; p.x = x; p.y = y; }
function pClose(p) { p.segs.push(5); p.cache = null; p.x = p.sx; p.y = p.sy; p.open = false; }
// The subpath to go on with: a new one at the start of the last after a
// `closePath()`, or at `x`, `y`.
function pEnsure(p, x, y) { if (!p.has) pMove(p, x, y); else if (!p.open) pMove(p, p.x, p.y); }
function pLineTo(p, x, y) { if (p.has) { pEnsure(p); pLine(p, x, y); } else pMove(p, x, y); }

function arcToPath(p, cx, cy, rx, ry, rot, start, end, ccw) {
  if (!(rx > 0) || !(ry > 0)) return;
  if (![cx, cy, rx, ry, rot, start, end].every(isFinite)) return;
  let sweep = end - start;
  if (ccw ? sweep <= -TAU : sweep >= TAU) sweep = ccw ? -TAU : TAU;
  else if (ccw ? sweep > 0 : sweep < 0) sweep = ccw ? sweep % TAU - TAU : TAU + sweep % TAU;
  const cosR = Math.cos(rot), sinR = Math.sin(rot);
  const at = a => {
    const x = Math.cos(a) * rx, y = Math.sin(a) * ry;
    return [cx + x * cosR - y * sinR, cy + x * sinR + y * cosR];
  };
  const p0 = at(start);
  pLineTo(p, p0[0], p0[1]);
  if (!sweep) return;
  const n = Math.max(1, Math.ceil(Math.abs(sweep) / (Math.PI / 2)));
  const delta = sweep / n;
  const k = 4 / 3 * Math.tan(delta / 4);
  for (let i = 0; i < n; i++) {
    const a0 = start + delta * i, a1 = a0 + delta;
    const s0 = at(a0), s1 = at(a1);
    const d0x = -Math.sin(a0) * rx, d0y = Math.cos(a0) * ry;
    const d1x = -Math.sin(a1) * rx, d1y = Math.cos(a1) * ry;
    const t0x = d0x * cosR - d0y * sinR, t0y = d0x * sinR + d0y * cosR;
    const t1x = d1x * cosR - d1y * sinR, t1y = d1x * sinR + d1y * cosR;
    pCubic(p, s0[0] + k * t0x, s0[1] + k * t0y, s1[0] - k * t1x, s1[1] - k * t1y, s1[0], s1[1]);
  }
  p.open = true;
}

// Everything finite (a call with anything else does nothing).
const finite = (a, b, c = 0, d = 0, e = 0, f = 0) => (a - a) + (b - b) + (c - c) + (d - d) + (e - e) + (f - f) === 0;
const negative = (what, name, r) => { throw domErr('IndexSizeError', `${what}The ${name} provided (${r}) is negative.`); };
// The members `CanvasPath` gives contexts and `Path2D`: `at(this)` is the path
// to add to, null when the transform leaves no space for one.
const pathMembers = (iface, at) => ({
  moveTo(x, y) { if (arguments.length < 2) count(arguments.length, 2, execute('moveTo', iface(this))); x = +x; y = +y; const p = at(this); if (p && finite(x, y)) pMove(p, x, y); },
  lineTo(x, y) { if (arguments.length < 2) count(arguments.length, 2, execute('lineTo', iface(this))); x = +x; y = +y; const p = at(this); if (p && finite(x, y)) pLineTo(p, x, y); },
  quadraticCurveTo(cpx, cpy, x, y) {
    if (arguments.length < 4) count(arguments.length, 4, execute('quadraticCurveTo', iface(this)));
    cpx = +cpx; cpy = +cpy; x = +x; y = +y;
    const p = at(this);
    if (p && finite(cpx, cpy, x, y)) pQuad(p, cpx, cpy, x, y);
  },
  bezierCurveTo(c1x, c1y, c2x, c2y, x, y) {
    if (arguments.length < 6) count(arguments.length, 6, execute('bezierCurveTo', iface(this)));
    c1x = +c1x; c1y = +c1y; c2x = +c2x; c2y = +c2y; x = +x; y = +y;
    const p = at(this);
    if (p && finite(c1x, c1y, c2x, c2y, x, y)) { pEnsure(p, c1x, c1y); pCubic(p, c1x, c1y, c2x, c2y, x, y); }
  },
  arc(x, y, r, start, end, ccw = false) {
    if (arguments.length < 5) count(arguments.length, 5, execute('arc', iface(this)));
    x = +x; y = +y; r = +r; start = +start; end = +end;
    const p = at(this);
    if (!finite(x, y, r, start, end)) return;
    if (r < 0) negative(execute('arc', iface(this)), 'radius', r);
    if (p) pathEllipse(p, x, y, r, r, 0, start, end, !!ccw);
  },
  arcTo(x1, y1, x2, y2, r) {
    if (arguments.length < 5) count(arguments.length, 5, execute('arcTo', iface(this)));
    x1 = +x1; y1 = +y1; x2 = +x2; y2 = +y2; r = +r;
    const p = at(this);
    if (!finite(x1, y1, x2, y2, r)) return;
    if (r < 0) negative(execute('arcTo', iface(this)), 'radius', r);
    if (p) pathArcTo(p, x1, y1, x2, y2, r);
  },
  ellipse(x, y, rx, ry, rot, start, end, ccw = false) {
    if (arguments.length < 7) count(arguments.length, 7, execute('ellipse', iface(this)));
    x = +x; y = +y; rx = +rx; ry = +ry; rot = +rot; start = +start; end = +end;
    const p = at(this);
    if (!finite(x, y, rx, ry, rot, start + end)) return;
    if (rx < 0) negative(execute('ellipse', iface(this)), 'major-axis radius', rx);
    if (ry < 0) negative(execute('ellipse', iface(this)), 'minor-axis radius', ry);
    if (p) pathEllipse(p, x, y, rx, ry, rot, start, end, !!ccw);
  },
  rect(x, y, w, h) { if (arguments.length < 4) count(arguments.length, 4, execute('rect', iface(this))); x = +x; y = +y; w = +w; h = +h; const p = at(this); if (p && finite(x, y, w, h)) pathRect(p, x, y, w, h); },
  roundRect(x, y, w, h, radii = 0) {
    const what = execute('roundRect', iface(this));
    if (arguments.length < 4) count(arguments.length, 4, what);
    x = +x; y = +y; w = +w; h = +h;
    const p = at(this) || newPath();
    if (finite(x, y, w, h)) pathRoundRect(p, x, y, w, h, radii, what);
  },
  closePath() { const p = at(this); if (p && p.has && p.open) pClose(p); },
});
function pathEllipse(p, x, y, rx, ry, rot, start, end, ccw) {
  if (rx && ry) { arcToPath(p, x, y, rx, ry, rot, start, end, ccw); return; }
  // Flat: lines between the extremes the arc passes.
  const at = a => { const c = Math.cos(a) * rx, s = Math.sin(a) * ry; pLineTo(p, x + c * Math.cos(rot) - s * Math.sin(rot), y + c * Math.sin(rot) + s * Math.cos(rot)); };
  let sweep = end - start;
  if (ccw ? sweep <= -TAU : sweep >= TAU) sweep = ccw ? -TAU : TAU;
  else if (ccw ? sweep > 0 : sweep < 0) sweep = ccw ? sweep % TAU - TAU : TAU + sweep % TAU;
  at(start);
  if (!rx && !ry || !sweep) return;
  const quarter = Math.PI / 2, step = ccw ? -1 : 1;
  for (let i = (ccw ? Math.ceil(start / quarter) : Math.floor(start / quarter)) + step; (i * quarter - start - sweep) * step < 0; i += step) at(i * quarter);
  at(start + sweep);
}
function pathRect(p, x, y, w, h) {
  pMove(p, x, y); pLine(p, x + w, y); pLine(p, x + w, y + h); pLine(p, x, y + h);
  pClose(p);
}
function pathRoundRect(p, x, y, w, h, radii, what) {
  const list = isObject(radii) && typeof radii[Symbol.iterator] === 'function' ? Array.from(radii) : [radii];
  if (list.length < 1 || list.length > 4) throw new RangeError(`${what}${list.length} radii provided. Between one and four radii are necessary.`);
  let skip = false;
  const each = [];
  for (const v of list) {
    const r = isObject(v) ? [v.x === undefined ? 0 : +v.x, v.y === undefined ? 0 : +v.y] : [+v, +v];
    if (!finite(r[0], r[1])) { skip = true; continue; }
    if (r[0] < 0 || r[1] < 0) throw new RangeError(`${what}Radius value ${r[0] < 0 ? r[0] : r[1]} is negative.`);
    each.push(r);
  }
  if (skip) return;
  const n = each.length;
  let c = [each[0], each[n > 1 ? 1 : 0], each[n > 2 ? 2 : 0], each[n > 3 ? 3 : n > 1 ? 1 : 0]];
  if (w < 0) { x += w; w = -w; c = [c[1], c[0], c[3], c[2]]; }
  if (h < 0) { y += h; h = -h; c = [c[3], c[2], c[1], c[0]]; }
  const fit = (side, a, b) => a + b > side ? side / (a + b) : 1;
  const scale = Math.min(fit(w, c[0][0], c[1][0]), fit(h, c[1][1], c[2][1]), fit(w, c[2][0], c[3][0]), fit(h, c[3][1], c[0][1]));
  const [tl, tr, br, bl] = c.map(r => [r[0] * scale, r[1] * scale]);
  // (A corner without a radius is where the sides meet.)
  for (const r of [tl, tr, br, bl]) if (!r[0] || !r[1]) r[0] = r[1] = 0;
  const corner = (r, cx, cy, from) => { if (r[0]) arcToPath(p, cx, cy, r[0], r[1], 0, from, from + Math.PI / 2, false); };
  pMove(p, x + tl[0], y);
  pLine(p, x + w - tr[0], y);
  corner(tr, x + w - tr[0], y + tr[1], -Math.PI / 2);
  pLine(p, x + w, y + h - br[1]);
  corner(br, x + w - br[0], y + h - br[1], 0);
  pLine(p, x + bl[0], y + h);
  corner(bl, x + bl[0], y + h - bl[1], Math.PI / 2);
  pLine(p, x, y + tl[1]);
  corner(tl, x + tl[0], y + tl[1], Math.PI);
  pClose(p);
  pMove(p, x, y);
}

function pathArcTo(p, x1, y1, x2, y2, r) {
  if (!p.has) { pMove(p, x1, y1); return; }
  pEnsure(p);
  const x0 = p.x, y0 = p.y;
  if ((x0 === x1 && y0 === y1) || (x1 === x2 && y1 === y2) || !r) { pLineTo(p, x1, y1); return; }
  const d1x = x0 - x1, d1y = y0 - y1, d2x = x2 - x1, d2y = y2 - y1;
  const l1 = Math.hypot(d1x, d1y), l2 = Math.hypot(d2x, d2y);
  if (!l1 || !l2) { pLineTo(p, x1, y1); return; }
  const a0 = Math.atan2(d1y, d1x), a2 = Math.atan2(d2y, d2x);
  let da = a2 - a0;
  while (da <= -Math.PI) da += TAU;
  while (da > Math.PI) da -= TAU;
  const tanHalf = Math.tan(Math.abs(da) / 2);
  if (!isFinite(tanHalf) || tanHalf <= 0) { pLineTo(p, x1, y1); return; }
  const t = r / tanHalf;
  const p1x = x1 + Math.cos(a0) * t, p1y = y1 + Math.sin(a0) * t;
  const p2x = x1 + Math.cos(a2) * t, p2y = y1 + Math.sin(a2) * t;
  const bis = a0 + da / 2;
  const cd = r / Math.sin(Math.abs(da) / 2);
  const cx = x1 + Math.cos(bis) * cd, cy = y1 + Math.sin(bis) * cd;
  pLineTo(p, p1x, p1y);
  arcToPath(p, cx, cy, r, r, 0, Math.atan2(p1y - cy, p1x - cx), Math.atan2(p2y - cy, p2x - cx), da < 0);
}

function pathBytes(p) {
  if (p.cache) return p.cache;
  const w = new Writer();
  const s = p.segs;
  let i = 0;
  while (i < s.length) {
    const op = s[i++];
    w.u8(op);
    const n = op === 1 || op === 2 ? 2 : op === 3 ? 4 : op === 4 ? 6 : 0;
    for (let j = 0; j < n; j++) w.f32(s[i++]);
  }
  p.cache = w.bytes().slice();
  return p.cache;
}
function writePath(w, p) {
  const b = pathBytes(p);
  w.u32(b.length);
  w.raw(b);
}

function svgArc(p, x1, y1, rx, ry, phiDeg, largeArc, sweep, x2, y2) {
  rx = Math.abs(rx); ry = Math.abs(ry);
  if (!rx || !ry) { pLineTo(p, x2, y2); return; }
  const phi = phiDeg * Math.PI / 180;
  const cos = Math.cos(phi), sin = Math.sin(phi);
  const dx2 = (x1 - x2) / 2, dy2 = (y1 - y2) / 2;
  const x1p = cos * dx2 + sin * dy2, y1p = -sin * dx2 + cos * dy2;
  let rxs = rx * rx, rys = ry * ry;
  const x1ps = x1p * x1p, y1ps = y1p * y1p;
  const lambda = x1ps / rxs + y1ps / rys;
  if (lambda > 1) { const s = Math.sqrt(lambda); rx *= s; ry *= s; rxs = rx * rx; rys = ry * ry; }
  let num = rxs * rys - rxs * y1ps - rys * x1ps;
  if (num < 0) num = 0;
  const den = rxs * y1ps + rys * x1ps;
  const coef = (largeArc === sweep ? -1 : 1) * Math.sqrt(den ? num / den : 0);
  const cxp = coef * (rx * y1p / ry), cyp = coef * (-ry * x1p / rx);
  const cx = cos * cxp - sin * cyp + (x1 + x2) / 2;
  const cy = sin * cxp + cos * cyp + (y1 + y2) / 2;
  const theta1 = Math.atan2((y1p - cyp) / ry, (x1p - cxp) / rx);
  let dtheta = Math.atan2((-y1p - cyp) / ry, (-x1p - cxp) / rx) - theta1;
  if (!sweep && dtheta > 0) dtheta -= TAU;
  if (sweep && dtheta < 0) dtheta += TAU;
  arcToPath(p, cx, cy, rx, ry, phi, theta1, theta1 + dtheta, dtheta < 0);
}

// SVG path data up to its first error.
const ARGS = { M: 2, L: 2, H: 1, V: 1, C: 6, S: 4, Q: 4, T: 2, A: 7, Z: 0 };
function svgCommands(d, run) {
  const n = d.length;
  let i = 0;
  const code = () => d.charCodeAt(i), digit = () => { const c = code(); return c >= 48 && c <= 57; };
  const spaces = () => { for (let c = code(); c === 32 || c >= 9 && c <= 13 && c !== 11; c = code()) i++; };
  const comma = () => { spaces(); if (code() === 44) { i++; spaces(); } };
  const number = () => {
    const from = i;
    if (code() === 43 || code() === 45) i++;
    const start = i;
    while (digit()) i++;
    let some = i > start;
    if (code() === 46) { i++; some = digit(); while (digit()) i++; }
    if (!some) return NaN;
    if (code() === 69 || code() === 101) {
      const e = i++;
      if (code() === 43 || code() === 45) i++;
      if (digit()) while (digit()) i++; else i = e;
    }
    return Number(d.slice(from, i));
  };
  const flag = () => { const c = code(); if (c !== 48 && c !== 49) return NaN; i++; return c - 48; };
  let first = true;
  for (spaces(); i < n; spaces()) {
    let letter = d[i];
    const arity = ARGS[letter.toUpperCase()];
    if (arity === undefined || first && arity !== 2 || first && letter !== 'M' && letter !== 'm') return;
    first = false;
    i++;
    spaces();
    if (!arity) { run(letter, []); continue; }
    for (;;) {
      const args = [];
      for (let k = 0; k < arity; k++) {
        if (k) comma();
        const v = arity === 7 && (k === 3 || k === 4) ? flag() : number();
        if (v !== v) return;
        args.push(v);
      }
      run(letter, args);
      if (letter === 'M') letter = 'L';
      if (letter === 'm') letter = 'l';
      const end = i;
      comma();
      const c = code();
      if (!(digit() || c === 43 || c === 45 || c === 46)) { if (d.slice(end, i).includes(',')) return; break; }
    }
  }
}
function parseSvgPath(p, d) {
  // The end of the last curve's control point, for `S` and `T`.
  let ctrlX = 0, ctrlY = 0, last = '';
  svgCommands(d, (letter, a) => {
    const command = letter.toUpperCase(), cx = p.x, cy = p.y;
    const dx = letter === command ? 0 : cx, dy = letter === command ? 0 : cy;
    const n = a.length, x = command === 'V' ? cx : command === 'H' ? a[0] + dx : a[n - 2] + dx, y = command === 'H' ? cy : a[n - 1] + dy;
    if (command === 'M') pMove(p, x, y);
    else if (command === 'Z') { if (p.open) pClose(p); }
    else {
      pEnsure(p);
      if (n <= 2 && command !== 'T') pLine(p, x, y);
      else if (command === 'A') svgArc(p, cx, cy, a[0], a[1], a[2], a[3] !== 0, a[4] !== 0, x, y);
      else if (command === 'C' || command === 'S') {
        const c = command === 'C', smooth = last === 'C' || last === 'S';
        const x1 = c ? a[0] + dx : smooth ? 2 * cx - ctrlX : cx, y1 = c ? a[1] + dy : smooth ? 2 * cy - ctrlY : cy;
        ctrlX = a[n - 4] + dx; ctrlY = a[n - 3] + dy;
        pCubic(p, x1, y1, ctrlX, ctrlY, x, y);
      } else {
        const smooth = last === 'Q' || last === 'T';
        ctrlX = n === 4 ? a[0] + dx : smooth ? 2 * cx - ctrlX : cx;
        ctrlY = n === 4 ? a[1] + dy : smooth ? 2 * cy - ctrlY : cy;
        pQuad(p, ctrlX, ctrlY, x, y);
      }
    }
    last = command;
  });
}

// Adds `src` to `dst` through `m`; `dst` may be `src`, with its segments
// taken out as `s`.
function transformPath(dst, src, m, s = src.segs) {
  const [a, b, c, d, e, f] = m || [1, 0, 0, 1, 0, 0];
  let i = 0;
  while (i < s.length) {
    const op = s[i++];
    dst.segs.push(op);
    const n = op === 1 || op === 2 ? 1 : op === 3 ? 2 : op === 4 ? 3 : 0;
    for (let j = 0; j < n; j++) {
      const x = s[i++], y = s[i++];
      dst.segs.push(a * x + c * y + e, b * x + d * y + f);
    }
  }
  dst.cache = null;
  const lx = a * src.x + c * src.y + e, ly = b * src.x + d * src.y + f;
  dst.x = lx; dst.y = ly;
  const sx = a * src.sx + c * src.sy + e, sy = b * src.sx + d * src.sy + f;
  dst.sx = sx; dst.sy = sy;
  dst.has ||= src.has;
  dst.open = src.open;
}
const invert = m => {
  const det = m[0] * m[3] - m[1] * m[2];
  if (!det || det - det !== 0) return null;
  return [m[3] / det, -m[1] / det, -m[2] / det, m[0] / det, (m[2] * m[5] - m[3] * m[4]) / det, (m[1] * m[4] - m[0] * m[5]) / det];
};
// The context's path in its user space of now; null while the transform
// cannot be undone (nothing is added or drawn then).
function currentPath(k) {
  const p = k.path, m = k.s.m;
  if (p.m === m) return p;
  const back = invert(m);
  if (!back) return null;
  if (p.has) transformPath(p, p, mul(back, p.m), p.segs.splice(0));
  p.m = m;
  return p;
}

// --- gradients / patterns ----------------------------------------------------
class CanvasGradient {
  constructor() { illegal(); }
  addColorStop(offset, color) {
    const what = execute('addColorStop', 'CanvasGradient');
    if (arguments.length < 2) count(arguments.length, 2, what);
    const off = +offset;
    if (!finite(off, 0)) throw new TypeError(what + 'The provided double value is non-finite.');
    if (off < 0 || off > 1) throw domErr('IndexSizeError', `${what}The provided value (${off}) is outside the range (0.0, 1.0).`);
    const c = parseColor(color, null);
    if (!c) throw domErr('SyntaxError', `${what}The value provided ('${color}') could not be parsed as a color.`);
    const { stops } = this[KEY];
    let at = stops.length;
    while (at && stops[at - 1][0] > off) at--;
    stops.splice(at, 0, [off, c[1], c[2], c[3], c[4]]);
  }
}
function makeGradient(kind, coords) {
  const g = Object.create(CanvasGradient.prototype);
  g[KEY] = { kind, coords, stops: [] };
  return g;
}
// Frees the surfaces of patterns, bitmaps and offscreen canvases nobody can
// use any more (after the drawing that did). `unregister` those that move to
// another object.
const unused = new FinalizationRegistry(handle => { flushAll(); C.release(handle); });
const keep = (owner, handle) => { if (handle) unused.register(owner, handle, owner); return handle; };
class CanvasPattern {
  constructor() { illegal(); }
  setTransform(transform = {}) {
    this[KEY].m = matrixFrom(transform, execute('setTransform', 'CanvasPattern'));
  }
}

// --- ImageData ---------------------------------------------------------------
const FORMATS = ['rgba-unorm8', 'rgba-float16'];
// `ImageDataSettings`: the color space and the pixel format.
const imageSettings = (o, what) => {
  if (o !== undefined && o !== null && !isObject(o)) throw new TypeError(`${what}The provided value is not of type 'ImageDataSettings'.`);
  o ??= {};
  return [member(o, 'colorSpace', COLOR_SPACES, 'srgb', what, 'ImageDataSettings', 'PredefinedColorSpace'),
    member(o, 'pixelFormat', FORMATS, 'rgba-unorm8', what, 'ImageDataSettings', 'ImageDataPixelFormat')];
};
const MAX_BYTES = 0x7fffffff;
class ImageData {
  constructor(a, b, c = undefined, d = undefined) {
    const what = "Failed to construct 'ImageData': ";
    if (arguments.length < 2) count(arguments.length, 2, what);
    const zero = side => domErr('IndexSizeError', `${what}The source ${side} is zero or not a number.`);
    const floats = !!G.Float16Array && a instanceof G.Float16Array;
    if (!floats && !(a instanceof Uint8ClampedArray)) {
      const width = toULong(a), height = toULong(b), [space, format] = imageSettings(c, what);
      if (!width) throw zero('width');
      if (!height) throw zero('height');
      const bytes = width * height * (format === FORMATS[1] ? 8 : 4);
      if (width > 0x7fffffff || height > 0x7fffffff) throw domErr('IndexSizeError', what + 'The requested image size exceeds the supported range.');
      if (bytes > MAX_BYTES) throw new RangeError(what + 'Out of memory at ImageData creation.');
      setPixels(this, width, height, emptyPixels(width * height, format), space, format);
      return;
    }
    const width = toULong(b), [space, format] = imageSettings(d, what);
    if (floats !== (format === FORMATS[1])) throw domErr('InvalidStateError', what + (floats ? 'Float16Array must use rgba-float16 pixelFormat.' : 'Uint8ClampedArray must use rgba-unorm8 pixelFormat.'));
    if (!width) throw zero('width');
    const n = a.length;
    if (!n) throw domErr('InvalidStateError', what + 'The input data has zero elements.');
    if (n % 4) throw domErr('InvalidStateError', what + 'The input data length is not a multiple of 4.');
    if (n % (4 * width)) throw domErr('IndexSizeError', what + 'The input data length is not a multiple of (4 * width).');
    const height = c === undefined ? n / (4 * width) : toULong(c);
    if (!height) throw zero('height');
    if (n !== 4 * width * height) throw domErr('IndexSizeError', what + 'The input data length is not equal to (4 * width * height).');
    setPixels(this, width, height, a, space, format);
  }
  get width() { return this[KEY].width; }
  get height() { return this[KEY].height; }
  get data() { return this[KEY].data; }
  get colorSpace() { return this[KEY].colorSpace; }
  get pixelFormat() { return this[KEY].pixelFormat; }
}
const emptyPixels = (n, format) => format === FORMATS[1] ? new G.Float16Array(n * 4) : new Uint8ClampedArray(n * 4);
function setPixels(image, width, height, data, colorSpace = 'srgb', pixelFormat = FORMATS[0]) {
  Object.defineProperty(image, KEY, { value: { width, height, data, colorSpace, pixelFormat }, configurable: true });
  Object.defineProperty(image, 'data', { value: data, enumerable: true, configurable: true });
  return image;
}
const makeImageData = (...a) => setPixels(Object.create(ImageData.prototype), ...a);
// How natives take pixels: bit 0: display-p3, bit 1: half floats.
const pixelKind = (colorSpace, pixelFormat) => (colorSpace === 'srgb' ? 0 : 1) | (pixelFormat === FORMATS[1] ? 2 : 0);
const bytesOf = data => new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
// Its pixels as sRGB bytes.
I.imagePixels = image => {
  const i = image[KEY], kind = pixelKind(i.colorSpace, i.pixelFormat);
  return kind ? C.pixels(bytesOf(i.data), kind) : i.data;
};

class TextMetrics {
  constructor() { illegal(); }
}
getters(TextMetrics.prototype, Object.fromEntries(['width', 'actualBoundingBoxLeft', 'actualBoundingBoxRight', 'fontBoundingBoxAscent', 'fontBoundingBoxDescent',
  'actualBoundingBoxAscent', 'actualBoundingBoxDescent', 'emHeightAscent', 'emHeightDescent', 'hangingBaseline', 'alphabeticBaseline', 'ideographicBaseline'].map((name, i) => [name, function () { return this[KEY][i]; }])));

// --- ImageBitmap / OffscreenCanvas ------------------------------------------
class ImageBitmap {
  constructor() { illegal(); }
  get width() { return this[KEY].width; }
  get height() { return this[KEY].height; }
  close() { closeBitmap(this[KEY]); }
}
function closeBitmap(s) {
  // (Recorded draws still need it.)
  if (!s.closed) { flushAll(); s.closed = true; s.width = s.height = 0; C.release(s.handle); }
}
// `straight`: uploads to WebGL take straight alpha (`premultiplyAlpha: 'none'`).
function makeBitmap(handle, width, height, straight = false) {
  const b = Object.create(ImageBitmap.prototype);
  Object.defineProperty(b, KEY, { value: { handle, width, height, closed: false, straight }, configurable: true });
  keep(b, handle);
  return b;
}

// A context: `s` is the drawing state (`save()` keeps a copy; its values are
// replaced, never changed), the rest belongs to the context.
const DEFAULTS = {
  m: [1, 0, 0, 1, 0, 0],
  // Colors as `parseColor` gives them, or a gradient or pattern in `…O`.
  fill: parseColor('#000000', null), fillO: null, stroke: parseColor('#000000', null), strokeO: null,
  lineWidth: 1, lineCap: 'butt', lineJoin: 'miter', miterLimit: 10, dash: [], dashOffset: 0,
  alpha: 1, composite: 'source-over',
  shadow: parseColor('transparent', null), shadowBlur: 0, shadowX: 0, shadowY: 0,
  // `font` is `head` (style and weight), `small-caps` and `tail`. `face`: what
  // natives take for it and the attributes below (null: to be made).
  head: '', tail: '10px sans-serif', size: 10, weight: 400, slope: 'normal', family: 'sans-serif', face: '10px sans-serif',
  align: 'start', baseline: 'alphabetic', direction: 'inherit',
  kerning: 'auto', stretch: 'normal', caps: 'normal', rendering: 'auto', letter: '0px', word: '0px', lang: 'inherit',
  smoothing: true, quality: 'low', filter: 'none', filterOps: null,
};
function makeState(canvas, handle, bw, bh, alpha, readFreq) {
  const k = {
    canvas, ctx: null, handle, bw, bh, alpha, readFreq, s: null, stack: null, path: null,
    w: new Writer(), strings: [], strMap: new Map(), dirty: false,
  };
  resetFields(k);
  return k;
}
function resetFields(k) {
  k.s = { ...DEFAULTS };
  if (elementLang(k)) k.s.face = null;
  k.stack = [];
  k.path = newPath(k.s.m);
}
// The language of a canvas: its own or an ancestor's, else the document's.
function elementLang(k) {
  const el = k.canvas;
  let id = el[ID] !== undefined ? nid(el) : N.parent && G.document && G.document.documentElement ? nid(G.document.documentElement) : null;
  if (!N.parent) return '';
  for (; id !== null && id !== undefined; id = N.parent(id)) { const lang = N.getAttr(id, 'lang'); if (lang) return lang; }
  return '';
}
const DOCUMENT = G.HTMLElement !== undefined;
function attrDim(el, name, def) {
  const raw = N.getAttr(nid(el), name);
  if (raw == null) return def;
  const m = /^[ \t\n\f\r]*\+?([0-9]+)/.exec(raw);
  return m && +m[1] <= 0x7fffffff ? +m[1] : def;
}
function sourceInfo(img) {
  const HC = G.HTMLCanvasElement;
  if (!img || typeof img !== 'object') return null;
  if (HC && img instanceof HC) {
    const st = STATES.get(img);
    if (st) {
      const h = ensureElement(st);
      return { kind: 1, id: h, w: st.bw, h: st.bh, node: img };
    }
    const shown = BITMAPS.get(img);
    if (shown) return { kind: 1, id: shown.handle, w: shown.w, h: shown.h };
    const w = attrDim(img, 'width', 300), h = attrDim(img, 'height', 150);
    const handle = isGl(img) ? I.glFrame(img) : C.element(nid(img), w >>> 0, h >>> 0, true) || 0;
    return { kind: 1, id: handle, w, h: handle ? h : 0 };
  }
  if (img instanceof OffscreenCanvas) {
    const s = img[KEY];
    const handle = isGl(img) ? I.glFrame(img) : ensureOffscreen(img);
    return { kind: 1, id: handle, w: handle ? s.w : 0, h: handle ? s.h : 0 };
  }
  if (img instanceof ImageBitmap) {
    const s = img[KEY];
    return s.closed ? null : { kind: 1, id: s.handle, w: s.width, h: s.height, straight: s.straight };
  }
  // Tag names avoid touching the media chunk's globals just to test a source.
  const isImg = img.tagName === 'IMG';
  if (isImg || img.tagName === 'VIDEO') {
    // The bitmap's size may differ from the natural size (`srcset`, a video
    // decoded smaller).
    const f = C.elementInfo(img[ID]), w = f ? (isImg ? img.naturalWidth : img.videoWidth) || 0 : 0, h = f ? (isImg ? img.naturalHeight : img.videoHeight) || 0 : 0;
    return { kind: 0, id: img[ID], w, h, node: img, scaleX: f && w ? f[0] / w : 1, scaleY: f && h ? f[1] / h : 1 };
  }
  return null;
}
const securityError = (method, iface, why) => domErr('SecurityError', "Failed to execute '" + method + "' on '" + iface + "': " + why);
const isGl = canvas => !!I.hasGlContext && I.hasGlContext(canvas);
// The surface with the current frame of a canvas, element or offscreen,
// whatever its context (0: it has none). `CanvasService::revision` tells
// whether it changed, `snapshot` copies it.
I.canvasFrame = canvas => { flushAll(); const info = sourceInfo(canvas); return info ? info.id : 0; };

// --- style / op encoding -----------------------------------------------------
const COMPS = ['source-over', 'source-in', 'source-out', 'source-atop', 'destination-over', 'destination-in',
  'destination-out', 'destination-atop', 'lighter', 'copy', 'xor', 'multiply', 'screen', 'overlay', 'darken',
  'lighten', 'color-dodge', 'color-burn', 'hard-light', 'soft-light', 'difference', 'exclusion', 'hue',
  'saturation', 'color', 'luminosity', 'clear'];
const CAPS = ['butt', 'round', 'square'], JOINS = ['miter', 'round', 'bevel'], ALIGNS = ['start', 'end', 'left', 'right', 'center'];
const BASELINES = ['alphabetic', 'top', 'middle', 'bottom', 'hanging', 'ideographic'];
const dirCode = k => k.s.direction === 'rtl' || k.s.direction === 'inherit' && elementValue(k.canvas, 'direction') === 'rtl' ? 1 : 0;
function writeM(w, m) { for (let i = 0; i < 6; i++) w.f32(m[i]); }
function writeStyle(w, color, object) {
  if (!object) {
    w.u8(0);
    colorBytes(w, color);
    return;
  }
  const st = object[KEY];
  if (st.stops) {
    w.u8(st.kind === 'linear' ? 1 : st.kind === 'radial' ? 2 : 3);
    for (const v of st.coords) w.f32(v);
    w.u32(st.stops.length);
    for (const s of st.stops) { w.f32(s[0]); w.u8(s[1]); w.u8(s[2]); w.u8(s[3]); w.u8(s[4]); }
  } else {
    w.u8(4);
    w.u8(st.kind === 'node' ? 0 : 1);
    w.u32(st.id);
    w.u8(st.repeat);
    if (st.m) { w.u8(1); writeM(w, st.m); } else w.u8(0);
  }
}
function writeCommon(w, s) {
  if (s.shadow[4] > 0) {
    w.u8(1);
    colorBytes(w, s.shadow);
    w.f32(s.shadowBlur);
    w.f32(s.shadowX);
    w.f32(s.shadowY);
  } else w.u8(0);
  w.f32(s.alpha);
  w.u8(COMPS.indexOf(s.composite));
  // Eight numbers per function of `filter`.
  const f = s.filterOps;
  if (!f) { w.u8(0); return; }
  w.u8(f.length / 8);
  for (const v of f) w.f32(v);
}
function writeLine(w, s) {
  w.f32(s.lineWidth);
  w.u8(CAPS.indexOf(s.lineCap));
  w.u8(JOINS.indexOf(s.lineJoin));
  w.f32(s.miterLimit);
  w.f32(s.dashOffset);
  w.u32(s.dash.length);
  for (const d of s.dash) w.f32(d);
}

function opFill(k, path, rule) {
  const { w, s } = k;
  if (!k.handle || !path) return;
  w.u8(4); writeM(w, s.m); w.u8(rule); writeStyle(w, s.fill, s.fillO); writeCommon(w, s); writePath(w, path);
  mark(k);
}
function opStroke(k, path) {
  const { w, s } = k;
  if (!k.handle || !path) return;
  w.u8(5); writeM(w, s.m); writeStyle(w, s.stroke, s.strokeO); writeLine(w, s); writeCommon(w, s); writePath(w, path);
  mark(k);
}
// The numbers of a rectangle member, or null: it draws nothing.
function rectangle(k, m, args) {
  count(args.length, 4, execute(m, nameOf(k)));
  let x = +args[0], y = +args[1], w = +args[2], h = +args[3];
  if (!k.handle || !finite(x, y, w, h)) return null;
  if (w < 0) { x += w; w = -w; }
  if (h < 0) { y += h; h = -h; }
  return [x, y, w, h];
}
function writeRect(k, r) {
  for (let i = 0; i < 4; i++) k.w.f32(r[i]);
  mark(k);
}
function opClip(k, path, rule) {
  if (!k.handle) return;
  const w = k.w;
  // (Without a way back from the transform nothing can be inside.)
  w.u8(3); writeM(w, k.s.m); w.u8(rule); writePath(w, path || newPath());
  mark(k);
}
// Loads the document's web fonts for text (Latin ones when the font is set).
function useFont({ s }, text) {
  if (N.matchFontFaces) N.matchFontFaces(s.family, s.weight, s.slope, text, true);
}
const latin = text => { for (let i = 0; i < text.length; i++) if (text.charCodeAt(i) > 127) return false; return true; };
// What natives take for the font and the text attributes.
function faceOf(k) {
  const s = k.s;
  if (s.face !== null) return s.face;
  let lang = s.lang === 'inherit' ? elementLang(k) : s.lang;
  if (lang === 'en' || lang.startsWith('en-')) lang = '';
  const font = s.head + s.tail, root = DOCUMENT ? elementValue(G.document.documentElement, 'font-size') : null;
  const spacing = v => v === '0px' ? 0 : C.pixels(v, font, root);
  const more = [s.caps, s.kerning, s.rendering, s.stretch, spacing(s.letter), spacing(s.word), lang].join('\n');
  return s.face = more === PLAIN ? font : font + '\n' + more;
}
const PLAIN = 'normal\nauto\nauto\nnormal\n0\n0\n';
function measure(k, text) {
  if (!latin(text)) useFont(k, text);
  return C.measure(faceOf(k), text, dirCode(k), ALIGNS.indexOf(k.s.align), BASELINES.indexOf(k.s.baseline));
}
function opText(k, name, args) {
  count(args.length, 3, execute(name, nameOf(k)));
  const { w, s } = k, stroke = name === 'strokeText';
  const text = String(args[0]), x = +args[1], y = +args[2], limit = args[3] === undefined ? Infinity : +args[3];
  if (!k.handle || !finite(x, y) || !(limit > 0) || !text) return;
  if (!latin(text)) useFont(k, text);
  // `maxWidth` condenses the text (1: it fits).
  let squeeze = 1;
  if (limit < Infinity) { const width = measure(k, text)[0]; if (width > limit) squeeze = limit / width; }
  w.u8(stroke ? 12 : 11); writeM(w, s.m); writeStyle(w, stroke ? s.stroke : s.fill, stroke ? s.strokeO : s.fillO); writeCommon(w, s);
  w.u32(str(k, faceOf(k)));
  w.u32(str(k, text));
  w.f32(x); w.f32(y);
  w.u8(ALIGNS.indexOf(s.align)); w.u8(BASELINES.indexOf(s.baseline)); w.u8(dirCode(k));
  w.f32(squeeze);
  if (stroke) writeLine(w, s);
  mark(k);
}

// --- fonts ---------------------------------------------------------------------
// By text and surroundings: what `C.font` makes of it.
const FONTS = new Map();
const RELATIVE = ['em', 'ex', 'ch', 'ic', 'cap', 'lh', '%', 'er'];
function setFont(k, value) {
  value = String(value);
  // What sizes and weights of a canvas element are relative to.
  let root = null, around = null;
  if (k.canvas[ID] !== undefined && RELATIVE.some(u => value.toLowerCase().includes(u))) {
    root = elementValue(G.document.documentElement, 'font-size');
    around = ['font-size', 'font-weight', 'font-family', 'line-height'].map(p => `${p}:${elementValue(k.canvas, p) || 'initial'}`).join(';');
    if (!N.connected(nid(k.canvas))) around = null;
  }
  const key = around === null ? value : `${value}\n${root}\n${around}`;
  let f = FONTS.get(key);
  if (f === undefined) {
    f = C.font(value, around, root);
    if (FONTS.size >= 256) FONTS.clear();
    FONTS.set(key, f);
  }
  if (!f) return;
  const s = k.s;
  s.head = f[0]; s.tail = f[1]; s.family = f[2]; s.size = +f[3]; s.weight = +f[4]; s.slope = f[5]; s.stretch = f[6]; s.caps = f[7];
  s.face = null;
  if (s.filterOps) s.filterOps = C.filter(s.filter, s.size);
  useFont(k, ' ');
}
const MATRIX = [['a', 'm11', 1], ['b', 'm12', 0], ['c', 'm21', 0], ['d', 'm22', 1], ['e', 'm41', 0], ['f', 'm42', 0]];
// The six numbers of a `DOMMatrix2DInit`.
function matrixFrom(m, what) {
  if (m === null || m === undefined) return DEFAULTS.m;
  if (!isObject(m)) throw new TypeError(`${what}The provided value is not of type 'DOMMatrixInit'.`);
  if (G.DOMMatrixReadOnly && m instanceof G.DOMMatrixReadOnly) {
    const v = m[KEY];
    return [v[0], v[1], v[4], v[5], v[12], v[13]];
  }
  return MATRIX.map(([short, long, usual]) => {
    const a = m[short] === undefined ? undefined : +m[short], b = m[long] === undefined ? undefined : +m[long];
    if (a !== undefined && b !== undefined && !(a === b || a !== a && b !== b)) throw new TypeError(`${what}The '${short}' property should equal the '${long}' property.`);
    return a ?? b ?? usual;
  });
}
function mul(a, b) {
  return [
    a[0] * b[0] + a[2] * b[1], a[1] * b[0] + a[3] * b[1],
    a[0] * b[2] + a[2] * b[3], a[1] * b[2] + a[3] * b[3],
    a[0] * b[4] + a[2] * b[5] + a[4], a[1] * b[4] + a[3] * b[5] + a[5],
  ];
}

// --- element / offscreen bitmaps --------------------------------------------
function ensureElement(k) {
  if (k.handle) return k.handle;
  const w = attrDim(k.canvas, 'width', 300), h = attrDim(k.canvas, 'height', 150);
  k.handle = C.element(nid(k.canvas), w >>> 0, h >>> 0, k.alpha) || 0;
  k.bw = k.handle ? w : 0;
  k.bh = k.handle ? h : 0;
  return k.handle;
}
function ensureOffscreen(o) {
  const s = o[KEY];
  if (s.handle || s.neutralized) return s.handle;
  s.handle = keep(o, C.create(s.w, s.h, s.alpha) || 0);
  s.owned = !!s.handle;
  return s.handle;
}
I.ocSurface = ensureOffscreen;
function makeCtx(k) {
  const ctx = Object.create((k.canvas instanceof OffscreenCanvas ? OffscreenCanvasRenderingContext2D : CanvasRenderingContext2D).prototype);
  Object.defineProperty(ctx, KEY, { value: k, configurable: true });
  k.ctx = ctx;
  return ctx;
}

// --- ImageBitmapRenderingContext ------------------------------------------------
// Canvas → `{ ctx, handle, w, h }`: the bitmap it shows, in the canvas's
// surface.
const BITMAPS = new WeakMap();
class ImageBitmapRenderingContext {
  constructor() { illegal(); }
  get canvas() { return own(this).canvas; }
  transferFromImageBitmap(bitmap) {
    const k = own(this), what = execute('transferFromImageBitmap', 'ImageBitmapRenderingContext');
    if (arguments.length < 1) count(arguments.length, 1, what);
    if (bitmap !== null && bitmap !== undefined && !(bitmap instanceof ImageBitmap)) throw new TypeError(what + "parameter 1 is not of type 'ImageBitmap'.");
    if (bitmap && bitmap[KEY].closed) throw domErr('InvalidStateError', what + 'The input ImageBitmap has been detached');
    flushAll();
    showBitmap(k, bitmap ? bitmap[KEY] : null);
  }
}
function bitmapSize(k) {
  const el = k.canvas, o = el instanceof OffscreenCanvas ? el[KEY] : null;
  return o ? [o.w, o.h] : [attrDim(el, 'width', 300), attrDim(el, 'height', 150)];
}
function showBitmap(k, b) {
  const o = k.canvas instanceof OffscreenCanvas ? k.canvas[KEY] : null;
  [k.w, k.h] = b ? [b.width, b.height] : bitmapSize(k);
  k.handle = o ? ensureOffscreen(k.canvas) : C.element(nid(k.canvas), ...bitmapSize(k), true) || 0;
  if (!k.handle) { if (b) closeBitmap(b); return; }
  C.resetHandle(k.handle, k.w, k.h, true);
  if (!b) return;
  if (!C.clean(b.handle)) C.taint(k.handle);
  // (`copy` of the whole surface.)
  const w = new Writer();
  w.u8(9); writeM(w, DEFAULTS.m); w.u8(1); w.u32(b.handle);
  for (const v of [0, 0, k.w, k.h, 0, 0, k.w, k.h]) w.f32(v);
  w.u8(0); w.u8(0); w.f32(1); w.u8(COMPS.indexOf('copy')); w.u8(0);
  C.dispatch(k.handle, w.bytes(), []);
  closeBitmap(b);
}
function bitmapContext(canvas) {
  let k = BITMAPS.get(canvas);
  if (k) return k.ctx;
  const ctx = Object.create(ImageBitmapRenderingContext.prototype);
  k = { canvas, ctx, handle: 0, w: 0, h: 0 };
  Object.defineProperty(ctx, KEY, { value: k, configurable: true });
  BITMAPS.set(canvas, k);
  showBitmap(k, null);
  return ctx;
}
// The state of a context (`this` of its members).
const own = o => (o !== null && o !== undefined && o[KEY]) || badThis();
const badThis = () => { throw new TypeError('Illegal invocation'); };

const handlers = (C, types) => getters(C.prototype, Object.fromEntries(types.map(t => ['on' + t, [function () { return I.getHandler(this, t); }, function (f) { I.setHandler(this, t, f); }]])));
class OffscreenCanvas extends I.EventTarget {
  constructor(width, height) {
    const what = "Failed to construct 'OffscreenCanvas': ";
    if (arguments.length < 2) count(arguments.length, 2, what);
    super();
    Object.defineProperty(this, KEY, { value: { w: enforceSize(width, what), h: enforceSize(height, what), handle: 0, alpha: true, ctx: null, owned: false, element: null, neutralized: false }, configurable: true });
  }
  get width() { return this[KEY].neutralized ? 0 : this[KEY].w; }
  set width(v) {
    const s = this[KEY];
    v = enforceSize(v, "Failed to set the 'width' property on 'OffscreenCanvas': ");
    if (s.neutralized) throw domErr('InvalidStateError', "Failed to set the 'width' property on 'OffscreenCanvas': The canvas has been transferred.");
    resizeOffscreen(this, v, s.h);
  }
  get height() { return this[KEY].neutralized ? 0 : this[KEY].h; }
  set height(v) {
    const s = this[KEY];
    v = enforceSize(v, "Failed to set the 'height' property on 'OffscreenCanvas': ");
    if (s.neutralized) throw domErr('InvalidStateError', "Failed to set the 'height' property on 'OffscreenCanvas': The canvas has been transferred.");
    resizeOffscreen(this, s.w, v);
  }
  getContext(type, opts) {
    const s = this[KEY], what = execute('getContext', 'OffscreenCanvas');
    if (arguments.length < 1) count(arguments.length, 1, what);
    const t = String(type);
    if (!['2d', 'webgl', 'webgl2', 'bitmaprenderer', 'webgpu'].includes(t)) throw new TypeError(`${what}The provided value '${t}' is not a valid enum value of type OffscreenRenderingContextType.`);
    if (s.neutralized) throw domErr('InvalidStateError', what + 'OffscreenCanvas object is detached');
    const o = I.contextAttributes(opts, 'OffscreenCanvas');
    const has = s.ctx instanceof OffscreenCanvasRenderingContext2D ? '2d' : s.ctx instanceof ImageBitmapRenderingContext ? 'bitmaprenderer' : '';
    if (t === 'webgpu' || s.ctx && (has || 'webgl') !== t.slice(0, has ? undefined : 5)) return null;
    if (t.startsWith('webgl')) {
      I.loadChunk('webgl');
      const gl = I.webglContext(this, t, o);
      s.ctx = s.ctx || gl;
      return gl;
    }
    if (s.ctx) return s.ctx;
    if (t !== '2d') return s.ctx = bitmapContext(this);
    const alpha = o.alpha === undefined || !!o.alpha;
    s.alpha = alpha;
    if (s.element) {
      // The placeholder canvas element's surface (created by
      // `transferControlToOffscreen`); drawing into it is what the page
      // paints, from either this realm or a worker that received it.
      s.handle = C.element(nid(s.element), s.w >>> 0, s.h >>> 0, alpha) || 0;
    } else ensureOffscreen(this);
    const k = makeState(this, s.handle, s.handle ? s.w : 0, s.handle ? s.h : 0, alpha, !!o.willReadFrequently);
    s.ctx = makeCtx(k);
    return s.ctx;
  }
  transferToImageBitmap() {
    const s = this[KEY];
    if (s.neutralized) throw domErr('InvalidStateError', "Failed to execute 'transferToImageBitmap' on 'OffscreenCanvas': The canvas has been transferred.");
    if (!s.ctx) throw domErr('InvalidStateError', "Failed to execute 'transferToImageBitmap' on 'OffscreenCanvas': The canvas has no context.");
    flushAll();
    if (isGl(this)) {
      const bitmap = C.create(s.w, s.h, true) || 0;
      if (!bitmap) throw domErr('InvalidStateError', "Failed to execute 'transferToImageBitmap' on 'OffscreenCanvas': The image could not be created.");
      I.glTake(this, bitmap);
      return makeBitmap(bitmap, s.w, s.h);
    }
    const shown = BITMAPS.get(this), w = shown ? shown.w : s.w, h = shown ? shown.h : s.h;
    const copy = s.handle ? C.copy(s.handle) : 0;
    if (!copy) throw domErr('InvalidStateError', "Failed to execute 'transferToImageBitmap' on 'OffscreenCanvas': The image could not be created.");
    resizeOffscreen(this, s.w, s.h);
    // The canvas itself stays tainted, as in Chrome.
    if (!C.clean(copy)) C.taint(s.handle);
    return makeBitmap(copy, w, h);
  }
  convertToBlob(options = undefined) {
    const s = this[KEY], what = execute('convertToBlob', 'OffscreenCanvas');
    const fail = (name, why) => Promise.reject(domErr(name, what + why));
    if (s.neutralized) return fail('InvalidStateError', 'OffscreenCanvas object is detached');
    if (!s.ctx) return fail('InvalidStateError', 'The OffscreenCanvas has no rendering context.');
    if (!s.w || !s.h) return fail('IndexSizeError', 'The size of the OffscreenCanvas is zero.');
    const o = isObject(options) ? options : {};
    flushAll();
    const picture = encode(isGl(this) ? I.glFrame(this) : s.handle, o.type === undefined ? '' : String(o.type), o.quality);
    if (picture === false) return fail('SecurityError', 'A tainted OffscreenCanvas may not be exported.');
    if (!picture) return Promise.reject(domErr('EncodingError', what + 'Encoding of the source image has failed.'));
    return new Promise(resolve => later(() => resolve(new Blob([picture.bytes], { type: picture.type })), 0));
  }
}
handlers(OffscreenCanvas, ['contextlost', 'contextrestored']);
// Resize/reset the bitmap (width/height setters, `transferToImageBitmap`):
// an element placeholder resets the page-owned surface in place; a
// standalone canvas allocates a new script-owned one.
function resizeOffscreen(o, w, h) {
  const s = o[KEY];
  if (isGl(o)) {
    flushAll();
    s.w = w; s.h = h;
    if (s.owned) {
      C.release(s.handle);
      s.handle = 0;
      s.owned = false;
    } else if (s.handle) {
      C.resetHandle(s.handle, w, h, s.alpha);
      if (!w || !h) s.handle = 0;
    }
    I.glResized(o);
    return;
  }
  const shown = BITMAPS.get(o);
  if (shown) { flushAll(); s.w = w; s.h = h; showBitmap(shown, null); return; }
  const k = s.ctx && s.ctx[KEY];
  if (k) discardOps(k);
  // (Others may have recorded draws of this canvas.)
  flushAll();
  s.w = w; s.h = h;
  if (s.element) {
    if (s.handle) C.resetHandle(s.handle, w, h, s.alpha);
    s.handle = (w && h) ? s.handle : 0;
  } else if (k || s.handle) {
    if (s.handle && s.owned) {
      C.release(s.handle);
      s.handle = (w && h) ? keep(o, C.create(w, h, s.alpha) || 0) : 0;
      s.owned = !!s.handle;
    } else if (s.handle) {
      // A transferred placeholder surface: the page owns it, so reset it in
      // place instead of freeing it from this realm.
      C.resetHandle(s.handle, w, h, s.alpha);
      if (!w || !h) s.handle = 0;
    } else {
      s.handle = (w && h) ? keep(o, C.create(w, h, s.alpha) || 0) : 0;
      s.owned = !!s.handle;
    }
  }
  if (k) {
    k.handle = s.handle; k.bw = s.handle ? w : 0; k.bh = s.handle ? h : 0;
    resetFields(k);
  }
}

// `crop`: `[x, y, width, height]` of the part to take, or null.
function makeImageBitmapFrom(source, crop, options) {
  return new Promise((resolve, reject) => {
    const o = isObject(options) ? options : {};
    const pick = (name, values, type) => member(o, name, values, undefined, BITMAP, 'ImageBitmapOptions', type);
    const flip = pick('imageOrientation', ['none', 'flipY', 'from-image'], 'ImageOrientation') === 'flipY';
    const straight = pick('premultiplyAlpha', ['none', 'premultiply', 'default'], 'PremultiplyAlpha') === 'none';
    pick('colorSpaceConversion', ['none', 'default'], 'ColorSpaceConversion');
    const quality = pick('resizeQuality', ['pixelated', 'low', 'medium', 'high'], 'ResizeQuality');
    if (!isSource(source)) throw new TypeError(`${BITMAP}The provided value is not of type '(Blob or HTMLCanvasElement or HTMLImageElement or HTMLVideoElement or ImageBitmap or ImageData or OffscreenCanvas or SVGImageElement or VideoFrame)'.`);
    if (crop && !(crop[2] && crop[3])) throw new RangeError(`${BITMAP}The crop rect ${crop[2] ? 'height' : 'width'} is 0.`);
    const size = name => o[name] === undefined ? 0 : enforceSize(o[name], `${BITMAP}Failed to read the '${name}' property from 'ImageBitmapOptions': `);
    const rw = size('resizeWidth'), rh = size('resizeHeight');
    if (o.resizeWidth !== undefined && !rw || o.resizeHeight !== undefined && !rh) throw domErr('InvalidStateError', BITMAP + "The options's resizeWidth or resizeHeight is 0.");
    if (!(source instanceof ImageBitmap || source instanceof ImageData)) {
      const drawn = source.tagName === 'CANVAS' || source instanceof OffscreenCanvas ? sourceInfo(source) : null;
      if (drawn && !(drawn.w && drawn.h)) throw domErr('InvalidStateError', `${BITMAP}The image source's ${drawn.w ? 'height' : 'width'} is 0.`);
    }
    const deliver = handle => {
      const size = handle && C.size(handle);
      if (!size) { reject(domErr('InvalidStateError', 'The source image could not be decoded.')); return; }
      const bitmap = makeBitmap(handle, size[0], size[1], straight);
      const [x, y, w, h] = crop || [0, 0, ...size];
      if (!crop && !flip && !rw && !rh) { resolve(bitmap); return; }
      const cw = Math.abs(w), ch = Math.abs(h);
      const dw = rw || (rh ? Math.ceil(cw * rh / ch) : cw), dh = rh || (rw ? Math.ceil(ch * rw / cw) : ch);
      const off = new OffscreenCanvas(dw, dh), c2 = off.getContext('2d');
      if (quality === 'pixelated') c2.imageSmoothingEnabled = false;
      if (flip) c2.setTransform(1, 0, 0, -1, 0, dh);
      // (Outside of the source the bitmap is transparent.)
      const x0 = Math.max(0, Math.min(x, x + w)), y0 = Math.max(0, Math.min(y, y + h));
      const x1 = Math.min(size[0], Math.max(x, x + w)), y1 = Math.min(size[1], Math.max(y, y + h));
      const sx = dw / cw, sy = dh / ch;
      if (x1 > x0 && y1 > y0) c2.drawImage(bitmap, x0, y0, x1 - x0, y1 - y0, (x0 - Math.min(x, x + w)) * sx, (y0 - Math.min(y, y + h)) * sy, (x1 - x0) * sx, (y1 - y0) * sy);
      flushAll();
      bitmap.close();
      const s = off[KEY];
      if (!s.handle) { reject(domErr('InvalidStateError', 'The source image could not be decoded.')); return; }
      // (The canvas is done: the bitmap takes its surface.)
      unused.unregister(off);
      resolve(makeBitmap(s.handle, dw, dh, straight));
    };
    const HC = G.HTMLCanvasElement;
    if (HC && source instanceof HC) { flushAll(); const info = sourceInfo(source); deliver(info && info.id ? C.copy(info.id) : 0); }
    else if (source instanceof OffscreenCanvas) { flushAll(); const info = sourceInfo(source); deliver(info.id ? C.copy(info.id) : 0); }
    else if (source instanceof ImageBitmap) {
      const s = source[KEY];
      if (s.closed) { reject(domErr('InvalidStateError', BITMAP + 'The image source is detached.')); return; }
      deliver(C.copy(s.handle));
    } else if (source instanceof ImageData) {
      const s = source[KEY];
      deliver(C.bitmapFromPixels(s.width, s.height, bytesOf(s.data), pixelKind(s.colorSpace, s.pixelFormat)));
    } else if (typeof Blob !== 'undefined' && source instanceof Blob) {
      source.arrayBuffer().then(buf => deliver(C.decode(buf)), () => reject(domErr('InvalidStateError', 'The source image could not be decoded.')));
    } else if (source && source.tagName === 'IMG') {
      whenLoaded(source).then(() => deliver(C.bitmapFromElement(source[ID])), reject);
    } else deliver(C.bitmapFromElement(source[ID]));
  });
}
// (`Blob` only when script can have one.)
const isSource = v => isObject(v) && (v instanceof ImageBitmap || v instanceof ImageData || v instanceof OffscreenCanvas || v instanceof G.Blob
  || v[ID] !== undefined && ['CANVAS', 'IMG', 'VIDEO'].includes(v.tagName));
const BITMAP = execute('createImageBitmap', DOCUMENT ? 'Window' : 'WorkerGlobalScope');
function whenLoaded(img) {
  if (C.elementInfo(img[ID])) return Promise.resolve();
  return new Promise((resolve, reject) => {
    const done = ok => {
      img.removeEventListener('load', onLoad);
      img.removeEventListener('error', onError);
      if (ok) resolve(); else reject(domErr('InvalidStateError', 'The source image could not be decoded.'));
    };
    const onLoad = () => done(true);
    const onError = () => done(false);
    img.addEventListener('load', onLoad);
    img.addEventListener('error', onError);
  });
}

// --- CanvasRenderingContext2D and OffscreenCanvasRenderingContext2D -----------
class CanvasRenderingContext2D {
  constructor() { illegal('CanvasRenderingContext2D'); }
}
class OffscreenCanvasRenderingContext2D {
  constructor() { illegal('OffscreenCanvasRenderingContext2D'); }
}
const nameOf = k => k.canvas instanceof OffscreenCanvas ? 'OffscreenCanvasRenderingContext2D' : 'CanvasRenderingContext2D';
const SOURCES = "The provided value is not of type '(CSSImageValue or HTMLCanvasElement or HTMLImageElement or HTMLVideoElement or ImageBitmap or OffscreenCanvas or SVGImageElement or VideoFrame)'.";
// The finite numbers of a gradient.
const coordinates = (k, m, args, n) => {
  const what = execute(m, nameOf(k)), v = [];
  count(args.length, n, what);
  for (let i = 0; i < n; i++) if (!finite(v[i] = +args[i], 0)) throw new TypeError(what + 'The provided double value is non-finite.');
  return v;
};
const RULES = ['nonzero', 'evenodd'];
const ruleOf = (v, what) => {
  if (v === undefined) return 0;
  const i = RULES.indexOf(String(v));
  if (i < 0) throw new TypeError(`${what}The provided value '${v}' is not a valid enum value of type CanvasFillRule.`);
  return i;
};
const pathOf = (v, what) => { if (!(v instanceof Path2D)) throw new TypeError(what + "parameter 1 is not of type 'Path2D'."); return v[KEY]; };
// `fill()` and `clip()`: `([path,] rule)`.
const shapeOf = (k, m, args) => {
  const what = execute(m, nameOf(k)), given = args[0] instanceof Path2D;
  const rule = ruleOf(args[given ? 1 : 0], what);
  return [given ? args[0][KEY] : currentPath(k), rule];
};
// `([path,] x, y, …)`: whether the point is in the path or on its stroke.
const hit = (k, m, args) => {
  const what = execute(m, nameOf(k)), stroke = m === 'isPointInStroke';
  count(args.length, 2, what);
  const given = args.length > 2 && isObject(args[0]) || args[0] instanceof Path2D, at = given ? 1 : 0;
  const path = given ? pathOf(args[0], what) : currentPath(k);
  if (given && args.length < 3) throw new TypeError(what + 'Overload resolution failed.');
  const x = +args[at], y = +args[at + 1], rule = stroke ? 0 : ruleOf(args[at + 2], what);
  if (!path || !finite(x, y)) return false;
  const w = new Writer();
  w.u8(stroke ? 1 : 0); w.u8(rule); w.f32(x); w.f32(y);
  writeM(w, k.s.m); writeLine(w, k.s);
  return C.hit(pathBytes(path), w.bytes());
};
const lineal = (k, name, args) => { const r = rectangle(k, name, args); return r && invert(k.s.m) ? r : null; };

const METHODS = {
  save() { const k = own(this); k.stack.push(k.s); k.s = { ...k.s }; if (k.handle) { k.w.u8(1); mark(k); } },
  restore() { const k = own(this); if (!k.stack.length) return; k.s = k.stack.pop(); if (k.handle) { k.w.u8(2); mark(k); } },
  reset() {
    const k = own(this);
    if (k.handle) {
      // (After the draws others recorded of this canvas.)
      k.w.u8(13);
      mark(k);
      flushAll();
    }
    resetFields(k);
  },
  scale(x, y) { const { s } = own(this); if (arguments.length < 2) count(arguments.length, 2, execute('scale', nameOf(own(this)))); x = +x; y = +y; if (finite(x, y)) s.m = mul(s.m, [x, 0, 0, y, 0, 0]); },
  rotate(angle) { const { s } = own(this); if (arguments.length < 1) count(arguments.length, 1, execute('rotate', nameOf(own(this)))); angle = +angle; if (!finite(angle, 0)) return; const c = Math.cos(angle), n = Math.sin(angle); s.m = mul(s.m, [c, n, -n, c, 0, 0]); },
  translate(x, y) { const { s } = own(this); if (arguments.length < 2) count(arguments.length, 2, execute('translate', nameOf(own(this)))); x = +x; y = +y; if (finite(x, y)) s.m = mul(s.m, [1, 0, 0, 1, x, y]); },
  transform(a, b, c, d, e, f) {
    const { s } = own(this);
    if (arguments.length < 6) count(arguments.length, 6, execute('transform', nameOf(own(this))));
    const m = [+a, +b, +c, +d, +e, +f];
    if (finite(...m)) s.m = mul(s.m, m);
  },
  setTransform(a = undefined, b = undefined, c = undefined, d = undefined, e = undefined, f = undefined) {
    const { s } = own(this);
    const m = arguments.length >= 6 ? [+a, +b, +c, +d, +e, +f] : matrixFrom(a, execute('setTransform', nameOf(own(this))));
    if (finite(...m)) s.m = m;
  },
  resetTransform() { own(this).s.m = DEFAULTS.m; },
  getTransform() { return new G.DOMMatrix(own(this).s.m); },
  createLinearGradient(x0, y0, x1, y1) { return makeGradient('linear', coordinates(own(this), 'createLinearGradient', arguments, 4)); },
  createRadialGradient(x0, y0, r0, x1, y1, r1) {
    const v = coordinates(own(this), 'createRadialGradient', arguments, 6);
    for (const i of [2, 5]) if (v[i] < 0) throw domErr('IndexSizeError', `${execute('createRadialGradient', nameOf(own(this)))}The r${i === 2 ? 0 : 1} provided is less than 0.`);
    return makeGradient('radial', v);
  },
  createConicGradient(startAngle, x, y) {
    const v = coordinates(own(this), 'createConicGradient', arguments, 3);
    return makeGradient('conic', [v[1], v[2], v[0]]);
  },
  createPattern(image, repetition) {
    const k = own(this), what = execute('createPattern', nameOf(k));
    if (arguments.length < 2) count(arguments.length, 2, what);
    if (!isImage(image)) throw new TypeError(what + SOURCES);
    const rep = repetition === null ? '' : String(repetition);
    const code = rep === '' ? 0 : ['repeat', 'repeat-x', 'repeat-y', 'no-repeat'].indexOf(rep);
    if (code < 0) throw domErr('SyntaxError', `${what}The provided type ('${rep}') is not one of 'repeat', 'no-repeat', 'repeat-x', or 'repeat-y'.`);
    flushAll();
    const info = sourceInfo(image);
    usable(image, info, what);
    if (!info || !info.id) return null;
    let clean, id = info.id;
    if (info.kind === 1) {
      clean = C.clean(id);
      // (The pattern keeps the picture; canvases go on drawing.)
      id = C.copy(id);
      if (!id) return null;
    }
    else {
      const e = C.elementInfo(info.id);
      if (!e && !(info.w > 0)) return null;
      clean = !e || !!e[2];
    }
    const p = Object.create(CanvasPattern.prototype);
    Object.defineProperty(p, KEY, { value: { kind: info.kind === 1 ? 'surface' : 'node', id, repeat: code, m: null, clean }, configurable: true });
    if (info.kind === 1) keep(p, id);
    return p;
  },
  clearRect(x, y, w, h) { const k = own(this), r = lineal(k, 'clearRect', arguments); if (r) { k.w.u8(8); writeM(k.w, k.s.m); writeRect(k, r); } },
  fillRect(x, y, w, h) {
    const k = own(this), r = lineal(k, 'fillRect', arguments), { s, w: out } = k;
    if (!r || !r[2] || !r[3]) return;
    out.u8(6); writeM(out, s.m); writeStyle(out, s.fill, s.fillO); writeCommon(out, s); writeRect(k, r);
  },
  strokeRect(x, y, w, h) {
    const k = own(this), r = lineal(k, 'strokeRect', arguments), { s, w: out } = k;
    if (!r || !r[2] && !r[3]) return;
    // (Without a height or width it is a line.)
    if (!r[2] || !r[3]) { const p = newPath(); pMove(p, r[0], r[1]); pLine(p, r[0] + r[2], r[1] + r[3]); pClose(p); opStroke(k, p); return; }
    out.u8(7); writeM(out, s.m); writeStyle(out, s.stroke, s.strokeO); writeLine(out, s); writeCommon(out, s); writeRect(k, r);
  },
  beginPath() { const k = own(this); k.path = newPath(k.s.m); },
  fill(a = undefined, b = undefined) { const k = own(this), [path, rule] = shapeOf(k, 'fill', [a, b]); if (invert(k.s.m)) opFill(k, path, rule); },
  stroke(path = undefined) { const k = own(this), p = arguments.length ? pathOf(path, execute('stroke', nameOf(k))) : currentPath(k); if (invert(k.s.m)) opStroke(k, p); },
  clip(a = undefined, b = undefined) { const k = own(this), [path, rule] = shapeOf(k, 'clip', [a, b]); opClip(k, path, rule); },
  isPointInPath(x, y) { return hit(own(this), 'isPointInPath', arguments); },
  isPointInStroke(x, y) { return hit(own(this), 'isPointInStroke', arguments); },
  fillText(text, x, y) { opText(own(this), 'fillText', arguments); },
  strokeText(text, x, y) { opText(own(this), 'strokeText', arguments); },
  measureText(text) {
    const k = own(this);
    if (arguments.length < 1) count(arguments.length, 1, execute('measureText', nameOf(k)));
    const t = Object.create(TextMetrics.prototype);
    Object.defineProperty(t, KEY, { value: measure(k, String(text)), configurable: true });
    return t;
  },
  drawImage(image, x, y) { recordDrawImage(own(this), arguments); },
  createImageData(a, b = undefined, settings = undefined) {
    const k = own(this), what = execute('createImageData', nameOf(k));
    if (arguments.length < 1) count(arguments.length, 1, what);
    if (arguments.length === 1) {
      if (!(a instanceof ImageData)) throw new TypeError(what + "parameter 1 is not of type 'ImageData'.");
      const i = a[KEY];
      return makeImageData(i.width, i.height, emptyPixels(i.width * i.height, i.pixelFormat), i.colorSpace, i.pixelFormat);
    }
    const w = Math.abs(enforce(a, what)), h = Math.abs(enforce(b, what)), [space, format] = imageSettings(settings, what);
    for (const [v, side] of [[w, 'width'], [h, 'height']]) if (!v) throw domErr('IndexSizeError', `${what}The source ${side} is zero or not a number.`);
    if (w * h * (format === FORMATS[1] ? 8 : 4) > MAX_BYTES) throw new RangeError(what + 'Out of memory at ImageData creation.');
    return makeImageData(w, h, emptyPixels(w * h, format), space, format);
  },
  getImageData(sx, sy, sw, sh, settings = undefined) {
    const k = own(this), what = execute('getImageData', nameOf(k));
    if (arguments.length < 4) count(arguments.length, 4, what);
    let x = enforce(sx, what), y = enforce(sy, what), w = enforce(sw, what), h = enforce(sh, what);
    const [space, format] = imageSettings(settings, what), kind = pixelKind(space, format);
    flushAll();
    if (k.handle && !C.clean(k.handle)) throw securityError('getImageData', nameOf(k), 'The canvas has been tainted by cross-origin data.');
    for (const [v, side] of [[w, 'width'], [h, 'height']]) if (!v) throw domErr('IndexSizeError', `${what}The source ${side} is 0.`);
    if (w < 0) { x += w; w = -w; }
    if (h < 0) { y += h; h = -h; }
    if (w * h * (kind & 2 ? 8 : 4) > MAX_BYTES) throw new RangeError(what + 'Out of memory at ImageData creation.');
    const bytes = k.handle ? C.region(k.handle, x, y, w, h, kind) : null;
    const data = !bytes ? emptyPixels(w * h, format) : kind & 2 ? new G.Float16Array(bytes) : new Uint8ClampedArray(bytes);
    return makeImageData(w, h, data, space, format);
  },
  putImageData(imageData, dx, dy) {
    const k = own(this), what = execute('putImageData', nameOf(k)), n = arguments.length;
    count(n, 3, what);
    if (n > 3 && n < 7) throw new TypeError(what + 'Overload resolution failed.');
    if (!(imageData instanceof ImageData)) throw new TypeError(what + "parameter 1 is not of type 'ImageData'.");
    const i = imageData[KEY];
    const [x, y, ox = 0, oy = 0, ow = i.width, oh = i.height] = Array.prototype.slice.call(arguments, 1, 7).map(v => enforce(v, what));
    if (!k.handle) return;
    if (!i.data.length) throw domErr('InvalidStateError', what + 'The source data has been detached.');
    // (Negative sizes extend the other way.)
    const x0 = Math.max(0, Math.min(ox, ox + ow)), y0 = Math.max(0, Math.min(oy, oy + oh));
    const x1 = Math.min(i.width, Math.max(ox, ox + ow)), y1 = Math.min(i.height, Math.max(oy, oy + oh));
    if (x1 <= x0 || y1 <= y0) return;
    const w = x1 - x0, h = y1 - y0, kind = pixelKind(i.colorSpace, i.pixelFormat);
    let bytes = bytesOf(i.data);
    if (w !== i.width || h !== i.height) {
      const per = kind & 2 ? 8 : 4, all = bytes;
      bytes = new Uint8Array(w * h * per);
      for (let row = 0; row < h; row++) {
        const from = ((y0 + row) * i.width + x0) * per;
        bytes.set(all.subarray(from, from + w * per), row * w * per);
      }
    }
    flushAll();
    C.putImageData(k.handle, x + x0, y + y0, w, h, bytes, kind);
  },
  getLineDash() { return own(this).s.dash.slice(); },
  setLineDash(segments) {
    const k = own(this), what = execute('setLineDash', nameOf(k));
    if (arguments.length < 1) count(arguments.length, 1, what);
    if (!isObject(segments) || typeof segments[Symbol.iterator] !== 'function') throw new TypeError(what + 'The provided value cannot be converted to a sequence.');
    const dash = Array.from(segments, Number);
    if (dash.some(v => !(v >= 0 && v < Infinity))) return;
    k.s.dash = dash.length % 2 ? dash.concat(dash) : dash;
  },
  getContextAttributes() {
    const k = own(this);
    // (Bitmaps are sRGB with 8 bits per channel, whatever was asked for.)
    return { alpha: k.alpha, colorSpace: 'srgb', colorType: 'unorm8', desynchronized: false, willReadFrequently: k.readFreq };
  },
  isContextLost() { own(this); return false; },
  ...pathMembers(o => nameOf(own(o)), o => currentPath(own(o))),
};
// What can be drawn; closed bitmaps and canvases without pixels cannot.
const isImage = v => isObject(v) && (v instanceof ImageBitmap || v instanceof OffscreenCanvas || v[ID] !== undefined && ['CANVAS', 'IMG', 'VIDEO'].includes(v.tagName));
function usable(source, info, what) {
  const why = source instanceof ImageBitmap ? !info && 'The image source is detached.'
    : info && info.kind === 1 && !(info.w > 0 && info.h > 0) && `The image argument is a canvas element with a width or height of 0.`;
  if (why) throw domErr('InvalidStateError', what + why);
}

function recordDrawImage(k, args) {
  const what = execute('drawImage', nameOf(k)), n = args.length, { s } = k;
  count(n, 3, what);
  if (n !== 3 && n !== 5 && n < 9) throw new TypeError(what + 'Overload resolution failed.');
  if (!isImage(args[0])) throw new TypeError(what + SOURCES);
  const v = [];
  for (let i = 1; i < Math.min(n, 9); i++) v.push(+args[i]);
  // (Recorded draws take their sources as they are now.)
  flushAll();
  const info = sourceInfo(args[0]);
  usable(args[0], info, what);
  if (!v.every(a => a - a === 0) || !info || !(info.w > 0) || !(info.h > 0)) return;
  let [sx, sy, sw, sh, dx, dy, dw, dh] = v.length === 8 ? v : [0, 0, info.w, info.h, v[0], v[1], v.length === 4 ? v[2] : info.w, v.length === 4 ? v[3] : info.h];
  if (!sw || !sh || !dw || !dh || !k.handle || !info.id || !invert(s.m)) return;
  if (info.scaleX !== undefined) { sx *= info.scaleX; sw *= info.scaleX; sy *= info.scaleY; sh *= info.scaleY; }
  const w = k.w;
  w.u8(9); writeM(w, s.m);
  w.u8(info.kind); w.u32(info.id);
  for (const a of [sx, sy, sw, sh, dx, dy, dw, dh]) w.f32(a);
  w.u8(s.smoothing ? 1 : 0);
  writeCommon(w, s);
  mark(k);
}

// The attributes: plain numbers and keywords by what they may be set to.
const attribute = (get, set) => [function () { return get(own(this).s, own(this)); }, function (v) { const k = own(this); set(k.s, v, k); }];
const numeric = (key, ok) => attribute(s => s[key], (s, v) => { v = +v; if (ok(v)) s[key] = v; });
const keyword = (key, values, changed) => attribute(s => s[key], (s, v) => { v = String(v); if (values.includes(v)) { s[key] = v; if (changed) s.face = null; } });
const real = v => v - v === 0, positive = v => v > 0 && v < Infinity;
const painted = (key, object) => attribute(s => s[object] || s[key][0], (s, v, k) => {
  if (v instanceof CanvasGradient || v instanceof CanvasPattern) { s[object] = v; if (v[KEY].clean === false) C.taint(k.handle); return; }
  const c = parseColor(v, k.canvas);
  if (c) { s[key] = c; s[object] = null; }
});
const spacing = key => attribute(s => s[key], (s, v) => { const length = C.length(String(v)); if (length) { s[key] = length; s.face = null; } });
const ACCESSORS = {
  canvas() { return own(this).canvas; },
  fillStyle: painted('fill', 'fillO'),
  strokeStyle: painted('stroke', 'strokeO'),
  lineWidth: numeric('lineWidth', positive),
  lineCap: keyword('lineCap', CAPS),
  lineJoin: keyword('lineJoin', JOINS),
  miterLimit: numeric('miterLimit', positive),
  lineDashOffset: numeric('dashOffset', real),
  globalAlpha: numeric('alpha', v => v >= 0 && v <= 1),
  globalCompositeOperation: keyword('composite', COMPS),
  shadowBlur: numeric('shadowBlur', v => v >= 0 && v < Infinity),
  shadowColor: attribute(s => s.shadow[0], (s, v, k) => { const c = parseColor(v, k.canvas); if (c) s.shadow = c; }),
  shadowOffsetX: numeric('shadowX', real),
  shadowOffsetY: numeric('shadowY', real),
  font: attribute(s => s.head + (s.caps === 'small-caps' ? 'small-caps ' : '') + s.tail, (s, v, k) => setFont(k, v)),
  textAlign: keyword('align', ALIGNS),
  textBaseline: keyword('baseline', BASELINES),
  direction: keyword('direction', ['ltr', 'rtl', 'inherit']),
  fontKerning: keyword('kerning', ['auto', 'normal', 'none'], true),
  fontStretch: keyword('stretch', ['ultra-condensed', 'extra-condensed', 'condensed', 'semi-condensed', 'normal', 'semi-expanded', 'expanded', 'extra-expanded', 'ultra-expanded'], true),
  fontVariantCaps: keyword('caps', ['normal', 'small-caps', 'all-small-caps', 'petite-caps', 'all-petite-caps', 'unicase', 'titling-caps'], true),
  textRendering: keyword('rendering', ['auto', 'optimizeSpeed', 'optimizeLegibility', 'geometricPrecision'], true),
  letterSpacing: spacing('letter'),
  wordSpacing: spacing('word'),
  lang: attribute(s => s.lang, (s, v) => { s.lang = String(v); s.face = null; }),
  imageSmoothingEnabled: attribute(s => s.smoothing, (s, v) => { s.smoothing = !!v; }),
  imageSmoothingQuality: keyword('quality', ['low', 'medium', 'high']),
  // (`url()` is no filter here: only elements' `filter` can refer to one.)
  filter: attribute(s => s.filter, (s, v) => {
    v = String(v);
    const ops = C.filter(v, s.size);
    if (ops) { s.filter = v; s.filterOps = ops.length ? ops : null; }
  }),
};
for (const Context of [CanvasRenderingContext2D, OffscreenCanvasRenderingContext2D]) {
  defineProps(Context.prototype, METHODS);
  getters(Context.prototype, ACCESSORS);
}
defineProps(CanvasRenderingContext2D.prototype, {
  drawFocusIfNeeded(path, element = undefined) {
    const k = own(this), n = arguments.length, what = execute('drawFocusIfNeeded', 'CanvasRenderingContext2D');
    count(n, 1, what);
    const el = n > 1 ? element : path, p = n > 1 ? pathOf(path, what) : null;
    if (!(el instanceof I.Element)) throw new TypeError(`${what}parameter ${n > 1 ? 2 : 1} is not of type 'Element'.`);
    if (G.document.activeElement !== el || el === k.canvas || !k.canvas.contains(el)) return;
    // The ring of a focused element, whatever the drawing state.
    const shape = p || currentPath(k), s = k.s;
    if (!shape) return;
    k.s = { ...DEFAULTS, m: s.m, stroke: parseColor('-webkit-focus-ring-color', null) || parseColor('#101010', null), lineWidth: 2 };
    opStroke(k, shape);
    k.s = s;
  },
});

// --- Path2D -------------------------------------------------------------------
class Path2D {
  constructor(path = undefined) {
    Object.defineProperty(this, KEY, { value: newPath(), configurable: true });
    if (path instanceof Path2D) transformPath(this[KEY], path[KEY], null);
    else if (path !== undefined) parseSvgPath(this[KEY], String(path));
  }
  addPath(path, transform = undefined) {
    const what = execute('addPath', 'Path2D');
    if (arguments.length < 1) count(arguments.length, 1, what);
    pathOf(path, what);
    const m = matrixFrom(transform, what);
    if (finite(...m)) transformPath(this[KEY], path[KEY], m, path[KEY].segs.slice());
  }
}
defineProps(Path2D.prototype, pathMembers(() => 'Path2D', o => own(o)));

// --- element hooks ------------------------------------------------------------
I.canvasOwned = (el, name) => {
  if (TRANSFERRED.has(el)) throw domErr('InvalidStateError', `Failed to set the '${name}' property on 'HTMLCanvasElement': Cannot resize canvas after call to transferControlToOffscreen().`);
};
I.canvasResized = function (el) {
  if (TRANSFERRED.has(el)) return;
  const k = STATES.get(el), shown = BITMAPS.get(el);
  if (shown) { flushAll(); showBitmap(shown, null); return; }
  if (!k) {
    if (I.glResized) I.glResized(el);
    return;
  }
  discardOps(k);
  flushAll();
  const w = attrDim(el, 'width', 300), h = attrDim(el, 'height', 150);
  k.handle = C.reset(nid(el), w >>> 0, h >>> 0) || 0;
  k.bw = k.handle ? w : 0;
  k.bh = k.handle ? h : 0;
  resetFields(k);
};
I.canvasContext = function (el, got, type, opts) {
  const what = execute('getContext', 'HTMLCanvasElement');
  count(got, 1, what);
  if (TRANSFERRED.has(el)) throw domErr('InvalidStateError', what + 'Cannot get context from a canvas that has transferred its control to offscreen.');
  const t = String(type), o = I.contextAttributes(opts, 'HTMLCanvasElement');
  const existing = STATES.get(el), shown = BITMAPS.get(el);
  if (t === '2d' ? shown || isGl(el) : existing || shown && t !== 'bitmaprenderer') return null;
  if (t === 'bitmaprenderer') return isGl(el) ? null : bitmapContext(el);
  if (t !== '2d') {
    if (!['webgl', 'webgl2', 'experimental-webgl'].includes(t)) return null;
    I.loadChunk('webgl');
    return I.webglContext(el, t, o);
  }
  if (existing) return existing.ctx;
  const alpha = o.alpha === undefined || !!o.alpha;
  const w = attrDim(el, 'width', 300), h = attrDim(el, 'height', 150);
  const handle = C.element(nid(el), w >>> 0, h >>> 0, alpha) || 0;
  const k = makeState(el, handle, handle ? w : 0, handle ? h : 0, alpha, !!o.willReadFrequently);
  STATES.set(el, k);
  return makeCtx(k);
};
// `HTMLCanvasElement.transferControlToOffscreen()`: the element keeps a
// placeholder bitmap (created here, so the page maps it and paints its
// snapshots) and an `OffscreenCanvas` bound to that same surface takes over.
I.canvasTransferControl = function (el) {
  if (TRANSFERRED.has(el)) throw domErr('InvalidStateError', "Failed to execute 'transferControlToOffscreen' on 'HTMLCanvasElement': Cannot transfer control from a canvas that has already had its control transferred.");
  if (STATES.has(el) || BITMAPS.has(el) || isGl(el)) throw domErr('InvalidStateError', "Failed to execute 'transferControlToOffscreen' on 'HTMLCanvasElement': Cannot transfer control from a canvas that has a rendering context.");
  const w = attrDim(el, 'width', 300), h = attrDim(el, 'height', 150);
  TRANSFERRED.add(el);
  const o = Object.create(OffscreenCanvas.prototype);
  Object.defineProperty(o, KEY, {
    value: {
      w, h, handle: C.element(nid(el), w >>> 0, h >>> 0, true) || 0,
      alpha: true, ctx: null, owned: false, element: el, neutralized: false,
    },
    configurable: true,
  });
  return o;
};
// Structured-clone wire for a transferred `OffscreenCanvas`: the state
// crosses realms, the surface under `ticket` (`messaging.js`); `I.ocTransfer` neuters the sender and
// `I.ocFromTransfer` binds the receiver (the canvas store is process-wide).
const ocState = v => v instanceof OffscreenCanvas ? v[KEY] : null;
I.ocState = ocState;
I.ocTransfer = function (v, ticket) {
  const s = ocState(v);
  if (s.handle && !C.send(s.handle, ticket)) throw new TypeError('Illegal invocation');
  unused.unregister(v);
  s.owned = false;
  s.neutralized = true;
  s.ctx = null;
  s.handle = 0;
  s.element = null;
};
I.ocFromTransfer = function (ticket, w, h, alpha) {
  const o = Object.create(OffscreenCanvas.prototype);
  const got = C.receive(ticket);
  const s = { w, h, handle: got ? got[0] : 0, alpha: !!alpha, ctx: null, owned: !!got && !!got[1], element: null, neutralized: false };
  Object.defineProperty(o, KEY, { value: s, configurable: true });
  if (s.owned) keep(o, s.handle);
  return o;
};
// The same for bitmaps, moved or copied.
// The `messaging` chunk moves and copies only those that are origin-clean.
I.ImageData = ImageData;
I.ImageBitmap = ImageBitmap;
I.bitmapClean = b => C.clean(b[KEY].handle);
I.bitmapTransfer = (b, ticket) => {
  const s = b[KEY];
  flushAll();
  C.send(s.handle, ticket);
  unused.unregister(b);
  s.closed = true;
  s.width = s.height = 0;
};
I.bitmapCopy = (b, ticket) => { C.send(C.copy(b[KEY].handle) || 0, ticket); };
I.bitmapFrom = (ticket, width, height, straight) => {
  const got = C.receive(ticket);
  if (!got) throw new Error('invalid clone data');
  return makeBitmap(got[0], width, height, straight);
};
// What `toBlob()`, `toDataURL()` and `convertToBlob()` make of a surface:
// `{ bytes, type }`, `false` for one script may not read.
const TYPES = ['image/png', 'image/jpeg', 'image/webp'];
function encode(handle, type, quality) {
  const kind = Math.max(0, TYPES.indexOf(String(type).toLowerCase()));
  const q = typeof quality === 'number' && quality >= 0 && quality <= 1 ? quality : -1;
  const bytes = handle ? C.encode(handle, kind, q) : null;
  return bytes && { bytes, type: TYPES[kind] };
}
function encodeElement(el, method, type, quality) {
  const k = STATES.get(el), shown = BITMAPS.get(el);
  let handle, temp = false;
  if (k) { flushAll(); handle = ensureElement(k); }
  else if (shown) handle = shown.handle;
  else if (isGl(el)) handle = I.glFrame(el);
  else {
    const w = attrDim(el, 'width', 300), h = attrDim(el, 'height', 150);
    handle = C.create(w >>> 0, h >>> 0, true) || 0;
    temp = true;
  }
  const picture = encode(handle, type, quality);
  if (temp && handle) C.release(handle);
  if (picture === false) throw securityError(method, 'HTMLCanvasElement', 'Tainted canvases may not be exported.');
  return picture;
}
I.canvasToDataURL = function (el, type, quality) {
  const picture = encodeElement(el, 'toDataURL', type === undefined ? '' : type, quality);
  return picture ? `data:${picture.type};base64,` + N.btoa(latin1(new Uint8Array(picture.bytes))) : 'data:,';
};
I.canvasToBlob = function (el, got, callback, type, quality) {
  const what = execute('toBlob', 'HTMLCanvasElement');
  count(got, 1, what);
  if (typeof callback !== 'function') throw new TypeError(what + "parameter 1 is not of type 'Function'.");
  const picture = encodeElement(el, 'toBlob', type === undefined ? '' : type, quality);
  const blob = picture ? new Blob([picture.bytes], { type: picture.type }) : null;
  later(() => callback(blob), 0);
};
function latin1(u8) {
  let s = '';
  for (let i = 0; i < u8.length; i += 8192) s += String.fromCharCode.apply(null, u8.subarray(i, i + 8192));
  return s;
}

// Attribute changes reset the bitmap and the context state (HTML §4.12.5.1).
const otherAttr = I.mediaAttr;
I.mediaAttr = (id, name) => ((name === 'width' || name === 'height') && N.name(id) === 'canvas' ? () => I.canvasResized(I.wrap(id)) : otherAttr ? otherAttr(id, name) : null);

// (A method, not a constructor.)
const { createImageBitmap } = {
  createImageBitmap(source, ...rest) {
    return new Promise(resolve => {
      if (arguments.length < 1) count(arguments.length, 1, BITMAP);
      if (rest.length > 1 && rest.length < 4) throw new TypeError(BITMAP + 'Overload resolution failed.');
      const crop = rest.length > 1 ? rest.slice(0, 4).map(v => enforce(v, BITMAP)) : null;
      resolve(makeImageBitmapFrom(source, crop, crop ? rest[4] : rest[0]));
    });
  },
};

I.canvasHas2D = el => STATES.has(el);
I.canvasSourceInfo = sourceInfo;
I.canvasFlush = flushAll;

({ CanvasRenderingContext2D, OffscreenCanvasRenderingContext2D, ImageBitmapRenderingContext, CanvasGradient, CanvasPattern, ImageData, TextMetrics, Path2D, ImageBitmap, OffscreenCanvas, createImageBitmap });
}
