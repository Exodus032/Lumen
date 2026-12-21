// Dedicated worker global scope prelude. Evaluated once per worker realm,
// before the worker's script. The private native object comes in through
// `globalThis.__lumenWorker`; the block's completion value is the internals
// object the worker's Rust event loop drives (`message`, `runTimer`,
// `netDone`, `reportRejection`).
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
  for (const k of Object.keys(props)) Object.defineProperty(o, k, { value: props[k], writable: true, configurable: true, enumerable: false });
};
const getters = (o, map) => {
  for (const k of Object.keys(map)) {
    const d = map[k];
    Object.defineProperty(o, k, typeof d === 'function' ? { get: d, configurable: true, enumerable: true } : { get: d[0], set: d[1], configurable: true, enumerable: true });
  }
};
const domErr = (name, msg) => new DOMException(msg || name, name);

// ---------------------------------------------------------------------------
// Events (single target: no tree, no retargeting).
// ---------------------------------------------------------------------------
function evs(e) {
  const s = e && e[EV];
  if (!s) throw new TypeError('Illegal invocation');
  return s;
}
class Event {
  constructor(type, init) {
    if (arguments.length === 0) throw new TypeError("Failed to construct 'Event': 1 argument required");
    init = init || {};
    this[EV] = { type: String(type), bubbles: !!init.bubbles, cancelable: !!init.cancelable, composed: !!init.composed, target: null, current: null, phase: 0, stop: false, stopImm: false, canceled: false, passive: false, trusted: false, time: W.now(), dispatching: false };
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
  get isTrusted() { return evs(this).trusted; }
  get timeStamp() { return evs(this).time; }
  get returnValue() { return !evs(this).canceled; }
  set returnValue(v) { if (!v) this.preventDefault(); }
  get cancelBubble() { return evs(this).stop; }
  set cancelBubble(v) { if (v) evs(this).stop = true; }
  composedPath() { const s = evs(this); return s.dispatching && s.target != null ? [s.target] : []; }
  stopPropagation() { evs(this).stop = true; }
  stopImmediatePropagation() { const s = evs(this); s.stop = s.stopImm = true; }
  preventDefault() { const s = evs(this); if (s.cancelable && !s.passive) s.canceled = true; }
  initEvent(type, bubbles, cancelable) {
    const s = evs(this);
    if (s.dispatching) return;
    s.type = String(type); s.bubbles = !!bubbles; s.cancelable = !!cancelable; s.canceled = false; s.stop = s.stopImm = false;
  }
}
for (const [i, n] of ['NONE', 'CAPTURING_PHASE', 'AT_TARGET', 'BUBBLING_PHASE'].entries()) {
  Event[n] = i;
  Event.prototype[n] = i;
}
const evClass = (Base, name, fields) => {
  const keys = Object.keys(fields);
  const C = { [name]: class extends Base {
    constructor(type, init) {
      super(type, init);
      init = init || {};
      // (Platform events pass `[KEY]`: their members are exact, so a message
      // whose data is `undefined` keeps it.)
      for (const k of keys) Object.defineProperty(this, k, { value: init[k] !== undefined || (init[KEY] && k in init) ? init[k] : fields[k], enumerable: true, configurable: true });
    }
  } }[name];
  return C;
};
const illegal = () => { throw new TypeError('Illegal constructor'); };
const MessageEvent = evClass(Event, 'MessageEvent', { data: null, origin: '', lastEventId: '', source: null, ports: [] });
const ErrorEvent = evClass(Event, 'ErrorEvent', { message: '', filename: '', lineno: 0, colno: 0, error: null });
const ProgressEvent = evClass(Event, 'ProgressEvent', { lengthComputable: false, loaded: 0, total: 0 });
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
  addEventListener(type, cb, opts) {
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
  removeEventListener(type, cb, opts) {
    const t = this == null ? G : this;
    const list = t[LS] && t[LS].get(String(type));
    if (!list) return;
    const capture = !!(typeof opts === 'boolean' ? opts : (opts || {}).capture);
    const i = list.findIndex(l => l.cb === cb && l.capture === capture && !l.handler);
    if (i >= 0) { list[i].removed = true; list.splice(i, 1); }
  }
  dispatchEvent(ev) {
    if (evs(ev).dispatching) throw domErr('InvalidStateError', 'The event is already being dispatched.');
    return dispatch(this, ev);
  }
}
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
      let ret;
      if (ev.type === 'error' && t === G && ev instanceof ErrorEvent) ret = fn.call(t, ev.message, ev.filename, ev.lineno, ev.colno, ev.error);
      else ret = fn.call(t, ev);
      if (ret === false) ev.preventDefault();
    };
    EventTarget.prototype.addEventListener.call(t, type, h.l);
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
const handlerProxy = new Proxy(EventTarget.prototype, {
  get(t, k, r) { const type = handlerType(k); return type ? getHandler(r, type) : Reflect.get(t, k, r); },
  set(t, k, v, r) { const type = handlerType(k); if (!type) return Reflect.set(t, k, v, r); setHandler(r, type, v); return true; },
  has(t, k) { return handlerType(k) !== null || Reflect.has(t, k); },
  getPrototypeOf() { return EventTarget.prototype; },
});

// ---------------------------------------------------------------------------
// Uncaught errors: worker `error` event, then the page's `Worker.onerror`.
// ---------------------------------------------------------------------------
let reporting = false;
function fmt(v) {
  if (typeof v === 'string') return v;
  if (v === undefined) return 'undefined';
  if (v === null) return 'null';
  if (v instanceof Error || (typeof v.name === 'string' && typeof v.message === 'string' && 'stack' in v)) {
    return (v.name || 'Error') + ': ' + v.message;
  }
  if (typeof v === 'object') {
    try { return JSON.stringify(v); } catch (_) { return String(v); }
  }
  return String(v);
}
function formatArgs(args) {
  return args.map(fmt).join(' ');
}
function errorInfo(e) {
  let text, file = '', line = 0, col = 0;
  if (e instanceof Error || (e && typeof e === 'object' && 'stack' in e && 'message' in e)) {
    text = `${e.name || 'Error'}: ${e.message}`;
    const stack = String(e.stack || '');
    for (const ln of stack.split('\n')) {
      const m = /(?:\(|at )([^()\s]+):(\d+):(\d+)\)?\s*$/.exec(ln);
      if (m && !m[1].startsWith('lumen:')) { file = m[1]; line = +m[2]; col = +m[3]; break; }
    }
  } else {
    try { text = typeof e === 'string' ? e : fmt(e); } catch (_) { text = 'exception'; }
  }
  return { text, file, line, col };
}
function report(e) {
  const info = errorInfo(e);
  let handled = false;
  if (!reporting) {
    reporting = true;
    try {
      const ev = new ErrorEvent('error', { cancelable: true, message: 'Uncaught ' + info.text, filename: info.file, lineno: info.line, colno: info.col, error: e });
      ev[EV].trusted = true;
      handled = !dispatch(G, ev);
    } catch (_) {
    } finally {
      reporting = false;
    }
  }
  if (!handled) {
    let wire = null;
    try { if (I.serialize) wire = I.serialize(e); } catch (_) {}
    W.error('Uncaught ' + info.text, info.file, info.line, info.col, wire);
  }
}
const loadedChunks = new Set();
// Lazy chunks a worker realm can use: WebAssembly, Intl, IndexedDB (all its
// own JS), canvas 2D (transferred `OffscreenCanvas`/`ImageBitmap`) and the
// service worker global surface; `util` holds helpers shared chunks use.
const WORKER_CHUNKS = new Set(['wasm', 'intl', 'idb', 'canvas', 'swglobal', 'util', 'audioworklet']);
function loadChunk(name) {
  // Everything else a worker needs (url, net, streams, worker) is evaluated
  // eagerly below; page-only chunks (win) stay unavailable here.
  if (!WORKER_CHUNKS.has(name) || loadedChunks.has(name)) return;
  loadedChunks.add(name);
  globalThis.__lumenChunk = [I, W];
  const exports = W.chunk(name);
  for (const k of Object.keys(exports)) defineProps(G, { [k]: exports[k] });
}
const I = { KEY, ID: Symbol('id'), Event, EventTarget, MessageEvent, ErrorEvent, ProgressEvent, dispatch, evs, domErr, illegal, evClass, defineProps, getters, report, handlerProxy, getHandler, setHandler, loadChunk, serialize: null, deserialize: null, netDone: null };
// Lazy `WebAssembly` (the `wasm` chunk), like the document's Window getter:
// only workers that use it pay for wasmi and the chunk.
Object.defineProperty(G, 'WebAssembly', {
  configurable: true,
  get() {
    loadChunk('wasm');
    const d = Object.getOwnPropertyDescriptor(G, 'WebAssembly');
    return d && d.value;
  },
});

// Lazy `IndexedDB` (its own in-realm JS, as in the document).
Object.defineProperty(G, 'indexedDB', {
  configurable: true, enumerable: true,
  get() {
    loadChunk('idb');
    const d = Object.getOwnPropertyDescriptor(G, 'indexedDB');
    return d && d.value;
  },
});

// Lazy canvas globals (the `canvas` chunk): WordPress detects emoji support
// with an `OffscreenCanvas` in a worker.
for (const k of ['OffscreenCanvas', 'ImageData', 'ImageBitmap', 'Path2D', 'CanvasGradient', 'CanvasPattern', 'TextMetrics', 'createImageBitmap']) {
  Object.defineProperty(G, k, {
    configurable: true,
    get() {
      loadChunk('canvas');
      const d = Object.getOwnPropertyDescriptor(G, k);
      return d && (d.get ? undefined : d.value);
    },
  });
}

// Lazy `Intl` (the `intl` chunk over the system ICU), as in the document.
Object.defineProperty(G, 'Intl', {
  configurable: true,
  get() {
    loadChunk('intl');
    const d = Object.getOwnPropertyDescriptor(G, 'Intl');
    return d && d.value;
  },
});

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
function makeTimer(repeat) {
  return function (fn, delay, ...args) {
    if (typeof fn !== 'function') {
      const src = String(fn);
      fn = () => (0, eval)(src);
    } else if (args.length) {
      const f = fn;
      fn = () => f(...args);
    }
    const id = W.setTimer(Number(delay) || 0, repeat);
    timers.set(id, fn);
    return id;
  };
}
const setTimeout = makeTimer(false);
const setInterval = makeTimer(true);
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
G.__lumenChunk = [I, W];
try {
  const exports = W.chunk('url');
  for (const k of Object.keys(exports)) defineProps(G, { [k]: exports[k] });
} catch (e) {
  throw new Error('loading chunk url: ' + e);
}
G.__lumenChunk = [I, W];
try {
  const exports = W.chunk('net');
  for (const k of Object.keys(exports)) defineProps(G, { [k]: exports[k] });
} catch (e) {
  throw new Error('loading chunk net: ' + e);
}
G.__lumenChunk = [I, W];
try {
  const exports = W.chunk('streams');
  for (const k of Object.keys(exports)) defineProps(G, { [k]: exports[k] });
} catch (e) {
  throw new Error('loading chunk streams: ' + e);
}
G.__lumenChunk = [I, W];
try {
  const exports = W.chunk('worker');
  for (const k of Object.keys(exports)) defineProps(G, { [k]: exports[k] });
} catch (e) {
  throw new Error('loading chunk worker: ' + e);
}

I.structuredCloneLite = v => I.deserialize(I.serialize(v));

const meta = W.meta();
const parts = W.urlParse(meta[0], null);

// ---------------------------------------------------------------------------
// Worker global scope objects.
// ---------------------------------------------------------------------------
class Location {
  toString() { return this.href; }
}
for (const [i, name] of ['href', 'origin', 'protocol', 'username', 'password', 'host', 'hostname', 'port', 'pathname', 'search', 'hash'].entries()) {
  Object.defineProperty(Location.prototype, name, { get() { return parts[i]; }, enumerable: true, configurable: true });
}
const location = Object.create(Location.prototype);

class WorkerNavigator {
  get userAgent() { return meta[3]; }
  get appVersion() { return String(meta[3]).slice(8); }
  get appName() { return 'Netscape'; }
  get appCodeName() { return 'Mozilla'; }
  get product() { return 'Gecko'; }
  get productSub() { return '20030107'; }
  get vendor() { return ''; }
  get vendorSub() { return ''; }
  get platform() { return 'Win32'; }
  get language() { return 'en-US'; }
  get languages() { return languages; }
  get onLine() { return true; }
  get hardwareConcurrency() { return meta[4]; }
  get maxTouchPoints() { return 0; }
  get doNotTrack() { return null; }
  get webdriver() { return false; }
  get mediaCapabilities() { return mediaCapabilities; }
}
// `navigator.mediaCapabilities` (decoding answers from the media engine).
const mediaCapabilities = {
  decodingInfo(config) {
    if (!config || typeof config !== 'object' || (!config.video && !config.audio)) {
      return Promise.reject(new TypeError("Failed to execute 'decodingInfo' on 'MediaCapabilities': The provided value is not a valid MediaDecodingConfiguration."));
    }
    const ok = [config.video, config.audio].every(c => !c || W.isTypeSupported(String(c.contentType || '')));
    return Promise.resolve({ supported: ok, smooth: ok, powerEfficient: ok, configuration: config });
  },
  encodingInfo(config) { return Promise.resolve({ supported: false, smooth: false, powerEfficient: false, configuration: config }); },
};
const languages = Object.freeze(['en-US', 'en']);
const navigator = Object.create(WorkerNavigator.prototype);

const performance = {
  now() { return W.now(); },
  get timeOrigin() { return Date.now() - W.now(); },
  mark() {},
  measure() {},
  clearMarks() {},
  clearMeasures() {},
  getEntries() { return []; },
  getEntriesByName() { return []; },
  getEntriesByType() { return []; },
  toJSON() { return { timeOrigin: this.timeOrigin }; },
};

function latin1(u8) {
  let s = '';
  for (let i = 0; i < u8.length; i += 8192) s += String.fromCharCode.apply(null, u8.subarray(i, i + 8192));
  return s;
}
const crypto = {
  getRandomValues(a) {
    if (!ArrayBuffer.isView(a)) throw new TypeError("Failed to execute 'getRandomValues' on 'Crypto': parameter 1 is not of type 'ArrayBufferView'.");
    if (a.byteLength > 65536) throw domErr('QuotaExceededError');
    new Uint8Array(a.buffer, a.byteOffset, a.byteLength).set(new Uint8Array(W.random(a.byteLength)));
    return a;
  },
  randomUUID() {
    const b = new Uint8Array(W.random(16));
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    const h = [...b].map(x => x.toString(16).padStart(2, '0')).join('');
    return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
  },
  subtle: undefined,
};

function postMessage(data, ...[transfer]) {
  if (!arguments.length) throw new TypeError("Failed to execute 'postMessage' on 'DedicatedWorkerGlobalScope': 1 argument required, but only 0 present.");
  W.postMessage(I.packMessage(I.serialize(data, transfer)));
}
function close() {
  W.close();
}
function importScripts(...urls) {
  if (meta[5]) throw new TypeError("Failed to execute 'importScripts' on 'WorkerGlobalScope': Module scripts don't support importScripts().");
  for (const u of urls) W.importScript(String(u));
}
function structuredClone(v, opts) {
  return I.deserialize(I.serialize(v, opts && opts.transfer));
}
function atob(s) { return W.atob(String(s)); }
function btoa(s) { return W.btoa(String(s)); }

const portMap = new Map();
const bcs = new Map();
I.ports = portMap;
I.bcs = bcs;
I.isPort = v => !!v && typeof v === 'object' && v[KEY] && typeof v[KEY].id === 'number' && typeof v.start === 'function';
const makePort = id => {
  const p = Object.create(MessagePort.prototype);
  p[KEY] = { id, closed: false };
  portMap.set(id, p);
  return p;
};
I.makePort = makePort;
class MessagePort extends EventTarget {
  constructor() { super(); throw new TypeError('Illegal constructor'); }
  postMessage(data, ...[transfer]) {
    if (!arguments.length) throw new TypeError("Failed to execute 'postMessage' on 'MessagePort': 1 argument required, but only 0 present.");
    const k = this[KEY];
    if (k.closed) return;
    W.portPost(k.id, I.packMessage(I.serialize(data, transfer)));
  }
  start() {}
  close() {
    const k = this[KEY];
    if (k.closed) return;
    k.closed = true;
    portMap.delete(k.id);
    W.portClose(k.id);
  }
}
Object.setPrototypeOf(MessagePort.prototype, handlerProxy);
class MessageChannel {
  constructor() {
    const ids = W.portPair();
    this[KEY] = [makePort(ids[0]), makePort(ids[1])];
  }
  get port1() { return this[KEY][0]; }
  get port2() { return this[KEY][1]; }
}
class BroadcastChannel extends EventTarget {
  constructor(name) {
    super();
    const n = String(name);
    this[KEY] = { id: W.broadcastCreate(n), name: n, closed: false };
    bcs.set(this[KEY].id, this);
  }
  get name() { return this[KEY].name; }
  postMessage(data) {
    if (!arguments.length) throw new TypeError("Failed to execute 'postMessage' on 'BroadcastChannel': 1 argument required, but only 0 present.");
    const k = this[KEY];
    if (k.closed) throw domErr('InvalidStateError', 'Channel is closed');
    W.broadcastPost(k.id, I.serialize(data));
  }
  close() {
    const k = this[KEY];
    if (k.closed) return;
    k.closed = true;
    bcs.delete(k.id);
    W.broadcastClose(k.id);
  }
}
Object.setPrototypeOf(BroadcastChannel.prototype, handlerProxy);
I.portMessage = (id, wire) => {
  const p = portMap.get(id);
  if (!p) return;
  let msg;
  try { msg = I.unpackMessage(wire); } catch (_) { dispatch(p, new MessageEvent('messageerror', { data: null })); return; }
  const ev = new MessageEvent('message', { [I.KEY]: 1, data: msg.data, ports: msg.ports });
  evs(ev).trusted = true;
  dispatch(p, ev);
};
I.portClosed = id => {
  const p = portMap.get(id);
  if (p) { p[KEY].closed = true; portMap.delete(id); }
};
I.broadcastMessage = (id, wire, origin) => {
  const c = bcs.get(id);
  if (!c) return;
  const ev = new MessageEvent('message', { [I.KEY]: 1, data: I.deserialize(wire), origin });
  evs(ev).trusted = true;
  dispatch(c, ev);
};

class WorkerGlobalScope extends EventTarget {}
Object.setPrototypeOf(WorkerGlobalScope.prototype, handlerProxy);
class DedicatedWorkerGlobalScope extends WorkerGlobalScope {
  get name() { return meta[2]; }
  get location() { return location; }
  get navigator() { return navigator; }
  get performance() { return performance; }
  get crypto() { return crypto; }
  get console() { return console; }
}
class SharedWorkerGlobalScope extends WorkerGlobalScope {
  get name() { return meta[2]; }
  get location() { return location; }
  get navigator() { return navigator; }
  get performance() { return performance; }
  get crypto() { return crypto; }
  get console() { return console; }
}
const GLOBAL_SCOPE = meta[6] ? SharedWorkerGlobalScope : DedicatedWorkerGlobalScope;
// The engine tags every global `Window`.
Object.defineProperty(G, Symbol.toStringTag, { value: meta[6] ? 'SharedWorkerGlobalScope' : 'DedicatedWorkerGlobalScope', configurable: true });
let protoSet = false;
try {
  Object.setPrototypeOf(G, GLOBAL_SCOPE.prototype);
  protoSet = Object.getPrototypeOf(G) === GLOBAL_SCOPE.prototype;
} catch (_) {
  protoSet = false;
}
if (!protoSet) {
  defineProps(G, {
    addEventListener: EventTarget.prototype.addEventListener,
    removeEventListener: EventTarget.prototype.removeEventListener,
    dispatchEvent: EventTarget.prototype.dispatchEvent,
  });
  for (const type of ['message', 'messageerror', 'error', 'connect']) {
    Object.defineProperty(G, 'on' + type, {
      get() { return getHandler(G, type); },
      set(v) { setHandler(G, type, v); },
      configurable: true,
      enumerable: true,
    });
  }
}
defineProps(G, {
  EventTarget, Event, MessageEvent, ErrorEvent, ProgressEvent, CustomEvent,
  WorkerGlobalScope, DedicatedWorkerGlobalScope, SharedWorkerGlobalScope, Location, WorkerNavigator, MessagePort, MessageChannel, BroadcastChannel,
  self: G,
  postMessage, close, importScripts, setTimeout, setInterval,
  clearTimeout: clearTimer, clearInterval: clearTimer,
  queueMicrotask, structuredClone, atob, btoa, console, navigator, location, performance, crypto,
  // Dedicated workers animate too (frames at ~60 Hz on timers).
  requestAnimationFrame(cb) { return setTimeout(() => cb(performance.now()), 16); },
  cancelAnimationFrame(id) { clearTimer(id); },
});
Object.defineProperty(G, 'isSecureContext', {
  get() { return String(meta[1]).startsWith('https:') || /^http:\/\/(localhost|127\.0\.0\.1)(:|$)/.test(meta[1]); },
  configurable: true, enumerable: true,
});
Object.defineProperty(G, 'crossOriginIsolated', { get() { return false; }, configurable: true, enumerable: true });

// ---------------------------------------------------------------------------
// Rust event-loop hooks.
// ---------------------------------------------------------------------------
const internals = {
  mark() {},
  sweep() {},
  message(wire) {
    let msg;
    try {
      msg = I.unpackMessage(wire);
    } catch (e) {
      report(e);
      dispatch(G, new MessageEvent('messageerror', { data: null }));
      return;
    }
    // From the owner page: origin '' and source null, as in Chrome
    // (Cloudflare's worker only evaluates messages that match exactly).
    const ev = new MessageEvent('message', { [I.KEY]: 1, data: msg.data, ports: msg.ports });
    evs(ev).trusted = true;
    dispatch(G, ev);
  },
  runTimer(id) {
    const fn = timers.get(id);
    if (!fn) return;
    try { fn(); } catch (e) { report(e); }
  },
  netDone(id, res) { I.netDone(id, res); },
  workerMessage(id, wire) { I.workerMessage(id, wire); },
  portMessage(id, wire) { I.portMessage(id, wire); },
  portClosed(id) { I.portClosed(id); },
  broadcastMessage(id, wire, origin) { I.broadcastMessage(id, wire, origin); },
  workerError(id, message, filename, line, col, wire) {
    I.workerError(id, message, filename, line, col, wire);
  },
  workerClosed(id) { I.workerClosed(id); },
  reportValue(v) { report(v); },
  connect(port) {
    W.portBind(port);
    dispatch(G, new MessageEvent('connect', { ports: [makePort(port)] }));
  },
  reportRejection(p, r) {
    try {
      const ev = new Event('unhandledrejection', { cancelable: true });
      Object.defineProperties(ev, { promise: { value: p }, reason: { value: r } });
      ev[EV].trusted = true;
      if (!dispatch(G, ev)) {
        const info = errorInfo(r);
        W.error('Uncaught (in promise) ' + info.text, info.file, info.line, info.col, null);
      }
    } catch (e) {
      report(e);
    }
  },
  watch(p) { p.then(null, report); },
};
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
internals;
}
