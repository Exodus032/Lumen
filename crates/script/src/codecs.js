//# chunk codecs
'use strict';
{
// WebCodecs: frames, sound, chunks, the four codecs and `ImageDecoder`, for
// documents and workers (natives: `codecs.rs`). Errors and the order of
// events are Chromium's.
const { I, N } = this;
const G = globalThis;
const { KEY, Event, EventTarget, dispatch, domErr, getHandler, setHandler, getters } = I;
const Q = I.Q || (I.Q = N.codecs());
const { later } = I;
const secure = G.isSecureContext;
const isObject = v => (typeof v === 'object' && v !== null) || typeof v === 'function';
const execute = (m, iface) => `Failed to execute '${m}' on '${iface}': `;
const construct = iface => `Failed to construct '${iface}': `;
const illegal = () => { throw new TypeError('Illegal constructor'); };
// --- dictionaries ---------------------------------------------------------------
// Members of `o`, a value for `dictionary`; `what` begins their errors.
class Reader {
  constructor(o, dictionary, what) {
    if (o === undefined || o === null) o = {};
    else if (!isObject(o)) throw new TypeError(`${what}The provided value is not of type '${dictionary}'.`);
    this.o = o; this.what = what; this.dictionary = dictionary;
  }
  at(name) { return `${this.what}Failed to read the '${name}' property from '${this.dictionary}': `; }
  any(name, need) {
    const v = this.o[name];
    if (v === undefined && need) throw new TypeError(this.at(name) + 'Required member is undefined.');
    return v;
  }
  text(name, need) { const v = this.any(name, need); return v === undefined ? undefined : `${v}`; }
  flag(name) { const v = this.any(name); return v === undefined ? undefined : !!v; }
  one(name, values, type, need) {
    const v = this.text(name, need);
    if (v !== undefined && !values.includes(v)) throw new TypeError(`${this.at(name)}The provided value '${v}' is not a valid enum value of type ${type}.`);
    return v;
  }
  // `[EnforceRange]`
  whole(name, type, need) {
    let v = this.any(name, need);
    if (v === undefined) return undefined;
    v = Number(v);
    const bad = v !== v ? 'not' : v === Infinity || v === -Infinity ? 'infinite and not' : null;
    if (bad) throw new TypeError(`${this.at(name)}Value is ${bad} of type '${type}'.`);
    v = Math.trunc(v) + 0;
    const [low, high] = type === 'unsigned long' ? [0, 0xffffffff] : type === 'unsigned long long' ? [0, Number.MAX_SAFE_INTEGER] : [Number.MIN_SAFE_INTEGER, Number.MAX_SAFE_INTEGER];
    if (v < low || v > high) throw new TypeError(`${this.at(name)}Value is outside the '${type}' value range.`);
    return v;
  }
  number(name, need) {
    let v = this.any(name, need);
    if (v === undefined) return undefined;
    v = Number(v);
    if (v - v !== 0) throw new TypeError(this.at(name) + 'The provided double value is non-finite.');
    return v;
  }
  // The bytes of a buffer source, copied.
  bytes(name, need) {
    const v = this.any(name, need);
    if (v === undefined) return undefined;
    const view = viewOf(v);
    if (!view) throw new TypeError(`${this.at(name)}The provided value is not of type '([AllowShared] ArrayBuffer or [AllowShared] ArrayBufferView)'.`);
    return view;
  }
}
const isBuffer = v => v instanceof ArrayBuffer || (typeof SharedArrayBuffer !== 'undefined' && v instanceof SharedArrayBuffer) || Object.prototype.toString.call(v) === '[object ArrayBuffer]';
const viewOf = v => !isObject(v) ? null : ArrayBuffer.isView(v) ? new Uint8Array(v.buffer, v.byteOffset, v.byteLength) : isBuffer(v) ? new Uint8Array(v) : null;
const copyOf = view => view.slice().buffer;
// The `transfer` member: its buffers are taken away once all is checked.
const transfers = (r, what) => {
  const list = r.any('transfer');
  if (list === undefined) return () => {};
  const buffers = [...list];
  if (new Set(buffers).size !== buffers.length) throw domErr('DataCloneError', what + 'Cannot transfer the same ArrayBuffer more than once.');
  for (const b of buffers) if (!isBuffer(b)) throw new TypeError(`${r.at('transfer')}Failed to convert value to 'ArrayBuffer'.`);
  return () => { for (const b of buffers) b.transfer(); };
};
// --- colours ----------------------------------------------------------------------
const PRIMARIES = { bt709: 1, bt470bg: 5, smpte170m: 6, bt2020: 9, smpte432: 12 };
const TRANSFER = { bt709: 1, smpte170m: 6, 'iec61966-2-1': 13, linear: 8, pq: 16, hlg: 18 };
const MATRIX = { rgb: 0, bt709: 1, bt470bg: 5, smpte170m: 6, 'bt2020-ncl': 9 };
const nameIn = (table, code) => Object.keys(table).find(k => table[k] === code) ?? null;
class VideoColorSpace {
  constructor(init = undefined) {
    const r = new Reader(init, 'VideoColorSpaceInit', construct('VideoColorSpace'));
    const o = r.o, pick = (name, values, type) => o[name] === undefined || o[name] === null ? null : r.one(name, Object.keys(values), type);
    const fullRange = o.fullRange === undefined || o.fullRange === null ? null : !!o.fullRange;
    this[KEY] = {
      fullRange, matrix: pick('matrix', MATRIX, 'VideoMatrixCoefficients'),
      primaries: pick('primaries', PRIMARIES, 'VideoColorPrimaries'), transfer: pick('transfer', TRANSFER, 'VideoTransferCharacteristics'),
    };
  }
  toJSON() { return { ...this[KEY] }; }
}
getters(VideoColorSpace.prototype, Object.fromEntries(['primaries', 'transfer', 'matrix', 'fullRange'].map(k => [k, function () { return this[KEY][k]; }])));
const spaceOf = k => { const s = Object.create(VideoColorSpace.prototype); s[KEY] = k; return s; };
const NO_SPACE = { fullRange: null, matrix: null, primaries: null, transfer: null };
const SRGB = { fullRange: true, matrix: 'rgb', primaries: 'bt709', transfer: 'iec61966-2-1' };
const REC709 = { fullRange: false, matrix: 'bt709', primaries: 'bt709', transfer: 'bt709' };
const codesOf = s => [PRIMARIES[s.primaries] ?? -1, TRANSFER[s.transfer] ?? -1, MATRIX[s.matrix] ?? -1, s.fullRange === null ? -1 : +s.fullRange];
const fromCodes = ([p, t, m, f]) => ({
  fullRange: f < 0 ? null : f !== 0, matrix: nameIn(MATRIX, m), primaries: nameIn(PRIMARIES, p),
  // (Those of BT.2020 are the curve of BT.709.)
  transfer: nameIn(TRANSFER, t === 14 || t === 15 ? 1 : t),
});
// --- pixel formats ------------------------------------------------------------------
const FORMATS = ['I420', 'I420P10', 'I420P12', 'I420A', 'I420AP10', 'I420AP12', 'I422', 'I422P10', 'I422P12', 'I422A', 'I422AP10', 'I422AP12', 'I444', 'I444P10', 'I444P12', 'I444A',
  'I444AP10', 'I444AP12', 'NV12', 'RGBA', 'RGBX', 'BGRA', 'BGRX'];
const RGB = ['RGBA', 'RGBX', 'BGRA', 'BGRX'];
// `[shift across, shift down, bytes per sample]` of each plane.
const planesOf = format => {
  if (RGB.includes(format)) return [[0, 0, 4]];
  if (format === 'NV12') return [[0, 0, 1], [1, 1, 2]];
  const b = format.includes('P') ? 2 : 1, s = [+(format[3] !== '4'), +(format[3] === '0'), b];
  return format[4] === 'A' ? [[0, 0, b], s, s, [0, 0, b]] : [[0, 0, b], s, s];
};
const rowsOf = ([across, down, bytes], w, h) => [Math.ceil(w / (1 << across)) * bytes, Math.ceil(h / (1 << down))];
// A `DOMRectInit` that has to lie in the coded picture: `[x, y, w, h]`.
const readRect = (init, name, dictionary, format, cw, ch, what) => {
  const r = new Reader(init, 'DOMRectInit', what), v = {};
  for (const k of ['height', 'width', 'x', 'y']) { const n = r.any(k); v[k] = n === undefined ? 0 : Number(n); }
  const bad = why => { throw new TypeError(`${what}Invalid ${name}. ${why}`); };
  for (const k of ['x', 'y', 'width', 'height']) {
    if (v[k] - v[k] !== 0) bad(`${k} must be finite.`);
    if (v[k] < 0) bad(`${k} cannot be negative.`);
  }
  const [x, y, w, h] = [v.x, v.y, v.width, v.height].map(Math.trunc);
  if (!w) bad('width must be nonzero.');
  if (!h) bad('height must be nonzero.');
  if (x + w > cw) bad(`right ${x + w} exceeds codedWidth ${cw}.`);
  if (y + h > ch) bad(`bottom ${y + h} exceeds codedHeight ${ch}.`);
  planesOf(format).forEach(([across, down], i) => {
    if (x % (1 << across)) bad(`x is not sample-aligned in plane ${i}.`);
    if (y % (1 << down)) bad(`y is not sample-aligned in plane ${i}.`);
  });
  return [x, y, w, h];
};
// `[{ offset, stride }]` for a picture part and the bytes it needs, from
// `layout` or packed.
const readLayout = (layout, format, w, h, what) => {
  const planes = planesOf(format), out = [];
  if (layout === undefined) {
    let offset = 0;
    for (const p of planes) { const [stride, rows] = rowsOf(p, w, h); out.push({ offset, stride }); offset += stride * rows; }
    return [out, offset];
  }
  const given = Array.from(layout, l => { const r = new Reader(l, 'PlaneLayout', what); return { offset: r.whole('offset', 'unsigned long', true), stride: r.whole('stride', 'unsigned long', true) }; });
  if (given.length !== planes.length) throw new TypeError(`${what}Invalid layout. Expected ${planes.length} planes, found ${given.length}.`);
  const ends = [];
  let size = 0;
  planes.forEach((p, i) => {
    const { offset, stride } = given[i], [row, rows] = rowsOf(p, w, h);
    if (stride < row) throw new TypeError(`${what}Invalid layout. Expected plane ${i} to have stride at least ${row}, found ${stride}.`);
    const end = offset + stride * rows;
    if (end > 0xffffffff) throw new TypeError(`${what}Invalid layout. Plane ${i} with stride ${stride} is too large.`);
    ends.forEach(([from, to], j) => { if (offset < to && from < end) throw new TypeError(`${what}Invalid layout. Plane ${i} overlaps with plane ${j}.`); });
    ends.push([offset, end]);
    size = Math.max(size, end);
  });
  return [given, size];
};
// --- VideoFrame ------------------------------------------------------------------------
const rects = [];
const rectOf = ([x, y, w, h]) => { if (!rects.length) rects.push(I.ours.DOMRectReadOnly); return new rects[0](x, y, w, h); };
const SOURCES = "The provided value is not of type '(CSSImageValue or HTMLCanvasElement or HTMLImageElement or HTMLVideoElement or ImageBitmap or OffscreenCanvas or SVGImageElement or VideoFrame)'.";
const turnOf = degrees => ((Math.round(degrees / 90) % 4) + 4) % 4 * 90;
const canvas = () => { if (!I.canvasSourceInfo) I.loadChunk('canvas'); return I.CV; };
// The members every kind of frame takes from its init: `k` has the values of
// the source.
const refine = (k, r, what) => {
  const { o } = r;
  const alpha = r.one('alpha', ['keep', 'discard'], 'AlphaOption');
  const duration = r.whole('duration', 'unsigned long long'), timestamp = r.whole('timestamp', 'long long');
  const dw = r.whole('displayWidth', 'unsigned long'), dh = r.whole('displayHeight', 'unsigned long');
  if (duration !== undefined) k.duration = duration;
  if (timestamp !== undefined) k.timestamp = timestamp;
  const before = k.visible;
  if (o.visibleRect !== undefined) k.visible = readRect(o.visibleRect, 'visibleRect', 'VideoFrameInit', k.format, k.cw, k.ch, what);
  const turn = turnOf(r.number('rotation') ?? 0), flip = r.flag('flip') ?? false;
  // (A turn of a mirrored picture goes the other way round.)
  k.rotation = ((k.flip ? k.rotation - turn : k.rotation + turn) + 360) % 360;
  k.flip = k.flip !== flip;
  if ((dw === undefined) !== (dh === undefined)) throw new TypeError(`${what}${dw === undefined ? 'displayHeight specified without displayWidth' : 'displayWidth specified without displayHeight'}.`);
  if (dw !== undefined) {
    if (!dw) throw new TypeError(what + 'displayWidth must be nonzero.');
    if (!dh) throw new TypeError(what + 'displayHeight must be nonzero.');
    k.dw = dw; k.dh = dh;
  } else {
    // Its pixels keep their shape.
    let [w, h] = [k.visible[2] * k.dw / before[2], k.visible[3] * k.dh / before[3]];
    if (turn % 180) [w, h] = [h, w];
    k.dw = Math.max(1, Math.round(w)); k.dh = Math.max(1, Math.round(h));
  }
  if (alpha === 'discard') k.discard = true;
  return k;
};
const plainState = (held, format, cw, ch, space) => ({
  held, format, cw, ch, visible: [0, 0, cw, ch], dw: cw, dh: ch, timestamp: 0, duration: null, space, rotation: 0, flip: false, closed: false, bitmap: 0,
});
const DISCARDED = { RGBA: 'RGBX', BGRA: 'BGRX' };
// The pixels of a drawable: `[held, format]`.
const picture = (source, what) => {
  const C = canvas();
  const tag = source.tagName, video = tag === 'VIDEO', image = tag === 'IMG';
  let handle, mine = false, bgra = false;
  if (video || image) {
    if (image && !(source.complete && source.naturalWidth)) throw domErr('InvalidStateError', what + 'Invalid source state');
    if (video && source.readyState < 2) throw domErr('InvalidStateError', what + 'Invalid source state');
    handle = C.bitmapFromElement(source[I.ID]);
    mine = true;
    bgra = image;
  } else {
    I.canvasFlush();
    const info = I.canvasSourceInfo(source);
    if (!info) throw domErr('InvalidStateError', what + 'The image source is detached');
    if (!(info.w && info.h)) throw domErr('InvalidStateError', what + 'The image argument is a canvas element with a width or height of 0.');
    handle = info.id;
    bgra = !(source instanceof I.ImageBitmap) && !I.canvasAlpha(source);
  }
  if (!handle) throw domErr('InvalidStateError', what + 'Invalid source state');
  const held = Q.framePixels(handle, bgra, true);
  if (mine) C.release(handle);
  if (held === false) throw domErr('SecurityError', what + "VideoFrames can't be created from tainted sources.");
  if (!held) throw domErr('InvalidStateError', what + 'Invalid source state');
  return held;
};
const isDrawable = v => (I.ImageBitmap && v instanceof I.ImageBitmap) || (I.ours.OffscreenCanvas && v instanceof I.ours.OffscreenCanvas) || v[I.ID] !== undefined && ['CANVAS', 'IMG', 'VIDEO'].includes(v.tagName);
class VideoFrame {
  constructor(source, init = undefined) {
    const what = construct('VideoFrame');
    if (!isObject(source)) throw new TypeError(what + 'Overload resolution failed.');
    const view = viewOf(source);
    if (view) {
      if (init === undefined) throw new TypeError(what + SOURCES);
      this[KEY] = fromBuffer(view, new Reader(init, 'VideoFrameBufferInit', what), what);
      return;
    }
    const r = new Reader(init, 'VideoFrameInit', what);
    let k;
    if (source instanceof VideoFrame) {
      const s = source[KEY];
      if (s.closed) throw domErr('InvalidStateError', what + 'The VideoFrame has been closed');
      k = { ...s, bitmap: 0, codedRect: undefined, visibleRect: undefined, colorSpace: undefined };
    } else {
      if (!isDrawable(source)) throw new TypeError(what + SOURCES);
      const video = source.tagName === 'VIDEO';
      if (!video && r.any('timestamp') === undefined) throw new TypeError(what + 'VideoFrameInit must provide timestamp');
      const held = picture(source, what), [format, w, h] = Q.frameInfo(held);
      k = plainState(held, format, w, h, SRGB);
      if (video) k.timestamp = Math.round(source.currentTime * 1e6);
    }
    refine(k, r, what);
    if (k.discard) { k.format = DISCARDED[k.format] || k.format.replace('A', ''); }
    this[KEY] = k;
  }
  get format() { const k = this[KEY]; return k.closed ? null : k.format; }
  get timestamp() { return this[KEY].timestamp; }
  get duration() { const k = this[KEY]; return k.closed ? null : k.duration; }
  get codedWidth() { const k = this[KEY]; return k.closed ? 0 : k.cw; }
  get codedHeight() { const k = this[KEY]; return k.closed ? 0 : k.ch; }
  get codedRect() { const k = this[KEY]; return k.closed ? null : k.codedRect ??= rectOf([0, 0, k.cw, k.ch]); }
  get visibleRect() { const k = this[KEY]; return k.closed ? null : k.visibleRect ??= rectOf(k.visible); }
  get rotation() { const k = this[KEY]; return k.closed ? 0 : k.rotation; }
  get flip() { const k = this[KEY]; return !k.closed && k.flip; }
  get displayWidth() { const k = this[KEY]; return k.closed ? 0 : k.dw; }
  get displayHeight() { const k = this[KEY]; return k.closed ? 0 : k.dh; }
  get colorSpace() { const k = this[KEY]; return k.closed ? spaceOf(NO_SPACE) : k.colorSpace ??= spaceOf(k.space); }
  allocationSize(options = undefined) {
    const k = this[KEY], what = execute('allocationSize', 'VideoFrame');
    if (k.closed) throw domErr('InvalidStateError', what + 'VideoFrame is closed.');
    return copyPlan(k, options, what).size;
  }
  clone() {
    const k = this[KEY];
    if (k.closed) throw domErr('InvalidStateError', execute('clone', 'VideoFrame') + 'Cannot clone closed VideoFrame.');
    return frameOf({ ...k, bitmap: 0 });
  }
  close() {
    const k = this[KEY];
    if (k.closed) return;
    k.closed = true;
    k.held = null;
    if (k.bitmap) { I.canvasFlush(); I.canvasFree(this, k.bitmap); k.bitmap = 0; }
  }
  async copyTo(destination, options = undefined) {
    const k = this[KEY], what = execute('copyTo', 'VideoFrame'), to = viewOf(destination);
    if (!to) throw new TypeError(what + "The provided value is not of type '([AllowShared] ArrayBuffer or [AllowShared] ArrayBufferView)'.");
    if (k.closed) throw domErr('InvalidStateError', what + 'Cannot copy closed VideoFrame.');
    const { rect, layout, size, format, space } = copyPlan(k, options, what);
    if (to.length < size) throw new TypeError(what + 'destination is not large enough.');
    const from = new Uint8Array(format ? Q.frameRgba(k.held, rect, codesOf(k.space), space === 'display-p3', format[0] === 'B') : Q.frameCopy(k.held, rect));
    let at = 0;
    planesOf(format || k.format).forEach((p, i) => {
      const [row, rows] = rowsOf(p, rect[2], rect[3]), { offset, stride } = layout[i];
      if (stride === row) to.set(from.subarray(at, at + row * rows), offset);
      else for (let y = 0; y < rows; y++) to.set(from.subarray(at + y * row, at + (y + 1) * row), offset + y * stride);
      at += row * rows;
    });
    return layout;
  }
  metadata() {
    if (this[KEY].closed) throw domErr('InvalidStateError', execute('metadata', 'VideoFrame') + 'VideoFrame is closed.');
    return {};
  }
}
const frameOf = k => { const f = Object.create(VideoFrame.prototype); delete k.codedRect; delete k.visibleRect; delete k.colorSpace; f[KEY] = k; return f; };
const fromBuffer = (view, r, what) => {
  const ch = r.whole('codedHeight', 'unsigned long', true), cw = r.whole('codedWidth', 'unsigned long', true);
  const format = r.one('format', FORMATS, 'VideoPixelFormat', true), timestamp = r.whole('timestamp', 'long long', true);
  const take = transfers(r, what);
  if (!cw) throw new TypeError(what + 'codedWidth must be nonzero.');
  if (!ch) throw new TypeError(what + 'codedHeight must be nonzero.');
  if (cw > 32768 || ch > 32768 || cw * ch > 0x7fffffff) throw domErr('NotSupportedError', `${what}Invalid coded size (${cw}, ${ch}) for ${format}.`);
  const { o } = r;
  const visible = o.visibleRect === undefined ? [0, 0, cw, ch] : readRect(o.visibleRect, 'visibleRect', r.dictionary, format, cw, ch, what);
  const [layout, size] = readLayout(o.layout, format, cw, ch, what);
  if (view.length < size) throw new TypeError(what + 'data is not large enough.');
  const space = o.colorSpace === undefined ? (RGB.includes(format) ? SRGB : REC709) : new VideoColorSpace(o.colorSpace)[KEY];
  const held = Q.frameFrom(view, format, [cw, ch], layout.flatMap(l => [l.offset, l.stride]), visible);
  if (!held) throw new TypeError(what + 'data is not large enough.');
  take();
  // Only the visible part was kept.
  const [, w, h] = Q.frameInfo(held), k = plainState(held, format, w, h, space);
  k.visible = [0, 0, visible[2], visible[3]];
  k.dw = visible[2]; k.dh = visible[3];
  k.timestamp = timestamp;
  const turn = turnOf(r.number('rotation') ?? 0);
  k.duration = r.whole('duration', 'unsigned long long') ?? null;
  const dw = r.whole('displayWidth', 'unsigned long'), dh = r.whole('displayHeight', 'unsigned long');
  if ((dw === undefined) !== (dh === undefined)) throw new TypeError(`${what}${dw === undefined ? 'displayHeight specified without displayWidth' : 'displayWidth specified without displayHeight'}.`);
  if (dw === 0) throw new TypeError(what + 'displayWidth must be nonzero.');
  if (dh === 0) throw new TypeError(what + 'displayHeight must be nonzero.');
  k.rotation = turn; k.flip = r.flag('flip') ?? false;
  if (dw !== undefined) { k.dw = dw; k.dh = dh; } else if (turn % 180) [k.dw, k.dh] = [k.dh, k.dw];
  return k;
};
// What `copyTo` and `allocationSize` make of their options.
const copyPlan = (k, options, what) => {
  const r = new Reader(options, 'VideoFrameCopyToOptions', what);
  const space = r.one('colorSpace', ['srgb', 'display-p3'], 'PredefinedColorSpace');
  const format = r.one('format', FORMATS, 'VideoPixelFormat');
  if (format !== undefined && !RGB.includes(format)) throw domErr('NotSupportedError', what + "copyTo() doesn't support explicit copy to non-RGB formats. Remove format parameter to use VideoFrame's pixel format.");
  const rect = r.o.rect === undefined ? k.visible : readRect(r.o.rect, 'rect', r.dictionary, k.format, k.cw, k.ch, what);
  const [layout, size] = readLayout(r.o.layout, format || k.format, rect[2], rect[3], what);
  return { rect, layout, size, format, space };
};
// For canvases and WebGL: the frame as a surface; null: it is closed. Freed
// with the frame.
I.VideoFrame = VideoFrame;
I.frameSource = f => {
  const k = f[KEY];
  if (k.closed) return null;
  if (!k.bitmap) {
    canvas();
    k.bitmap = Q.frameBitmap(k.held, k.visible, codesOf(k.space), k.rotation / 90, k.flip) || 0;
    if (k.bitmap) I.canvasKeep(f, k.bitmap);
  }
  const [w, h] = k.rotation % 180 ? [k.visible[3], k.visible[2]] : [k.visible[2], k.visible[3]];
  return { kind: 1, id: k.bitmap, w: k.dw, h: k.dh, scaleX: w / k.dw, scaleY: h / k.dh };
};
// --- AudioData ----------------------------------------------------------------------------
const SOUNDS = ['u8', 's16', 's32', 'f32', 'u8-planar', 's16-planar', 's32-planar', 'f32-planar'];
const WIDTHS = { u: 1, s1: 2, s3: 4, f: 4 };
const widthOf = format => WIDTHS[format[0]] || WIDTHS[format.slice(0, 2)];
class AudioData {
  constructor(init) {
    const what = construct('AudioData'), r = new Reader(init, 'AudioDataInit', what);
    const data = r.bytes('data', true), format = r.one('format', SOUNDS, 'AudioSampleFormat', true);
    const channels = r.whole('numberOfChannels', 'unsigned long', true), frames = r.whole('numberOfFrames', 'unsigned long', true);
    const rate = r.number('sampleRate', true), timestamp = r.whole('timestamp', 'long long', true), take = transfers(r, what);
    if (!channels) throw new TypeError(what + 'numberOfChannels must be greater than 0.');
    if (!frames) throw new TypeError(what + 'numberOfFrames must be greater than 0.');
    if (!(rate > 0)) throw new TypeError(what + 'sampleRate must be greater than 0.');
    if (channels > 32) throw domErr('NotSupportedError', `${what}numberOfChannels exceeds supported implementation limits: ${channels} vs 32.`);
    if (rate < 3000 || rate > 768000) throw domErr('NotSupportedError', `${what}sampleRate is outside of supported implementation limits: need between 3000 and 768000, received ${rate}.`);
    const need = channels * frames * widthOf(format);
    if (data.length < need) throw new TypeError(`${what}data is too small: needs ${need} bytes, received ${data.length}.`);
    this[KEY] = { held: Q.soundFrom(data, format, rate, channels, frames), format, rate, channels, frames, timestamp, closed: false };
    take();
  }
  get format() { const k = this[KEY]; return k.closed ? null : k.format; }
  get sampleRate() { const k = this[KEY]; return k.closed ? 0 : k.rate; }
  get numberOfFrames() { const k = this[KEY]; return k.closed ? 0 : k.frames; }
  get numberOfChannels() { const k = this[KEY]; return k.closed ? 0 : k.channels; }
  get duration() { const k = this[KEY]; return k.closed ? 0 : Math.floor(k.frames * 1e6 / k.rate); }
  get timestamp() { return this[KEY].timestamp; }
  allocationSize(options) {
    const k = this[KEY], what = execute('allocationSize', 'AudioData');
    if (k.closed) throw domErr('InvalidStateError', what + 'AudioData is closed.');
    return soundPlan(k, options, what).size;
  }
  clone() {
    const k = this[KEY];
    if (k.closed) throw domErr('InvalidStateError', execute('clone', 'AudioData') + 'Cannot clone closed AudioData.');
    return soundOf({ ...k });
  }
  close() { const k = this[KEY]; k.closed = true; k.held = null; }
  copyTo(destination, options) {
    const k = this[KEY], what = execute('copyTo', 'AudioData'), to = viewOf(destination);
    if (!to) throw new TypeError(what + "The provided value is not of type '([AllowShared] ArrayBuffer or [AllowShared] ArrayBufferView)'.");
    if (k.closed) throw domErr('InvalidStateError', what + 'Cannot copy closed AudioData.');
    const { format, plane, first, count, size } = soundPlan(k, options, what);
    if (to.length < size) throw new RangeError(what + 'destination is not large enough.');
    to.set(new Uint8Array(Q.soundPart(k.held, format, plane, first, count)));
  }
}
const soundOf = k => { const a = Object.create(AudioData.prototype); a[KEY] = k; return a; };
const soundPlan = (k, options, what) => {
  const r = new Reader(options, 'AudioDataCopyToOptions', what);
  const format = r.one('format', SOUNDS, 'AudioSampleFormat') ?? k.format, frames = r.whole('frameCount', 'unsigned long');
  const first = r.whole('frameOffset', 'unsigned long') ?? 0, plane = r.whole('planeIndex', 'unsigned long', true);
  const planar = format.endsWith('r');
  if (plane >= (planar ? k.channels : 1)) throw new RangeError(what + 'Invalid planeIndex.');
  if (first >= k.frames) throw new RangeError(`${what}Frame offset exceeds total frames (${first} >= ${k.frames}).`);
  const left = k.frames - first, count = frames ?? left;
  if (count > left) throw new RangeError(`${what}Frame count exceeds available_frames frames (${count} > ${left}).`);
  return { format, plane, first, count, size: count * (planar ? 1 : k.channels) * widthOf(format) };
};
// --- chunks -----------------------------------------------------------------------------------
const chunkClass = name => {
  const C = { [name]: class {
    constructor(init) {
      const what = construct(name), r = new Reader(init, name + 'Init', what);
      const data = r.bytes('data', true), duration = r.whole('duration', 'unsigned long long');
      const timestamp = r.whole('timestamp', 'long long', true), take = transfers(r, what);
      const type = r.one('type', ['key', 'delta'], name + 'Type', true);
      this[KEY] = { held: Q.chunkFrom(data), length: data.length, type, timestamp, duration: duration ?? null };
      take();
    }
    get type() { return this[KEY].type; }
    get timestamp() { return this[KEY].timestamp; }
    get duration() { return this[KEY].duration; }
    get byteLength() { return this[KEY].length; }
    copyTo(destination) {
      const k = this[KEY], what = execute('copyTo', name), to = viewOf(destination);
      if (!to) throw new TypeError(what + "The provided value is not of type '([AllowShared] ArrayBuffer or [AllowShared] ArrayBufferView)'.");
      if (to.length < k.length) throw new TypeError(what + 'destination is not large enough.');
      to.set(new Uint8Array(Q.chunkBytes(k.held)));
    }
  } }[name];
  return C;
};
const EncodedVideoChunk = chunkClass('EncodedVideoChunk'), EncodedAudioChunk = chunkClass('EncodedAudioChunk');
const chunkOf = (C, k) => { const c = Object.create(C.prototype); c[KEY] = k; return c; };
// --- messages ------------------------------------------------------------------------------------
// The wire forms of `messaging.js` for an object of this chunk: `[VF, ticket,
// state]`; nothing for others.
I.codecsOffer = ({ item, at, fail, ticket }) => {
  const frame = item instanceof VideoFrame, sound = item instanceof AudioData;
  if (frame || sound) {
    const k = item[KEY], what = frame ? 'A VideoFrame' : 'AudioData';
    if (k.closed) fail(at < 0 ? `${what} could not be cloned because it was closed.` : `${frame ? 'VideoFrame' : 'AudioData'} at index ${at} is already closed.`);
    const t = ticket(), { held } = k;
    const state = frame ? [k.format, k.cw, k.ch, k.visible, k.dw, k.dh, k.timestamp, k.duration, k.space, k.rotation, k.flip] : [k.format, k.rate, k.channels, k.frames, k.timestamp];
    Q.send(held, t);
    return { wire: `["${frame ? 'VF' : 'AU'}","${t}",${JSON.stringify(state)}]`, move: () => { item.close(); } };
  }
  const video = item instanceof EncodedVideoChunk;
  if (at >= 0 || !video && !(item instanceof EncodedAudioChunk)) return undefined;
  const k = item[KEY], t = ticket();
  Q.send(k.held, t);
  return { wire: `["EC","${t}",${JSON.stringify([video, k.length, k.type, k.timestamp, k.duration])}]` };
};
I.codecsFrom = (tag, ticket, s) => {
  const held = Q.receive(ticket);
  if (!held) throw new Error('invalid clone data');
  if (tag === 'EC') return chunkOf(s[0] ? EncodedVideoChunk : EncodedAudioChunk, { held, length: s[1], type: s[2], timestamp: s[3], duration: s[4] });
  if (tag === 'AU') return soundOf({ held, format: s[0], rate: s[1], channels: s[2], frames: s[3], timestamp: s[4], closed: false });
  const k = plainState(held, s[0], s[1], s[2], s[8]);
  return frameOf(Object.assign(k, { visible: s[3], dw: s[4], dh: s[5], timestamp: s[6], duration: s[7], rotation: s[9], flip: s[10] }));
};
// --- configurations ------------------------------------------------------------------------------------
const HARDWARE = ['no-preference', 'prefer-hardware', 'prefer-software'];
// Each reads a dictionary, checks it and gives `[as script gets it back, for
// the natives]`.
const known = o => Object.fromEntries(Object.entries(o).filter(([, v]) => v !== undefined));
const needCodec = (codec, what) => { if (!codec.trim()) throw new TypeError(what + 'Invalid codec; codec is required.'); };
const together = (a, b, first, second, what) => {
  if (a === undefined && b !== undefined) throw new TypeError(`${what}Invalid config, ${second} specified without ${first}.`);
  if (b === undefined && a !== undefined) throw new TypeError(`${what}Invalid config, ${first} specified without ${second}.`);
};
const CONFIGS = [(init, what) => {
  const r = need(init, 'VideoDecoderConfig', what), codec = r.text('codec', true);
  const ch = r.whole('codedHeight', 'unsigned long'), cw = r.whole('codedWidth', 'unsigned long');
  const space = r.any('colorSpace'), colorSpace = space === undefined ? undefined : new VideoColorSpace(space).toJSON();
  const description = r.bytes('description'), ah = r.whole('displayAspectHeight', 'unsigned long'), aw = r.whole('displayAspectWidth', 'unsigned long');
  const flip = r.flag('flip') ?? false, hardwareAcceleration = r.one('hardwareAcceleration', HARDWARE, 'HardwarePreference') ?? HARDWARE[0];
  const optimizeForLatency = r.flag('optimizeForLatency'), rotation = r.number('rotation') ?? 0;
  needCodec(codec, what);
  together(cw, ch, 'codedWidth', 'codedHeight', what);
  if (cw === 0 || ch === 0) throw new TypeError(`${what}Invalid coded size (${cw}, ${ch}).`);
  together(aw, ah, 'displayAspectWidth', 'displayAspectHeight', what);
  if (aw === 0 || ah === 0) throw new TypeError(`${what}Invalid display aspect (${aw}, ${ah}).`);
  const shown = known({ codec, codedHeight: ch, codedWidth: cw, colorSpace, description: description && copyOf(description), displayAspectHeight: ah, displayAspectWidth: aw, flip, hardwareAcceleration, optimizeForLatency, rotation });
  return [shown, { __proto__: null, codec: codec.trim(), codedWidth: cw, codedHeight: ch, description, hardwareAcceleration }];
}, (init, what) => {
  const r = need(init, 'AudioDecoderConfig', what), codec = r.text('codec', true), description = r.bytes('description');
  const numberOfChannels = r.whole('numberOfChannels', 'unsigned long', true), sampleRate = r.whole('sampleRate', 'unsigned long', true);
  needCodec(codec, what);
  soundLimits(numberOfChannels, sampleRate, what);
  return [known({ codec, description: description && copyOf(description), numberOfChannels, sampleRate }), { __proto__: null, codec: codec.trim(), description, numberOfChannels, sampleRate }];
}, (init, what) => {
  const r = need(init, 'VideoEncoderConfig', what);
  const alpha = r.one('alpha', ['keep', 'discard'], 'AlphaOption') ?? 'discard', given = r.any('avc');
  const avc = given === undefined ? undefined : { format: new Reader(given, 'AvcEncoderConfig', r.at('avc')).one('format', ['annexb', 'avc'], 'AvcBitstreamFormat') ?? 'avc' };
  const bitrate = r.whole('bitrate', 'unsigned long long'), bitrateMode = r.one('bitrateMode', ['constant', 'variable', 'quantizer'], 'VideoEncoderBitrateMode') ?? 'variable';
  const codec = r.text('codec', true), contentHint = r.text('contentHint') ?? '';
  const displayHeight = r.whole('displayHeight', 'unsigned long'), displayWidth = r.whole('displayWidth', 'unsigned long'), framerate = r.number('framerate');
  const hardwareAcceleration = r.one('hardwareAcceleration', HARDWARE, 'HardwarePreference') ?? HARDWARE[0], height = r.whole('height', 'unsigned long', true);
  const latencyMode = r.one('latencyMode', ['quality', 'realtime'], 'LatencyMode') ?? 'quality', scalabilityMode = r.text('scalabilityMode'), width = r.whole('width', 'unsigned long', true);
  needCodec(codec, what);
  if (!width || !height) throw new TypeError(what + 'Invalid size; height and width must be greater than zero.');
  if (!displayWidth !== !displayHeight || displayWidth === 0) throw new TypeError(what + 'Invalid display size; both height and width must be set together.');
  if (bitrate === 0) throw new TypeError(what + 'Bitrate must be greater than zero.');
  const shown = known({ alpha, avc, bitrate, bitrateMode, codec, contentHint, displayHeight, displayWidth, framerate, hardwareAcceleration, height, latencyMode, scalabilityMode, width });
  return [shown, { __proto__: null, alpha, avcFormat: avc && avc.format, bitrate, bitrateMode, codec: codec.trim(), framerate, hardwareAcceleration, height, latencyMode, scalabilityMode, width }];
}, (init, what) => {
  const r = need(init, 'AudioEncoderConfig', what), some = r.any('aac'), more = r.any('opus');
  const aac = some === undefined ? undefined : { format: new Reader(some, 'AacEncoderConfig', r.at('aac')).one('format', ['aac', 'adts'], 'AacBitstreamFormat') ?? 'aac' };
  const bitrate = r.whole('bitrate', 'unsigned long long'), bitrateMode = r.one('bitrateMode', ['constant', 'variable'], 'BitrateMode') ?? 'variable', codec = r.text('codec', true);
  const numberOfChannels = r.whole('numberOfChannels', 'unsigned long', true);
  let opus;
  if (more !== undefined) {
    const o = new Reader(more, 'OpusEncoderConfig', r.at('opus'));
    opus = {
      application: o.one('application', ['voip', 'audio', 'lowdelay'], 'OpusApplication') ?? 'audio', complexity: o.whole('complexity', 'unsigned long') ?? 9, format: o.one('format', ['opus', 'ogg'], 'OpusBitstreamFormat') ?? 'opus',
      frameDuration: o.whole('frameDuration', 'unsigned long long') ?? 20000, packetlossperc: o.whole('packetlossperc', 'unsigned long') ?? 0, signal: o.one('signal', ['auto', 'music', 'voice'], 'OpusSignal') ?? 'auto',
      usedtx: o.flag('usedtx') ?? false, useinbandfec: o.flag('useinbandfec') ?? false,
    };
  }
  const sampleRate = r.whole('sampleRate', 'unsigned long', true);
  needCodec(codec, what);
  soundLimits(numberOfChannels, sampleRate, what);
  if (/^opus$/i.test(codec.trim())) {
    if (bitrate !== undefined && bitrate < 6000) throw new TypeError(`${what}Opus bitrate is too low; expected at least 6000, received ${bitrate}.`);
    if (opus) {
      if (opus.frameDuration < 2500 || opus.frameDuration > 120000) throw new TypeError(`${what}The Opus frameDuration provided (${opus.frameDuration}) is outside the range [2500, 120000].`);
      if (opus.complexity > 10) throw new TypeError(`${what}The Opus complexity provided (${opus.complexity}) is greater than the maximum bound (10).`);
      if (opus.packetlossperc > 100) throw new TypeError(`${what}The Opus packetlossperc provided (${opus.packetlossperc}) is greater than the maximum bound (100).`);
      if (opus.format === 'ogg') throw domErr('NotSupportedError', what + 'Opus Ogg format is unsupported');
    }
  }
  return [known({ aac, bitrate, bitrateMode, codec, numberOfChannels, opus, sampleRate }), { __proto__: null, ...opus, aacFormat: aac && aac.format, bitrate, bitrateMode, codec: codec.trim(), numberOfChannels, sampleRate }];
}];
const need = (init, dictionary, what) => {
  if (!isObject(init)) throw new TypeError(`${what}The provided value is not of type '${dictionary}'.`);
  return new Reader(init, dictionary, what);
};
const soundLimits = (channels, rate, what) => {
  if (!channels) throw new TypeError(`${what}Invalid channel count; channel count must be non-zero, received ${channels}.`);
  if (!rate) throw new TypeError(`${what}Invalid sample rate; sample rate must be non-zero, received ${rate}.`);
};
// --- the codecs ------------------------------------------------------------------------------------------------
// The running ones by session, for the events of `codecs.rs`. (They live on
// without a reference from script while there is something to report: at
// first, whether the configuration works. `opening` counts those.)
const running = new Map();
const lost = new FinalizationRegistry(id => { running.delete(id); Q.close(id); });
const hold = k => { const entry = running.get(k.id); if (entry) entry.strong = k.opening || k.queue || k.flushes.size ? k.self.deref() : null; };
const stateName = (k, m, iface) => {
  if (k.state === 'closed') throw domErr('InvalidStateError', `${execute(m, iface)}Cannot call '${m}' on a closed codec.`);
};
const codecClass = (name, kind, does, Input, work) => {
  const decoder = kind < 2, queueName = does + 'QueueSize';
  const C = { [name]: class extends EventTarget {
    constructor(init) {
      super();
      const r = need(init, name + 'Init', construct(name)), callback = member => {
        const f = r.any(member, true);
        if (typeof f !== 'function') throw new TypeError(`${r.at(member)}The given value is not a function.`);
        return f;
      };
      const error = callback('error'), output = callback('output');
      this[KEY] = { self: new WeakRef(this), kind, name, error, output, state: 'unconfigured', id: 0, queue: 0, flushes: new Map(), next: 0, needsKey: true, config: null, codec: null, dequeue: false };
    }
    static isConfigSupported(config) {
      return new Promise(resolve => {
        const [shown, inner] = CONFIGS[kind](config, execute('isConfigSupported', name));
        resolve({ config: shown, supported: Q.supported(kind, inner) });
      });
    }
    get state() { return this[KEY].state; }
    configure(config) {
      const k = this[KEY], what = execute('configure', name), [shown, inner] = CONFIGS[kind](config, what);
      stateName(k, 'configure', name);
      k.state = 'configured';
      k.config = shown;
      k.codec = inner;
      k.needsKey = true;
      k.told = false;
      k.opening = (k.opening || 0) + 1;
      if (k.id) { Q.reconfigure(k.id, kind, inner); hold(k); return; }
      const id = Q.open(kind, inner);
      if (!id) { later(() => fail(k, 'NotSupportedError', 'Unsupported codec type.'), 0); return; }
      k.id = id;
      running.set(id, { strong: null, weak: k.self });
      lost.register(this, id, k);
      hold(k);
    }
    flush() {
      return new Promise((resolve, reject) => {
        const k = this[KEY];
        stateName(k, 'flush', name);
        if (k.state === 'unconfigured') throw domErr('InvalidStateError', `${execute('flush', name)}Cannot call 'flush' on an unconfigured codec.`);
        if (decoder) k.needsKey = true;
        k.flushes.set(++k.next, { resolve, reject });
        hold(k);
        Q.flush(k.id, k.next);
      });
    }
    reset() {
      const k = this[KEY];
      stateName(k, 'reset', name);
      stop(k, 'unconfigured', 'reset');
    }
    close() {
      const k = this[KEY];
      stateName(k, 'close', name);
      stop(k, 'closed', 'close');
    }
  } }[name];
  I.defineProps(C.prototype, { [does](input, options = undefined) {
    const k = this[KEY], what = execute(does, name);
    if (!isObject(input) || !(input instanceof Input)) throw new TypeError(`${what}parameter 1 is not of type '${Input.name}'.`);
    work(k, input, options, what);
  } });
  Object.defineProperty(C.prototype[does], 'length', { value: 1, configurable: true });
  getters(C.prototype, { [queueName]() { return this[KEY].queue; }, ondequeue: [function () { return getHandler(this, 'dequeue'); }, function (f) { setHandler(this, 'dequeue', f); }] });
  return C;
};
const configured = (k, m, what) => {
  stateName(k, m, k.name);
  if (k.state === 'unconfigured') throw domErr('InvalidStateError', `${what}Cannot call '${m}' on an unconfigured codec.`);
};
const dequeued = k => {
  if (k.dequeue) return;
  k.dequeue = true;
  const self = k.self.deref();
  if (self) later(() => { k.dequeue = false; dispatch(self, new Event('dequeue')); }, 0);
};
// End the work under way.
const quit = (k, error) => {
  if (k.id) { Q.close(k.id); running.delete(k.id); lost.unregister(k); k.id = 0; }
  k.queue = k.opening = 0;
  const flushes = [...k.flushes.values()];
  k.flushes.clear();
  for (const f of flushes) f.reject(error);
};
const stop = (k, state, m) => {
  // (Encoders only tell of work that was dropped.)
  const idle = k.kind > 1 ? !k.queue : k.state === 'unconfigured' && state === 'unconfigured';
  k.state = state;
  quit(k, domErr('AbortError', `Aborted due to ${m}()`));
  if (!idle) dequeued(k);
};
const fail = (k, name, message) => {
  if (k.state === 'closed') return;
  const error = domErr(name, message);
  k.state = 'closed';
  const { flushes } = k;
  k.flushes = new Map();
  quit(k, error);
  report(k.error, error);
  for (const f of flushes.values()) f.reject(error);
  if (k.kind < 2) dequeued(k);
};
const report = (f, ...args) => { try { f(...args); } catch (e) { I.report(e); } };
const keyText = 'A key frame is required after configure() or flush().';
const VideoDecoder = codecClass('VideoDecoder', 0, 'decode', EncodedVideoChunk, (k, chunk, _, what) => {
  configured(k, 'decode', what);
  const c = chunk[KEY];
  if (k.needsKey) {
    if (c.type !== 'key') throw domErr('DataError', what + keyText);
    const { codec, description } = k.codec;
    if (!Q.isKey(codec, description, c.held)) {
      if (/^avc[13]\./.test(codec) && !description) throw domErr('DataError', `${what}${keyText} If you're using AVC formatted H.264 you must fill out the description field in the VideoDecoderConfig.`);
      if (/^(hvc1|hev1)\./.test(codec) && !description) throw domErr('DataError', `${what}${keyText} If you're using HEVC formatted H.265 you must fill out the description field in the VideoDecoderConfig.`);
      throw domErr('DataError', `${what}An EncodedVideoChunk was marked as type \`key\` but wasn't a key frame. ${keyText}`);
    }
    k.needsKey = false;
  }
  k.queue++;
  hold(k);
  Q.decode(k.id, c.held, c.type === 'key', c.timestamp, c.duration ?? undefined);
});
const AudioDecoder = codecClass('AudioDecoder', 1, 'decode', EncodedAudioChunk, (k, chunk, _, what) => {
  configured(k, 'decode', what);
  const c = chunk[KEY];
  if (k.needsKey && c.type !== 'key') throw domErr('DataError', what + keyText);
  k.needsKey = false;
  k.queue++;
  hold(k);
  Q.decode(k.id, c.held, true, c.timestamp, c.duration ?? undefined);
});
const VideoEncoder = codecClass('VideoEncoder', 2, 'encode', VideoFrame, (k, frame, options, what) => {
  const key = new Reader(options, 'VideoEncoderEncodeOptions', what).flag('keyFrame') ?? false, f = frame[KEY];
  configured(k, 'encode', what);
  if (f.closed) throw new TypeError(what + 'Cannot encode closed input.');
  k.queue++;
  hold(k);
  k.turn = [f.rotation, f.flip];
  Q.encodeFrame(k.id, f.held, f.visible, codesOf(f.space), f.timestamp, f.duration ?? undefined, key);
});
const AudioEncoder = codecClass('AudioEncoder', 3, 'encode', AudioData, (k, data, _, what) => {
  configured(k, 'encode', what);
  const a = data[KEY];
  if (a.closed) throw new TypeError(what + 'Cannot encode closed input.');
  k.queue++;
  hold(k);
  Q.encodeSound(k.id, a.held, a.timestamp);
});
// `decoderConfig` of an encoder's first output.
const describe = (k, about) => {
  const c = k.config, { description } = about;
  if (k.kind === 3) return known({ codec: c.codec, description, numberOfChannels: c.numberOfChannels, sampleRate: c.sampleRate });
  const [rotation, flip] = k.turn || [0, false];
  return known({ codec: c.codec, codedHeight: c.height, codedWidth: c.width, colorSpace: fromCodes(about.colour), description, displayAspectHeight: c.displayHeight, displayAspectWidth: c.displayWidth, flip, hardwareAcceleration: c.hardwareAcceleration, rotation });
};
// Rust's report: see `codecs::deliver`.
I.codecEvent = (id, what, a, b, c, d, e) => {
  const entry = running.get(id);
  if (!entry) return;
  const self = entry.weak.deref();
  if (!self) return;
  const k = self[KEY];
  if (what === 0) {
    k.queue--;
    hold(k);
    dispatch(self, new Event('dequeue'));
  } else if (what === 1) {
    const [format, cw, ch] = Q.frameInfo(a), f = plainState(a, format, cw, ch, k.config.colorSpace || fromCodes(c));
    f.visible = b;
    f.timestamp = d[0];
    f.duration = e;
    let [w, h] = [b[2], b[3]];
    // The shape script stated; the longer side grows.
    const { displayAspectWidth: aw, displayAspectHeight: ah } = k.config;
    if (aw) { if (aw * h > w * ah) w = Math.round(h * aw / ah); else h = Math.round(w * ah / aw); }
    f.rotation = turnOf(k.config.rotation); f.flip = k.config.flip;
    [f.dw, f.dh] = f.rotation % 180 ? [h, w] : [w, h];
    report(k.output, frameOf(f));
  } else if (what === 2) {
    const [format, rate, channels, frames] = Q.soundInfo(a);
    report(k.output, soundOf({ held: a, format, rate, channels, frames, timestamp: b, closed: false }));
  } else if (what === 3) {
    const video = k.kind === 2, meta = {};
    if (b.colour) meta.decoderConfig = describe(k, b);
    if (b.layer !== undefined && b.layer !== null) meta.svc = { temporalLayerId: b.layer };
    const chunk = { held: a, length: Q.chunkBytes(a).byteLength, type: b.key ? 'key' : 'delta', timestamp: b.timestamp, duration: b.duration };
    report(k.output, chunkOf(video ? EncodedVideoChunk : EncodedAudioChunk, chunk), meta);
  } else if (what === 4 && !a) {
    k.opening--;
    hold(k);
  } else if (what === 4) {
    const flush = k.flushes.get(a);
    k.flushes.delete(a);
    hold(k);
    if (flush) flush.resolve();
  } else fail(k, a, b);
};
// --- ImageDecoder -----------------------------------------------------------------------------------------------
const isType = t => Q.imageType(t);
class ImageTrack {
  constructor() { illegal(); }
  get frameCount() { return this[KEY].frames; }
  get animated() { return this[KEY].plays >= 0; }
  get repetitionCount() { const { plays } = this[KEY]; return plays === 0 ? Infinity : Math.max(0, plays - 1); }
  get selected() { return this[KEY].selected; }
  set selected(v) {
    const t = this[KEY], { k } = t;
    v = !!v;
    if (k.closed || t.selected === v) return;
    t.selected = v;
    abort(k, domErr('AbortError', 'Aborted by track change'));
  }
}
class ImageTrackList {
  constructor() { illegal(); }
  get length() { return this[KEY].list.length; }
  get selectedIndex() { return this[KEY].list.findIndex(t => t[KEY].selected); }
  get selectedTrack() { return this[KEY].list.find(t => t[KEY].selected) ?? null; }
  get ready() { return this[KEY].ready.promise; }
}
Object.defineProperty(ImageTrackList.prototype, Symbol.iterator, { value: Array.prototype[Symbol.iterator], writable: true, configurable: true });
const promise = () => { const p = Promise.withResolvers(); p.promise.catch(() => {}); return p; };
const abort = (k, error) => { const waiting = k.waiting; k.waiting = []; for (const w of waiting) w.reject(error); };
const closeImage = (k, error) => {
  if (k.closed) return;
  k.closed = true;
  k.image = null;
  abort(k, error);
  k.completed.reject(error);
  k.tracks[KEY].ready.reject(error);
  k.tracks[KEY].list = [];
  if (k.reader) { k.reader.cancel(error).catch(() => {}); k.reader = null; }
};
class ImageDecoder {
  constructor(init) {
    const what = construct('ImageDecoder'), r = need(init, 'ImageDecoderInit', what);
    r.one('colorSpaceConversion', ['default', 'none'], 'ColorSpaceConversion');
    const source = r.any('data', true), dh = r.whole('desiredHeight', 'unsigned long'), dw = r.whole('desiredWidth', 'unsigned long');
    r.flag('preferAnimation');
    const take = transfers(r, what), type = r.text('type', true).toLowerCase();
    if (!/^image\/[^\s]+$/.test(type)) throw new TypeError(what + 'The provided type is not an image type');
    if ((dw === undefined) !== (dh === undefined)) throw new TypeError(what + 'desiredWidth and desiredHeight must be provided together.');
    const stream = I.streams && source instanceof I.streams.ReadableStream, view = stream ? null : viewOf(source);
    if (!stream && !view) throw new TypeError(`${r.at('data')}The provided value is not of type '(ArrayBuffer or ArrayBufferView or ReadableStream)'.`);
    if (view && !view.length) throw new TypeError(what + 'No image data provided');
    if (stream && source.locked) throw new TypeError(what + 'ImageDecoder can only accept readable streams that are not yet locked to a reader');
    const tracks = Object.create(ImageTrackList.prototype);
    tracks[KEY] = { list: [], ready: promise() };
    const k = this[KEY] = { type, complete: !stream, completed: promise(), tracks, image: null, closed: false, waiting: [], reader: null, failed: false };
    if (!isType(type)) {
      const error = domErr('NotSupportedError', `The provided image type (${type}) is not supported`);
      k.unsupported = error;
      later(() => closeImage(k, error), 0);
      return;
    }
    if (view) {
      const bytes = view.slice();
      take();
      k.completed.resolve();
      later(() => arrived(k, bytes), 0);
    } else gather(k, source);
  }
  static isTypeSupported(type) {
    return new Promise(resolve => {
      type = String(type).toLowerCase();
      if (!/^image\/[^\s]+$/.test(type)) throw new TypeError(execute('isTypeSupported', 'ImageDecoder') + 'The provided type is not an image type');
      resolve(isType(type));
    });
  }
  get type() { return this[KEY].type; }
  get complete() { return this[KEY].complete; }
  get completed() { return this[KEY].completed.promise; }
  get tracks() { return this[KEY].tracks; }
  decode(options = undefined) {
    return new Promise((resolve, reject) => {
      const k = this[KEY], r = new Reader(options, 'ImageDecodeOptions', execute('decode', 'ImageDecoder'));
      r.flag('completeFramesOnly');
      const index = r.whole('frameIndex', 'unsigned long') ?? 0;
      if (k.unsupported) throw k.unsupported;
      if (k.closed) throw domErr('InvalidStateError', execute('decode', 'ImageDecoder') + 'The decoder has been closed.');
      const track = k.tracks.selectedTrack;
      if (k.image && !track) throw domErr('InvalidStateError', execute('decode', 'ImageDecoder') + 'No selected track');
      k.waiting.push({ index, resolve, reject });
      if (k.image || k.failed) later(() => decodeWaiting(k), 0);
    });
  }
  reset() {
    const k = this[KEY];
    abort(k, domErr('AbortError', 'Aborted by reset.'));
  }
  close() { closeImage(this[KEY], domErr('AbortError', 'Aborted by close')); }
}
const gather = async (k, stream) => {
  const parts = [];
  let size = 0;
  const reader = k.reader = stream.getReader();
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (k.closed) return;
      if (done) break;
      const view = viewOf(value);
      if (!view) throw new TypeError('Failed to convert value to ArrayBufferView');
      parts.push(view.slice());
      size += view.length;
    }
  } catch (_) {
    k.reader = null;
    closeImage(k, domErr('EncodingError', 'Failed to read image data'));
    return;
  }
  k.reader = null;
  k.complete = true;
  const bytes = new Uint8Array(size);
  let at = 0;
  for (const part of parts) { bytes.set(part, at); at += part.length; }
  arrived(k, bytes);
  if (!k.failed) k.completed.resolve();
};
const arrived = (k, bytes) => {
  if (k.closed) return;
  const image = bytes.length ? Q.imageOpen(bytes, k.type) : null;
  if (!image) {
    k.failed = true;
    const error = domErr('EncodingError', 'Failed to decode image');
    decodeWaiting(k);
    k.tracks[KEY].ready.reject(domErr('InvalidStateError', 'Failed to retrieve track metadata.'));
    k.completed.reject(error);
    return;
  }
  k.image = image;
  const [frames, plays] = Q.imageInfo(image), track = Object.create(ImageTrack.prototype), t = k.tracks[KEY];
  track[KEY] = { frames, plays, selected: true, k };
  t.list = [track];
  Object.defineProperty(k.tracks, 0, { value: track, enumerable: true, configurable: true });
  t.ready.resolve();
  decodeWaiting(k);
};
const decodeWaiting = k => {
  const { waiting } = k;
  k.waiting = [];
  for (const { index, resolve, reject } of waiting) {
    const got = k.image && index < Q.imageInfo(k.image)[0] ? Q.imageFrame(k.image, index) : null;
    if (!k.image) reject(domErr('EncodingError', `Failed to decode frame at index ${index}`));
    else if (!got || !got[0]) reject(new RangeError(`The frame index provided (${index}) is outside the range [0, ${Q.imageInfo(k.image)[0]}).`));
    else {
      const [held, timestamp, duration] = got, [format, w, h] = Q.frameInfo(held), f = plainState(held, format, w, h, SRGB);
      f.timestamp = timestamp;
      f.duration = duration;
      resolve({ complete: true, image: frameOf(f) });
    }
  }
};
// For the `tracks` chunk.
I.AudioData = AudioData;
I.codecsState = { KEY, frameOf, soundOf, plainState, fromCodes, codesOf, Reader };
// (Codecs need a secure context; the data classes do not.)
({ EncodedVideoChunk, EncodedAudioChunk, VideoFrame, VideoColorSpace, AudioData, ...(secure ? { VideoDecoder, VideoEncoder, AudioDecoder, AudioEncoder, ImageDecoder, ImageTrack, ImageTrackList } : {}) });
}
//# chunk tracks
'use strict';
{
// Media stream tracks as streams of frames: `MediaStreamTrackProcessor` and
// `MediaStreamTrackGenerator` (documents only, as in Chromium).
const { I } = this;
I.loadChunk('streams');
I.loadChunk('mstream');
I.loadChunk('codecs');
const G = globalThis;
const { KEY, domErr } = I, { Q, streams } = I;
const { frameOf, soundOf, plainState, fromCodes, codesOf, Reader } = I.codecsState;
const { MediaStreamTrack } = G;
const readers = new Map();
const countsOf = p => p ? p.counts = Q.trackCounts(p.id) || p.counts : [0, 0];
// Hand on what the track has; false once it is over.
const pump = p => {
  while (p.wants > 0) {
    const got = Q.trackNext(p.id);
    if (got === null) return true;
    if (got === false) {
      readers.delete(p.id);
      p.controller.close();
      return false;
    }
    const [held, at, codes, length] = got;
    p.wants--;
    countsOf(p);
    if (p.video) {
      const [format, w, h] = Q.frameInfo(held), f = plainState(held, format, w, h, fromCodes(codes));
      f.timestamp = at;
      f.duration = length;
      p.controller.enqueue(frameOf(f));
    } else {
      const [format, rate, channels, frames] = Q.soundInfo(held);
      p.controller.enqueue(soundOf({ held, format, rate, channels, frames, timestamp: at, closed: false }));
    }
  }
  return true;
};
I.trackData = id => { const p = readers.get(id); if (p) pump(p); };
class MediaStreamTrackProcessor {
  constructor(init) {
    const what = "Failed to construct 'MediaStreamTrackProcessor': ";
    // (A bare track is taken, too.)
    const bare = init instanceof MediaStreamTrack, r = bare ? null : new Reader(init, 'MediaStreamTrackProcessorInit', what);
    const most = bare ? undefined : r.whole('maxBufferSize', 'unsigned long'), track = bare ? init : r.any('track', true);
    if (!(track instanceof MediaStreamTrack)) throw new TypeError(`${bare ? what : r.at('track')}Failed to convert value to 'MediaStreamTrack'.`);
    const video = track.kind === 'video';
    if (I.mstream.ended(track)) throw new TypeError(what + 'Input track cannot be ended');
    this[KEY] = { track: I.mstream.handle(track), video, most: Math.max(1, most ?? (video ? 1 : 10)), stream: null, p: null };
  }
  get totalFrames() { return countsOf(this[KEY].p)[0]; }
  get discardedFrames() { return countsOf(this[KEY].p)[1]; }
  get readable() {
    const k = this[KEY];
    if (k.stream) return k.stream;
    const p = k.p = { id: 0, video: k.video, wants: 0, counts: [0, 0], controller: null };
    k.stream = new streams.ReadableStream({
      start(controller) { p.controller = controller; p.id = Q.trackRead(k.track, k.most) || 0; if (p.id) readers.set(p.id, p); else controller.close(); },
      pull() { p.wants = 1; if (p.id) pump(p); },
      cancel() { readers.delete(p.id); Q.trackClose(p.id); },
    }, { highWaterMark: 0 });
    return k.stream;
  }
}
class MediaStreamTrackGenerator extends MediaStreamTrack {
  constructor(init) {
    const what = "Failed to construct 'MediaStreamTrackGenerator': ";
    const kind = typeof init === 'string' ? init : new Reader(init, 'MediaStreamTrackGeneratorInit', what).text('kind', true);
    if (kind !== 'video' && kind !== 'audio') throw new TypeError(what + 'Invalid track generator kind');
    const [h, feed] = Q.trackMake(kind === 'video');
    super(I.mstream.token, I.mstream.generated(h, kind));
    this[FEED] = { feed, video: kind === 'video', stream: null };
  }
  get writable() {
    const g = this[FEED];
    if (g.stream) return g.stream;
    const Kind = g.video ? I.VideoFrame : I.AudioData;
    return g.stream = new streams.WritableStream({
      write: chunk => {
        if (!(chunk instanceof Kind)) throw new TypeError(`Failed to convert value to '${Kind.name}'.`);
        const k = chunk[KEY];
        if (k.closed) throw new TypeError(`${Kind.name} is closed`);
        const used = g.video ? Q.trackFrame(g.feed, k.held, k.visible, codesOf(k.space), k.duration == null ? [k.timestamp] : [k.timestamp, k.duration]) : Q.trackSound(g.feed, k.held);
        chunk.close();
        if (!used) throw domErr('InvalidStateError', 'Stream closed');
      },
      close: () => { Q.trackEnd(g.feed); },
      abort: () => { Q.trackEnd(g.feed); },
    });
  }
}
const FEED = Symbol('feed');
({ MediaStreamTrackProcessor, MediaStreamTrackGenerator });
}
