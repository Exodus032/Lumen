//# chunk canvas
'use strict';
{
const { I, N } = this;
I.loadChunk('dom');
const G = globalThis;
const { ID, KEY, domErr, defineProps, getters, nid } = I;
const C = I.CV || (I.CV = N.canvas());
const TAU = Math.PI * 2;
const STATES = new WeakMap();
// Canvases whose control moved to an `OffscreenCanvas` (the element's
// placeholder bitmap is owned by the OffscreenCanvas from then on).
const TRANSFERRED = new WeakSet();
const dirtyStates = new Set();
let scheduled = false;

const clamp = (v, lo, hi) => v < lo ? lo : v > hi ? hi : v;
const toLong = v => Math.trunc(Number(v)) | 0;
const toULong = v => Math.trunc(Number(v)) >>> 0;
const num = (v, def = 0) => { v = +v; return isFinite(v) ? v : def; };

// --- colors -----------------------------------------------------------------
const NAMED = 'aliceblue f0f8ff,antiquewhite faebd7,aqua 00ffff,aquamarine 7fffd4,azure f0ffff,'
 + 'beige f5f5dc,bisque ffe4c4,black 000000,blanchedalmond ffebcd,blue 0000ff,blueviolet 8a2be2,'
 + 'brown a52a2a,burlywood deb887,cadetblue 5f9ea0,chartreuse 7fff00,chocolate d2691e,coral ff7f50,'
 + 'cornflowerblue 6495ed,cornsilk fff8dc,crimson dc143c,cyan 00ffff,darkblue 00008b,darkcyan 008b8b,'
 + 'darkgoldenrod b8860b,darkgray a9a9a9,darkgreen 006400,darkgrey a9a9a9,darkkhaki bdb76b,'
 + 'darkmagenta 8b008b,darkolivegreen 556b2f,darkorange ff8c00,darkorchid 9932cc,darkred 8b0000,'
 + 'darksalmon e9967a,darkseagreen 8fbc8f,darkslateblue 483d8b,darkslategray 2f4f4f,darkslategrey 2f4f4f,'
 + 'darkturquoise 00ced1,darkviolet 9400d3,deeppink ff1493,deepskyblue 00bfff,dimgray 696969,dimgrey 696969,'
 + 'dodgerblue 1e90ff,firebrick b22222,floralwhite fffaf0,forestgreen 228b22,fuchsia ff00ff,gainsboro dcdcdc,'
 + 'ghostwhite f8f8ff,gold ffd700,goldenrod daa520,gray 808080,green 008000,greenyellow adff2f,grey 808080,'
 + 'honeydew f0fff0,hotpink ff69b4,indianred cd5c5c,indigo 4b0082,ivory fffff0,khaki f0e68c,lavender e6e6fa,'
 + 'lavenderblush fff0f5,lawngreen 7cfc00,lemonchiffon fffacd,lightblue add8e6,lightcoral f08080,lightcyan e0ffff,'
 + 'lightgoldenrodyellow fafad2,lightgray d3d3d3,lightgreen 90ee90,lightgrey d3d3d3,lightpink ffb6c1,'
 + 'lightsalmon ffa07a,lightseagreen 20b2aa,lightskyblue 87cefa,lightslategray 778899,lightslategrey 778899,'
 + 'lightsteelblue b0c4de,lightyellow ffffe0,lime 00ff00,limegreen 32cd32,linen faf0e6,magenta ff00ff,'
 + 'maroon 800000,mediumaquamarine 66cdaa,mediumblue 0000cd,mediumorchid ba55d3,mediumpurple 9370db,'
 + 'mediumseagreen 3cb371,mediumslateblue 7b68ee,mediumspringgreen 00fa9a,mediumturquoise 48d1cc,'
 + 'mediumvioletred c71585,midnightblue 191970,mintcream f5fffa,mistyrose ffe4e1,moccasin ffe4b5,'
 + 'navajowhite ffdead,navy 000080,oldlace fdf5e6,olive 808000,olivedrab 6b8e23,orange ffa500,'
 + 'orangered ff4500,orchid da70d6,palegoldenrod eee8aa,palegreen 98fb98,paleturquoise afeeee,'
 + 'palevioletred db7093,papayawhip ffefd5,peachpuff ffdab9,peru cd853f,pink ffc0cb,plum dda0dd,'
 + 'powderblue b0e0e6,purple 800080,rebeccapurple 663399,red ff0000,rosybrown bc8f8f,royalblue 4169e1,'
 + 'saddlebrown 8b4513,salmon fa8072,sandybrown f4a460,seagreen 2e8b57,seashell fff5ee,sienna a0522d,'
 + 'silver c0c0c0,skyblue 87ceeb,slateblue 6a5acd,slategray 708090,slategrey 708090,snow fffafa,'
 + 'springgreen 00ff7f,steelblue 4682b4,tan d2b48c,teal 008080,thistle d8bfd8,tomato ff6347,'
 + 'turquoise 40e0d0,violet ee82ee,wheat f5deb3,white ffffff,whitesmoke f5f5f5,yellow ffff00,'
 + 'yellowgreen 9acd32';
let namedMap = null;
function namedColor(name) {
  if (!namedMap) {
    namedMap = Object.create(null);
    for (const entry of NAMED.split(',')) {
      const i = entry.indexOf(' ');
      namedMap[entry.slice(0, i)] = entry.slice(i + 1);
    }
  }
  return namedMap[name] || null;
}

function hslToRgb(h, s, l) {
  if (s === 0) { const v = Math.round(l * 255); return [v, v, v]; }
  const q = l < 0.5 ? l * (1 + s) : l + s - l * s;
  const p = 2 * l - q;
  const f = t => {
    if (t < 0) t += 1;
    if (t > 1) t -= 1;
    if (t < 1 / 6) return p + (q - p) * 6 * t;
    if (t < 1 / 2) return q;
    if (t < 2 / 3) return p + (q - p) * (2 / 3 - t) * 6;
    return p;
  };
  return [Math.round(f(h + 1 / 3) * 255), Math.round(f(h) * 255), Math.round(f(h - 1 / 3) * 255)];
}

function parseColor(value) {
  if (typeof value !== 'string') return null;
  const s = value.trim().toLowerCase();
  if (!s) return null;
  if (s === 'transparent') return [0, 0, 0, 0];
  if (s === 'currentcolor') return [0, 0, 0, 1];
  if (s[0] === '#') {
    const h = s.slice(1);
    if (!/^[0-9a-f]+$/.test(h)) return null;
    if (h.length === 3 || h.length === 4) {
      const r = parseInt(h[0] + h[0], 16), g = parseInt(h[1] + h[1], 16), b = parseInt(h[2] + h[2], 16);
      const a = h.length === 4 ? parseInt(h[3] + h[3], 16) / 255 : 1;
      return [r, g, b, a];
    }
    if (h.length === 6 || h.length === 8) {
      const r = parseInt(h.slice(0, 2), 16), g = parseInt(h.slice(2, 4), 16), b = parseInt(h.slice(4, 6), 16);
      const a = h.length === 8 ? parseInt(h.slice(6), 16) / 255 : 1;
      return [r, g, b, a];
    }
    return null;
  }
  let m = /^rgba?\(([^)]*)\)$/.exec(s);
  if (m) {
    const raw = m[1].replace(/\//g, ' ').split(/[\s,]+/).filter(Boolean);
    if (raw.length < 3 || raw.length > 4) return null;
    const comp = v => v.endsWith('%') ? Math.round(parseFloat(v) * 2.55) : Math.round(parseFloat(v));
    const r = comp(raw[0]), g = comp(raw[1]), b = comp(raw[2]);
    let a = raw.length === 4 ? (raw[3].endsWith('%') ? parseFloat(raw[3]) / 100 : parseFloat(raw[3])) : 1;
    if (![r, g, b, a].every(isFinite)) return null;
    return [clamp(r, 0, 255), clamp(g, 0, 255), clamp(b, 0, 255), clamp(a, 0, 1)];
  }
  m = /^hsla?\(([^)]*)\)$/.exec(s);
  if (m) {
    const raw = m[1].replace(/\//g, ' ').split(/[\s,]+/).filter(Boolean);
    if (raw.length < 3 || raw.length > 4) return null;
    let h = parseFloat(raw[0]);
    if (/rad$/.test(raw[0])) h *= 180 / Math.PI;
    else if (/turn$/.test(raw[0])) h *= 360;
    else if (/grad$/.test(raw[0])) h *= 0.9;
    if (!isFinite(h)) return null;
    h = ((h % 360) + 360) % 360;
    const sat = clamp(parseFloat(raw[1]) / 100, 0, 1);
    const li = clamp(parseFloat(raw[2]) / 100, 0, 1);
    let a = raw.length === 4 ? (raw[3].endsWith('%') ? parseFloat(raw[3]) / 100 : parseFloat(raw[3])) : 1;
    if (![sat, li, a].every(isFinite)) return null;
    const rgb = hslToRgb(h / 360, sat, li);
    return [rgb[0], rgb[1], rgb[2], clamp(a, 0, 1)];
  }
  const hex = namedColor(s);
  return hex ? parseColor('#' + hex) : null;
}

const hex2 = v => ('0' + v.toString(16)).slice(-2);
function cssColor(c) {
  const r = Math.round(c[0]), g = Math.round(c[1]), b = Math.round(c[2]), a = c[3];
  if (a >= 1) return '#' + hex2(r) + hex2(g) + hex2(b);
  const sa = Math.round(a * 1000) / 1000;
  return 'rgba(' + r + ', ' + g + ', ' + b + ', ' + sa + ')';
}
function colorBytes(w, c) {
  w.u8(Math.round(c[0]));
  w.u8(Math.round(c[1]));
  w.u8(Math.round(c[2]));
  w.u8(Math.round(c[3] * 255));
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
function newPath() { return { segs: [], cache: null, x: 0, y: 0, sx: 0, sy: 0, has: false, open: false }; }
function pMove(p, x, y) { p.segs.push(1, x, y); p.cache = null; p.x = x; p.y = y; p.sx = x; p.sy = y; p.has = true; p.open = true; }
function pLine(p, x, y) { p.segs.push(2, x, y); p.cache = null; p.x = x; p.y = y; }
function pQuad(p, cx, cy, x, y) { p.segs.push(3, cx, cy, x, y); p.cache = null; p.x = x; p.y = y; }
function pCubic(p, c1x, c1y, c2x, c2y, x, y) { p.segs.push(4, c1x, c1y, c2x, c2y, x, y); p.cache = null; p.x = x; p.y = y; }
function pClose(p) { p.segs.push(5); p.cache = null; p.x = p.sx; p.y = p.sy; p.open = false; }
function pEnsure(p) { if (!p.open) pMove(p, p.x, p.y); }
function pLineTo(p, x, y) { if (p.open) pLine(p, x, y); else pMove(p, x, y); }

function arcToPath(p, cx, cy, rx, ry, rot, start, end, ccw) {
  if (!(rx > 0) || !(ry > 0)) return;
  if (![cx, cy, rx, ry, rot, start, end].every(isFinite)) return;
  let sweep = end - start;
  if (ccw) {
    if (start - end >= TAU) sweep = -TAU;
    else { while (sweep >= 0) sweep -= TAU; if (sweep < -TAU) sweep = -TAU; }
  } else {
    if (end - start >= TAU) sweep = TAU;
    else { while (sweep <= 0) sweep += TAU; if (sweep > TAU) sweep = TAU; }
  }
  const cosR = Math.cos(rot), sinR = Math.sin(rot);
  const at = a => {
    const x = Math.cos(a) * rx, y = Math.sin(a) * ry;
    return [cx + x * cosR - y * sinR, cy + x * sinR + y * cosR];
  };
  const p0 = at(start);
  if (p.has) { pEnsure(p); pLine(p, p0[0], p0[1]); } else pMove(p, p0[0], p0[1]);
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
    if (i === 0) { pCubic(p, s0[0] + k * t0x, s0[1] + k * t0y, s1[0] - k * t1x, s1[1] - k * t1y, s1[0], s1[1]); }
    else { pCubic(p, s0[0] + k * t0x, s0[1] + k * t0y, s1[0] - k * t1x, s1[1] - k * t1y, s1[0], s1[1]); }
  }
  p.open = true;
}

function pathArc(p, x, y, r, start, end, ccw) {
  if (!(r > 0)) { if (r === 0) pLineTo(p, x, y); return; }
  arcToPath(p, x, y, r, r, 0, start, end, ccw);
}
function pathEllipse(p, x, y, rx, ry, rot, start, end, ccw) {
  if (rx < 0 || ry < 0) return;
  arcToPath(p, x, y, rx, ry, rot, start, end, ccw);
}
function pathRect(p, x, y, w, h) {
  if (w < 0) { x += w; w = -w; }
  if (h < 0) { y += h; h = -h; }
  pMove(p, x, y); pLine(p, x + w, y); pLine(p, x + w, y + h); pLine(p, x, y + h);
  p.segs.push(5); p.cache = null; p.x = x; p.y = y; p.open = false;
}
function pathRoundRect(p, x, y, w, h, radii) {
  if (![x, y, w, h].every(isFinite)) return;
  if (w < 0) { x += w; w = -w; }
  if (h < 0) { y += h; h = -h; }
  let r = radii;
  if (typeof r === 'number') r = [r, r, r, r];
  else if (r && typeof r.length === 'number') {
    const a = [...r].map(v => v && typeof v === 'object' ? (+v.x || +v.y || 0) : +v);
    r = a.length === 0 ? [0, 0, 0, 0] : a.length === 1 ? [a[0], a[0], a[0], a[0]]
      : a.length === 2 ? [a[0], a[1], a[0], a[1]]
      : a.length === 3 ? [a[0], a[1], a[2], a[1]] : [a[0], a[1], a[2], a[3]];
  } else r = [0, 0, 0, 0];
  if (r.some(v => !(v >= 0) || !isFinite(v))) throw domErr('RangeError', 'The radius provided is negative.');
  let scale = 1;
  if (r[0] + r[1] > w) scale = Math.min(scale, w / (r[0] + r[1]));
  if (r[1] + r[2] > h) scale = Math.min(scale, h / (r[1] + r[2]));
  if (r[2] + r[3] > w) scale = Math.min(scale, w / (r[2] + r[3]));
  if (r[3] + r[0] > h) scale = Math.min(scale, h / (r[3] + r[0]));
  const [tl, tr, br, bl] = r.map(v => v * scale);
  if (w === 0 || h === 0) { pMove(p, x, y); return; }
  pMove(p, x + tl, y);
  pLine(p, x + w - tr, y);
  if (tr) arcToPath(p, x + w - tr, y + tr, tr, tr, 0, -Math.PI / 2, 0, false);
  pLine(p, x + w, y + h - br);
  if (br) arcToPath(p, x + w - br, y + h - br, br, br, 0, 0, Math.PI / 2, false);
  pLine(p, x + bl, y + h);
  if (bl) arcToPath(p, x + bl, y + h - bl, bl, bl, 0, Math.PI / 2, Math.PI, false);
  pLine(p, x, y + tl);
  if (tl) arcToPath(p, x + tl, y + tl, tl, tl, 0, Math.PI, Math.PI * 1.5, false);
  p.segs.push(5); p.cache = null; p.x = x + tl; p.y = y; p.open = false;
}

function pathArcTo(p, x1, y1, x2, y2, radius) {
  const r = Math.abs(+radius);
  if (![x1, y1, x2, y2, r].every(isFinite)) return;
  if (!p.has) { pMove(p, x1, y1); return; }
  const x0 = p.x, y0 = p.y;
  if (x0 === x1 && y0 === y1) { pLineTo(p, x1, y1); return; }
  if (!(r > 0)) { pLineTo(p, x1, y1); return; }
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
  if (t > l1 || t > l2) { pLineTo(p, x1, y1); return; }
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

function parseSvgPath(p, d) {
  const tokens = String(d).match(/[MmLlHhVvCcSsQqTtAaZz]|[-+]?(?:\d*\.\d+|\d+\.?)(?:[eE][-+]?\d+)?/g) || [];
  let i = 0, cmd = '', cx = 0, cy = 0, startX = 0, startY = 0;
  let lastCtrlX = 0, lastCtrlY = 0, lastCmd = '';
  const nextNum = () => { const v = parseFloat(tokens[i++]); return isFinite(v) ? v : 0; };
  const isCmd = t => /^[A-Za-z]$/.test(t);
  while (i < tokens.length) {
    if (isCmd(tokens[i])) { cmd = tokens[i++]; if (!/[Mm]/.test(cmd)) pEnsure(p); }
    else if (!cmd) { i++; continue; }
    const rel = cmd === cmd.toLowerCase();
    const C_ = cmd.toUpperCase();
    if (C_ === 'M') {
      const x = nextNum(), y = nextNum();
      cx = rel ? cx + x : x; cy = rel ? cy + y : y;
      pMove(p, cx, cy); startX = cx; startY = cy;
      cmd = rel ? 'l' : 'L';
    } else if (C_ === 'L') { const x = nextNum(), y = nextNum(); cx = rel ? cx + x : x; cy = rel ? cy + y : y; pEnsure(p); pLine(p, cx, cy); }
    else if (C_ === 'H') { const x = nextNum(); cx = rel ? cx + x : x; pEnsure(p); pLine(p, cx, cy); }
    else if (C_ === 'V') { const y = nextNum(); cy = rel ? cy + y : y; pEnsure(p); pLine(p, cx, cy); }
    else if (C_ === 'C') {
      const x1 = nextNum(), y1 = nextNum(), x2 = nextNum(), y2 = nextNum(), x = nextNum(), y = nextNum();
      const c1x = rel ? cx + x1 : x1, c1y = rel ? cy + y1 : y1;
      const c2x = rel ? cx + x2 : x2, c2y = rel ? cy + y2 : y2;
      const ex = rel ? cx + x : x, ey = rel ? cy + y : y;
      pEnsure(p); pCubic(p, c1x, c1y, c2x, c2y, ex, ey);
      lastCtrlX = c2x; lastCtrlY = c2y; cx = ex; cy = ey;
    } else if (C_ === 'S') {
      const x2 = nextNum(), y2 = nextNum(), x = nextNum(), y = nextNum();
      const c1x = /[CS]/.test(lastCmd) ? 2 * cx - lastCtrlX : cx;
      const c1y = /[CS]/.test(lastCmd) ? 2 * cy - lastCtrlY : cy;
      const c2x = rel ? cx + x2 : x2, c2y = rel ? cy + y2 : y2;
      const ex = rel ? cx + x : x, ey = rel ? cy + y : y;
      pEnsure(p); pCubic(p, c1x, c1y, c2x, c2y, ex, ey);
      lastCtrlX = c2x; lastCtrlY = c2y; cx = ex; cy = ey;
    } else if (C_ === 'Q') {
      const x1 = nextNum(), y1 = nextNum(), x = nextNum(), y = nextNum();
      const qx = rel ? cx + x1 : x1, qy = rel ? cy + y1 : y1;
      const ex = rel ? cx + x : x, ey = rel ? cy + y : y;
      pEnsure(p); pQuad(p, qx, qy, ex, ey);
      lastCtrlX = qx; lastCtrlY = qy; cx = ex; cy = ey;
    } else if (C_ === 'T') {
      const x = nextNum(), y = nextNum();
      const qx = /[QT]/.test(lastCmd) ? 2 * cx - lastCtrlX : cx;
      const qy = /[QT]/.test(lastCmd) ? 2 * cy - lastCtrlY : cy;
      const ex = rel ? cx + x : x, ey = rel ? cy + y : y;
      pEnsure(p); pQuad(p, qx, qy, ex, ey);
      lastCtrlX = qx; lastCtrlY = qy; cx = ex; cy = ey;
    } else if (C_ === 'A') {
      const rx = nextNum(), ry = nextNum(), rot = nextNum();
      const large = nextNum() !== 0, sweep = nextNum() !== 0;
      const x = nextNum(), y = nextNum();
      const ex = rel ? cx + x : x, ey = rel ? cy + y : y;
      pEnsure(p);
      svgArc(p, cx, cy, rx, ry, rot, large, sweep, ex, ey);
      cx = ex; cy = ey;
    } else if (C_ === 'Z') {
      if (p.has) pClose(p);
      cx = startX; cy = startY; p.open = false;
    } else { i++; }
    lastCmd = C_;
  }
}

function transformPath(dst, src, m) {
  const [a, b, c, d, e, f] = m || [1, 0, 0, 1, 0, 0];
  const s = src.segs;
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
  dst.has = src.has;
  dst.open = src.open;
}

// --- gradients / patterns ----------------------------------------------------
class CanvasGradient {
  constructor() { throw new TypeError('Illegal constructor'); }
  addColorStop(offset, color) {
    const k = this[KEY];
    const off = +offset;
    if (!isFinite(off) || off < 0 || off > 1) throw domErr('IndexSizeError', "Failed to execute 'addColorStop' on 'CanvasGradient': The provided value (" + offset + ") is outside the range (0.0, 1.0).");
    const c = parseColor(color);
    if (!c) throw domErr('SyntaxError', "Failed to execute 'addColorStop' on 'CanvasGradient': The value provided ('" + color + "') could not be parsed as a color.");
    k.stops.push([off, Math.round(c[0]), Math.round(c[1]), Math.round(c[2]), Math.round(c[3] * 255)]);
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
  constructor() { throw new TypeError('Illegal constructor'); }
  setTransform(...args) {
    const k = this[KEY];
    k.m = matrixFrom(args);
  }
}

// --- ImageData ---------------------------------------------------------------
class ImageData {
  constructor(a, b, c) {
    let width, height, data;
    if (typeof a === 'number') {
      width = toULong(a); height = toULong(b);
      if (!width || !height) throw domErr('IndexSizeError', "Failed to construct 'ImageData': The source width is 0.");
      if (width * height * 4 > 0x7fffffff) throw new RangeError("Failed to construct 'ImageData': The requested image size is too large.");
      data = new Uint8ClampedArray(width * height * 4);
    } else {
      const input = a && a.buffer ? new Uint8Array(a.buffer, a.byteOffset, a.byteLength) : new Uint8Array(a);
      data = new Uint8ClampedArray(input);
      width = toULong(b);
      if (!width) throw domErr('IndexSizeError', "Failed to construct 'ImageData': The source width is 0.");
      height = c === undefined ? Math.floor(data.length / (4 * width)) : toULong(c);
      if (!height || data.length !== width * height * 4) throw domErr('IndexSizeError', "Failed to construct 'ImageData': The data length is not " + width + " * " + height + " * 4.");
    }
    Object.defineProperty(this, KEY, { value: { width, height, data, colorSpace: 'srgb' }, configurable: true });
  }
  get width() { return this[KEY].width; }
  get height() { return this[KEY].height; }
  get data() { return this[KEY].data; }
  get colorSpace() { return this[KEY].colorSpace; }
}
function makeImageData(width, height, data) { return new ImageData(data, width, height); }

class TextMetrics {
  constructor() { throw new TypeError('Illegal constructor'); }
}
getters(TextMetrics.prototype, {
  width() { return this[KEY][0]; },
  actualBoundingBoxLeft() { return this[KEY][1]; },
  actualBoundingBoxRight() { return this[KEY][2]; },
  actualBoundingBoxAscent() { return this[KEY][3]; },
  actualBoundingBoxDescent() { return this[KEY][4]; },
  fontBoundingBoxAscent() { return this[KEY][5]; },
  fontBoundingBoxDescent() { return this[KEY][6]; },
  emHeightAscent() { return this[KEY][5]; },
  emHeightDescent() { return this[KEY][6]; },
  alphabeticBaseline() { return 0; },
  hangingBaseline() { return this[KEY][5] * 0.8; },
  ideographicBaseline() { return -this[KEY][6]; },
});

// --- ImageBitmap / OffscreenCanvas ------------------------------------------
class ImageBitmap {
  constructor() { throw new TypeError('Illegal constructor'); }
  get width() { return this[KEY].width; }
  get height() { return this[KEY].height; }
  close() {
    const s = this[KEY];
    // (Recorded draws still need it.)
    if (!s.closed) { flushAll(); s.closed = true; C.release(s.handle); }
  }
}
// `straight`: uploads to WebGL take straight alpha (`premultiplyAlpha: 'none'`).
function makeBitmap(handle, width, height, straight = false) {
  const b = Object.create(ImageBitmap.prototype);
  Object.defineProperty(b, KEY, { value: { handle, width, height, closed: false, straight }, configurable: true });
  keep(b, handle);
  return b;
}

function makeState(canvasObj, handle, bw, bh, alpha) {
  return {
    canvas: canvasObj, ctx: null, handle, bw, bh, alpha,
    m: [1, 0, 0, 1, 0, 0],
    fill: '#000000', fillC: [0, 0, 0, 1], fillO: null,
    stroke: '#000000', strokeC: [0, 0, 0, 1], strokeO: null,
    lineWidth: 1, lineCap: 'butt', lineJoin: 'miter', miterLimit: 10, dash: [], dashOffset: 0,
    alpha: 1, composite: 'source-over',
    shadowColor: 'rgba(0, 0, 0, 0)', shadowC: [0, 0, 0, 0], shadowBlur: 0, shadowX: 0, shadowY: 0,
    font: '10px sans-serif', fontSpec: { size: 10, weight: 400, style: 'normal', family: 'sans-serif' },
    align: 'start', baseline: 'alphabetic', direction: 'inherit',
    smoothing: true, quality: 'low', filter: 'none',
    stack: [], clipDepth: 0, path: newPath(),
    w: new Writer(), strings: [], strMap: new Map(), dirty: false,
  };
}
const DEFAULT_STATE = {
  fill: '#000000', fillC: [0, 0, 0, 1], fillO: null,
  stroke: '#000000', strokeC: [0, 0, 0, 1], strokeO: null,
  lineWidth: 1, lineCap: 'butt', lineJoin: 'miter', miterLimit: 10, dash: [], dashOffset: 0,
  alpha: 1, composite: 'source-over',
  shadowColor: 'rgba(0, 0, 0, 0)', shadowC: [0, 0, 0, 0], shadowBlur: 0, shadowX: 0, shadowY: 0,
  font: '10px sans-serif', fontSpec: { size: 10, weight: 400, style: 'normal', family: 'sans-serif' },
  align: 'start', baseline: 'alphabetic', direction: 'inherit',
  smoothing: true, quality: 'low', filter: 'none',
};
function resetFields(k) {
  const d = DEFAULT_STATE;
  k.fill = d.fill; k.fillC = d.fillC.slice(); k.fillO = null;
  k.stroke = d.stroke; k.strokeC = d.strokeC.slice(); k.strokeO = null;
  k.lineWidth = d.lineWidth; k.lineCap = d.lineCap; k.lineJoin = d.lineJoin; k.miterLimit = d.miterLimit;
  k.dash = []; k.dashOffset = 0;
  k.alpha = 1; k.composite = 'source-over';
  k.shadowColor = d.shadowColor; k.shadowC = d.shadowC.slice(); k.shadowBlur = 0; k.shadowX = 0; k.shadowY = 0;
  k.font = d.font; k.fontSpec = Object.assign({}, d.fontSpec);
  k.align = 'start'; k.baseline = 'alphabetic'; k.direction = 'inherit';
  k.smoothing = true; k.quality = 'low'; k.filter = 'none';
  k.m = [1, 0, 0, 1, 0, 0];
  k.stack = [];
  k.clipDepth = 0;
  k.path = newPath();
}
function attrDim(el, name, def) {
  const raw = N.getAttr(nid(el), name);
  if (raw == null) return def;
  const m = /^[ \t\n\f\r]*([0-9]+)/.exec(raw);
  return m ? Math.min(+m[1], 0xffffffff) : def;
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
  'saturation', 'color', 'luminosity'];
const compCode = k => { const i = COMPS.indexOf(k.composite); return i < 0 ? 0 : i; };
const alignCode = a => a === 'end' ? 1 : a === 'left' ? 2 : a === 'right' ? 3 : a === 'center' ? 4 : 0;
const baselineCode = b => b === 'top' ? 1 : b === 'middle' ? 2 : b === 'bottom' ? 3 : b === 'hanging' ? 4 : b === 'ideographic' ? 5 : 0;
function dirCode(k) {
  if (k.direction === 'rtl') return 1;
  if (k.direction === 'ltr') return 0;
  const el = k.canvas;
  if (el && el[ID] !== undefined && G.HTMLElement && el instanceof G.HTMLElement) {
    try { return N.cs(nid(el), null, 'direction') === 'rtl' ? 1 : 0; } catch (_) { return 0; }
  }
  return 0;
}
function writeM(w, k) { for (const v of k.m) w.f32(v); }
function writeStyle(w, k, stroke) {
  const obj = stroke ? k.strokeO : k.fillO;
  if (!obj) {
    w.u8(0);
    colorBytes(w, stroke ? k.strokeC : k.fillC);
    return;
  }
  const st = obj[KEY];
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
    if (st.m) { w.u8(1); for (const v of st.m) w.f32(v); } else w.u8(0);
  }
}
function writeShadow(w, k) {
  const c = k.shadowC;
  if (!(c[3] > 0)) { w.u8(0); return; }
  w.u8(1);
  colorBytes(w, c);
  w.f32(k.shadowBlur);
  w.f32(k.shadowX);
  w.f32(k.shadowY);
}
function writeCommon(w, k) { writeShadow(w, k); w.f32(k.alpha); w.u8(compCode(k)); }
function writeLine(w, k) {
  w.f32(k.lineWidth);
  w.u8(k.lineCap === 'round' ? 1 : k.lineCap === 'square' ? 2 : 0);
  w.u8(k.lineJoin === 'round' ? 1 : k.lineJoin === 'bevel' ? 2 : 0);
  w.f32(k.miterLimit);
  w.f32(k.dashOffset);
  w.u32(k.dash.length);
  for (const d of k.dash) w.f32(d);
}

function opFill(k, path, rule) {
  if (!k.handle) return;
  const w = k.w;
  w.u8(4); writeM(w, k); w.u8(rule); writeStyle(w, k, false); writeCommon(w, k); writePath(w, path);
  mark(k);
}
function opStroke(k, path, rule) {
  if (!k.handle) return;
  const w = k.w;
  w.u8(5); writeM(w, k); writeStyle(w, k, true); writeLine(w, k); writeCommon(w, k); writePath(w, path);
  mark(k);
}
function opFillRect(k, x, y, wd, ht) {
  if (!k.handle || !wd || !ht) return;
  if (wd < 0) { x += wd; wd = -wd; }
  if (ht < 0) { y += ht; ht = -ht; }
  const w = k.w;
  w.u8(6); writeM(w, k); writeStyle(w, k, false); writeCommon(w, k);
  w.f32(x); w.f32(y); w.f32(wd); w.f32(ht);
  mark(k);
}
function opStrokeRect(k, x, y, wd, ht) {
  if (!k.handle || !wd || !ht) return;
  if (wd < 0) { x += wd; wd = -wd; }
  if (ht < 0) { y += ht; ht = -ht; }
  const w = k.w;
  w.u8(7); writeM(w, k); writeStyle(w, k, true); writeLine(w, k); writeCommon(w, k);
  w.f32(x); w.f32(y); w.f32(wd); w.f32(ht);
  mark(k);
}
function opClearRect(k, x, y, wd, ht) {
  if (!k.handle || !wd || !ht) return;
  if (wd < 0) { x += wd; wd = -wd; }
  if (ht < 0) { y += ht; ht = -ht; }
  const w = k.w;
  w.u8(8); writeM(w, k); w.f32(x); w.f32(y); w.f32(wd); w.f32(ht);
  mark(k);
}
function opClip(k, path, rule) {
  if (!k.handle) return;
  const w = k.w;
  w.u8(3); writeM(w, k); w.u8(rule); writePath(w, path);
  k.clipDepth++;
  mark(k);
}
// Loads the document's web fonts for text (Latin ones when the font is set).
function useFont(k, text) {
  const f = k.fontSpec;
  if (N.matchFontFaces) N.matchFontFaces(f.family, f.weight, f.style, text, true);
}
// `fillText`/`strokeText` `maxWidth` condense factor (1 = no scaling).
function textScale(k, text, maxWidth) {
  if (maxWidth === undefined) return 1;
  const limit = +maxWidth;
  if (!isFinite(limit) || limit <= 0) return 1;
  const width = C.measure(k.font, String(text), dirCode(k), alignCode(k.align))[0];
  return width > limit ? limit / width : 1;
}
function opText(k, text, x, y, stroke, maxWidth) {
  if (!k.handle) return;
  if (/[^\0-\x7f]/.test(text)) useFont(k, String(text));
  const w = k.w;
  const xscale = textScale(k, text, maxWidth);
  w.u8(stroke ? 12 : 11); writeM(w, k); writeStyle(w, k, stroke); writeCommon(w, k);
  w.u32(str(k, k.font));
  w.u32(str(k, String(text)));
  w.f32(+x); w.f32(+y);
  w.u8(alignCode(k.align)); w.u8(baselineCode(k.baseline)); w.u8(dirCode(k));
  w.f32(xscale);
  if (stroke) writeLine(w, k);
  mark(k);
}
function opSave(k) {
  k.stack.push(snapshotState(k));
  if (k.handle) { k.w.u8(1); mark(k); }
}
function snapshotState(k) {
  return {
    m: k.m.slice(), fill: k.fill, fillC: k.fillC.slice(), fillO: k.fillO,
    stroke: k.stroke, strokeC: k.strokeC.slice(), strokeO: k.strokeO,
    lineWidth: k.lineWidth, lineCap: k.lineCap, lineJoin: k.lineJoin, miterLimit: k.miterLimit,
    dash: k.dash.slice(), dashOffset: k.dashOffset, alpha: k.alpha, composite: k.composite,
    shadowColor: k.shadowColor, shadowC: k.shadowC.slice(), shadowBlur: k.shadowBlur,
    shadowX: k.shadowX, shadowY: k.shadowY,
    font: k.font, fontSpec: Object.assign({}, k.fontSpec),
    align: k.align, baseline: k.baseline, direction: k.direction,
    smoothing: k.smoothing, quality: k.quality, filter: k.filter, clipDepth: k.clipDepth,
  };
}
function opRestore(k) {
  const s = k.stack.pop();
  if (!s) return;
  k.m = s.m; k.fill = s.fill; k.fillC = s.fillC; k.fillO = s.fillO;
  k.stroke = s.stroke; k.strokeC = s.strokeC; k.strokeO = s.strokeO;
  k.lineWidth = s.lineWidth; k.lineCap = s.lineCap; k.lineJoin = s.lineJoin; k.miterLimit = s.miterLimit;
  k.dash = s.dash; k.dashOffset = s.dashOffset; k.alpha = s.alpha; k.composite = s.composite;
  k.shadowColor = s.shadowColor; k.shadowC = s.shadowC; k.shadowBlur = s.shadowBlur;
  k.shadowX = s.shadowX; k.shadowY = s.shadowY;
  k.font = s.font; k.fontSpec = s.fontSpec;
  k.align = s.align; k.baseline = s.baseline; k.direction = s.direction;
  k.smoothing = s.smoothing; k.quality = s.quality; k.filter = s.filter;
  k.clipDepth = s.clipDepth;
  if (k.handle) { k.w.u8(2); mark(k); }
}

// --- font parsing ------------------------------------------------------------
const FONT_UNITS = { px: 1, pt: 96 / 72, pc: 16, in: 96, cm: 96 / 2.54, mm: 96 / 25.4, em: 16, rem: 16, '%': 0.16 };
function parseFont(input) {
  const s = String(input).trim();
  if (!s) return null;
  const tokens = s.split(/\s+/);
  let style = 'normal', weight = 400, size = null, at = -1;
  for (let i = 0; i < tokens.length; i++) {
    const t = tokens[i].toLowerCase();
    const m = /^([0-9]*\.?[0-9]+)(px|pt|pc|in|cm|mm|em|rem|%)$/.exec(t);
    if (m) { size = parseFloat(m[1]) * FONT_UNITS[m[2]]; at = i; break; }
    if (t === 'italic' || t === 'oblique') style = t;
    else if (t === 'bold' || t === 'bolder') weight = 700;
    else if (t === 'lighter') weight = 300;
    else if (/^[0-9]+$/.test(t)) { const n = +t; if (n >= 1 && n <= 1000) weight = n; }
  }
  if (size === null || !(size > 0) || !isFinite(size)) return null;
  const family = tokens.slice(at + 1).join(' ');
  if (!family) return null;
  return { size, weight, style, family };
}
function fontString(f) {
  let out = '';
  if (f.style !== 'normal') out += f.style + ' ';
  if (f.weight !== 400) out += (f.weight === 700 ? 'bold' : String(f.weight)) + ' ';
  out += (+f.size.toFixed(2)) + 'px ' + f.family;
  return out;
}
function matrixFrom(args) {
  if (args.length === 1) {
    const m = args[0];
    if (m == null) throw new TypeError("Failed to execute 'setTransform': The provided value is not a DOMMatrix.");
    if (G.DOMMatrixReadOnly && m instanceof G.DOMMatrixReadOnly) {
      const v = m[KEY];
      return [v[0], v[1], v[4], v[5], v[12], v[13]];
    }
    if (typeof m.length === 'number') {
      const v = Array.from(m).map(Number);
      if (v.length === 6) return v;
      if (v.length === 16) return [v[0], v[1], v[4], v[5], v[12], v[13]];
    }
    if (typeof m === 'object') {
      const get = (k, d) => m[k] === undefined ? d : +m[k];
      if ('a' in m || 'm11' in m) return [get('a', get('m11', 1)), get('b', get('m12', 0)), get('c', get('m21', 0)), get('d', get('m22', 1)), get('e', get('m41', 0)), get('f', get('m42', 0))];
    }
    throw new TypeError("Failed to execute 'setTransform': The provided value is not a DOMMatrix.");
  }
  if (args.length === 6) return args.map(Number);
  throw new TypeError("Failed to execute 'setTransform': 6 arguments required.");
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
  const ctx = Object.create(CanvasRenderingContext2D.prototype);
  Object.defineProperty(ctx, KEY, { value: k, configurable: true });
  k.ctx = ctx;
  return ctx;
}

class OffscreenCanvas extends I.EventTarget {
  constructor(width, height) {
    if (arguments.length < 2) throw new TypeError("Failed to construct 'OffscreenCanvas': 2 arguments required.");
    super();
    Object.defineProperty(this, KEY, { value: { w: toULong(width), h: toULong(height), handle: 0, alpha: true, ctx: null, owned: false, element: null, neutralized: false }, configurable: true });
  }
  get width() { return this[KEY].neutralized ? 0 : this[KEY].w; }
  set width(v) {
    const s = this[KEY];
    if (s.neutralized) throw domErr('InvalidStateError', "Failed to set the 'width' property on 'OffscreenCanvas': The canvas has been transferred.");
    resizeOffscreen(this, toULong(v), s.h);
  }
  get height() { return this[KEY].neutralized ? 0 : this[KEY].h; }
  set height(v) {
    const s = this[KEY];
    if (s.neutralized) throw domErr('InvalidStateError', "Failed to set the 'height' property on 'OffscreenCanvas': The canvas has been transferred.");
    resizeOffscreen(this, s.w, toULong(v));
  }
  getContext(type, opts) {
    const s = this[KEY];
    if (s.neutralized) throw domErr('InvalidStateError', "Failed to execute 'getContext' on 'OffscreenCanvas': The canvas has been transferred.");
    const t = String(type);
    if (!['2d', 'webgl', 'webgl2', 'bitmaprenderer', 'webgpu'].includes(t)) throw new TypeError("Failed to execute 'getContext' on 'OffscreenCanvas': The provided value '" + t + "' is not a valid enum value of type OffscreenRenderingContextType.");
    if (t !== '2d') {
      if (!t.startsWith('webgl') || s.ctx && !isGl(this)) return null;
      I.loadChunk('webgl');
      const gl = I.webglContext(this, t, opts);
      s.ctx = s.ctx || gl;
      return gl;
    }
    if (isGl(this)) return null;
    if (s.ctx) return s.ctx;
    const alpha = opts && opts.alpha === false ? false : true;
    s.alpha = alpha;
    if (s.element) {
      // The placeholder canvas element's surface (created by
      // `transferControlToOffscreen`); drawing into it is what the page
      // paints, from either this realm or a worker that received it.
      s.handle = C.element(nid(s.element), s.w >>> 0, s.h >>> 0, alpha) || 0;
    } else ensureOffscreen(this);
    const k = makeState(this, s.handle, s.handle ? s.w : 0, s.handle ? s.h : 0, alpha);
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
    const copy = s.handle ? C.copy(s.handle) : 0;
    if (!copy) throw domErr('InvalidStateError', "Failed to execute 'transferToImageBitmap' on 'OffscreenCanvas': The image could not be created.");
    resetOffscreen(this, s.w, s.h);
    // The canvas itself stays tainted, as in Chrome.
    if (!C.clean(copy)) C.taint(s.handle);
    return makeBitmap(copy, s.w, s.h);
  }
  convertToBlob(opts) {
    const s = this[KEY];
    return new Promise((resolve, reject) => {
      if (s.neutralized) { resolve(new Blob([], { type: 'image/png' })); return; }
      flushAll();
      const handle = isGl(this) ? I.glFrame(this) : s.handle;
      const bytes = handle ? C.png(handle) : null;
      if (bytes === false) { reject(securityError('convertToBlob', 'OffscreenCanvas', 'A tainted OffscreenCanvas may not be exported.')); return; }
      resolve(new Blob(bytes ? [bytes] : [], { type: 'image/png' }));
    });
  }
}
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
const resetOffscreen = resizeOffscreen;

// `crop`: `[x, y, width, height]` of the part to take, or null.
function makeImageBitmapFrom(source, crop, options) {
  return new Promise((resolve, reject) => {
    const o = options && typeof options === 'object' ? options : {};
    if (crop && !(crop[2] && crop[3])) throw new RangeError("Failed to execute 'createImageBitmap': The crop rect " + (crop[2] ? 'height' : 'width') + ' is 0.');
    const straight = o.premultiplyAlpha === 'none', flip = o.imageOrientation === 'flipY';
    const deliver = handle => {
      const size = handle && C.size(handle);
      if (!size) { reject(domErr('InvalidStateError', 'The source image could not be decoded.')); return; }
      const bitmap = makeBitmap(handle, size[0], size[1], straight);
      const [x, y, w, h] = crop || [0, 0, ...size];
      const rw = o.resizeWidth === undefined ? 0 : toULong(o.resizeWidth);
      const rh = o.resizeHeight === undefined ? 0 : toULong(o.resizeHeight);
      if (!crop && !flip && !rw && !rh) { resolve(bitmap); return; }
      const cw = Math.abs(w), ch = Math.abs(h);
      const dw = rw || (rh ? Math.ceil(cw * rh / ch) : cw), dh = rh || (rw ? Math.ceil(ch * rw / cw) : ch);
      const off = new OffscreenCanvas(dw, dh), c2 = off.getContext('2d');
      if (o.resizeQuality === 'pixelated') c2.imageSmoothingEnabled = false;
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
      if (s.closed) { reject(domErr('InvalidStateError', "Failed to execute 'createImageBitmap': The source ImageBitmap is closed.")); return; }
      deliver(C.copy(s.handle));
    } else if (source instanceof ImageData) {
      const s = source[KEY];
      deliver(C.bitmapFromPixels(s.width, s.height, new Uint8Array(s.data)));
    } else if (typeof Blob !== 'undefined' && source instanceof Blob) {
      source.arrayBuffer().then(buf => deliver(C.decode(buf)), () => reject(domErr('InvalidStateError', 'The source image could not be decoded.')));
    } else if (source && source.tagName === 'IMG') {
      whenLoaded(source).then(() => deliver(C.bitmapFromElement(source[ID])), reject);
    } else if (source && source.tagName === 'VIDEO') {
      deliver(C.bitmapFromElement(source[ID]));
    } else {
      reject(new TypeError("Failed to execute 'createImageBitmap': The provided value is not of type '(Blob or HTMLCanvasElement or HTMLImageElement or ImageBitmap or ImageData or OffscreenCanvas)'."));
    }
  });
}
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

// --- CanvasRenderingContext2D -----------------------------------------------
class CanvasRenderingContext2D {
  constructor() { throw new TypeError('Illegal constructor'); }
}
const P = CanvasRenderingContext2D.prototype;

defineProps(P, {
  save() { opSave(this[KEY]); },
  restore() { opRestore(this[KEY]); },
  reset() {
    const k = this[KEY];
    if (k.handle) {
      // (After the draws others recorded of this canvas.)
      k.w.u8(13);
      mark(k);
      flushAll();
    }
    resetFields(k);
  },
  scale(x, y) { const k = this[KEY]; const sx = num(x, 1), sy = y === undefined ? sx : num(y, 1); k.m = mul(k.m, [sx, 0, 0, sy, 0, 0]); },
  rotate(angle) { const k = this[KEY]; const r = num(angle); const c = Math.cos(r), s = Math.sin(r); k.m = mul(k.m, [c, s, -s, c, 0, 0]); },
  translate(x, y) { const k = this[KEY]; k.m = mul(k.m, [1, 0, 0, 1, num(x), num(y)]); },
  transform(a, b, c, d, e, f) {
    const k = this[KEY];
    if (arguments.length === 1) { k.m = mul(k.m, matrixFrom([a])); return; }
    k.m = mul(k.m, [num(a, 1), num(b), num(c), num(d, 1), num(e), num(f)]);
  },
  setTransform(...args) { this[KEY].m = matrixFrom(args); },
  resetTransform() { this[KEY].m = [1, 0, 0, 1, 0, 0]; },
  getTransform() { return new G.DOMMatrix(this[KEY].m); },
  createLinearGradient(x0, y0, x1, y1) {
    const v = [x0, y0, x1, y1].map(Number);
    if (!v.every(isFinite)) throw new TypeError("Failed to execute 'createLinearGradient': The provided double value is non-finite.");
    return makeGradient('linear', v);
  },
  createRadialGradient(x0, y0, r0, x1, y1, r1) {
    const v = [x0, y0, r0, x1, y1, r1].map(Number);
    if (!v.every(isFinite)) throw new TypeError("Failed to execute 'createRadialGradient': The provided double value is non-finite.");
    if (v[2] < 0 || v[5] < 0) throw domErr('IndexSizeError', "Failed to execute 'createRadialGradient': The r0 or r1 radius is negative.");
    return makeGradient('radial', v);
  },
  createConicGradient(startAngle, x, y) {
    const v = [startAngle, x, y].map(Number);
    if (!v.every(isFinite)) throw new TypeError("Failed to execute 'createConicGradient': The provided double value is non-finite.");
    return makeGradient('conic', [v[1], v[2], v[0]]);
  },
  createPattern(image, repetition) {
    const rep = repetition === undefined ? '' : String(repetition).toLowerCase();
    const code = rep === '' || rep === 'repeat' ? 0 : rep === 'repeat-x' ? 1 : rep === 'repeat-y' ? 2 : rep === 'no-repeat' ? 3 : -1;
    if (code < 0) throw domErr('SyntaxError', "Failed to execute 'createPattern': The provided value ('" + repetition + "') is not a valid enum value of type CanvasFillRule.");
    if (image instanceof ImageData) throw new TypeError("Failed to execute 'createPattern': The provided value is not of type 'CanvasImageSource'.");
    flushAll();
    const info = sourceInfo(image);
    usable(image, info, 'createPattern');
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
  clearRect(x, y, w, h) { opClearRect(this[KEY], num(x), num(y), num(w), num(h)); },
  fillRect(x, y, w, h) { opFillRect(this[KEY], num(x), num(y), num(w), num(h)); },
  strokeRect(x, y, w, h) { opStrokeRect(this[KEY], num(x), num(y), num(w), num(h)); },
  beginPath() { this[KEY].path = newPath(); },
  closePath() { const p = this[KEY].path; if (p.has) pClose(p); },
  moveTo(x, y) { pMove(this[KEY].path, num(x), num(y)); },
  lineTo(x, y) { pLineTo(this[KEY].path, num(x), num(y)); },
  quadraticCurveTo(cpx, cpy, x, y) { const p = this[KEY].path; pEnsure(p); pQuad(p, num(cpx), num(cpy), num(x), num(y)); },
  bezierCurveTo(c1x, c1y, c2x, c2y, x, y) { const p = this[KEY].path; pEnsure(p); pCubic(p, num(c1x), num(c1y), num(c2x), num(c2y), num(x), num(y)); },
  arc(x, y, r, start, end, ccw) { pathArc(this[KEY].path, num(x), num(y), num(r), num(start), num(end), !!ccw); },
  arcTo(x1, y1, x2, y2, r) { pathArcTo(this[KEY].path, num(x1), num(y1), num(x2), num(y2), num(r)); },
  ellipse(x, y, rx, ry, rot, start, end, ccw) { pathEllipse(this[KEY].path, num(x), num(y), num(rx), num(ry), num(rot), num(start), num(end), !!ccw); },
  rect(x, y, w, h) { pathRect(this[KEY].path, num(x), num(y), num(w), num(h)); },
  roundRect(x, y, w, h, radii) { pathRoundRect(this[KEY].path, num(x), num(y), num(w), num(h), radii); },
  fill(...args) { const { path, rule } = pathArgs(this[KEY], args); opFill(this[KEY], path, rule); },
  stroke(...args) { const path = pathArg(this[KEY], args); opStroke(this[KEY], path, 0); },
  clip(...args) { const { path, rule } = pathArgs(this[KEY], args); opClip(this[KEY], path, rule); },
  isPointInPath(...args) { return this[HIT](args, false); },
  isPointInStroke(...args) { return this[HIT](args, true); },
  fillText(text, x, y, maxWidth) { opText(this[KEY], text, num(x), num(y), false, maxWidth); },
  strokeText(text, x, y, maxWidth) { opText(this[KEY], text, num(x), num(y), true, maxWidth); },
  measureText(text) {
    const k = this[KEY];
    if (/[^\0-\x7f]/.test(text)) useFont(k, String(text));
    const m = C.measure(k.font, String(text), dirCode(k), alignCode(k.align));
    const t = Object.create(TextMetrics.prototype);
    Object.defineProperty(t, KEY, { value: m, configurable: true });
    return t;
  },
  drawImage(...args) { recordDrawImage(this[KEY], args); },
  createImageData(...args) {
    if (args[0] instanceof ImageData) {
      const s = args[0][KEY];
      return makeImageData(s.width, s.height, new Uint8ClampedArray(s.width * s.height * 4));
    }
    const w = toULong(args[0]), h = toULong(args[1]);
    if (!w || !h) throw domErr('IndexSizeError', "Failed to execute 'createImageData': The source width is 0.");
    return makeImageData(w, h, new Uint8ClampedArray(w * h * 4));
  },
  getImageData(x, y, w, h) {
    const k = this[KEY];
    const sx = toLong(x), sy = toLong(y), sw = toLong(w), sh = toLong(h);
    flushAll();
    const img = k.handle ? C.imageData(k.handle) : null;
    if (img === false) throw securityError('getImageData', k.canvas instanceof OffscreenCanvas ? 'OffscreenCanvasRenderingContext2D' : 'CanvasRenderingContext2D', 'The canvas has been tainted by cross-origin data.');
    if (!sw || !sh) throw domErr('IndexSizeError', "Failed to execute 'getImageData': The source width is 0.");
    if (sw < 0 || sh < 0) throw domErr('IndexSizeError', "Failed to execute 'getImageData': The source width is negative.");
    const out = new Uint8ClampedArray(sw * sh * 4);
    if (img) {
      const data = new Uint8Array(img.data);
      const cw = img.width, ch = img.height;
      const ix = Math.max(0, sx), iy = Math.max(0, sy);
      const ix2 = Math.min(cw, sx + sw), iy2 = Math.min(ch, sy + sh);
      if (ix2 > ix && iy2 > iy) {
        const row = sw * 4;
        for (let rowY = iy; rowY < iy2; rowY++) {
          const src = (rowY * cw + ix) * 4;
          const dst = (rowY - sy) * row + (ix - sx) * 4;
          out.set(data.subarray(src, src + (ix2 - ix) * 4), dst);
        }
      }
    }
    return makeImageData(sw, sh, out);
  },
  putImageData(imageData, dx, dy, dirtyX, dirtyY, dirtyW, dirtyH) {
    if (!(imageData instanceof ImageData)) throw new TypeError("Failed to execute 'putImageData' on 'CanvasRenderingContext2D': parameter 1 is not of type 'ImageData'.");
    const k = this[KEY];
    if (!k.handle) return;
    const s = imageData[KEY];
    let ox = 0, oy = 0, ow = s.width, oh = s.height;
    if (arguments.length >= 7) {
      ox = toLong(dirtyX); oy = toLong(dirtyY); ow = toLong(dirtyW); oh = toLong(dirtyH);
    }
    if (!ow || !oh) return;
    if (ow < 0 || oh < 0) throw domErr('IndexSizeError', "Failed to execute 'putImageData': The source width is negative.");
    const x0 = Math.max(0, ox), y0 = Math.max(0, oy);
    const x1 = Math.min(s.width, ox + ow), y1 = Math.min(s.height, oy + oh);
    if (x1 <= x0 || y1 <= y0) return;
    const w = x1 - x0, h = y1 - y0;
    let bytes;
    if (w === s.width && h === s.height) bytes = s.data;
    else {
      bytes = new Uint8ClampedArray(w * h * 4);
      const srcRow = s.width * 4, dstRow = w * 4;
      for (let row = 0; row < h; row++) {
        bytes.set(s.data.subarray((y0 + row) * srcRow + x0 * 4, (y0 + row) * srcRow + (x0 + w) * 4), row * dstRow);
      }
    }
    const destX = toLong(dx) + (x0 - ox), destY = toLong(dy) + (y0 - oy);
    flushAll();
    C.putImageData(k.handle, destX, destY, w, h, new Uint8Array(bytes));
  },
  getLineDash() { return this[KEY].dash.slice(); },
  setLineDash(segments) {
    const k = this[KEY];
    const vals = Array.from(segments || []).map(Number);
    if (vals.some(v => !isFinite(v) || v < 0)) throw domErr('TypeError', "Failed to execute 'setLineDash': The provided sequence contains a negative or non-finite value.");
    const dash = vals.slice();
    if (dash.length % 2) dash.push(...dash.slice());
    k.dash = dash;
  },
  getContextAttributes() {
    const k = this[KEY];
    return { alpha: k.alpha, desynchronized: false, colorSpace: 'srgb', willReadFrequently: !!k.readFreq };
  },
  isContextLost() { return false; },
});

const HIT = Symbol('canvasHit');
P[HIT] = function (args, stroke) {
  const k = this[KEY];
  let path = null, rule = 0;
  const nums = [];
  for (const a of args) {
    if (a instanceof Path2D) path = a;
    else if (typeof a === 'string') { const r = a.toLowerCase(); if (r === 'evenodd') rule = 1; }
    else nums.push(+a);
  }
  if (nums.length < 2) throw new TypeError("Failed to execute 'isPointInPath' on 'CanvasRenderingContext2D': 2 arguments required.");
  const w = new Writer();
  w.u8(stroke ? 1 : 0);
  w.u8(rule);
  w.f32(nums[0]);
  w.f32(nums[1]);
  for (const v of k.m) w.f32(v);
  w.f32(k.lineWidth);
  w.f32(k.miterLimit);
  w.f32(k.dashOffset);
  w.u8(k.lineCap === 'round' ? 1 : k.lineCap === 'square' ? 2 : 0);
  w.u8(k.lineJoin === 'round' ? 1 : k.lineJoin === 'bevel' ? 2 : 0);
  w.u32(k.dash.length);
  for (const d of k.dash) w.f32(d);
  return C.hit(pathBytes(path ? path[KEY] : k.path), w.bytes());
};
function pathArg(k, args) {
  for (const a of args) if (a instanceof Path2D) return a[KEY];
  return k.path;
}
function pathArgs(k, args) {
  let path = null, rule = 0;
  for (const a of args) {
    if (a instanceof Path2D) path = a;
    else if (typeof a === 'string' && a.toLowerCase() === 'evenodd') rule = 1;
  }
  return { path: path ? path[KEY] : k.path, rule };
}

// Closed bitmaps and canvases without pixels cannot be drawn.
function usable(source, info, method) {
  const why = source instanceof ImageBitmap ? !info && 'The image source is detached.'
    : info && info.kind === 1 && !(info.w > 0 && info.h > 0) && `The image argument is a canvas element with a width or height of 0.`;
  if (why) throw domErr('InvalidStateError', `Failed to execute '${method}' on 'CanvasRenderingContext2D': ${why}`);
}

function recordDrawImage(k, args) {
  // (Recorded draws take their sources as they are now.)
  flushAll();
  const info = sourceInfo(args[0]);
  usable(args[0], info, 'drawImage');
  if (!info) throw new TypeError("Failed to execute 'drawImage' on 'CanvasRenderingContext2D': The provided value is not of type '(Blob or HTMLCanvasElement or HTMLImageElement or ImageBitmap or ImageData or OffscreenCanvas)'.");
  if (!(info.w > 0) || !(info.h > 0)) return;
  // (Arguments that are not finite draw nothing.)
  for (let i = 1; i < args.length; i++) if (!isFinite(+args[i])) return;
  let sx = 0, sy = 0, sw = info.w, sh = info.h, dx, dy, dw, dh;
  if (args.length === 3) { dx = num(args[1]); dy = num(args[2]); dw = sw; dh = sh; }
  else if (args.length === 5) { dx = num(args[1]); dy = num(args[2]); dw = num(args[3]); dh = num(args[4]); }
  else if (args.length === 9) {
    sx = num(args[1]); sy = num(args[2]); sw = num(args[3]); sh = num(args[4]);
    dx = num(args[5]); dy = num(args[6]); dw = num(args[7]); dh = num(args[8]);
  } else throw new TypeError("Failed to execute 'drawImage' on 'CanvasRenderingContext2D': Valid arities are: [3, 5, 9], but " + args.length + ' arguments provided.');
  if (!sw || !sh || !dw || !dh) return;
  if (!k.handle || !info.id) return;
  if (info.scaleX !== undefined) { sx *= info.scaleX; sw *= info.scaleX; sy *= info.scaleY; sh *= info.scaleY; }
  const w = k.w;
  w.u8(9); writeM(w, k);
  w.u8(info.kind); w.u32(info.id);
  for (const v of [sx, sy, sw, sh, dx, dy, dw, dh]) w.f32(v);
  w.u8(k.smoothing ? 1 : 0);
  writeCommon(w, k);
  mark(k);
}

getters(P, {
  canvas() { return this[KEY].canvas; },
  fillStyle: [function () { const k = this[KEY]; return k.fillO || k.fill; }, function (v) {
    const k = this[KEY];
    if (v instanceof CanvasGradient || v instanceof CanvasPattern) { k.fillO = v; if (v[KEY].clean === false) C.taint(k.handle); return; }
    const c = parseColor(v);
    if (c) { k.fillO = null; k.fillC = c; k.fill = cssColor(c); }
  }],
  strokeStyle: [function () { const k = this[KEY]; return k.strokeO || k.stroke; }, function (v) {
    const k = this[KEY];
    if (v instanceof CanvasGradient || v instanceof CanvasPattern) { k.strokeO = v; if (v[KEY].clean === false) C.taint(k.handle); return; }
    const c = parseColor(v);
    if (c) { k.strokeO = null; k.strokeC = c; k.stroke = cssColor(c); }
  }],
  lineWidth: [function () { return this[KEY].lineWidth; }, function (v) { v = +v; if (isFinite(v) && v > 0) this[KEY].lineWidth = v; }],
  lineCap: [function () { return this[KEY].lineCap; }, function (v) { const s = String(v).toLowerCase(); if (s === 'butt' || s === 'round' || s === 'square') this[KEY].lineCap = s; }],
  lineJoin: [function () { return this[KEY].lineJoin; }, function (v) { const s = String(v).toLowerCase(); if (s === 'round' || s === 'bevel' || s === 'miter') this[KEY].lineJoin = s; }],
  miterLimit: [function () { return this[KEY].miterLimit; }, function (v) { v = +v; if (isFinite(v) && v > 0) this[KEY].miterLimit = v; }],
  lineDashOffset: [function () { return this[KEY].dashOffset; }, function (v) { v = +v; if (isFinite(v)) this[KEY].dashOffset = v; }],
  globalAlpha: [function () { return this[KEY].alpha; }, function (v) { v = +v; if (isFinite(v) && v >= 0 && v <= 1) this[KEY].alpha = v; }],
  globalCompositeOperation: [function () { return this[KEY].composite; }, function (v) { const s = String(v).toLowerCase(); if (COMPS.indexOf(s) >= 0) this[KEY].composite = s; }],
  shadowBlur: [function () { return this[KEY].shadowBlur; }, function (v) { v = +v; if (isFinite(v) && v >= 0) this[KEY].shadowBlur = v; }],
  shadowColor: [function () { return this[KEY].shadowColor; }, function (v) {
    const c = parseColor(v);
    if (c) { this[KEY].shadowC = c; this[KEY].shadowColor = cssColor(c); }
  }],
  shadowOffsetX: [function () { return this[KEY].shadowX; }, function (v) { v = +v; if (isFinite(v)) this[KEY].shadowX = v; }],
  shadowOffsetY: [function () { return this[KEY].shadowY; }, function (v) { v = +v; if (isFinite(v)) this[KEY].shadowY = v; }],
  font: [function () { return this[KEY].font; }, function (v) {
    const f = parseFont(v);
    if (f) { this[KEY].fontSpec = f; this[KEY].font = fontString(f); useFont(this[KEY], ' '); }
  }],
  textAlign: [function () { return this[KEY].align; }, function (v) { const s = String(v).toLowerCase(); if (s === 'start' || s === 'end' || s === 'left' || s === 'right' || s === 'center') this[KEY].align = s; }],
  textBaseline: [function () { return this[KEY].baseline; }, function (v) { const s = String(v).toLowerCase(); if (s === 'top' || s === 'hanging' || s === 'middle' || s === 'alphabetic' || s === 'ideographic' || s === 'bottom') this[KEY].baseline = s; }],
  direction: [function () { return this[KEY].direction; }, function (v) { const s = String(v).toLowerCase(); if (s === 'ltr' || s === 'rtl' || s === 'inherit') this[KEY].direction = s; }],
  imageSmoothingEnabled: [function () { return this[KEY].smoothing; }, function (v) { this[KEY].smoothing = !!v; }],
  imageSmoothingQuality: [function () { return this[KEY].quality; }, function (v) { const s = String(v).toLowerCase(); if (s === 'low' || s === 'medium' || s === 'high') this[KEY].quality = s; }],
  filter: [function () { return 'none'; }, function (v) { if (String(v).toLowerCase() !== 'none') { /* only 'none' is supported */ } }],
});

// --- Path2D -------------------------------------------------------------------
class Path2D {
  constructor(arg) {
    Object.defineProperty(this, KEY, { value: newPath(), configurable: true });
    if (arg !== undefined) {
      if (typeof arg === 'string') parseSvgPath(this[KEY], arg);
      else if (arg instanceof Path2D) {
        const src = arg[KEY];
        transformPath(this[KEY], src, null);
      } else throw new TypeError("Failed to construct 'Path2D': The provided value is not of type '(DOMString or Path2D)'.");
    }
  }
  moveTo(x, y) { pMove(this[KEY], num(x), num(y)); }
  lineTo(x, y) { pLineTo(this[KEY], num(x), num(y)); }
  quadraticCurveTo(cpx, cpy, x, y) { const p = this[KEY]; pEnsure(p); pQuad(p, num(cpx), num(cpy), num(x), num(y)); }
  bezierCurveTo(c1x, c1y, c2x, c2y, x, y) { const p = this[KEY]; pEnsure(p); pCubic(p, num(c1x), num(c1y), num(c2x), num(c2y), num(x), num(y)); }
  arc(x, y, r, start, end, ccw) { pathArc(this[KEY], num(x), num(y), num(r), num(start), num(end), !!ccw); }
  arcTo(x1, y1, x2, y2, r) { pathArcTo(this[KEY], num(x1), num(y1), num(x2), num(y2), num(r)); }
  ellipse(x, y, rx, ry, rot, start, end, ccw) { pathEllipse(this[KEY], num(x), num(y), num(rx), num(ry), num(rot), num(start), num(end), !!ccw); }
  rect(x, y, w, h) { pathRect(this[KEY], num(x), num(y), num(w), num(h)); }
  roundRect(x, y, w, h, radii) { pathRoundRect(this[KEY], num(x), num(y), num(w), num(h), radii); }
  closePath() { const p = this[KEY]; if (p.has) pClose(p); }
  addPath(path, transform) {
    if (!(path instanceof Path2D)) throw new TypeError("Failed to execute 'addPath' on 'Path2D': parameter 1 is not of type 'Path2D'.");
    transformPath(this[KEY], path[KEY], transform === undefined ? null : matrixFrom([transform]));
  }
}

// --- element hooks ------------------------------------------------------------
I.canvasOwned = (el, name) => {
  if (TRANSFERRED.has(el)) throw domErr('InvalidStateError', `Failed to set the '${name}' property on 'HTMLCanvasElement': Cannot resize canvas after call to transferControlToOffscreen().`);
};
I.canvasResized = function (el) {
  if (TRANSFERRED.has(el)) return;
  const k = STATES.get(el);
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
I.canvasContext = function (el, type, opts) {
  if (TRANSFERRED.has(el)) throw domErr('InvalidStateError', "Failed to execute 'getContext' on 'HTMLCanvasElement': Cannot get context from a canvas that has had its control transferred to offscreen.");
  const t = type == null ? '' : String(type).toLowerCase();
  if (t !== '2d') {
    I.loadChunk('webgl');
    return I.webglContext(el, type, opts);
  }
  if (I.hasGlContext && I.hasGlContext(el)) return null;
  const existing = STATES.get(el);
  if (existing) return existing.ctx;
  const alpha = opts && opts.alpha === false ? false : true;
  const w = attrDim(el, 'width', 300), h = attrDim(el, 'height', 150);
  const handle = C.element(nid(el), w >>> 0, h >>> 0, alpha) || 0;
  const k = makeState(el, handle, handle ? w : 0, handle ? h : 0, alpha);
  k.readFreq = !!(opts && opts.willReadFrequently);
  STATES.set(el, k);
  return makeCtx(k);
};
// `HTMLCanvasElement.transferControlToOffscreen()`: the element keeps a
// placeholder bitmap (created here, so the page maps it and paints its
// snapshots) and an `OffscreenCanvas` bound to that same surface takes over.
I.canvasTransferControl = function (el) {
  if (TRANSFERRED.has(el)) throw domErr('InvalidStateError', "Failed to execute 'transferControlToOffscreen' on 'HTMLCanvasElement': Cannot transfer control from a canvas that has already had its control transferred.");
  if (STATES.has(el) || (I.hasGlContext && I.hasGlContext(el))) throw domErr('InvalidStateError', "Failed to execute 'transferControlToOffscreen' on 'HTMLCanvasElement': Cannot transfer control from a canvas that has a rendering context.");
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
const isPng = type => type === undefined || type === null || type === '' || String(type).toLowerCase() === 'image/png';
// The canvas element's PNG bytes, `null` when it has no bitmap (or another
// `type` is asked for: PNG is the only encoder).
function elementPng(el, method, type) {
  const k = STATES.get(el);
  let handle, temp = false;
  if (k) { flushAll(); handle = ensureElement(k); }
  else if (isGl(el)) handle = I.glFrame(el);
  else {
    const w = attrDim(el, 'width', 300), h = attrDim(el, 'height', 150);
    handle = C.create(w >>> 0, h >>> 0, true) || 0;
    temp = true;
  }
  const bytes = !handle ? null : isPng(type) ? C.png(handle) : C.clean(handle) && null;
  if (temp && handle) C.release(handle);
  if (bytes === false) throw securityError(method, 'HTMLCanvasElement', 'Tainted canvases may not be exported.');
  return bytes;
}
I.canvasToDataURL = function (el, type, quality) {
  const bytes = elementPng(el, 'toDataURL', type);
  return bytes ? 'data:image/png;base64,' + N.btoa(latin1(new Uint8Array(bytes))) : 'data:,';
};
I.canvasToBlob = function (el, callback, type, quality) {
  if (typeof callback !== 'function') throw new TypeError("Failed to execute 'toBlob' on 'HTMLCanvasElement': The callback provided as parameter 1 is not a function.");
  const bytes = elementPng(el, 'toBlob', type);
  const blob = bytes ? new Blob([bytes], { type: 'image/png' }) : null;
  setTimeout(() => callback(blob), 0);
};
function latin1(u8) {
  let s = '';
  for (let i = 0; i < u8.length; i += 8192) s += String.fromCharCode.apply(null, u8.subarray(i, i + 8192));
  return s;
}

// Attribute changes reset the bitmap and the context state (HTML §4.12.5.1).
const CP = G.HTMLCanvasElement && G.HTMLCanvasElement.prototype;
if (CP) {
  for (const name of ['setAttribute', 'removeAttribute']) {
    const base = I.Element.prototype[name];
    defineProps(CP, {
      [name]: function (...args) {
        const r = base.apply(this, args);
        const a = args[0] == null ? '' : String(args[0]).toLowerCase();
        if (a === 'width' || a === 'height') I.canvasResized(this);
        return r;
      },
    });
  }
}

function createImageBitmap(source, ...rest) {
  if (rest.length >= 4) return makeImageBitmapFrom(source, rest.slice(0, 4).map(toLong), rest[4]);
  return makeImageBitmapFrom(source, null, rest[0]);
}

I.canvasHas2D = el => STATES.has(el);
I.canvasSourceInfo = sourceInfo;
I.canvasFlush = flushAll;

I.loadChunk('util');
I.fixLengths(CanvasRenderingContext2D.prototype, 'createImageData:1 drawImage:3 isPointInPath:2 isPointInStroke:2 fillText:3 strokeText:3 roundRect:4 arc:5 ellipse:7 putImageData:3');
({ CanvasRenderingContext2D, CanvasGradient, CanvasPattern, ImageData, TextMetrics, Path2D, ImageBitmap, OffscreenCanvas, createImageBitmap });
}
