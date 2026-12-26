//# chunk mstream
'use strict';
{
// Media Capture and Streams: streams, tracks, `getUserMedia`, canvas and
// element capture (natives: `mstream.rs`). Device settings are chosen from
// the constraints as Chrome chooses them.
const { I, N } = this;
I.loadChunk('win');
const G = globalThis;
const { KEY, Event, EventTarget, dispatch, domErr, getHandler, setHandler, needArgs, nid } = I;
const T = I.T || (I.T = N.mstream());
const tag = (...cs) => { for (const C of cs) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true }); };
const onProps = (C, events) => { for (const ev of events) Object.defineProperty(C.prototype, 'on' + ev, { get() { return getHandler(this, ev); }, set(f) { setHandler(this, ev, f); }, enumerable: true, configurable: true }); };
const fire = (t, type, more) => dispatch(t, new Event(type, more));
const hex = n => Array.from(new Uint8Array(N.random(n)), b => b.toString(16).padStart(2, '0')).join('');
const uuid = () => {
  const h = hex(16);
  return `${h.slice(0, 8)}-${h.slice(8, 12)}-4${h.slice(13, 16)}-${'89ab'[parseInt(h[16], 16) & 3]}${h.slice(17, 20)}-${h.slice(20)}`;
};
// --- constraints -------------------------------------------------------------
// By name: l long, d double, s strings, b boolean, p number or boolean.
const NAMES = {
  aspectRatio: 'd', autoGainControl: 'b', brightness: 'd', channelCount: 'l', colorTemperature: 'd', contrast: 'd', deviceId: 's', displaySurface: 's', echoCancellation: 'b',
  exposureCompensation: 'd', exposureMode: 's', exposureTime: 'd', facingMode: 's', focusDistance: 'd', focusMode: 's', frameRate: 'd', groupId: 's', height: 'l', iso: 'd', latency: 'd',
  noiseSuppression: 'b', pan: 'p', pointsOfInterest: 'x', resizeMode: 's', restrictOwnAudio: 'b', sampleRate: 'l', sampleSize: 'l', saturation: 'd', sharpness: 'd',
  suppressLocalAudioPlayback: 'b', tilt: 'p', torch: 'b', voiceIsolation: 'b', whiteBalanceMode: 's', width: 'l', zoom: 'p',
};
const SUPPORTED = Object.keys(NAMES);
const isObject = v => (typeof v === 'object' && v !== null) || typeof v === 'function';
const convert = (type, v) => {
  if (type === 'b' || (type === 'p' && typeof v === 'boolean')) return !!v;
  if (type === 's') return Array.isArray(v) ? v.map(String) : String(v);
  const n = Number(v);
  if (type === 'l') return n | 0;
  if (!Number.isFinite(n)) throw new TypeError('The provided double value is non-finite.');
  return n;
};
// A constraint set as script gets it back (`getConstraints`): members in
// alphabetical order, bare values for a lone `ideal`.
// (In the advanced sets a bare value is an `exact` one.)
const cleanSet = (raw, bare = 'ideal') => {
  const out = {};
  for (const name of SUPPORTED) {
    const v = raw[name], type = NAMES[name];
    if (v === undefined || type === 'x') continue;
    if (!isObject(v) || Array.isArray(v)) { if (v !== null || type === 's') out[name] = convert(type, v); continue; }
    const c = {};
    if (type !== 's' && type !== 'b') for (const k of ['max', 'min']) if (v[k] !== undefined) c[k] = convert('l' === type ? 'l' : 'd', v[k]);
    for (const k of ['exact', 'ideal']) if (v[k] !== undefined) c[k] = convert(type, v[k]);
    const keys = Object.keys(c);
    if (keys.length) out[name] = keys.length === 1 && keys[0] === bare ? c[bare] : c;
  }
  return out;
};
const clean = raw => {
  if (raw == null) return {};
  const out = cleanSet(raw);
  if (raw.advanced !== undefined) out.advanced = Array.from(raw.advanced, set => cleanSet(set, 'exact'));
  return out;
};
// One constraint in long form.
const full = (set, name) => {
  const v = set[name];
  return v === undefined ? {} : isObject(v) && !Array.isArray(v) ? v : { ideal: v };
};
// An advanced set with its bare values spelled out.
const advancedSet = set => Object.fromEntries(Object.entries(set).map(([k, v]) => [k, isObject(v) && !Array.isArray(v) ? v : { exact: v }]));
const list = v => Array.isArray(v) ? v : [v];
const EPS = 1e-5;
const distance = (a, b) => Math.abs(a - b) <= EPS ? 0 : Math.abs(a - b) / Math.max(Math.abs(a), Math.abs(b));
const low = (c, none) => c.exact ?? c.min ?? none;
const high = (c, none) => c.exact ?? c.max ?? none;
const near = (a, b) => a === b || (b === 0 ? Math.abs(a) <= EPS : Math.abs(a / b - 1) <= EPS);
const less = (a, b) => a < b && !near(a, b);
// Whether a device satisfies the mandatory string constraints: the name of
// the first it does not.
const deviceFails = (d, set) => {
  for (const [name, value] of [['deviceId', d.id], ['groupId', d.group], ['facingMode', undefined]]) {
    const c = d.kind === 'audioinput' && name === 'facingMode' ? {} : full(set, name);
    if (c.exact !== undefined && !list(c.exact).includes(value)) return name;
  }
  return null;
};
const deviceDistance = (d, set) => {
  let sum = 0;
  for (const [name, value] of [['deviceId', d.id], ['groupId', d.group], ['facingMode', undefined]]) {
    const c = full(set, name);
    if (c.ideal !== undefined && (d.kind === 'videoinput' || name !== 'facingMode') && !list(c.ideal).includes(value)) sum++;
  }
  return sum;
};
// The picture sizes a constraint set allows: a polygon in the height/width
// plane, bounded by both sides and the aspect ratio.
const MAX_SIDE = 0x7ffffffe;
class Sizes {
  constructor(h0, h1, w0, w1, a0, a1) { this.h0 = h0; this.h1 = h1; this.w0 = w0; this.w1 = w1; this.a0 = a0; this.a1 = a1; }
  static of(set) {
    const side = v => Math.min(Math.max(v, 0), MAX_SIDE);
    const h = full(set, 'height'), w = full(set, 'width'), a = full(set, 'aspectRatio');
    return new Sizes(side(low(h, 0)), side(high(h, MAX_SIDE)), side(low(w, 0)), side(high(w, MAX_SIDE)), Math.max(low(a, 0), 0), Math.max(high(a, Infinity), 0));
  }
  and(o) { return new Sizes(Math.max(this.h0, o.h0), Math.min(this.h1, o.h1), Math.max(this.w0, o.w0), Math.min(this.w1, o.w1), Math.max(this.a0, o.a0), Math.min(this.a1, o.a1)); }
  // The side that leaves nothing, or null.
  empty() {
    if (this.w0 > this.w1 || this.w1 <= 0) return 'width';
    if (this.h0 > this.h1 || this.h1 <= 0) return 'height';
    if (less(this.a1, this.a0) || less(this.w1 / this.h0, this.a0) || less(this.a1, this.w0 / this.h1) || this.a1 <= 0 || this.a0 === Infinity) return 'aspectRatio';
    return null;
  }
  has([h, w]) { return h >= this.h0 && h <= this.h1 && w >= this.w0 && w <= this.w1 && !less(w / h, this.a0) && !less(this.a1, w / h); }
  corners() {
    const { h0, h1, w0, w1, a0, a1 } = this, out = [];
    const add = (h, w) => { if (this.has([h, w]) && !out.some(p => p[0] === h && p[1] === w)) out.push([h, w]); };
    const by = (a, f) => { if (a > 0 && a < Infinity) f(a); };
    add(h0, w0); by(a1, a => add(w0 / a, w0)); by(a0, a => add(w0 / a, w0)); add(h1, w0);
    by(a0, a => add(h1, h1 * a)); by(a1, a => add(h1, h1 * a)); add(h1, w1);
    by(a0, a => add(w1 / a, w1)); by(a1, a => add(w1 / a, w1)); add(h0, w1);
    by(a1, a => add(h0, h0 * a)); by(a0, a => add(h0, h0 * a));
    return out;
  }
  closest(p) {
    if (this.has(p)) return p;
    const cs = this.corners();
    let best = p, d = Infinity;
    cs.forEach((a, i) => {
      const q = onSegment(p, a, cs[(i + 1) % cs.length]), e = (q[0] - p[0]) ** 2 + (q[1] - p[1]) ** 2;
      if (e < d) { d = e; best = q; }
    });
    return best;
  }
  // The corners whose `value` is nearest to `to`.
  nearest(value, to) {
    let best = Infinity, out = [];
    for (const c of this.corners()) {
      const d = Math.abs(value(c) - to);
      if (d < best) { best = d; out = []; }
      if (d === best) out.push(c);
    }
    return out;
  }
  byRatio(ratio, h, w) {
    const line = this.and(new Sizes(0, MAX_SIDE, 0, MAX_SIDE, ratio, ratio));
    let points;
    if (!line.empty()) points = [line.closest([h, h * ratio]), line.closest([w / ratio, w])];
    else {
      const side = this.nearest(c => c[1] / c[0], ratio), a = side[0][1] / side[0][0];
      points = [toSide(side, [h, h * a]), toSide(side, [w / a, w])];
    }
    return points[0][0] * points[0][1] > points[1][0] * points[1][1] ? points[0] : points[1];
  }
  // The size nearest to the ideals of `set`, for a source of `h` × `w`.
  ideal(set, h, w) {
    const ih = full(set, 'height').ideal, iw = full(set, 'width').ideal, ia = full(set, 'aspectRatio').ideal;
    const count = [ih, iw, ia].filter(v => v !== undefined).length, ratio = w / h;
    if (count === 0) return this.byRatio(ratio, h, w);
    if (count === 1 && ia !== undefined) return this.byRatio(Math.max(ia, 0), h, w);
    if (count > 1) {
      const a = Math.max(ia ?? 1, 0), H = Math.max(ih ?? iw / a, 0), W = Math.max(iw ?? ih * a, 0);
      return this.closest([H, W]);
    }
    const tall = ih !== undefined, v = Math.max(tall ? ih : iw, 0);
    const line = this.and(tall ? new Sizes(v, v, 0, MAX_SIDE, 0, Infinity) : new Sizes(0, MAX_SIDE, v, v, 0, Infinity));
    if (!line.empty()) return line.closest(tall ? [v, v * ratio] : [v / ratio, v]);
    const side = this.nearest(c => c[tall ? 0 : 1], v), s = side[0][tall ? 0 : 1];
    return toSide(side, tall ? [s, s * ratio] : [s / ratio, s]);
  }
}
const onSegment = (p, a, b) => {
  const d = [b[0] - a[0], b[1] - a[1]], len = d[0] * d[0] + d[1] * d[1];
  if (!len) return a;
  const m = Math.min(1, Math.max(0, (d[0] * (p[0] - a[0]) + d[1] * (p[1] - a[1])) / len));
  return [a[0] + m * d[0], a[1] + m * d[1]];
};
const toSide = (side, p) => side.length < 2 ? side[0] : onSegment(p, side[0], side[1]);
// A format with the constraint sets applied so far.
const candidate = f => ({ f, sizes: new Sizes(1, f.h, 1, f.w, 0, Infinity), native: Sizes.of({}), rate: [0, Infinity], modes: ['none', 'crop-and-scale'] });
// `c` under one more set, or the name of the constraint that fails.
const restrict = (c, set) => {
  const mode = full(set, 'resizeMode').exact, modes = mode === undefined ? c.modes : c.modes.filter(m => list(mode).includes(m));
  if (!modes.length) return 'resizeMode';
  let sizes = c.sizes.and(Sizes.of(set));
  const { f } = c;
  if (!modes.includes('crop-and-scale')) sizes = sizes.and(new Sizes(f.h, f.h, f.w, f.w, f.w / f.h, f.w / f.h));
  const bad = sizes.empty();
  if (bad) return bad;
  const r = full(set, 'frameRate'), r0 = low(r, -1), r1 = high(r, 1000);
  if (r0 > f.r || r0 > c.rate[1] + EPS || r1 < 1 || r1 < c.rate[0] - EPS || r0 > r1) return 'frameRate';
  return { f, sizes, modes, native: c.native.and(Sizes.of(set)), rate: [Math.max(c.rate[0], low(r, 0)), Math.min(c.rate[1], high(r, Infinity))] };
};
const rateOf = (c, set) => {
  const ideal = full(set, 'frameRate').ideal;
  return ideal === undefined ? c.rate[1] : Math.min(Math.max(ideal, 1, c.rate[0]), c.rate[1]);
};
// The settings `c` gives with their distance from the ideals.
const settle = (c, set) => {
  const { f } = c, rate = Math.min(rateOf(c, set), f.r);
  const fitness = (w, h) => {
    let sum = 0;
    for (const [name, v] of [['aspectRatio', w / h], ['height', h], ['width', w], ['frameRate', rate]]) {
      const { ideal } = full(set, name);
      if (ideal !== undefined) sum += distance(v, ideal);
    }
    return sum;
  };
  const wish = full(set, 'resizeMode').ideal, off = m => wish !== undefined && !list(wish).includes(m) ? 1 : 0;
  let best = null;
  if (c.modes.includes('none') && c.native.has([f.h, f.w])) best = { w: f.w, h: f.h, mode: 'none', d: fitness(f.w, f.h) + off('none') };
  if (c.modes.includes('crop-and-scale')) {
    const [h, w] = c.sizes.ideal(set, f.h, f.w).map(v => Math.max(1, Math.round(v))), d = fitness(w, h) + off('crop-and-scale');
    if (!best || d < best.d) best = { w, h, mode: 'crop-and-scale', d };
  }
  return best && { ...best, rate, f };
};
// How far the camera's own format is from what is asked for.
const nativeDistance = (c, set) => {
  const { f, sizes: s } = c;
  const one = (name, v, min, max) => {
    const { ideal } = full(set, name);
    return distance(v, ideal === undefined ? max : Math.max(Math.min(ideal, max), min));
  };
  return one('width', f.w, s.w0, s.w1) + one('height', f.h, s.h0, s.h1) + one('frameRate', f.r, Math.max(c.rate[0], 1), Math.min(c.rate[1], f.r));
};
// The best of the cameras' formats: `{ device, w, h, mode, rate, f }`, or
// `{ failed }` with a constraint's name.
const chooseVideo = (devices, cons) => {
  const advanced = (cons.advanced || []).map(advancedSet);
  let best = null, order = null, failed = '';
  devices.forEach((device, place) => {
    const bad = deviceFails(device, cons);
    if (bad) { failed = bad; return; }
    for (const f of device.formats) {
      let c = restrict(candidate(f), cons);
      if (typeof c === 'string') { failed = c; continue; }
      const score = [];
      for (const more of advanced) {
        const next = deviceFails(device, more) ? '' : restrict(c, more);
        if (typeof next === 'string') score.push(1);
        else { c = next; score.push(0); }
      }
      const got = settle(c, cons);
      if (!got) continue;
      score.push(deviceDistance(device, cons) + got.d, nativeDistance(c, cons), place, (f.h - 480) ** 2 + (f.w - 640) ** 2, distance(f.r, 30));
      const at = order ? score.findIndex((v, i) => v !== order[i]) : 0;
      if (!order || (at >= 0 && score[at] < order[at])) { order = score; best = { ...got, device }; }
    }
  });
  return best || { failed: failed || 'deviceId' };
};
// Microphones: Windows delivers 48 kHz in one or two channels.
const AUDIO = { sampleRate: [48000, 48000], sampleSize: [16, 16], channelCount: [1, 2], latency: [0.01, 0.01] };
const inRange = (c, [min, max]) => low(c, min) <= max && high(c, max) >= min && low(c, min) <= high(c, max);
const chooseAudio = (devices, cons) => {
  let failed = '', best = null, score = Infinity;
  for (const name of Object.keys(AUDIO)) if (!inRange(full(cons, name), AUDIO[name])) return { failed: name };
  if (full(cons, 'voiceIsolation').exact === true) return { failed: 'voiceIsolation' };
  for (const device of devices) {
    const bad = deviceFails(device, cons);
    if (bad) { failed = bad; continue; }
    const d = deviceDistance(device, cons);
    if (d < score) { score = d; best = device; }
  }
  if (!best) return { failed: failed || 'deviceId' };
  const flag = (name, otherwise) => { const c = full(cons, name); return c.exact ?? c.ideal ?? otherwise; };
  const echo = flag('echoCancellation', true);
  const count = full(cons, 'channelCount'), channels = Math.min(Math.max(count.exact ?? count.ideal ?? (echo ? 1 : 2), low(count, 1), 1), high(count, 2), 2);
  return { device: best, echo, gain: flag('autoGainControl', echo), noise: flag('noiseSuppression', echo), channels };
};
// --- errors --------------------------------------------------------------------
class OverconstrainedError extends G.DOMException {
  constructor(constraint, message = '') {
    needArgs(arguments.length, 1, 'OverconstrainedError');
    super(message, 'OverconstrainedError');
    Object.defineProperty(this, KEY, { value: String(constraint) });
  }
  get constraint() { return this[KEY]; }
}
// --- tracks --------------------------------------------------------------------
const TOKEN = Symbol('track');
const byId = new Map();
// Unreachable tracks stop, like Chrome's.
const gone = new FinalizationRegistry(id => { byId.delete(id); T.dropTrack(id); });
class MediaStreamTrack extends EventTarget {
  constructor(token, k) {
    if (token !== TOKEN) throw new TypeError("Failed to construct 'MediaStreamTrack': Illegal constructor");
    super();
    const [live, muted] = T.trackState(k.h);
    // `streams`: those that hold the track.
    Object.defineProperty(this, KEY, { value: { enabled: true, hint: '', cons: {}, ended: !live, muted: !!muted, streams: new Set(), ...k } });
    if (k.h) { byId.set(k.h, new WeakRef(this)); gone.register(this, k.h); }
  }
  get kind() { return this[KEY].kind; }
  get id() { return this[KEY].id; }
  get label() { return this[KEY].label; }
  get enabled() { return this[KEY].enabled; }
  set enabled(v) { const k = this[KEY]; k.enabled = !!v; T.enableTrack(k.h, k.enabled); }
  get muted() { return this[KEY].muted; }
  get readyState() { return this[KEY].ended ? 'ended' : 'live'; }
  get contentHint() { return this[KEY].hint; }
  set contentHint(v) {
    const k = this[KEY], audio = k.kind === 'audio';
    v = String(v);
    if (v !== '' && !(audio ? ['speech', 'speech-recognition', 'music'] : ['motion', 'detail', 'text']).includes(v)) return;
    k.hint = v;
    if (!audio) T.hintTrack(k.h, v);
  }
  // (Of pictures only a camera's are counted.)
  get stats() {
    const k = this[KEY];
    if (k.kind === 'video' && !k.native) return null;
    if (!k.stats) {
      k.stats = Object.create((k.kind === 'video' ? MediaStreamTrackVideoStats : MediaStreamTrackAudioStats).prototype);
      Object.defineProperty(k.stats, KEY, { value: this });
    }
    return k.stats;
  }
  clone() {
    const k = this[KEY];
    const t = make({ ...k, stats: null, h: k.ended ? 0 : T.cloneTrack(k.h), id: uuid(), streams: new Set(), cons: { ...k.cons }, settings: k.settings && { ...k.settings } });
    t[KEY].ended = k.ended;
    return t;
  }
  stop() { end(this); }
  getConstraints() { return structured(this[KEY].cons); }
  getCapabilities() { const { caps } = this[KEY]; return structured(typeof caps === 'function' ? caps(this[KEY]) : caps); }
  getSettings() { return settingsOf(this[KEY]); }
  applyConstraints(constraints = undefined) {
    const k = this[KEY];
    let cons;
    try { cons = clean(constraints); } catch (e) { return Promise.reject(e); }
    if (k.ended) return Promise.reject(new OverconstrainedError('', 'The track is not connected to any source'));
    const bad = k.kind === 'audio' ? applyAudio(k, cons) : applyVideo(k, cons);
    if (bad) return Promise.reject(new OverconstrainedError(bad, 'Cannot satisfy constraints'));
    k.cons = cons;
    return Promise.resolve();
  }
}
onProps(MediaStreamTrack, ['mute', 'unmute', 'ended']);
class MediaStreamTrackAudioStats {
  constructor() { throw new TypeError("Failed to construct 'MediaStreamTrackAudioStats': Illegal constructor"); }
  resetLatency() { T.resetLatency(this[KEY][KEY].h); }
}
class MediaStreamTrackVideoStats {
  constructor() { throw new TypeError("Failed to construct 'MediaStreamTrackVideoStats': Illegal constructor"); }
}
// Members by what they read of `T.trackStats` (sound: 48 frames a millisecond).
for (const [C, members] of [
  [MediaStreamTrackAudioStats, { deliveredFrames: s => s[0], deliveredFramesDuration: s => s[0] / 48, totalFrames: s => s[2], totalFramesDuration: s => s[2] / 48,
    latency: s => s[3], averageLatency: s => s[4], minimumLatency: s => s[5], maximumLatency: s => s[6] }],
  [MediaStreamTrackVideoStats, { deliveredFrames: s => s[0], discardedFrames: s => s[1], totalFrames: s => s[2] }],
]) {
  const read = o => T.trackStats(o[KEY][KEY].h);
  I.getters(C.prototype, Object.fromEntries(Object.entries(members).map(([k, f]) => [k, function () { return f(read(this)); }])));
  I.defineProps(C.prototype, { toJSON() { const s = read(this); return Object.fromEntries(Object.entries(members).map(([k, f]) => [k, f(s)])); } });
}
const structured = v => Array.isArray(v) ? v.map(structured) : v !== null && typeof v === 'object' ? Object.fromEntries(Object.entries(v).map(([k, x]) => [k, structured(x)])) : v;
class CanvasCaptureMediaStreamTrack extends MediaStreamTrack {
  get canvas() { return this[KEY].canvas; }
  requestFrame() { T.requestFrame(this[KEY].h); }
}
const make = k => new (k.canvas ? CanvasCaptureMediaStreamTrack : MediaStreamTrack)(TOKEN, k);
const sorted = o => Object.fromEntries(Object.entries(o).filter(([, v]) => v !== undefined).sort(([a], [b]) => a < b ? -1 : 1));
// `settings`: what does not change; the picture's size and rate go with the
// source.
const settingsOf = k => {
  const out = { ...k.settings };
  if (k.kind === 'video' && !k.ended) {
    const [, , w, h] = T.trackState(k.h);
    if (w) { out.width = w; out.height = h; out.aspectRatio = w / h; }
    out.frameRate = k.rate ?? k.sourceRate;
    out.resizeMode = k.display ? scaled(k) ? 'crop-and-scale' : 'none' : k.mode || 'none';
  }
  return sorted(out);
};
const applyVideo = (k, cons) => {
  if (k.display) return applyDisplay(k, cons);
  if (!Object.keys(cons).length) return null;
  const native = k.native || (() => { const [, , w, h] = T.trackState(k.h); return { w, h, r: k.sourceRate || 30 }; })();
  if (!native.w) return null;
  const got = chooseVideo([{ kind: 'videoinput', id: k.settings.deviceId, group: k.settings.groupId, formats: [native] }], cons);
  if (got.failed) return got.failed;
  setFormat(k, got);
  return null;
};
const setFormat = (k, got) => {
  k.mode = got.mode;
  k.rate = got.rate;
  T.formatTrack(k.h, got.w, got.h, got.rate < got.f.r ? got.rate : 0, false);
};
// A display's pictures keep their shape, whatever shape it takes: a size only
// bounds them.
const DISPLAY_RATE = 30, MAX_DISPLAY_RATE = 120;
const scaled = k => { const [, , w, h, sw, sh] = T.trackState(k.h); return w !== sw || h !== sh; };
const applyDisplay = (k, cons) => {
  const [, , , , w, h] = T.trackState(k.h);
  if (w) {
    const got = chooseVideo([{ kind: 'videoinput', id: k.settings.deviceId, formats: [{ w, h, r: MAX_DISPLAY_RATE }] }], cons);
    if (got.failed) return got.failed;
  }
  const most = (name, otherwise) => { const c = full(cons, name); return c.exact ?? Math.min(c.ideal ?? otherwise, c.max ?? Infinity); };
  const side = name => Math.min(Math.max(most(name, Infinity), 2), MAX_SIDE);
  k.rate = Math.min(Math.max(most('frameRate', DISPLAY_RATE), low(full(cons, 'frameRate'), 0), 1), MAX_DISPLAY_RATE);
  T.formatTrack(k.h, side('width'), side('height'), k.rate, true);
  return null;
};
// A running microphone keeps its settings.
const applyAudio = (k, cons) => {
  const s = k.settings;
  for (const name of ['deviceId', 'groupId']) { const { exact } = full(cons, name); if (exact !== undefined && !list(exact).includes(s[name])) return name; }
  for (const name of ['autoGainControl', 'echoCancellation', 'noiseSuppression', 'voiceIsolation']) { const { exact } = full(cons, name); if (exact !== undefined && exact !== s[name]) return name; }
  for (const name of ['channelCount', 'latency', 'sampleRate', 'sampleSize']) if (s[name] !== undefined && !inRange(full(cons, name), [s[name], s[name]])) return name;
  return null;
};
// The track is over: by `stop()` without an event, by its source with one.
const end = (t, event) => {
  const k = t[KEY];
  if (k.ended) return;
  k.ended = true;
  T.stopTrack(k.h);
  if (event) fire(t, 'ended');
  for (const s of k.streams) changed(s);
};
I.trackChanged = id => {
  const t = byId.get(id)?.deref();
  if (!t) return;
  const k = t[KEY], [live, muted] = T.trackState(id);
  if (!live) return end(t, true);
  if (k.muted !== !!muted) { k.muted = !!muted; fire(t, muted ? 'mute' : 'unmute'); }
};
class MediaStreamTrackEvent extends Event {
  #track;
  constructor(type, init) {
    needArgs(arguments.length, 2, 'MediaStreamTrackEvent');
    const what = "Failed to construct 'MediaStreamTrackEvent': Failed to read the 'track' property from 'MediaStreamTrackEventInit': ";
    if (init == null || init.track === undefined) throw new TypeError(what + 'Required member is undefined.');
    if (!(init.track instanceof MediaStreamTrack)) throw new TypeError(what + "Failed to convert value to 'MediaStreamTrack'.");
    super(type, init);
    this.#track = init.track;
  }
  get track() { return this.#track; }
}
// --- streams -------------------------------------------------------------------
const isLive = k => k.tracks.some(t => !t[KEY].ended);
class MediaStream extends EventTarget {
  constructor(from) {
    super();
    const k = { id: uuid(), tracks: [], active: false };
    Object.defineProperty(this, KEY, { value: k });
    if (from === undefined) return;
    const bad = m => new TypeError(`Failed to construct 'MediaStream': ${m}`);
    let tracks;
    if (from instanceof MediaStream) tracks = from[KEY].tracks;
    else if (isObject(from) && typeof from[Symbol.iterator] === 'function') tracks = Array.from(from);
    else throw bad('Overload resolution failed.');
    for (const t of tracks) if (!(t instanceof MediaStreamTrack)) throw bad("Failed to convert value to 'MediaStreamTrack'.");
    for (const t of tracks) hold(this, t);
    k.active = isLive(k);
  }
  get id() { return this[KEY].id; }
  get active() { return isLive(this[KEY]); }
  getAudioTracks() { return this[KEY].tracks.filter(t => t.kind === 'audio'); }
  getVideoTracks() { return this[KEY].tracks.filter(t => t.kind === 'video'); }
  getTracks() { return [...this.getAudioTracks(), ...this.getVideoTracks()]; }
  getTrackById(id) {
    needArgs(arguments.length, 1, 'getTrackById', 'MediaStream');
    id = String(id);
    return this[KEY].tracks.find(t => t[KEY].id === id) ?? null;
  }
  addTrack(t) { checkTrack(arguments.length, t, 'addTrack'); if (hold(this, t)) changed(this); }
  removeTrack(t) { checkTrack(arguments.length, t, 'removeTrack'); if (release(this, t)) changed(this); }
  clone() { return new MediaStream(this[KEY].tracks.map(t => t.clone())); }
}
onProps(MediaStream, ['addtrack', 'removetrack', 'active', 'inactive']);
const checkTrack = (got, t, m) => {
  needArgs(got, 1, m, 'MediaStream');
  if (!(t instanceof MediaStreamTrack)) throw new TypeError(`Failed to execute '${m}' on 'MediaStream': parameter 1 is not of type 'MediaStreamTrack'.`);
};
const hold = (s, t) => {
  const k = s[KEY];
  if (k.tracks.includes(t)) return false;
  k.tracks.push(t);
  t[KEY].streams.add(s);
  return true;
};
const release = (s, t) => {
  const k = s[KEY], i = k.tracks.indexOf(t);
  if (i < 0) return false;
  k.tracks.splice(i, 1);
  t[KEY].streams.delete(s);
  return true;
};
// The tracks of a stream, or what they can do, changed: elements that play it
// and recorders follow; `active`/`inactive` come as a task.
const listeners = new WeakMap();
const changed = s => {
  const k = s[KEY], active = isLive(k);
  for (const f of listeners.get(s) || []) f();
  if (active === k.active) return;
  k.active = active;
  G.setTimeout(() => fire(s, active ? 'active' : 'inactive'), 0);
};
// Tracks a stream gets from its producer come with events.
const deliver = (s, t, add) => {
  if (!(add ? hold(s, t) : release(s, t))) return;
  changed(s);
  dispatch(s, new MediaStreamTrackEvent(add ? 'addtrack' : 'removetrack', { track: t }));
};
tag(MediaStream, MediaStreamTrackAudioStats, MediaStreamTrackVideoStats, MediaStreamTrack, MediaStreamTrackEvent, CanvasCaptureMediaStreamTrack, OverconstrainedError);
// --- capture devices --------------------------------------------------------------
const askRust = (start, empty) => new Promise(r => { if (!I.perm.platform(start, r)) r(empty); });
// (Its natives answer these requests.)
I.loadChunk('perm');
// What the page may know at this moment: of a kind without the permission
// one entry without names, if there is any device.
const devices = async () => {
  const rows = await askRust(id => (T.devices(id), true)), out = [];
  for (let i = 0; i < rows.length; i++) { const r = rows[i]; out[i] = { kind: r[0], id: r[1], label: r[2], group: r[3], formats: [] }; }
  return out;
};
const withFormats = d => askRust(id => T.cameraFormats(id, d.id), []).then(flat => {
  d.formats = [];
  for (let i = 0; i < flat.length; i += 3) d.formats.push({ w: flat[i], h: flat[i + 1], r: flat[i + 2] });
  return d;
});
const span = values => ({ max: Math.max(...values), min: 1 });
const videoCaps = d => {
  const w = span(d.formats.map(f => f.w)), h = span(d.formats.map(f => f.h));
  return { aspectRatio: { max: w.max, min: 1 / h.max }, deviceId: d.id, facingMode: [], frameRate: { max: Math.max(...d.formats.map(f => f.r)), min: 0 }, groupId: d.group, height: h, resizeMode: ['none', 'crop-and-scale'], width: w };
};
const range = ([min, max]) => ({ max, min });
const audioCaps = d => ({
  autoGainControl: [true, false], channelCount: range(AUDIO.channelCount), deviceId: d.id, echoCancellation: [true, false], groupId: d.group, latency: range(AUDIO.latency),
  noiseSuppression: [true, false], sampleRate: range(AUDIO.sampleRate), sampleSize: range(AUDIO.sampleSize), voiceIsolation: [false],
});
const PTZ = ['pan', 'tilt', 'zoom'];
const wants = (v, api) => {
  if (v === undefined || v === null || v === false) return null;
  if (!isObject(v)) return v ? {} : null;
  const cons = clean(v);
  for (const name of PTZ) {
    const c = full(cons, name);
    if (['exact', 'min', 'max'].some(k => c[k] !== undefined)) throw new TypeError(`Failed to execute '${api}: Mandatory ${name} constraints are not supported`);
  }
  return cons;
};
const openVideo = async (rows, cons) => {
  const cams = [];
  for (const d of rows) if (d.kind === 'videoinput') cams.push(await withFormats(d));
  const usable = cams.filter(d => d.formats.length);
  if (!usable.length) throw domErr('NotReadableError', 'Could not start video source');
  const got = chooseVideo(usable, cons);
  if (got.failed) throw new OverconstrainedError(got.failed);
  const { device, f } = got;
  const h = await askRust(id => T.openCamera(id, device.id, f.w, f.h, f.r), 'Permission denied');
  if (typeof h !== 'number') throw openError(h, 'video');
  // (Another page may keep the camera in a format of its choice.)
  const [, , w, ht] = T.trackState(h);
  const native = w ? { w, h: ht, r: f.r } : f;
  const t = make({ h, kind: 'video', id: uuid(), label: device.label, cons, native, sourceRate: f.r, settings: { deviceId: device.id, groupId: device.group }, caps: videoCaps(device) });
  const shared = native.w !== f.w || native.h !== f.h;
  if (shared || got.mode !== 'none' || got.rate < f.r) setFormat(t[KEY], got);
  return t;
};
const openError = (why, kind) => why === 'Permission denied' ? domErr('NotAllowedError', why) : domErr('NotReadableError', `Could not start ${kind} source`);
const openAudio = async (rows, cons) => {
  const got = chooseAudio(rows.filter(d => d.kind === 'audioinput'), cons);
  if (got.failed) throw new OverconstrainedError(got.failed);
  const { device, echo, gain, noise, channels } = got;
  const h = await askRust(id => T.openMicrophone(id, device.id, channels, echo || gain || noise), 'Permission denied');
  if (typeof h !== 'number') throw openError(h, 'audio');
  return make({
    h, kind: 'audio', id: uuid(), label: device.label, cons,
    settings: { autoGainControl: gain, channelCount: channels, deviceId: device.id, echoCancellation: echo, groupId: device.group, latency: 0.01, noiseSuppression: noise, sampleRate: 48000, sampleSize: 16, voiceIsolation: false },
    caps: audioCaps(device),
  });
};
const getUserMedia = async (c, where) => {
  const api = `getUserMedia' on '${where}'`, bad = m => new TypeError(`Failed to execute '${api}: ${m}`);
  if (c !== undefined && c !== null && !isObject(c)) throw bad("The provided value is not of type 'UserMediaStreamConstraints'.");
  const audio = wants(c?.audio, api), video = wants(c?.video, api);
  if (!audio && !video) throw bad('At least one of audio and video must be requested');
  const present = async () => {
    const rows = await devices();
    if ((audio && !rows.some(d => d.kind === 'audioinput')) || (video && !rows.some(d => d.kind === 'videoinput'))) throw domErr('NotFoundError', 'Requested device not found');
    return rows;
  };
  await present();
  const s = await I.perm.ask([...(audio ? ['microphone'] : []), ...(video ? ['camera'] : [])]);
  if (s !== 'granted') throw domErr('NotAllowedError', s === 'dismissed' ? 'Permission dismissed' : 'Permission denied');
  // (Their names only now.)
  const rows = await present();
  const tracks = [];
  try {
    if (audio) tracks.push(await openAudio(rows, audio));
    if (video) tracks.push(await openVideo(rows, video));
  } catch (e) {
    tracks.forEach(t => t.stop());
    throw e;
  }
  return new MediaStream(tracks);
};
// --- displays -----------------------------------------------------------------------
const FOCUS = ['focus-capturing-application', 'focus-captured-surface', 'no-focus-change'];
class CaptureController extends EventTarget {
  constructor() { super(); Object.defineProperty(this, KEY, { value: { used: false, focus: null, over: false } }); }
  setFocusBehavior(v) {
    const what = "Failed to execute 'setFocusBehavior' on 'CaptureController': ", k = this[KEY];
    needArgs(arguments.length, 1, 'setFocusBehavior', 'CaptureController');
    v = String(v);
    if (!FOCUS.includes(v)) throw new TypeError(`${what}The provided value '${v}' is not a valid enum value of type CaptureStartFocusBehavior.`);
    if (k.over) throw domErr('InvalidStateError', what + 'The window of opportunity for focus-decision is closed.');
    k.focus = v;
  }
}
tag(CaptureController);
const getDisplayMedia = async options => {
  const api = "getDisplayMedia' on 'MediaDevices'", what = `Failed to execute '${api}: `, bad = m => new TypeError(what + m);
  if (options != null && !isObject(options)) throw bad("The provided value is not of type 'DisplayMediaStreamOptions'.");
  const o = options ?? {}, member = name => `Failed to read the '${name}' property from 'DisplayMediaStreamOptions': `;
  const choice = (name, values = ['include', 'exclude'], type = 'DisplayMediaIncludeOrExclude') => {
    if (o[name] === undefined) return undefined;
    const v = String(o[name]);
    if (!values.includes(v)) throw bad(`${member(name)}The provided value '${v}' is not a valid enum value of type ${type}.`);
    return v;
  };
  const audio = wants(o.audio, api), { controller } = o;
  if (controller !== undefined && !(controller instanceof CaptureController)) throw bad(member('controller') + "Failed to convert value to 'CaptureController'.");
  const screens = choice('monitorTypeSurfaces'), thisTab = !!o.preferCurrentTab, self = choice('selfBrowserSurface');
  const switching = choice('surfaceSwitching'), systemAudio = choice('systemAudio');
  const video = wants(o.video === undefined ? true : o.video, api);
  choice('windowAudio', ['system', 'window', 'exclude'], 'DisplayMediaSystemWindowOrExclude');
  if (!T.displayAllowed()) throw domErr('NotAllowedError', what + 'Access to the feature "display-capture" is disallowed by permissions policy.');
  if (controller) {
    if (controller[KEY].used) throw domErr('InvalidStateError', what + 'A CaptureController object may only be used with a single getDisplayMedia() invocation.');
    controller[KEY].used = true;
  }
  if (!video) throw audio ? domErr('NotSupportedError', 'Not supported') : bad('either audio or video must be requested');
  for (const cons of [audio, video]) {
    if (!cons) continue;
    if (cons.advanced !== undefined) throw bad('Advanced constraints are not supported');
    for (const kind of ['min', 'exact']) if (SUPPORTED.some(name => full(cons, name)[kind] !== undefined)) throw bad(`${kind} constraints are not supported`);
  }
  const prefer = list(full(video, 'displaySurface').ideal ?? '')[0];
  if (thisTab && self === 'exclude') throw bad('Self-contradictory configuration (selfBrowserSurface and preferCurrentTab).');
  if (screens === 'exclude' && prefer === 'monitor') throw bad('Self-contradictory configuration (displaySurface and monitorTypeSurfaces).');
  if (screens === 'exclude' && systemAudio === 'include') throw bad('Self-contradictory configuration (systemAudio and monitorTypeSurfaces).');
  const flags = (audio ? 1 : 0) | (thisTab ? 2 : 0) | (self === 'include' ? 4 : 0) | (switching === 'include' ? 8 : 0) | (audio && systemAudio !== 'exclude' ? 16 : 0) | (screens !== 'exclude' ? 32 : 0);
  let asked = 0;
  const got = await askRust(id => (asked = T.openDisplay(id, flags, prefer)) > 0, null);
  if (asked === 0) throw domErr('InvalidStateError', what + 'getDisplayMedia() requires transient activation (user gesture).');
  if (asked < 0) throw domErr('NotAllowedError', 'Permission denied');
  if (typeof got === 'boolean') throw got ? domErr('NotAllowedError', 'Permission denied by user') : domErr('NotReadableError', 'Could not start video source');
  const [surface, v, a] = got, number = new Uint32Array(N.random(4))[0];
  const id = surface === 'monitor' ? `screen:${number}:0` : surface === 'window' ? `window:${number}:0` : `web-contents-media-stream://${number}:1`;
  const track = make({
    h: v, kind: 'video', id: uuid(), label: id, cons: video, display: true, sourceRate: DISPLAY_RATE,
    settings: { cursor: surface === 'browser' ? 'never' : 'motion', deviceId: id, displaySurface: surface, logicalSurface: true },
    caps: k => {
      const [, , , , w, h] = T.trackState(k.h);
      return { aspectRatio: { max: w, min: 1 / Math.max(h, 1) }, deviceId: id, displaySurface: surface, facingMode: [], frameRate: { max: Math.max(k.rate, DISPLAY_RATE), min: 0 }, height: { max: h, min: 1 }, resizeMode: ['none', 'crop-and-scale'], width: { max: w, min: 1 } };
    },
  });
  // (A size nothing can satisfy leaves the picture as it is.)
  if (applyDisplay(track[KEY], video)) applyDisplay(track[KEY], {});
  const sound = a && make({
    h: a, kind: 'audio', id: uuid(), label: 'System Audio', cons: audio,
    settings: { autoGainControl: false, channelCount: 2, deviceId: 'loopback', echoCancellation: false, latency: 0.01, noiseSuppression: false, restrictOwnAudio: true, sampleRate: 48000, sampleSize: 16 },
    caps: { ...audioCaps({ id: 'loopback', group: '' }), restrictOwnAudio: [true] },
  });
  // The page has the task in which it gets the stream to say what comes to
  // the front.
  G.setTimeout(() => {
    const k = controller?.[KEY];
    if (k) k.over = true;
    T.focusDisplay(!k || k.focus === null || k.focus === 'focus-captured-surface');
  }, 0);
  return new MediaStream(sound ? [sound, track] : [track]);
};
// --- other sources -------------------------------------------------------------------
const word = () => N.btoa(String.fromCharCode(...new Uint8Array(N.random(64))));
const captureCanvas = (el, args) => {
  const what = "Failed to execute 'captureStream' on 'HTMLCanvasElement': ";
  let rate = -1;
  if (args.length && args[0] !== undefined) {
    rate = Number(args[0]);
    if (!Number.isFinite(rate)) throw new TypeError(what + 'The provided double value is non-finite.');
    if (rate < 0) throw domErr('NotSupportedError', what + 'Given frame rate is not supported.');
  }
  const h = T.captureCanvas(nid(el), rate, el.width, el.height);
  if (!h) throw domErr('SecurityError', what + 'Canvas is not origin-clean.');
  const label = word(), sourceRate = rate < 0 ? 60 : Math.min(rate, 60);
  return new MediaStream([make({
    h, kind: 'video', id: uuid(), label, canvas: el, sourceRate, settings: { deviceId: label },
    caps: () => ({ aspectRatio: { max: el.width, min: 1 / Math.max(1, el.height) }, deviceId: label, facingMode: [], frameRate: { max: sourceRate, min: 0 }, height: { max: el.height, min: 1 }, resizeMode: ['none', 'crop-and-scale'], width: { max: el.width, min: 1 } }),
  })]);
};
const capturePlayer = player => {
  const ids = T.capturePlayer(player);
  if (!ids) return null;
  const own = (h, kind) => {
    if (!h) return null;
    const id = uuid(), settings = { deviceId: id };
    return make({ h, kind, id: uuid(), label: id, sourceRate: 30, settings: kind === 'video' ? settings : { ...settings, channelCount: 2, latency: 0.01, sampleRate: 48000, sampleSize: 16 }, caps: settings });
  };
  return [own(ids[1], 'audio'), own(ids[0], 'video')].filter(Boolean);
};
// The state of a track that script feeds (`MediaStreamTrackGenerator`).
const generated = (h, kind) => { const id = uuid(); return { h, kind, id, label: uuid(), sourceRate: 30, settings: { deviceId: id }, caps: { deviceId: id } }; };
const wrapTrack = (h, k = {}) => make({ h, kind: k.kind || 'video', id: k.id || uuid(), label: k.label || '', settings: k.settings || {}, caps: k.caps || {}, sourceRate: k.sourceRate, node: k.node });
I.mstream = {
  getUserMedia, getDisplayMedia, capturePlayer, captureCanvas, wrapTrack, OverconstrainedError,
  handle: t => t[KEY].h,
  ended: t => t[KEY].ended,
  token: TOKEN, generated,
  hold: (t, ms) => T.holdTrack(t[KEY].h, ms),
  is: v => v instanceof MediaStream,
  isTrack: v => v instanceof MediaStreamTrack,
  newStream(tracks, id) { const s = new MediaStream(tracks); if (id) s[KEY].id = String(id); return s; },
  add: (s, t) => deliver(s, t, true),
  remove: (s, t) => deliver(s, t, false),
  end: t => end(t, true),
  // Call `f` when the tracks of `s` or their state changed; returns the undo.
  watch(s, f) {
    let set = listeners.get(s);
    if (!set) listeners.set(s, (set = new Set()));
    set.add(f);
    return () => set.delete(f);
  },
  // What `InputDeviceInfo.getCapabilities()` reports, by device id.
  async capabilities() {
    const out = new Map();
    for (const d of await devices()) {
      if (d.kind === 'audioinput') out.set(d.kind + d.id, audioCaps(d));
      else if (d.kind === 'videoinput' && (await withFormats(d)).formats.length) out.set(d.kind + d.id, videoCaps(d));
    }
    return out;
  },
  watchDevices: () => T.watchDevices(),
};
({ MediaStream, webkitMediaStream: MediaStream, MediaStreamTrackAudioStats, MediaStreamTrackVideoStats, MediaStreamTrack, MediaStreamTrackEvent, OverconstrainedError, CanvasCaptureMediaStreamTrack, CaptureController });
}
//# chunk recorder
'use strict';
{
// `MediaRecorder` (natives: `mstream.rs`, `media/src/recorder`).
const { I, N } = this;
I.loadChunk('mstream');
I.loadChunk('net');
const G = globalThis;
const { KEY, Event, EventTarget, dispatch, domErr, getHandler, setHandler, needArgs } = I;
const { T } = I;
const M = I.mstream;
const running = new Map();
class BlobEvent extends Event {
  #data; #timecode;
  constructor(type, init) {
    needArgs(arguments.length, 2, 'BlobEvent');
    if (init == null || !(init.data instanceof G.Blob)) throw new TypeError("Failed to construct 'BlobEvent': Failed to read the 'data' property from 'BlobEventInit': " + (init?.data === undefined ? 'Required member is undefined.' : "Failed to convert value to 'Blob'."));
    super(type, init);
    this.#data = init.data;
    this.#timecode = Number(init.timecode ?? 0);
  }
  get data() { return this.#data; }
  get timecode() { return this.#timecode; }
}
const uint = v => Math.min(Math.trunc(Number(v)) >>> 0, 0x7fffffff);
const audioRate = v => Math.min(Math.max(v, 5000), 510000), videoRate = v => Math.max(v, 75000);
class MediaRecorder extends EventTarget {
  constructor(stream, options) {
    needArgs(arguments.length, 1, 'MediaRecorder');
    if (!M.is(stream)) throw new TypeError("Failed to construct 'MediaRecorder': parameter 1 is not of type 'MediaStream'.");
    super();
    const o = options ?? {}, type = o.mimeType === undefined ? '' : String(o.mimeType);
    if (T.recorderType(type, false, false) === null) throw domErr('NotSupportedError', `Failed to construct 'MediaRecorder': Failed to initialize native MediaRecorder the type provided (${type}) is not supported.`);
    let audio = o.audioBitsPerSecond === undefined ? 128000 : uint(o.audioBitsPerSecond), video = o.videoBitsPerSecond === undefined ? 2500000 : uint(o.videoBitsPerSecond), overall;
    if (o.bitsPerSecond !== undefined) {
      overall = uint(o.bitsPerSecond);
      audio = audioRate(Math.trunc(overall / 10));
      video = videoRate(Math.max(0, overall - audio));
    }
    Object.defineProperty(this, KEY, { value: { stream, asked: type, type, state: 'inactive', audio, video, overall, mode: o.audioBitrateMode === 'constant' ? 'constant' : 'variable', id: 0, first: null, unwatch: null, error: null } });
  }
  static isTypeSupported(type) {
    needArgs(arguments.length, 1, 'isTypeSupported', 'MediaRecorder');
    return T.recorderType(String(type), false, false) !== null;
  }
  get stream() { return this[KEY].stream; }
  get mimeType() { return this[KEY].type; }
  get state() { return this[KEY].state; }
  get videoBitsPerSecond() { return this[KEY].video; }
  get audioBitsPerSecond() { return this[KEY].audio; }
  get audioBitrateMode() { return this[KEY].mode; }
  start(slice) {
    const k = this[KEY], fail = (name, m) => domErr(name, `Failed to execute 'start' on 'MediaRecorder': ${m}`);
    if (k.state !== 'inactive') throw fail('InvalidStateError', `The MediaRecorder's state is '${k.state}'.`);
    const all = k.stream.getTracks();
    if (!all.length) throw fail('NotSupportedError', 'The MediaRecorder cannot start becausethere are no audio or video tracks available.');
    const audio = k.stream.getAudioTracks()[0], video = k.stream.getVideoTracks()[0];
    if (!audio) { k.audio = 0; if (k.overall !== undefined) k.video = videoRate(k.overall); }
    if (!video) { k.video = 0; if (k.overall !== undefined) k.audio = audioRate(k.overall); }
    const live = t => t && t.readyState === 'live' ? M.handle(t) : 0, a = live(audio), v = live(video);
    const start = 'There was an error starting the MediaRecorder.';
    if ((!a && !v) || T.recorderType(k.asked, !!v, !!a) === null) throw fail('NotSupportedError', start);
    k.id = T.record(k.asked, v, a, k.video, k.audio, slice === undefined ? 0 : Math.max(0, Number(slice) | 0));
    if (!k.id) throw fail('NotSupportedError', start);
    k.state = 'recording';
    k.first = null;
    running.set(k.id, this);
    // A stream that gets other tracks ends the recording.
    k.unwatch = M.watch(k.stream, () => {
      const now = k.stream.getTracks();
      if (now.length !== all.length || now.some(t => !all.includes(t))) {
        const added = now.some(t => !all.includes(t));
        k.unwatch();
        G.setTimeout(() => { if (k.state !== 'inactive') { k.error = domErr('InvalidModificationError', `Tracks in MediaStream were ${added ? 'added' : 'removed'}.`); finish(k); } }, 0);
      }
    });
  }
  stop() { if (this[KEY].state !== 'inactive') finish(this[KEY]); }
  pause() { change(this, 'pause', 'paused', 0); }
  resume() { change(this, 'resume', 'recording', 1); }
  requestData() { active(this, 'requestData'); T.recorderDo(this[KEY].id, 2); }
}
const active = (r, m) => { if (r[KEY].state === 'inactive') throw domErr('InvalidStateError', `Failed to execute '${m}' on 'MediaRecorder': The MediaRecorder's state is 'inactive'.`); };
const change = (r, m, state, what) => {
  active(r, m);
  const k = r[KEY];
  if (k.state === state) return;
  k.state = state;
  T.recorderDo(k.id, what);
  G.setTimeout(() => dispatch(r, new Event(m)), 0);
};
const finish = k => {
  k.state = 'inactive';
  k.unwatch();
  T.recorderDo(k.id, 3);
};
I.recorderEvent = (id, kind, value) => {
  const r = running.get(id);
  if (!r) return;
  const k = r[KEY];
  // (An error goes before the data recorded until then.)
  if (k.error && kind !== 'start') {
    const e = k.error;
    k.error = null;
    dispatch(r, new I.ErrorEvent('error', { error: e, message: e.message }));
  }
  if (kind === 'start') {
    k.type = value;
    dispatch(r, new Event('start'));
  } else if (kind === 'data') {
    const now = G.performance.now(), first = k.first ?? (k.first = now);
    dispatch(r, new BlobEvent('dataavailable', { data: new G.Blob([value], { type: k.type }), timecode: now - first }));
  } else if (kind === 'error') {
    k.state = 'inactive';
    k.unwatch();
    k.error = domErr('UnknownError', value);
  } else if (kind === 'ended') {
    k.state = 'inactive';
    k.unwatch();
  } else {
    running.delete(id);
    T.recorderDo(id, 4);
    // (`start()` may have run again since.)
    if (k.id === id) k.id = 0;
    dispatch(r, new Event('stop'));
  }
};
for (const ev of ['start', 'stop', 'dataavailable', 'pause', 'resume', 'error']) Object.defineProperty(MediaRecorder.prototype, 'on' + ev, { get() { return getHandler(this, ev); }, set(f) { setHandler(this, ev, f); }, enumerable: true, configurable: true });
for (const C of [MediaRecorder, BlobEvent]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
Object.defineProperty(MediaRecorder.prototype.start, 'length', { value: 0 });
Object.defineProperty(MediaRecorder, 'length', { value: 1 });
({ MediaRecorder, BlobEvent });
}
