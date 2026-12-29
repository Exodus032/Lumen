// Worker global scope prelude (dedicated, shared, service workers and audio
// worklets). Evaluated once per worker realm, before the worker's script. The
// private native object comes in through `globalThis.__lumenWorker`; the
// block's completion value is the internals object the worker's Rust event
// loop drives (`message`, `runTimer`, `netDone`, `reportRejection`).
'use strict';
{
const W = globalThis.__lumenWorker;
delete globalThis.__lumenWorker;
const G = globalThis;
const KEY = Symbol('key');
const LS = Symbol('listeners');
const HS = Symbol('handlers');
const EV = Symbol('event');
const defineProps = (o, props) => {
  for (const k of Object.keys(props)) Object.defineProperty(o, k, { value: props[k], writable: true, configurable: true, enumerable: o !== G || (typeof props[k] === 'function' && !('prototype' in props[k])) });
};
const getters = (o, map) => {
  for (const k of Object.keys(map)) {
    const d = map[k];
    Object.defineProperty(o, k, typeof d === 'function' ? { get: d, configurable: true, enumerable: true } : { get: d[0], set: d[1], configurable: true, enumerable: true });
  }
};
const members = (o, map) => { for (const k of Object.keys(map)) Object.defineProperty(o, k, { value: map[k], writable: true, enumerable: true, configurable: true }); };
// (Exceptions of the browser say where script was; one that script makes does
// not.)
const captureStack = Error.captureStackTrace;
const withStack = e => { captureStack(e, domErr); return e; };
const domErr = (name, msg) => withStack(new DOMException(msg || name, name));

// ---------------------------------------------------------------------------
// Events (single target: no tree, no retargeting).
// ---------------------------------------------------------------------------
function evs(e) {
  const s = e && e[EV];
  if (!s) throw new TypeError('Illegal invocation');
  return s;
}
const isTrusted = Object.getOwnPropertyDescriptor({ get isTrusted() { return evs(this).trusted; } }, 'isTrusted');
isTrusted.configurable = false;
class Event {
  constructor(type, init = undefined) {
    if (arguments.length === 0) throw new TypeError("Failed to construct 'Event': 1 argument required");
    init = init || {};
    this[EV] = { type: String(type), bubbles: !!init.bubbles, cancelable: !!init.cancelable, composed: !!init.composed, target: null, current: null, phase: 0, stop: false, stopImm: false, canceled: false, passive: false, trusted: false, time: W.now(), dispatching: false };
    // (An own property of every event, as WebIDL's `LegacyUnforgeable`.)
    Object.defineProperty(this, 'isTrusted', isTrusted);
  }
  get type() { return evs(this).type; }
  get target() { return evs(this).target; }
  get srcElement() { return evs(this).target; }
  get currentTarget() { return evs(this).current; }
  get eventPhase() { return evs(this).phase; }
  get bubbles() { return evs(this).bubbles; }
  get cancelable() { return evs(this).cancelable; }
  get composed() { return evs(this).composed; }
  get defaultPrevented() { return evs(this).canceled; }
  get timeStamp() { return evs(this).time; }
  get returnValue() { return !evs(this).canceled; }
  set returnValue(v) { if (!v) this.preventDefault(); }
  get cancelBubble() { return evs(this).stop; }
  set cancelBubble(v) { if (v) evs(this).stop = true; }
  composedPath() { const s = evs(this); return s.dispatching && s.target != null ? [s.target] : []; }
  stopPropagation() { evs(this).stop = true; }
  stopImmediatePropagation() { const s = evs(this); s.stop = s.stopImm = true; }
  preventDefault() { const s = evs(this); if (s.cancelable && !s.passive) s.canceled = true; }
  initEvent(type, bubbles = false, cancelable = false) {
    const s = evs(this);
    if (s.dispatching) return;
    s.type = String(type); s.bubbles = !!bubbles; s.cancelable = !!cancelable; s.canceled = false; s.stop = s.stopImm = false;
  }
}
const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
tag(Event, 'Event');
for (const [i, n] of ['NONE', 'CAPTURING_PHASE', 'AT_TARGET', 'BUBBLING_PHASE'].entries()) {
  Event[n] = i;
  Event.prototype[n] = i;
}
// Event subclasses: `fields` are the members and their defaults. (Platform
// events pass `[KEY]`: their members are exact, so a message whose data is
// `undefined` keeps it.)
const evClass = (Base, name, fields) => {
  const keys = Object.keys(fields);
  const C = { [name]: class extends Base {
    constructor(type, init = undefined) {
      super(type, init);
      init = init || {};
      const s = this[EV];
      for (const k of keys) {
        const v = init[k] !== undefined || (init[KEY] && k in init) ? init[k] : fields[k];
        s['$' + k] = k === 'ports' ? Object.freeze([...v]) : v;
      }
    }
  } }[name];
  getters(C.prototype, Object.fromEntries(keys.map(k => [k, function () { return evs(this)['$' + k]; }])));
  tag(C, name);
  Object.defineProperty(C, 'length', { value: 1 });
  return C;
};
const illegal = () => { throw new TypeError('Illegal constructor'); };
const MessageEvent = evClass(Event, 'MessageEvent', { data: null, origin: '', lastEventId: '', source: null, ports: [] });
Object.defineProperty(MessageEvent.prototype, 'initMessageEvent', { value(type, bubbles = false, cancelable = false, data = null, origin = '', lastEventId = '', source = null, ports = []) {
  const s = evs(this);
  if (s.dispatching) return;
  this.initEvent(type, bubbles, cancelable);
  Object.assign(s, { $data: data, $origin: String(origin), $lastEventId: String(lastEventId), $source: source, $ports: Object.freeze([...ports]) });
}, writable: true, configurable: true, enumerable: true });
getters(MessageEvent.prototype, { userActivation() { evs(this); return null; } });
const ErrorEvent = evClass(Event, 'ErrorEvent', { message: '', filename: '', lineno: 0, colno: 0, error: null });
const ProgressEvent = evClass(Event, 'ProgressEvent', { lengthComputable: false, loaded: 0, total: 0 });
const PromiseRejectionEvent = evClass(Event, 'PromiseRejectionEvent', { promise: undefined, reason: undefined });
const CustomEvent = evClass(Event, 'CustomEvent', { detail: null });

function dispatch(target, ev) {
  const s = evs(ev);
  if (s.dispatching) throw domErr('InvalidStateError', 'The event is already being dispatched.');
  s.target = target;
  s.current = target;
  s.phase = 2;
  s.dispatching = true;
  const list = target[LS] && target[LS].get(s.type);
  try {
    if (list) {
      for (const l of list.slice()) {
        if (l.removed) continue;
        if (l.once) { l.removed = true; const i = list.indexOf(l); if (i >= 0) list.splice(i, 1); }
        s.passive = l.passive;
        try {
          const cb = l.cb;
          if (typeof cb === 'function') cb.call(target, ev);
          else if (cb && typeof cb.handleEvent === 'function') cb.handleEvent(ev);
        } catch (e) {
          report(e);
        }
        s.passive = false;
        if (s.stopImm) break;
      }
    }
  } finally {
    s.phase = 0;
    s.current = null;
    s.dispatching = false;
  }
  return !s.canceled;
}
class EventTarget {
  addEventListener(type, cb, opts = undefined) {
    if (cb == null) return;
    const o = typeof opts === 'boolean' ? { capture: opts } : (opts || {});
    const t = this == null ? G : this;
    let map = t[LS];
    if (!map) {
      map = new Map();
      Object.defineProperty(t, LS, { value: map, configurable: true });
    }
    type = String(type);
    let list = map.get(type);
    if (!list) map.set(type, (list = []));
    const capture = !!o.capture;
    if (list.some(l => l.cb === cb && l.capture === capture && !l.removed)) return;
    const l = { cb, capture, once: !!o.once, passive: !!o.passive, removed: false };
    list.push(l);
    if (o.signal) {
      if (o.signal.aborted) { l.removed = true; list.splice(list.indexOf(l), 1); return; }
      o.signal.addEventListener('abort', () => this.removeEventListener(type, cb, { capture }));
    }
  }
  removeEventListener(type, cb, opts = undefined) {
    const t = this == null ? G : this;
    const list = t[LS] && t[LS].get(String(type));
    if (!list) return;
    const capture = !!(typeof opts === 'boolean' ? opts : (opts || {}).capture);
    const i = list.findIndex(l => l.cb === cb && l.capture === capture && !l.handler);
    if (i >= 0) { list[i].removed = true; list.splice(i, 1); }
  }
  dispatchEvent(ev) {
    const s = evs(ev);
    if (s.dispatching) throw domErr('InvalidStateError', 'The event is already being dispatched.');
    s.trusted = false;
    return dispatch(this == null ? G : this, ev);
  }
}
tag(EventTarget, 'EventTarget');
// (Scripts replace it.)
const listen = EventTarget.prototype.addEventListener;
function handlerEntry(t, type, create) {
  let hs = t[HS];
  if (!hs) {
    if (!create) return null;
    hs = new Map();
    Object.defineProperty(t, HS, { value: hs, configurable: true });
  }
  let h = hs.get(type);
  if (!h && create) {
    h = { fn: null };
    h.l = ev => {
      const fn = h.fn;
      if (typeof fn !== 'function') return;
      if (ev.type === 'error' && t === G && ev instanceof ErrorEvent) {
        if (fn.call(t, ev.message, ev.filename, ev.lineno, ev.colno, ev.error) === true) ev.preventDefault();
      } else if (fn.call(t, ev) === false) ev.preventDefault();
    };
    listen.call(t, type, h.l);
    hs.set(type, h);
  }
  return h;
}
function getHandler(t, type) {
  const h = handlerEntry(t, type, false);
  return h ? h.fn : null;
}
function setHandler(t, type, v) {
  const h = handlerEntry(t, type, true);
  h.fn = typeof v === 'function' ? v : null;
}
const handlerType = k => (typeof k === 'string' && k.length > 2 && k[0] === 'o' && k[1] === 'n' ? k.slice(2) : null);
const { get: readFrom, set: writeTo, has: hasMember } = Reflect;
// (Script sees `EventTarget.prototype` in its place.)
const handlerProxy = W.markLink(new Proxy(EventTarget.prototype, {
  get(t, k, r) { const type = handlerType(k); return type ? getHandler(r, type) : readFrom(t, k, r); },
  set(t, k, v, r) { const type = handlerType(k); if (!type) return writeTo(t, k, v, r); setHandler(r, type, v); return true; },
  has(t, k) { return handlerType(k) !== null || hasMember(t, k); },
}), 1);

// ---------------------------------------------------------------------------
// Uncaught errors: worker `error` event, then the page's `Worker.onerror`.
// ---------------------------------------------------------------------------
let reporting = false;
function fmt(v) {
  if (typeof v === 'string') return v;
  if (v === undefined) return 'undefined';
  if (v === null) return 'null';
  if (typeof v === 'object') {
    const error = W.errorInfo(v)[0];
    if (error !== undefined) return error;
    try { return JSON.stringify(v); } catch (_) { return String(v); }
  }
  return String(v);
}
function formatArgs(args) {
  return args.map(fmt).join(' ');
}
// (Errors are read without running code of the script, as V8 does it.)
function errorInfo(e) {
  const i = W.errorInfo(e);
  let text = i[0], file = i[1];
  if (text === undefined) try { text = `${e}`; } catch (_) { text = 'exception'; }
  if (i[2] && /<anonymous>$/.test(file)) file = String(G.location);
  // The frames, as the console shows them under the message.
  const stack = i[4].split('\n').filter(l => /^\s*at /.test(l)).slice(0, 6).map(l => '\n' + l).join('');
  return { text, file, line: i[2], col: i[3], stack };
}
function report(e) {
  let message = 'Script error.', file = '', line = 0, col = 0, stack = '';
  // (A muted error is not touched: the page may have replaced built-ins.)
  if (W.mutedText(e) === null) {
    const info = errorInfo(e);
    ({ file, line, col, stack } = info);
    message = 'Uncaught ' + info.text;
  } else e = null;
  if (!reporting) {
    reporting = true;
    try {
      const ev = new ErrorEvent('error', { cancelable: true, message, filename: file, lineno: line, colno: col, error: e });
      ev[EV].trusted = true;
      if (!dispatch(G, ev)) return;
    } finally {
      reporting = false;
    }
  }
  W.error(message, file, line, col, stack);
}
// The scope's members live on `WorkerGlobalScope.prototype`, constructors on
// the global itself, as in Chrome.
class WorkerGlobalScope extends EventTarget { constructor() { illegal(); } }
tag(WorkerGlobalScope, 'WorkerGlobalScope');
const SCOPE = WorkerGlobalScope.prototype;
const SCOPE_MEMBERS = new Set(['fetch', 'caches', 'scheduler', 'indexedDB', 'createImageBitmap', 'crypto', 'performance', 'fonts']);
const replaceable = (o, k, get) => Object.defineProperty(o, k, {
  get, set(value) { Object.defineProperty(G, k, { value, writable: true, enumerable: true, configurable: true }); },
  enumerable: true, configurable: true,
});
// The engine's own classes by name (as in `prelude.js`).
const chunkOf = { __proto__: null };
const ours = Object.create(new Proxy({ __proto__: null }, {
  get(t, k) {
    if (chunkOf[k]) loadChunk(chunkOf[k]);
    return Object.hasOwn(ours, k) ? ours[k] : undefined;
  },
}));
ours.DOMException = DOMException;
function expose(exports) {
  for (const k of Object.keys(exports)) {
    const value = exports[k];
    if (typeof value === 'function' && /^[A-Z]/.test(k)) ours[k] = value;
    if (!SCOPE_MEMBERS.has(k)) {
      // (Unless the script assigned or deleted the lazy name before.)
      const d = Object.getOwnPropertyDescriptor(G, k);
      if (d ? d.get && d.get.lazy : !lazyNames.has(k)) defineProps(G, { [k]: value });
    } else if (typeof value === 'function') Object.defineProperty(SCOPE, k, { value, writable: true, enumerable: true, configurable: true });
    else if (k === 'performance' || k === 'scheduler') replaceable(SCOPE, k, () => value);
    else getters(SCOPE, { [k]: () => value });
  }
}
const loadedChunks = new Set();
const lazyNames = new Set();
// Chunks (`chunk_source`) and marked parts of page chunks (`part_source`,
// with the code around them) a worker realm uses; everything else is
// evaluated eagerly below or page-only.
const WORKER_CHUNKS = new Set(['wasm', 'intl', 'idb', 'canvas', 'webgl', 'swglobal', 'swmore', 'util', 'audioworklet', 'ws', 'codecs']);
const interfaceMembers = 'for (const [k, d] of Object.entries(Object.getOwnPropertyDescriptors(OBJ))) { Object.defineProperty(CLASS.prototype, k, { ...d, enumerable: true }); delete OBJ[k]; }\nObject.setPrototypeOf(OBJ, CLASS.prototype);';
const tagged = name => `Object.defineProperty(${name}.prototype, Symbol.toStringTag, { value: '${name}', configurable: true });\n`;
const WORKER_PARTS = {
  geometry: ['', '({ ...I.geometry });'],
  crypto: ['class Crypto { constructor() { illegal(); } }', interfaceMembers.replaceAll('OBJ', 'crypto').replaceAll('CLASS', 'Crypto') + tagged('Crypto') + '({ Crypto, CryptoKey, SubtleCrypto, crypto });'],
  performance: ['const { getHandler, setHandler } = I;\nclass Performance extends EventTarget { constructor() { illegal(); } }', "for (const k of ['timing', 'navigation', 'eventCounts', 'memory']) delete Performance.prototype[k];\nI.performance = performanceObj;\n" + tagged('Performance') + "({ Performance, PerformanceEntry, PerformanceMark, PerformanceMeasure, PerformanceResourceTiming, performance: performanceObj });"],
  observer: ['', '({ PerformanceObserver, PerformanceObserverEntryList });'],
  locks: ['', 'I.locks = Object.create(LockManager.prototype);\n({ Lock, LockManager });'],
  connection: ['', 'I.connection = Object.create(NetworkInformation.prototype);\n({ NetworkInformation });'],
  storage: ['const permChunk = () => ({ persisted: () => false });', 'delete StorageManager.prototype.persist;\nI.storageManager = storageManager;\n({ StorageManager });'],
  fonts: [`const { getHandler, setHandler } = I, C = N.canvas();
const fontParts = font => {
  const p = C.font(font, null, null);
  if (!p) throw domErr('SyntaxError', \`Could not resolve '\${font}' as a font.\`);
  return [p[2], +p[4] || 400, p[5]];
};`, '({ FontFace, FontFaceSet, fonts: fontFaceSet });'],
  violation: ['const { evClass } = I;', '({ SecurityPolicyViolationEvent });'],
  trustedtypes: ["const ID = I.ID, NS = ['http://www.w3.org/1999/xhtml', 'http://www.w3.org/2000/svg'];",
    `T.hook(required === null ? null : checkEval);
if (required !== null) I.sink = {
  url: (v, iface, member) => trust(URL, v, \`\${iface} \${member}\`, execute(iface, member)),
  worker: (v, iface) => trust(URL, v, \`\${iface} constructor\`, \`Failed to construct '\${iface}': \`),
  timer: (v, member) => trust(SCRIPT, v, \`WorkerGlobalScope \${member}\`, execute('WorkerGlobalScope', member)),
};
({ TrustedHTML, TrustedScript, TrustedScriptURL, TrustedTypePolicy, TrustedTypePolicyFactory, trustedTypes });`],
  uadata: ["const CHROME_MAJOR = (/ Chrome\\/(\\d+)/.exec(N.meta()[3]) || [])[1];", '}\nI.uaData = uaData;\n({ NavigatorUAData });'],
};
// Interfaces look like the browser's own: members, tags, arities.
function shape(exports, name) {
  for (const k of Object.keys(exports)) {
    const C = exports[k], proto = typeof C === 'function' && /^[A-Z]/.test(k) ? C.prototype : null;
    if (!proto) continue;
    if (name !== 'util') { loadChunk('util'); I.fixShape(k, C); }
    W.fixInterface(C, true);
    W.fixInterface(proto, false);
    if (!Object.prototype.hasOwnProperty.call(proto, Symbol.toStringTag)) tag(C, C.name);
  }
}
function loadChunk(name) {
  const part = WORKER_PARTS[name];
  if ((!part && !WORKER_CHUNKS.has(name)) || loadedChunks.has(name)) return;
  loadedChunks.add(name);
  const exports = part ? W.part(name, part[0], part[1], I, W) : W.chunk(name, I, W);
  // (A worker's 2D contexts are always an OffscreenCanvas's.)
  if (name === 'canvas') delete exports.CanvasRenderingContext2D;
  shape(exports, name);
  expose(exports);
}
const evaluate = eval;
// (`lateHandlers`: only pages show their handler attributes to scripts that
// inspect a prototype; here `handlerProxy` alone serves them.)
const I = { __proto__: null, ours, listen, unlisten: EventTarget.prototype.removeEventListener, lateHandlers() {}, onAttr: type => { const k = 'on' + type; return Object.getOwnPropertyDescriptor({ get [k]() { return getHandler(this, type); }, set [k](f) { setHandler(this, type, f); } }, k); }, NativeFunction: Function, assign: Object.assign, KEY, EV, ID: Symbol('id'), Event, EventTarget, MessageEvent, ErrorEvent, ProgressEvent, dispatch, evs, domErr, illegal, evClass, defineProps, getters, report, handlerProxy, getHandler, setHandler, loadChunk, serialize: null, deserialize: null, netDone: null, isolated: W.meta()[9] };
// Names a chunk defines on first use, so only workers that use them pay.
const lazy = (chunk, names) => {
  for (const k of names.split(' ')) {
    chunkOf[k] = chunk;
    const get = function () {
      loadChunk(chunk);
      const d = Object.getOwnPropertyDescriptor(SCOPE_MEMBERS.has(k) ? SCOPE : G, k);
      return d && (d.get && !d.get.lazy ? d.get.call(G) : d.value);
    };
    get.lazy = true;
    if (SCOPE_MEMBERS.has(k)) { replaceable(SCOPE, k, get); continue; }
    lazyNames.add(k);
    Object.defineProperty(G, k, { get, set(value) { Object.defineProperty(G, k, { value, writable: true, enumerable: true, configurable: true }); }, configurable: true });
  }
};
lazy('wasm', 'WebAssembly');
lazy('intl', 'Intl');
lazy('idb', 'indexedDB IDBFactory IDBRequest IDBOpenDBRequest IDBDatabase IDBTransaction IDBObjectStore IDBIndex IDBCursor IDBCursorWithValue IDBKeyRange IDBVersionChangeEvent');
lazy('canvas', 'OffscreenCanvas OffscreenCanvasRenderingContext2D ImageBitmapRenderingContext ImageData ImageBitmap Path2D CanvasGradient CanvasPattern TextMetrics createImageBitmap');
lazy('webgl', 'WebGLRenderingContext WebGL2RenderingContext WebGLObject WebGLBuffer WebGLTexture WebGLShader WebGLProgram WebGLFramebuffer WebGLRenderbuffer WebGLUniformLocation WebGLActiveInfo WebGLShaderPrecisionFormat WebGLVertexArrayObject WebGLSampler WebGLQuery WebGLSync WebGLTransformFeedback WebGLContextEvent');
lazy('codecs', 'VideoFrame VideoColorSpace AudioData EncodedVideoChunk EncodedAudioChunk' + (W.meta()[7] ? ' VideoDecoder VideoEncoder AudioDecoder AudioEncoder ImageDecoder ImageTrack ImageTrackList' : ''));
lazy('ws', 'WebSocket EventSource CloseEvent');
lazy('geometry', 'DOMRectReadOnly DOMRect DOMPointReadOnly DOMPoint DOMQuad DOMMatrixReadOnly DOMMatrix');
lazy('crypto', 'crypto Crypto CryptoKey SubtleCrypto');
lazy('performance', 'performance Performance PerformanceEntry PerformanceMark PerformanceMeasure PerformanceResourceTiming');
lazy('observer', 'PerformanceObserver PerformanceObserverEntryList');
lazy('locks', 'Lock LockManager');
lazy('connection', 'NetworkInformation');
lazy('storage', 'StorageManager');
lazy('uadata', 'NavigatorUAData');
lazy('fonts', 'fonts FontFace FontFaceSet');
lazy('violation', 'SecurityPolicyViolationEvent');
lazy('trustedtypes', 'trustedTypes TrustedHTML TrustedScript TrustedScriptURL TrustedTypePolicy TrustedTypePolicyFactory');
I.cspViolation = (_, init) => { loadChunk('violation'); I.violationEvent(G, init); };
// (The engine's own versions would hide the scope's; `SharedArrayBuffer` comes back
// where there is cross-origin isolation.)
for (const k of ['performance', 'queueMicrotask', 'atob', 'btoa', 'navigator', 'SharedArrayBuffer']) delete G[k];
// The page chunks the parts come from read the document's timings here.
const timeOrigin = Date.now() - W.now();
W.timeOrigin = () => timeOrigin;
W.perfPaintTimes = W.perfResources = () => null;
W.perfClearResources = W.perfSetLimit = () => {};

// Locale-sensitive built-ins through `Intl`, as in the document (QuickJS's
// own ignore locales and options).
{
  const II = () => { if (!I.IntlInternals) loadChunk('intl'); return I.IntlInternals; };
  const fmt = (kind, d) => (l, o) => new (II()[kind])(l, o, d);
  const num = fmt('NumberFormat'), dtAll = fmt('DateTimeFormat', 'all'), dtDate = fmt('DateTimeFormat', 'date'), dtTime = fmt('DateTimeFormat', 'time');
  defineProps(Number.prototype, { toLocaleString(l, o) { return num(l, o).format(Number.prototype.valueOf.call(this)); } });
  defineProps(Date.prototype, {
    toLocaleString(l, o) { return Number.isNaN(+this) ? 'Invalid Date' : dtAll(l, o).format(this); },
    toLocaleDateString(l, o) { return Number.isNaN(+this) ? 'Invalid Date' : dtDate(l, o).format(this); },
    toLocaleTimeString(l, o) { return Number.isNaN(+this) ? 'Invalid Date' : dtTime(l, o).format(this); },
  });
}

// ---------------------------------------------------------------------------
// Console, timers, microtasks.
// ---------------------------------------------------------------------------
const console = {
  log(...a) { W.console(1, formatArgs(a)); },
  info(...a) { W.console(2, formatArgs(a)); },
  debug(...a) { W.console(0, formatArgs(a)); },
  warn(...a) { W.console(3, formatArgs(a)); },
  error(...a) { W.console(4, formatArgs(a)); },
  trace(...a) { W.console(0, formatArgs(a)); },
  dir(v) { W.console(1, fmt(v)); },
  dirxml(v) { W.console(1, fmt(v)); },
  assert(c, ...a) { if (!c) W.console(4, 'Assertion failed: ' + formatArgs(a)); },
  group(...a) { if (a.length) W.console(1, formatArgs(a)); },
  groupCollapsed(...a) { if (a.length) W.console(1, formatArgs(a)); },
  groupEnd() {},
  table(v) { W.console(1, fmt(v)); },
  count() {},
  countReset() {},
  time() {},
  timeEnd() {},
  timeLog() {},
};
const timers = new Map();
function addTimer(fn, delay, repeat, args) {
  const src = typeof fn === 'function' ? null : I.sink ? I.sink.timer(fn, repeat ? 'setInterval' : 'setTimeout') : String(fn);
  const run = src === null ? () => { Reflect.apply(fn, G, args); } : W.cspTimer(src) ? () => { W.evalPass(); evaluate(src); } : () => {};
  const id = W.setTimer(Number(delay) || 0, repeat);
  timers.set(id, { run, repeat });
  return id;
}
function setTimeout(handler, ...[delay, ...args]) { return addTimer(handler, delay, false, args); }
function setInterval(handler, ...[delay, ...args]) { return addTimer(handler, delay, true, args); }
function clearTimer(id) {
  id = Number(id) || 0;
  timers.delete(id);
  W.clearTimer(id);
}
function queueMicrotask(cb) {
  if (typeof cb !== 'function') throw new TypeError("Failed to execute 'queueMicrotask': The callback provided as parameter 1 is not a function.");
  Promise.resolve().then(() => {
    try { cb(); } catch (e) { report(e); }
  });
}

// ---------------------------------------------------------------------------
// Lazily shared APIs: URL/URLSearchParams/TextEncoder/TextDecoder and the
// fetch/XHR/Blob chunk (same source as the document realm).
// ---------------------------------------------------------------------------
for (const name of ['url', 'net', 'streams', 'worker']) {
  try {
    const exports = W.chunk(name, I, W);
    // Shared and service workers cannot start workers, and a service worker
    // has no `XMLHttpRequest`.
    const kind = W.meta()[6];
    if (name === 'worker' && kind !== 'dedicated') delete exports.Worker;
    if (name === 'net' && kind === 'service') for (const k of ['XMLHttpRequest', 'XMLHttpRequestEventTarget', 'XMLHttpRequestUpload']) delete exports[k];
    shape(exports, name);
    expose(exports);
  } catch (e) {
    throw new Error(`loading chunk ${name}: ${e}`);
  }
}
I.structuredCloneLite = v => I.deserialize(I.serialize(v));

const meta = W.meta();
const parts = W.urlParse(meta[0], null);

// ---------------------------------------------------------------------------
// Worker global scope objects.
// ---------------------------------------------------------------------------
class WorkerLocation {
  constructor() { illegal(); }
  toString() { return this.href; }
}
tag(WorkerLocation, 'WorkerLocation');
for (const [i, name] of ['href', 'origin', 'protocol', 'username', 'password', 'host', 'hostname', 'port', 'pathname', 'search', 'hash'].entries()) {
  if (name !== 'username' && name !== 'password') getters(WorkerLocation.prototype, { [name]() { return parts[i]; } });
}
const location = Object.create(WorkerLocation.prototype);

class WorkerNavigator { constructor() { illegal(); } }
tag(WorkerNavigator, 'WorkerNavigator');
const part = (chunk, key) => () => { loadChunk(chunk); return I[key]; };
getters(WorkerNavigator.prototype, {
  userAgent() { return meta[3]; },
  appVersion() { return String(meta[3]).slice(8); },
  appName() { return 'Netscape'; },
  appCodeName() { return 'Mozilla'; },
  product() { return 'Gecko'; },
  platform() { return 'Win32'; },
  language() { return languages[0]; },
  languages() { return languages; },
  onLine() { return true; },
  hardwareConcurrency() { return meta[4]; },
  deviceMemory() { return meta[8]; },
  mediaCapabilities() { return mediaCapabilities; },
  locks: part('locks', 'locks'),
  connection: part('connection', 'connection'),
  storage: part('storage', 'storageManager'),
});
// (Only a Chrome user agent comes with client hints, as in the document.)
if (/ Chrome\//.test(meta[3])) getters(WorkerNavigator.prototype, { userAgentData: part('uadata', 'uaData') });
// `navigator.mediaCapabilities` (decoding answers from the media engine).
class MediaCapabilities { constructor() { illegal(); } }
tag(MediaCapabilities, 'MediaCapabilities');
members(MediaCapabilities.prototype, {
  decodingInfo(config) {
    if (!config || typeof config !== 'object' || (!config.video && !config.audio)) {
      return Promise.reject(new TypeError("Failed to execute 'decodingInfo' on 'MediaCapabilities': The provided value is not a valid MediaDecodingConfiguration."));
    }
    const types = [config.video, config.audio].filter(Boolean).map(c => String(c.contentType || ''));
    const ok = types.every(t => W.isTypeSupported(t) && !/^\s*video\/mp2t/i.test(t));
    return Promise.resolve({ supported: ok, smooth: ok, powerEfficient: ok && types.every(t => W.powerEfficient(t)), configuration: config });
  },
  encodingInfo(config) { return Promise.resolve({ supported: false, smooth: false, powerEfficient: false, configuration: config }); },
});
const mediaCapabilities = Object.create(MediaCapabilities.prototype);
const language = W.language();
const languages = Object.freeze([language, language.split('-')[0]]);
const navigator = Object.create(WorkerNavigator.prototype);

function close() {
  W.close();
}
function importScripts(...urls) {
  if (meta[5]) throw new TypeError("Failed to execute 'importScripts' on 'WorkerGlobalScope': Module scripts don't support importScripts().");
  for (const u of urls) W.importScript(I.sink ? I.sink.url(u, 'WorkerGlobalScope', 'importScripts') : String(u));
}
const needArgs = (n, name) => { if (!n) throw new TypeError(`Failed to execute '${name}' on 'WorkerGlobalScope': 1 argument required, but only 0 present.`); };
function structuredClone(value, options = undefined) {
  needArgs(arguments.length, 'structuredClone');
  return I.structuredClone(value, options, "'structuredClone' on 'WorkerGlobalScope'");
}
function atob(data) { needArgs(arguments.length, 'atob'); return W.atob(String(data)); }
function btoa(data) { needArgs(arguments.length, 'btoa'); return W.btoa(String(data)); }
function reportError(e) { needArgs(arguments.length, 'reportError'); report(e); }

// Blocking reads, only for workers.
class FileReaderSync {}
tag(FileReaderSync, 'FileReaderSync');
const blobBytes = (b, name) => {
  if (!(b instanceof I.Blob)) throw new TypeError(`Failed to execute '${name}' on 'FileReaderSync': parameter 1 is not of type 'Blob'.`);
  return b[KEY].bytes;
};
const binary = bytes => { let s = ''; for (let i = 0; i < bytes.length; i += 8192) s += String.fromCharCode.apply(null, bytes.subarray(i, i + 8192)); return s; };
defineProps(FileReaderSync.prototype, {
  readAsText(blob, encoding = 'utf-8') { return new TextDecoder(encoding).decode(blobBytes(blob, 'readAsText')); },
  readAsArrayBuffer(blob) { return blobBytes(blob, 'readAsArrayBuffer').slice().buffer; },
  readAsBinaryString(blob) { return binary(blobBytes(blob, 'readAsBinaryString')); },
  readAsDataURL(blob) { const b = W.btoa(binary(blobBytes(blob, 'readAsDataURL'))); return `data:${blob.type || 'application/octet-stream'};base64,${b}`; },
});

getters(SCOPE, {
  self() { return G; },
  location() { return location; },
  navigator() { return navigator; },
  isSecureContext() { return meta[7]; },
  crossOriginIsolated() { return meta[9]; },
});
replaceable(SCOPE, 'origin', () => meta[1]);
members(SCOPE, {
  atob, btoa, importScripts, queueMicrotask, reportError, structuredClone, setTimeout, setInterval,
  clearTimeout(id) { clearTimer(id); }, clearInterval(id) { clearTimer(id); },
});
const handlers = (o, types) => getters(o, Object.fromEntries(types.map(type => ['on' + type, [
  () => getHandler(G, type), v => setHandler(G, type, v),
]])));
handlers(SCOPE, ['error', 'languagechange', 'rejectionhandled', 'unhandledrejection']);
shape({ EventTarget, Event, MessageEvent, ErrorEvent, ProgressEvent, CustomEvent, PromiseRejectionEvent, WorkerGlobalScope, WorkerLocation, WorkerNavigator, MediaCapabilities, FileReaderSync }, '');
defineProps(G, {
  EventTarget, Event, MessageEvent, ErrorEvent, ProgressEvent, CustomEvent, PromiseRejectionEvent,
  WorkerGlobalScope, WorkerLocation, WorkerNavigator, MediaCapabilities, FileReaderSync, console,
});
// The global's own class and what only it has: `kind` is its interface.
I.setScope = (kind, own, types) => {
  const C = { [kind]: class extends WorkerGlobalScope { constructor() { illegal(); } } }[kind];
  tag(C, kind);
  defineProps(G, { [kind]: C });
  // The engine tags every global `Window` and has an error class of its own.
  delete G[Symbol.toStringTag];
  delete G.InternalError;
  Object.setPrototypeOf(G, C.prototype);
  members(G, own);
  handlers(G, types);
};
// Dedicated workers animate too (frames at ~60 Hz on timers). Callbacks that
// callbacks drawing WebGL asked for (`drawing`) are paced by `I.glLoop`.
const rafs = new Map(), drawing = new Map();
let rafSeq = 0;
const armFrame = (id, ms) => { rafs.get(id).timer = setTimeout(() => runFrame(id), ms); };
function runFrame(id) {
  const loop = drawing.get(id) || 0, gl = I.glLoop;
  const wait = loop ? gl.wait(loop) : 0;
  if (wait > 0) { armFrame(id, Math.ceil(wait)); return; }
  const { callback } = rafs.get(id), before = rafSeq;
  rafs.delete(id);
  drawing.delete(id);
  if (gl) gl.start();
  try { callback(G.performance.now()); } finally {
    const next = gl ? gl.finish(loop) : 0;
    if (next) {
      let waits = false;
      for (let n = before + 1; n <= rafSeq; n++) if (rafs.has(n)) { drawing.set(n, next); waits = true; }
      if (!waits) gl.end(next);
    }
  }
}
// They may run sooner than their timer says.
I.glWake = () => {
  if (I.glLoop) I.glLoop.woken();
  for (const id of drawing.keys()) { clearTimer(rafs.get(id).timer); armFrame(id, 0); }
};
const POST = "'postMessage' on 'DedicatedWorkerGlobalScope'";
if (meta[6] === 'dedicated') {
  replaceable(G, 'name', () => meta[2]);
  I.setScope('DedicatedWorkerGlobalScope', {
    postMessage(message, ...[transfer]) {
      if (!arguments.length) throw new TypeError(`Failed to execute ${POST}: 1 argument required, but only 0 present.`);
      W.postMessage(I.packMessage(message, transfer, POST, null));
    },
    close,
    requestAnimationFrame(callback) {
      if (typeof callback !== 'function') throw new TypeError("Failed to execute 'requestAnimationFrame' on 'DedicatedWorkerGlobalScope': parameter 1 is not of type 'Function'.");
      const id = ++rafSeq;
      rafs.set(id, { callback, timer: 0 });
      armFrame(id, 16);
      return id;
    },
    cancelAnimationFrame(id) { id = +id; if (rafs.has(id)) { clearTimer(rafs.get(id).timer); rafs.delete(id); if (drawing.has(id)) { I.glLoop.end(drawing.get(id)); drawing.delete(id); } } },
  }, ['message', 'messageerror']);
} else if (meta[6] === 'shared') {
  replaceable(G, 'name', () => meta[2]);
  I.setScope('SharedWorkerGlobalScope', { close }, ['connect']);
} else if (meta[6] === 'worklet') {
  defineProps(G, { queueMicrotask, structuredClone });
}
// ---------------------------------------------------------------------------
// Rust event-loop hooks.
// ---------------------------------------------------------------------------
// Rejected promises already reported (`rejectionhandled` may follow).
const reported = new WeakMap();
const internals = {
  // (Called when the worker ends, see the `wasm` chunk.)
  get __lumenWasmRelease() { return I.__lumenWasmRelease; },
  // From the owner: origin '' and source null, as in Chrome (Cloudflare's
  // worker only evaluates messages that match exactly).
  message(packed) { I.deliverMessageTo(G, packed); },
  runTimer(id) {
    const t = timers.get(id);
    if (!t) return;
    if (!t.repeat) timers.delete(id);
    try { t.run(); } catch (e) { report(e); }
  },
  reportValue(v) { report(v); },
  connect(ticket) {
    const p = I.boundPort(ticket);
    const ev = new MessageEvent('connect', { source: p, ports: [p] });
    evs(ev).trusted = true;
    dispatch(G, ev);
  },
  reportRejection(p, r) {
    const hidden = W.mutedText(r);
    if (hidden !== null) { W.consoleError('Uncaught (in promise) ' + hidden, '', 0); return; }
    reported.set(p, r);
    const ev = new PromiseRejectionEvent('unhandledrejection', { cancelable: true, promise: p, reason: r });
    evs(ev).trusted = true;
    if (!dispatch(G, ev)) return;
    const info = errorInfo(r);
    W.consoleError('Uncaught (in promise) ' + info.text + info.stack, info.file, info.line);
  },
  rejectionHandled(p) {
    if (!reported.has(p)) return;
    const ev = new PromiseRejectionEvent('rejectionhandled', { promise: p, reason: reported.get(p) });
    evs(ev).trusted = true;
    reported.delete(p);
    dispatch(G, ev);
  },
  watch(p) { p.then(null, report); },
};
for (const k of ['netDone', 'netHead', 'netFail', 'workerMessage', 'workerError', 'workerLoadFailed', 'workerClosed', 'portMessage', 'portDone', 'broadcastMessage', 'glEvicted', 'glWake', 'codecEvent', 'cspViolation']) internals[k] = (...args) => I[k](...args);
for (const k of ['wsOpen', 'wsText', 'wsBinary', 'wsError', 'wsClose', 'esOpen', 'esMessage', 'esError', 'esFatal']) internals[k] = (...args) => I[k](...args);
// A service worker global: the extra chunks define `self.registration`,
// `clients`, the `fetch` event and the lifecycle hooks on `internals`.
if (W.swInfo && W.swInfo()) {
  loadChunk('swglobal');
  if (I.initServiceWorker) I.initServiceWorker(internals);
}
// An AudioWorkletGlobalScope: the `audioworklet` chunk (lazy.js) swaps the
// worker surface for the worklet one and adds the processor hooks.
if (W.workletInfo) {
  loadChunk('audioworklet');
  I.initWorklet(internals);
}
if (W.trustedRequired() !== null) loadChunk('trustedtypes');
internals;
}
