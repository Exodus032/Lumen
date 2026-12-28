//# chunk streams
'use strict';
{
const { I, N } = this;
const { KEY, defineProps, getters, domErr, illegal } = I;
const G = globalThis;
const S = Symbol('lumen.stream');
const C = Symbol('lumen.ctrl');
// The transform behind a text or codec stream.
const ENDS = Symbol('ends');

const isObject = v => v !== null && (typeof v === 'object' || typeof v === 'function');
const isFn = f => typeof f === 'function';
const typeErr = msg => new TypeError(msg);
const rangeErr = msg => new RangeError(msg);
// Promises as the specification uses them, whatever the page did to theirs.
const { then } = Promise.prototype, { apply } = Reflect;
const nothing = () => {};
const resolved = v => new Promise(r => r(v));
const rejected = e => new Promise((_, r) => r(e));
const after = (p, f, r) => apply(then, p, [f, r]);
// (A stream that fails with nobody watching is not an unhandled rejection.)
const quiet = p => { after(p, undefined, nothing); return p; };
const later = f => { after(resolved(), f); };
const pair = () => {
  const d = { promise: null, resolve: null, reject: null, pending: true };
  d.promise = new Promise((res, rej) => { d.resolve = v => { d.pending = false; res(v); }; d.reject = e => { d.pending = false; rej(e); }; });
  return d;
};
const settled = v => { const d = pair(); d.resolve(v); return d; };
const failed = e => { const d = pair(); quiet(d.promise); d.reject(e); return d; };
// A promise that may be settled already becomes a rejected one.
const fail = (d, e) => { if (d.pending) { quiet(d.promise); d.reject(e); return d; } return failed(e); };
const { transfer } = ArrayBuffer.prototype;
const move = b => apply(transfer, b, []);
function toBytes(v) {
  if (v instanceof ArrayBuffer) return new Uint8Array(v.slice(0));
  if (ArrayBuffer.isView(v)) return new Uint8Array(v.buffer.slice(v.byteOffset, v.byteOffset + v.byteLength));
  throw typeErr('The provided value is not of type BufferSource');
}
// Members of a dictionary: functions called on it, `undefined` when absent.
const method = (o, k, what) => {
  const f = o === null ? undefined : o[k];
  if (f === undefined) return undefined;
  if (!isFn(f)) throw typeErr(`${what}: Failed to read the '${k}' property: The provided value is not a function.`);
  return (...a) => apply(f, o, a);
};
const promised = f => (f ? (...a) => { try { return resolved(f(...a)); } catch (e) { return rejected(e); } } : () => resolved());
const objectArg = (v, what) => { if (v === undefined) return null; if (!isObject(v)) throw typeErr(`${what}: parameter 1 is not of type 'Object'.`); return v; };
function strategyOf(v, what) {
  if (v === undefined || v === null) return { hwm: undefined, size: undefined };
  if (!isObject(v)) throw typeErr(`${what}: The provided value is not of type 'QueuingStrategy'.`);
  const hwm = v.highWaterMark, given = hwm === undefined ? undefined : Number(hwm), { size } = v;
  if (size !== undefined && !isFn(size)) throw typeErr(`${what}: Failed to read the 'size' property from 'QueuingStrategy': The provided value is not a function.`);
  return { hwm: given, size: size && (chunk => Number(apply(size, undefined, [chunk]))) };
}
const markOf = (strategy, def) => {
  if (strategy.hwm === undefined) return def;
  if (!(strategy.hwm >= 0)) throw rangeErr('A queuing strategy\'s highWaterMark property must be a nonnegative, non-NaN number');
  return strategy.hwm;
};
// Queues of the default controllers: [value, size] each.
const put = (c, value, size) => {
  if (!(size >= 0) || size === Infinity) throw rangeErr("The return value of a queuing strategy's size function must be a finite, non-NaN, non-negative number");
  c.queue.push([value, size]);
  c.total += size;
};
const take = c => { const [value, size] = c.queue.shift(); c.total = Math.max(0, c.total - size); return value; };
const drop = c => { c.queue = []; c.total = 0; };

// --- ReadableStream -------------------------------------------------------------
// (`s`: the state of a stream, `c` of its controller, `r` of its reader.)
const blankReadable = () => ({ state: 'readable', reader: null, stored: undefined, disturbed: false, c: null });
const waiting = s => (s.reader && !s.reader.byob ? s.reader.requests.length : 0);
const waitingInto = s => (s.reader && s.reader.byob ? s.reader.requests.length : 0);
function rsClose(s) {
  s.state = 'closed';
  const r = s.reader;
  if (!r) return;
  r.closed.resolve();
  if (!r.byob) for (const q of r.requests.splice(0)) q.close();
}
function rsError(s, e) {
  s.state = 'errored';
  s.stored = e;
  const r = s.reader;
  if (!r) return;
  quiet(r.closed.promise);
  r.closed.reject(e);
  for (const q of r.requests.splice(0)) q.error(e);
}
function rsCancel(s, reason) {
  s.disturbed = true;
  if (s.state === 'closed') return resolved();
  if (s.state === 'errored') return rejected(s.stored);
  rsClose(s);
  if (s.reader && s.reader.byob) for (const q of s.reader.requests.splice(0)) q.close(undefined);
  return after(s.c.cancelSteps(reason), nothing);
}
const canPut = c => !c.closing && c.s.state === 'readable';
const roomOf = c => (c.s.state === 'errored' ? null : c.s.state === 'closed' ? 0 : c.hwm - c.total);
function wantsMore(c) {
  if (!canPut(c) || !c.started) return false;
  return waiting(c.s) > 0 || waitingInto(c.s) > 0 || roomOf(c) > 0;
}
function pullMore(c) {
  if (!wantsMore(c)) return;
  if (c.pulling) { c.again = true; return; }
  c.pulling = true;
  after(c.pull(), () => { c.pulling = false; if (c.again) { c.again = false; pullMore(c); } }, e => c.fail(e));
}
const forget = c => { c.pull = c.cancel = c.size = null; };
function begin(c, start) {
  after(resolved(start && start()), () => { c.started = true; pullMore(c); }, e => c.fail(e));
}
function defaultClose(c) {
  if (!canPut(c)) return;
  c.closing = true;
  if (!c.queue.length) { forget(c); rsClose(c.s); }
}
function defaultPut(c, chunk) {
  if (!canPut(c)) return;
  if (waiting(c.s)) c.s.reader.requests.shift().chunk(chunk);
  else {
    try { put(c, chunk, c.size ? c.size(chunk) : 1); } catch (e) { c.fail(e); throw e; }
  }
  pullMore(c);
}
function defaultController(s, start, pull, cancel, hwm, size) {
  const c = s.c = {
    s, queue: [], total: 0, started: false, closing: false, again: false, pulling: false, hwm, size, pull, cancel,
    fail(e) { if (s.state !== 'readable') return; drop(c); forget(c); rsError(s, e); },
    cancelSteps(reason) { drop(c); const p = c.cancel(reason); forget(c); return p; },
    pullSteps(q) {
      if (!c.queue.length) { s.reader.requests.push(q); pullMore(c); return; }
      const chunk = take(c);
      if (c.closing && !c.queue.length) { forget(c); rsClose(s); } else pullMore(c);
      q.chunk(chunk);
    },
    releaseSteps() {},
  };
  c.iface = Object.create(ReadableStreamDefaultController.prototype);
  c.iface[C] = c;
  begin(c, start && (() => start(c.iface)));
  return c;
}

// Byte streams. A queue of { buffer, at, len }, and what readers with a buffer
// of their own (or `autoAllocateChunkSize`) wait to have filled.
const VIEWS = { __proto__: null };
for (const V of [Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array, BigInt64Array, BigUint64Array, G.Float16Array]) if (V) VIEWS[V.name] = V;
const { get: viewName } = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(Uint8Array.prototype), Symbol.toStringTag);
const typeOfView = v => VIEWS[apply(viewName, v, [])] || DataView;
const shut = c => { if (c.request) { c.request[C] = null; c.request = null; } };
const queueBytes = (c, buffer, at, len) => { c.queue.push({ buffer, at, len }); c.total += len; };
function queueCopy(c, buffer, at, len) {
  let copy;
  try { copy = buffer.slice(at, at + len); } catch (e) { c.fail(e); throw e; }
  queueBytes(c, copy, 0, len);
}
function byteFail(c, e) {
  if (c.s.state !== 'readable') return;
  shut(c);
  c.into = [];
  drop(c);
  forget(c);
  rsError(c.s, e);
}
const drained = c => { if (!c.total && c.closing) { forget(c); rsClose(c.s); } else pullMore(c); };
// Fill `d` from the queue; whether it has enough.
function fillFrom(c, d) {
  let left = Math.min(c.total, d.len - d.filled), ready = false;
  const most = d.filled + left, whole = most - most % d.unit;
  if (whole >= d.min) { left = whole - d.filled; ready = true; }
  while (left > 0) {
    const head = c.queue[0], n = Math.min(left, head.len);
    new Uint8Array(d.buffer).set(new Uint8Array(head.buffer, head.at, n), d.at + d.filled);
    if (n === head.len) c.queue.shift(); else { head.at += n; head.len -= n; }
    c.total -= n;
    d.filled += n;
    left -= n;
  }
  return ready;
}
const filledView = d => new d.View(move(d.buffer), d.at, d.filled / d.unit);
function hand(s, d) {
  const q = s.reader.requests.shift(), v = filledView(d);
  if (s.state === 'closed') q.close(v); else q.chunk(v);
}
function fillWaiting(c) {
  const out = [];
  while (c.into.length && c.total) { if (!fillFrom(c, c.into[0])) break; out.push(c.into.shift()); }
  return out;
}
function handQueued(c, q) {
  const { buffer, at, len } = c.queue.shift();
  c.total -= len;
  drained(c);
  q.chunk(new Uint8Array(buffer, at, len));
}
// What was filled for a reader that is gone goes into the queue.
function queueOrphan(c, d) { if (d.filled) queueCopy(c, d.buffer, d.at, d.filled); c.into.shift(); }
function byteClose(c) {
  if (!canPut(c)) return;
  if (c.total) { c.closing = true; return; }
  if (c.into.length && c.into[0].filled % c.into[0].unit) { const e = typeErr('Insufficient bytes to fill elements in the given buffer'); c.fail(e); throw e; }
  forget(c);
  rsClose(c.s);
}
function bytePut(c, view) {
  if (!canPut(c)) return;
  const { byteOffset: at, byteLength: len } = view, { s } = c;
  if (view.buffer.detached) throw typeErr('The chunk\'s buffer is detached');
  const buffer = move(view.buffer), [first] = c.into;
  if (first) {
    if (first.buffer.detached) throw typeErr("The BYOB request's buffer is detached");
    shut(c);
    first.buffer = move(first.buffer);
    if (first.kind === 'none') queueOrphan(c, first);
  }
  if (s.reader && !s.reader.byob) {
    while (waiting(s) && c.total) handQueued(c, s.reader.requests.shift());
    if (!waiting(s)) queueBytes(c, buffer, at, len);
    else { c.into.shift(); s.reader.requests.shift().chunk(new Uint8Array(buffer, at, len)); }
  } else {
    queueBytes(c, buffer, at, len);
    if (s.reader) for (const d of fillWaiting(c)) hand(s, d);
  }
  pullMore(c);
}
function requestOf(c) {
  if (!c.request && c.into.length) {
    const d = c.into[0];
    c.request = Object.create(ReadableStreamBYOBRequest.prototype);
    c.request[C] = { c, view: new Uint8Array(d.buffer, d.at + d.filled, d.len - d.filled) };
  }
  return c.request;
}
function respondWith(c, n) {
  const [d] = c.into, { s } = c;
  shut(c);
  if (s.state === 'closed') {
    if (d.kind === 'none') c.into.shift();
    if (s.reader && s.reader.byob) for (const f of c.into.splice(0, waitingInto(s))) hand(s, f);
  } else {
    d.filled += n;
    if (d.kind === 'none') { queueOrphan(c, d); for (const f of fillWaiting(c)) hand(s, f); }
    else if (d.filled >= d.min) {
      c.into.shift();
      const over = d.filled % d.unit;
      if (over) queueCopy(c, d.buffer, d.at + d.filled - over, over);
      d.filled -= over;
      const more = fillWaiting(c);
      hand(s, d);
      for (const f of more) hand(s, f);
    }
  }
  pullMore(c);
}
function respond(c, n) {
  const [d] = c.into;
  if (c.s.state === 'closed') { if (n) throw typeErr('bytesWritten must be 0 when calling respond() on a closed stream'); }
  else {
    if (!n) throw typeErr('bytesWritten must be greater than 0 when calling respond() on a readable stream');
    if (d.filled + n > d.len) throw rangeErr('bytesWritten out of range');
  }
  d.buffer = move(d.buffer);
  respondWith(c, n);
}
function respondView(c, view) {
  const [d] = c.into, n = view.byteLength;
  if (c.s.state === 'closed') { if (n) throw typeErr('The view\'s length must be 0 when calling respondWithNewView() on a closed stream'); }
  else if (!n) throw typeErr('The view\'s length must be greater than 0 when calling respondWithNewView() on a readable stream');
  if (d.at + d.filled !== view.byteOffset) throw rangeErr('The region specified by view does not match byobRequest');
  if (d.whole !== view.buffer.byteLength) throw rangeErr('The buffer of view has different capacity than byobRequest');
  if (d.filled + n > d.len) throw rangeErr('The region specified by view is larger than byobRequest');
  d.buffer = move(view.buffer);
  respondWith(c, n);
}
function byteController(s, start, pull, cancel, hwm, auto) {
  const c = s.c = {
    s, bytes: true, queue: [], total: 0, started: false, closing: false, again: false, pulling: false, hwm, pull, cancel, into: [], request: null,
    fail(e) { byteFail(c, e); },
    cancelSteps(reason) { shut(c); c.into = []; drop(c); const p = c.cancel(reason); forget(c); return p; },
    pullSteps(q) {
      if (c.total) { handQueued(c, q); return; }
      if (auto !== undefined) {
        let buffer;
        try { buffer = new ArrayBuffer(auto); } catch (e) { q.error(e); return; }
        c.into.push({ buffer, whole: auto, at: 0, len: auto, filled: 0, min: 1, unit: 1, View: Uint8Array, kind: 'default' });
      }
      s.reader.requests.push(q);
      pullMore(c);
    },
    releaseSteps() { if (c.into.length) { c.into.length = 1; c.into[0].kind = 'none'; } },
  };
  c.iface = Object.create(ReadableByteStreamController.prototype);
  c.iface[C] = c;
  begin(c, start && (() => start(c.iface)));
  return c;
}
function readInto(r, view, min, q) {
  const { s } = r, { c } = s;
  s.disturbed = true;
  if (s.state === 'errored') { q.error(s.stored); return; }
  const View = typeOfView(view), unit = View === DataView ? 1 : View.BYTES_PER_ELEMENT, { byteOffset: at, byteLength: len } = view;
  let buffer;
  try { buffer = move(view.buffer); } catch (e) { q.error(e); return; }
  const d = { buffer, whole: buffer.byteLength, at, len, filled: 0, min: min * unit, unit, View, kind: 'byob' };
  if (!c.into.length) {
    if (s.state === 'closed') { q.close(new View(d.buffer, at, 0)); return; }
    if (c.total) {
      if (fillFrom(c, d)) { const v = filledView(d); drained(c); q.chunk(v); return; }
      if (c.closing) { const e = typeErr('Insufficient bytes to fill elements in the given buffer'); c.fail(e); q.error(e); return; }
    }
  }
  c.into.push(d);
  r.requests.push(q);
  pullMore(c);
}

// Readers.
function lock(s, byob, iface) {
  if (s.reader) throw typeErr('ReadableStream is locked to a reader');
  if (byob && !s.c.bytes) throw typeErr('Cannot use a BYOB reader with a non-byte stream');
  const r = s.reader = { s, byob, requests: [], closed: s.state === 'readable' ? pair() : s.state === 'closed' ? settled() : failed(s.stored) };
  if (!iface) iface = Object.create((byob ? ReadableStreamBYOBReader : ReadableStreamDefaultReader).prototype);
  iface[S] = r;
  r.iface = iface;
  return r;
}
function unlock(r) {
  const { s } = r;
  if (!s) return;
  const e = typeErr('Releasing reader');
  r.closed = s.state === 'readable' ? fail(r.closed, e) : failed(e);
  s.c.releaseSteps();
  s.reader = null;
  r.s = null;
  for (const q of r.requests.splice(0)) q.error(e);
}
function readFrom(r, q) {
  const { s } = r;
  s.disturbed = true;
  if (s.state === 'closed') q.close(); else if (s.state === 'errored') q.error(s.stored); else s.c.pullSteps(q);
}
const gone = what => typeErr(`This readable stream reader has been released and cannot be used to ${what} its previous owner stream`);
class ReadableStreamDefaultReader {
  constructor(stream) {
    if (!(stream instanceof ReadableStream)) throw typeErr("Failed to construct 'ReadableStreamDefaultReader': parameter 1 is not of type 'ReadableStream'.");
    lock(stream[S], false, this);
  }
  get closed() { return this[S].closed.promise; }
  read() {
    const r = this[S];
    if (!r.s) return rejected(gone('read from'));
    const d = pair();
    readFrom(r, { chunk: value => d.resolve({ value, done: false }), close: () => d.resolve({ value: undefined, done: true }), error: d.reject });
    return d.promise;
  }
  cancel(reason = undefined) { const { s } = this[S]; return s ? rsCancel(s, reason) : rejected(gone('cancel')); }
  releaseLock() { unlock(this[S]); }
}
class ReadableStreamBYOBReader {
  constructor(stream) {
    if (!(stream instanceof ReadableStream)) throw typeErr("Failed to construct 'ReadableStreamBYOBReader': parameter 1 is not of type 'ReadableStream'.");
    lock(stream[S], true, this);
  }
  get closed() { return this[S].closed.promise; }
  read(view, options = undefined) {
    const r = this[S];
    if (!ArrayBuffer.isView(view)) return rejected(typeErr("Failed to execute 'read' on 'ReadableStreamBYOBReader': parameter 1 is not of type 'ArrayBufferView'."));
    let min = 1;
    if (options !== undefined && options !== null) {
      try {
        if (!isObject(options)) throw typeErr("Failed to execute 'read' on 'ReadableStreamBYOBReader': The provided value is not of type 'ReadableStreamBYOBReaderReadOptions'.");
        if (options.min !== undefined) { min = Math.trunc(Number(options.min)); if (!(min >= 0 && min <= Number.MAX_SAFE_INTEGER)) throw typeErr("Failed to execute 'read' on 'ReadableStreamBYOBReader': Value is outside the 'unsigned long long' value range."); }
      } catch (e) { return rejected(e); }
    }
    if (view.buffer.detached) return rejected(typeErr("The view's buffer has been detached"));
    if (!view.byteLength) return rejected(typeErr('This readable byte stream reader cannot read into a view of length 0'));
    if (!min) return rejected(typeErr('min must be greater than 0'));
    if (min > (view.length ?? view.byteLength)) return rejected(rangeErr("min must be less than or equal to the view's length"));
    if (!r.s) return rejected(gone('read from'));
    const d = pair();
    readInto(r, view, min, { chunk: value => d.resolve({ value, done: false }), close: value => d.resolve({ value, done: true }), error: d.reject });
    return d.promise;
  }
  cancel(reason = undefined) { const { s } = this[S]; return s ? rsCancel(s, reason) : rejected(gone('cancel')); }
  releaseLock() { unlock(this[S]); }
}
class ReadableStreamDefaultController {
  constructor() { illegal(); }
  get desiredSize() { return roomOf(this[C]); }
  close() { const c = this[C]; if (!canPut(c)) throw typeErr(`Failed to execute 'close' on 'ReadableStreamDefaultController': Cannot close ${c.closing ? 'a stream that has already been requested to be closed' : `an ${c.s.state} readable stream`}`); defaultClose(c); }
  enqueue(chunk = undefined) { const c = this[C]; if (!canPut(c)) throw typeErr(`Failed to execute 'enqueue' on 'ReadableStreamDefaultController': Cannot enqueue a chunk into ${c.closing ? 'a readable stream that is closed or has been requested to be closed' : `an ${c.s.state} readable stream`}`); defaultPut(c, chunk); }
  error(e = undefined) { this[C].fail(e); }
}
class ReadableByteStreamController {
  constructor() { illegal(); }
  get byobRequest() { return requestOf(this[C]); }
  get desiredSize() { return roomOf(this[C]); }
  close() { const c = this[C]; if (!canPut(c)) throw typeErr("Failed to execute 'close' on 'ReadableByteStreamController': The stream has already been closed; do not close it again!"); byteClose(c); }
  enqueue(chunk) {
    const c = this[C], what = "Failed to execute 'enqueue' on 'ReadableByteStreamController': ";
    if (!ArrayBuffer.isView(chunk)) throw typeErr(`${what}parameter 1 is not of type 'ArrayBufferView'.`);
    if (!chunk.byteLength || !chunk.buffer.byteLength) throw typeErr(`${what}chunk is empty`);
    if (!canPut(c)) throw typeErr(`${what}${c.closing ? 'close requested already' : 'stream is not readable'}`);
    bytePut(c, chunk);
  }
  error(e = undefined) { this[C].fail(e); }
}
class ReadableStreamBYOBRequest {
  constructor() { illegal(); }
  get view() { const q = this[C]; return q ? q.view : null; }
  respond(n) {
    const q = this[C];
    if (!arguments.length) throw typeErr("Failed to execute 'respond' on 'ReadableStreamBYOBRequest': 1 argument required, but only 0 present.");
    n = Math.trunc(Number(n));
    if (!(n >= 0 && n <= Number.MAX_SAFE_INTEGER)) throw typeErr("Failed to execute 'respond' on 'ReadableStreamBYOBRequest': Value is outside the 'unsigned long long' value range.");
    if (!q) throw typeErr('This BYOB request has been invalidated');
    if (q.view.buffer.detached) throw typeErr("The BYOB request's buffer has been detached and so cannot be used as a response");
    respond(q.c, n);
  }
  respondWithNewView(view) {
    const q = this[C];
    if (!ArrayBuffer.isView(view)) throw typeErr("Failed to execute 'respondWithNewView' on 'ReadableStreamBYOBRequest': parameter 1 is not of type 'ArrayBufferView'.");
    if (!q) throw typeErr('This BYOB request has been invalidated');
    if (view.buffer.detached) throw typeErr("The given view's buffer has been detached and so cannot be used as a response");
    respondView(q.c, view);
  }
}
const newReadable = (start, pull, cancel, hwm = 1, size = undefined) => {
  const stream = Object.create(ReadableStream.prototype), s = stream[S] = blankReadable();
  defaultController(s, start, pull, cancel, hwm, size);
  return stream;
};
const newByteStream = (pull, cancel) => {
  const stream = Object.create(ReadableStream.prototype), s = stream[S] = blankReadable();
  byteController(s, null, pull, cancel, 0, undefined);
  return stream;
};
// Two streams of what comes from `s`; `copy`: the second has its own chunks.
function tee(s, copy) {
  if (s.c.bytes) return teeBytes(s);
  const r = lock(s, false), over = pair(), off = [false, false], why = [];
  let reading = false, again = false, two;
  const each = f => two.forEach((b, i) => { if (!off[i]) f(b[S].c, i); });
  const pull = () => {
    if (reading) { again = true; return resolved(); }
    reading = true;
    readFrom(r, {
      chunk: chunk => later(() => {
        again = false;
        let other = chunk;
        if (copy && !off[1]) try { other = G.structuredClone(chunk); } catch (e) { each(c => c.fail(e)); over.resolve(rsCancel(s, e)); return; }
        each((c, i) => defaultPut(c, i ? other : chunk));
        reading = false;
        if (again) pull();
      }),
      close() { reading = false; each(defaultClose); if (!off[0] || !off[1]) over.resolve(); },
      error() { reading = false; },
    });
    return resolved();
  };
  const cancel = i => reason => { off[i] = true; why[i] = reason; if (off[1 - i]) over.resolve(rsCancel(s, [...why])); return over.promise; };
  two = [0, 1].map(i => newReadable(null, pull, cancel(i)));
  after(r.closed.promise, undefined, e => { two.forEach(b => b[S].c.fail(e)); if (!off[0] || !off[1]) over.resolve(); });
  return two;
}
function teeBytes(s) {
  let r = lock(s, false), reading = false, two;
  const over = pair(), off = [false, false], why = [], again = [false, false];
  const ctl = i => two[i][S].c;
  const watch = own => after(own.closed.promise, undefined, e => { if (own !== r) return; ctl(0).fail(e); ctl(1).fail(e); if (!off[0] || !off[1]) over.resolve(); });
  const copyOf = chunk => { try { return new Uint8Array(chunk.buffer.slice(chunk.byteOffset, chunk.byteOffset + chunk.byteLength)); } catch (e) { ctl(0).fail(e); ctl(1).fail(e); over.resolve(rsCancel(s, e)); return null; } };
  const next = () => { reading = false; if (again[0]) pull(0)(); else if (again[1]) pull(1)(); };
  const change = byob => { if (r.byob !== byob) { unlock(r); r = lock(s, byob); watch(r); } };
  const plain = () => {
    change(false);
    readFrom(r, {
      chunk: chunk => later(() => {
        again[0] = again[1] = false;
        let other = chunk;
        if (!off[0] && !off[1] && !(other = copyOf(chunk))) return;
        if (!off[0]) bytePut(ctl(0), chunk);
        if (!off[1]) bytePut(ctl(1), other);
        next();
      }),
      close() {
        reading = false;
        for (const i of [0, 1]) if (!off[i]) byteClose(ctl(i));
        for (const i of [0, 1]) if (ctl(i).into.length) respond(ctl(i), 0);
        if (!off[0] || !off[1]) over.resolve();
      },
      error() { reading = false; },
    });
  };
  const into = (view, i) => {
    change(true);
    readInto(r, view, 1, {
      chunk: chunk => later(() => {
        again[0] = again[1] = false;
        if (!off[1 - i]) {
          const other = copyOf(chunk);
          if (!other) return;
          if (!off[i]) respondView(ctl(i), chunk);
          bytePut(ctl(1 - i), other);
        } else if (!off[i]) respondView(ctl(i), chunk);
        next();
      }),
      close(chunk) {
        reading = false;
        if (!off[i]) byteClose(ctl(i));
        if (!off[1 - i]) byteClose(ctl(1 - i));
        if (chunk !== undefined) {
          if (!off[i]) respondView(ctl(i), chunk);
          if (!off[1 - i] && ctl(1 - i).into.length) respond(ctl(1 - i), 0);
        }
        if (!off[0] || !off[1]) over.resolve();
      },
      error() { reading = false; },
    });
  };
  const pull = i => () => {
    if (reading) { again[i] = true; return resolved(); }
    reading = true;
    const q = requestOf(ctl(i));
    if (q) into(q[C].view, i); else plain();
    return resolved();
  };
  const cancel = i => reason => { off[i] = true; why[i] = reason; if (off[1 - i]) over.resolve(rsCancel(s, [...why])); return over.promise; };
  two = [0, 1].map(i => newByteStream(pull(i), cancel(i)));
  watch(r);
  return two;
}
// The iterator of `for await`: one step after the other.
const iterators = Object.create(Object.getPrototypeOf(Object.getPrototypeOf(async function* () {}).prototype));
const inTurn = (k, step) => { k.ongoing = k.ongoing ? after(k.ongoing, step, step) : step(); return k.ongoing; };
defineProps(iterators, {
  next() {
    const k = this[S];
    if (!k) return rejected(typeErr('Illegal invocation'));
    return inTurn(k, () => {
      if (k.finished) return resolved({ value: undefined, done: true });
      const d = pair();
      readFrom(k.r, {
        chunk: value => { k.ongoing = null; later(() => d.resolve({ value, done: false })); },
        close: () => { k.ongoing = null; k.finished = true; unlock(k.r); d.resolve({ value: undefined, done: true }); },
        error: e => { k.ongoing = null; k.finished = true; unlock(k.r); d.reject(e); },
      });
      return d.promise;
    });
  },
  return(value = undefined) {
    const k = this[S];
    if (!k) return rejected(typeErr('Illegal invocation'));
    const step = () => {
      if (k.finished) return resolved({ value, done: true });
      k.finished = true;
      const p = k.keep ? resolved() : rsCancel(k.r.s, value);
      unlock(k.r);
      return after(p, () => ({ value, done: true }));
    };
    return k.ongoing ? (k.ongoing = after(k.ongoing, step, step)) : (k.ongoing = step());
  },
});
function fromIterable(iterable) {
  const what = "Failed to execute 'from' on 'ReadableStream': ";
  if (iterable === null || iterable === undefined) throw typeErr(`${what}the provided value is not iterable`);
  let make = iterable[Symbol.asyncIterator], sync = false;
  if (make === undefined || make === null) { make = iterable[Symbol.iterator]; sync = true; }
  if (!isFn(make)) throw typeErr(`${what}the provided value is not async iterable`);
  const it = apply(make, iterable, []);
  if (!isObject(it)) throw typeErr(`${what}the iterator is not an object`);
  const { next } = it;
  // (An asynchronous step of a synchronous iterator waits for its value.)
  const settledStep = o => { if (!isObject(o)) throw typeErr('The iterator result is not an object'); const { done } = o; return done ? o : after(resolved(o.value), value => ({ value, done })); };
  const stream = newReadable(null, () => {
    let p;
    try { p = resolved(apply(next, it, [])); } catch (e) { return rejected(e); }
    if (sync) p = after(p, settledStep);
    return after(p, o => {
      if (!isObject(o)) throw typeErr('The promise returned by the iterator.next() method must fulfill with an object');
      if (o.done) defaultClose(stream[S].c); else defaultPut(stream[S].c, o.value);
    });
  }, reason => {
    let p;
    try {
      const f = it.return;
      if (f === undefined || f === null) return resolved();
      if (!isFn(f)) throw typeErr('iterator.return is not a function');
      p = resolved(apply(f, it, [reason]));
    } catch (e) { return rejected(e); }
    return after(p, o => { if (!isObject(o)) throw typeErr('The promise returned by the iterator.return() method must fulfill with an object'); });
  }, 0);
  return stream;
}
const pipeOptions = (o, what) => {
  if (o === undefined || o === null) return {};
  if (!isObject(o)) throw typeErr(`${what}: The provided value is not of type 'StreamPipeOptions'.`);
  const preventAbort = !!o.preventAbort, preventCancel = !!o.preventCancel, preventClose = !!o.preventClose, { signal } = o;
  if (signal !== undefined && !(signal instanceof I.ours.AbortSignal && signal[KEY])) throw typeErr(`${what}: Failed to read the 'signal' property from 'StreamPipeOptions': Failed to convert value to 'AbortSignal'.`);
  return { preventAbort, preventCancel, preventClose, signal };
};
class ReadableStream {
  constructor(source = undefined, strategy = undefined) {
    const what = "Failed to construct 'ReadableStream'";
    source = objectArg(source, what);
    const given = strategyOf(strategy, what);
    let auto = source === null ? undefined : source.autoAllocateChunkSize;
    if (auto !== undefined) { auto = Math.trunc(Number(auto)); if (!(auto >= 0 && auto <= Number.MAX_SAFE_INTEGER)) throw typeErr(`${what}: autoAllocateChunkSize is outside the 'unsigned long long' value range.`); }
    const cancel = promised(method(source, 'cancel', what)), pull = method(source, 'pull', what), start = method(source, 'start', what), type = source === null ? undefined : source.type;
    if (type !== undefined && String(type) !== 'bytes') throw typeErr(`${what}: Failed to read the 'type' property from 'UnderlyingSource': The provided value '${type}' is not a valid enum value of type ReadableStreamType.`);
    const s = this[S] = blankReadable();
    if (type !== undefined) {
      if (given.size) throw rangeErr(`${what}: Cannot specify a size function when the stream type is "bytes"`);
      const hwm = markOf(given, 0);
      if (auto === 0) throw typeErr(`${what}: autoAllocateChunkSize must be greater than 0`);
      byteController(s, start, promised(pull && (() => pull(s.c.iface))), cancel, hwm, auto);
    } else defaultController(s, start, promised(pull && (() => pull(s.c.iface))), cancel, markOf(given, 1), given.size);
  }
  get locked() { return this[S].reader !== null; }
  cancel(reason = undefined) {
    const s = this?.[S];
    if (!s) return rejected(typeErr('Illegal invocation'));
    return s.reader ? rejected(typeErr("Failed to execute 'cancel' on 'ReadableStream': Cannot cancel a locked stream")) : rsCancel(s, reason);
  }
  getReader(options = undefined) {
    const what = "Failed to execute 'getReader' on 'ReadableStream'";
    let mode;
    if (options !== undefined && options !== null) {
      if (!isObject(options)) throw typeErr(`${what}: The provided value is not of type 'ReadableStreamGetReaderOptions'.`);
      ({ mode } = options);
      if (mode !== undefined && (mode = String(mode)) !== 'byob') throw typeErr(`${what}: Failed to read the 'mode' property from 'ReadableStreamGetReaderOptions': The provided value '${mode}' is not a valid enum value of type ReadableStreamReaderMode.`);
    }
    return lock(this[S], mode === 'byob').iface;
  }
  tee() { return tee(this[S], false); }
  pipeTo(dest, options = undefined) {
    const what = "Failed to execute 'pipeTo' on 'ReadableStream'";
    if (!(dest instanceof WritableStream)) return rejected(typeErr(`${what}: parameter 1 is not of type 'WritableStream'.`));
    try { options = pipeOptions(options, what); } catch (e) { return rejected(e); }
    if (!(this instanceof ReadableStream)) return rejected(typeErr('Illegal invocation'));
    if (this[S].reader) return rejected(typeErr(`${what}: Cannot pipe a locked stream`));
    if (dest[S].writer) return rejected(typeErr(`${what}: Cannot pipe to a locked stream`));
    return pipe(this[S], dest[S], options);
  }
  pipeThrough(transform, options = undefined) {
    const what = "Failed to execute 'pipeThrough' on 'ReadableStream'";
    if (!isObject(transform)) throw typeErr(`${what}: parameter 1 is not of type 'ReadableWritablePair'.`);
    const { readable } = transform;
    if (!(readable instanceof ReadableStream)) throw typeErr(`${what}: Failed to read the 'readable' property from 'ReadableWritablePair': Failed to convert value to 'ReadableStream'.`);
    const { writable } = transform;
    if (!(writable instanceof WritableStream)) throw typeErr(`${what}: Failed to read the 'writable' property from 'ReadableWritablePair': Failed to convert value to 'WritableStream'.`);
    options = pipeOptions(options, what);
    if (this[S].reader) throw typeErr(`${what}: Cannot pipe a locked stream`);
    if (writable[S].writer) throw typeErr(`${what}: parameter 1's 'writable' is locked`);
    quiet(pipe(this[S], writable[S], options));
    return readable;
  }
  values(options = undefined) {
    if (options !== undefined && options !== null && !isObject(options)) throw typeErr("Failed to execute 'values' on 'ReadableStream': The provided value is not of type 'ReadableStreamIteratorOptions'.");
    const keep = !!options?.preventCancel, it = Object.create(iterators);
    it[S] = { r: lock(this[S], false), keep, ongoing: null, finished: false };
    return it;
  }
  static from(iterable) { return fromIterable(iterable); }
}
Object.defineProperty(ReadableStream.prototype, Symbol.asyncIterator, { value: ReadableStream.prototype.values, writable: true, configurable: true });

// --- WritableStream -------------------------------------------------------------
const CLOSE = Symbol('close');
const ending = s => s.closing !== null || s.closed !== null;
const wsRoom = s => (s.state === 'errored' || s.state === 'erroring' ? null : s.state === 'closed' ? 0 : s.c.hwm - s.c.total);
function setPressure(s, on) {
  if (s.writer && on !== s.pressure) { if (on) s.writer.ready = pair(); else s.writer.ready.resolve(); }
  s.pressure = on;
}
function failClosed(s) {
  if (s.closing) { s.closing.reject(s.stored); s.closing = null; }
  if (s.writer) s.writer.closed = fail(s.writer.closed, s.stored);
}
function finishErroring(s) {
  s.state = 'errored';
  drop(s.c);
  for (const d of s.writes.splice(0)) d.reject(s.stored);
  const a = s.abort;
  if (!a) { failClosed(s); return; }
  s.abort = null;
  if (a.late) { a.reject(s.stored); failClosed(s); return; }
  const p = s.c.abort(a.reason);
  forgetSink(s.c);
  after(p, () => { a.resolve(); failClosed(s); }, e => { a.reject(e); failClosed(s); });
}
function startErroring(s, reason) {
  s.state = 'erroring';
  s.stored = reason;
  if (s.writer) s.writer.ready = fail(s.writer.ready, reason);
  if (!s.writing && !s.closed && s.c.started) finishErroring(s);
}
const wsRefused = (s, e) => { if (s.state === 'writable') startErroring(s, e); else finishErroring(s); };
const forgetSink = c => { c.write = c.close = c.abort = c.size = null; };
const wsFail = (s, e) => { if (s.state === 'writable') { forgetSink(s.c); startErroring(s, e); } };
function wsAbort(s, reason) {
  if (s.state === 'closed' || s.state === 'errored') return resolved();
  s.c.aborted = [reason];
  if (s.c.signal) s.c.signal.abort(reason);
  if (s.state === 'closed' || s.state === 'errored') return resolved();
  if (s.abort) return s.abort.promise;
  const late = s.state === 'erroring', a = s.abort = Object.assign(pair(), { late, reason: late ? undefined : reason });
  if (!late) startErroring(s, reason);
  return a.promise;
}
function wsClose(s) {
  if (s.state === 'closed' || s.state === 'errored') return rejected(typeErr(`Cannot close a ${s.state === 'closed' ? 'CLOSED' : 'ERRORED'} writable stream`));
  const d = s.closing = pair();
  if (s.writer && s.pressure && s.state === 'writable') s.writer.ready.resolve();
  put(s.c, CLOSE, 0);
  advance(s);
  return d.promise;
}
function advance(s) {
  const { c } = s;
  if (!c.started || s.writing) return;
  if (s.state === 'erroring') { finishErroring(s); return; }
  if (!c.queue.length) return;
  const [chunk] = c.queue[0];
  if (chunk === CLOSE) {
    const d = s.closed = s.closing;
    s.closing = null;
    take(c);
    const p = c.close();
    forgetSink(c);
    after(p, () => {
      d.resolve();
      s.closed = null;
      if (s.state === 'erroring') { s.stored = undefined; if (s.abort) { s.abort.resolve(); s.abort = null; } }
      s.state = 'closed';
      if (s.writer) s.writer.closed.resolve();
    }, e => {
      d.reject(e);
      s.closed = null;
      if (s.abort) { s.abort.reject(e); s.abort = null; }
      wsRefused(s, e);
    });
    return;
  }
  const d = s.writing = s.writes.shift();
  after(c.write(chunk), () => {
    d.resolve();
    s.writing = null;
    take(c);
    if (!ending(s) && s.state === 'writable') setPressure(s, c.hwm - c.total <= 0);
    advance(s);
  }, e => {
    if (s.state === 'writable') forgetSink(c);
    d.reject(e);
    s.writing = null;
    wsRefused(s, e);
  });
}
function writeTo(w, chunk) {
  const { s } = w, { c } = s;
  let size = 1;
  if (c.size) try { size = c.size(chunk); } catch (e) { wsFail(s, e); }
  if (w.s !== s) return rejected(typeErr('This writable stream writer has been released and cannot be used to write to'));
  if (s.state === 'errored') return rejected(s.stored);
  if (ending(s) || s.state === 'closed') return rejected(typeErr(`Cannot write to a ${s.state === 'closed' ? 'CLOSED' : 'CLOSING'} writable stream`));
  if (s.state === 'erroring') return rejected(s.stored);
  const d = pair();
  s.writes.push(d);
  try { put(c, chunk, size); } catch (e) { wsFail(s, e); return d.promise; }
  if (s.state === 'writable') setPressure(s, c.hwm - c.total <= 0);
  advance(s);
  return d.promise;
}
function lockWriter(s, iface) {
  if (s.writer) throw typeErr('Cannot create writer when WritableStream is locked');
  const w = s.writer = { s, ready: null, closed: null, iface: iface || Object.create(WritableStreamDefaultWriter.prototype) };
  w.iface[S] = w;
  w.ready = s.state === 'errored' || s.state === 'erroring' ? failed(s.stored) : s.state === 'writable' && !ending(s) && s.pressure ? pair() : settled();
  w.closed = s.state === 'errored' ? failed(s.stored) : s.state === 'closed' ? settled() : pair();
  return w;
}
function unlockWriter(w) {
  if (!w.s) return;
  const e = typeErr('This writable stream writer has been released and cannot be used to monitor the stream\'s state');
  w.ready = fail(w.ready, e);
  w.closed = fail(w.closed, e);
  w.s.writer = null;
  w.s = null;
}
function sinkController(s, start, write, close, abort, hwm, size) {
  const c = s.c = { s, queue: [], total: 0, started: false, hwm, size, write, close, abort, signal: null, aborted: null };
  c.iface = Object.create(WritableStreamDefaultController.prototype);
  c.iface[C] = c;
  setPressure(s, hwm <= 0);
  after(resolved(start && start(c.iface)), () => { c.started = true; advance(s); }, e => { c.started = true; wsRefused(s, e); });
}
const blankWritable = () => ({ state: 'writable', stored: undefined, writer: null, c: null, writes: [], writing: null, closing: null, closed: null, abort: null, pressure: false });
class WritableStream {
  constructor(sink = undefined, strategy = undefined) {
    const what = "Failed to construct 'WritableStream'";
    sink = objectArg(sink, what);
    const given = strategyOf(strategy, what);
    const abort = promised(method(sink, 'abort', what)), close = promised(method(sink, 'close', what)), start = method(sink, 'start', what), type = sink === null ? undefined : sink.type, write = method(sink, 'write', what);
    if (type !== undefined) throw rangeErr(`${what}: Invalid type is specified`);
    const s = this[S] = blankWritable();
    sinkController(s, start, promised(write && (chunk => write(chunk, s.c.iface))), close, abort, markOf(given, 1), given.size);
  }
  get locked() { return this[S].writer !== null; }
  abort(reason = undefined) {
    const s = this[S];
    return s.writer ? rejected(typeErr("Failed to execute 'abort' on 'WritableStream': Cannot abort a locked stream")) : wsAbort(s, reason);
  }
  close() {
    const s = this[S], what = "Failed to execute 'close' on 'WritableStream': ";
    if (s.writer) return rejected(typeErr(`${what}Cannot close a locked stream`));
    return ending(s) ? rejected(typeErr(`${what}Cannot close an already-closing stream`)) : wsClose(s);
  }
  getWriter() { return lockWriter(this[S]).iface; }
}
class WritableStreamDefaultWriter {
  constructor(stream) {
    if (!(stream instanceof WritableStream)) throw typeErr("Failed to construct 'WritableStreamDefaultWriter': parameter 1 is not of type 'WritableStream'.");
    lockWriter(stream[S], this);
  }
  get closed() { return this[S].closed.promise; }
  get desiredSize() { const { s } = this[S]; if (!s) throw typeErr('This writable stream writer has been released and cannot be used to get the desiredSize'); return wsRoom(s); }
  get ready() { return this[S].ready.promise; }
  abort(reason = undefined) { const { s } = this[S]; return s ? wsAbort(s, reason) : rejected(typeErr('This writable stream writer has been released and cannot be used to abort its previous owner stream')); }
  close() {
    const { s } = this[S];
    if (!s) return rejected(typeErr('This writable stream writer has been released and cannot be used to close its previous owner stream'));
    return ending(s) ? rejected(typeErr('Cannot close an already-closing stream')) : wsClose(s);
  }
  releaseLock() { unlockWriter(this[S]); }
  write(chunk = undefined) { const w = this[S]; return w.s ? writeTo(w, chunk) : rejected(typeErr('This writable stream writer has been released and cannot be used to write to')); }
}
class WritableStreamDefaultController {
  constructor() { illegal(); }
  get signal() { const c = this[C]; if (!c.signal) { c.signal = new AbortController(); if (c.aborted) c.signal.abort(c.aborted[0]); } return c.signal.signal; }
  error(e = undefined) { wsFail(this[C].s, e); }
}

// --- pipeTo ------------------------------------------------------------------------
function pipe(source, dest, { preventAbort, preventCancel, preventClose, signal }) {
  const r = lock(source, false), w = lockWriter(dest), out = pair();
  let over = false, writing = resolved(), stop = null;
  source.disturbed = true;
  const finish = (bad, e) => {
    unlockWriter(w);
    unlock(r);
    if (stop) I.unlisten.call(signal, 'abort', stop);
    if (bad) out.reject(e); else out.resolve();
  };
  const written = () => { const last = writing; return after(last, () => (last === writing ? undefined : written())); };
  const end = (action, bad, e) => {
    if (over) return;
    over = true;
    const go = () => { if (action) after(action(), () => finish(bad, e), why => finish(true, why)); else finish(bad, e); };
    if (dest.state === 'writable' && !ending(dest)) after(written(), go); else go();
  };
  if (signal) {
    stop = () => {
      const { reason } = signal, both = [];
      if (!preventAbort) both.push(() => (dest.state === 'writable' ? wsAbort(dest, reason) : resolved()));
      if (!preventCancel) both.push(() => (source.state === 'readable' ? rsCancel(source, reason) : resolved()));
      end(() => Promise.all(both.map(f => f())), true, reason);
    };
    if (signal.aborted) { stop(); return out.promise; }
    I.listen.call(signal, 'abort', stop);
  }
  const step = () => {
    if (over) return;
    after(w.ready.promise, () => {
      if (over) return;
      readFrom(r, {
        // (Never while the page is still in `enqueue`.)
        chunk: chunk => { writing = after(resolved(), () => { const p = writeTo(w, chunk); step(); return after(p, nothing, nothing); }); },
        close: nothing,
        error: nothing,
      });
    }, nothing);
  };
  const failing = (s, promise, f) => { if (s.state === 'errored') f(s.stored); else after(promise, undefined, f); };
  failing(source, r.closed.promise, e => end(preventAbort ? null : () => wsAbort(dest, e), true, e));
  failing(dest, w.closed.promise, e => end(preventCancel ? null : () => rsCancel(source, e), true, e));
  const closed = () => end(preventClose ? null : () => (ending(dest) || dest.state === 'closed' ? resolved() : dest.state === 'errored' ? rejected(dest.stored) : wsClose(dest)));
  if (source.state === 'closed') closed(); else after(r.closed.promise, closed, nothing);
  if (ending(dest) || dest.state === 'closed') {
    const e = typeErr('the destination writable stream closed before all data could be piped to it');
    end(preventCancel ? null : () => rsCancel(source, e), true, e);
  }
  step();
  return out.promise;
}

// --- TransformStream -------------------------------------------------------------
const setBack = (t, on) => { if (t.change) t.change.resolve(); t.change = pair(); t.back = on; };
const forgetTransformer = c => { c.transform = c.flush = c.cancel = null; };
const failWritable = (t, e) => { forgetTransformer(t.c); wsFail(t.writable[S], e); if (t.back) setBack(t, false); };
const failBoth = (t, e) => { t.readable[S].c.fail(e); failWritable(t, e); };
function transformPut(t, chunk) {
  const rs = t.readable[S];
  if (!canPut(rs.c)) throw typeErr('Readable side is not in a state that permits enqueue');
  try { defaultPut(rs.c, chunk); } catch (e) { failWritable(t, e); throw rs.stored; }
  const back = !wantsMore(rs.c);
  if (back !== t.back) setBack(t, true);
}
class TransformStreamDefaultController {
  constructor() { illegal(); }
  get desiredSize() { return roomOf(this[C].readable[S].c); }
  enqueue(chunk = undefined) { transformPut(this[C], chunk); }
  error(reason = undefined) { failBoth(this[C], reason); }
  terminate() { const t = this[C]; defaultClose(t.readable[S].c); failWritable(t, typeErr('The transform stream has been terminated')); }
}
class TransformStream {
  constructor(transformer = undefined, writableStrategy = undefined, readableStrategy = undefined) {
    const what = "Failed to construct 'TransformStream'";
    transformer = objectArg(transformer, what);
    const w = strategyOf(writableStrategy, what), r = strategyOf(readableStrategy, what);
    const cancel = promised(method(transformer, 'cancel', what)), flush = method(transformer, 'flush', what), readableType = transformer === null ? undefined : transformer.readableType, start = method(transformer, 'start', what), transform = method(transformer, 'transform', what);
    if (readableType !== undefined) throw rangeErr(`${what}: Invalid readableType is specified`);
    if (transformer !== null && transformer.writableType !== undefined) throw rangeErr(`${what}: Invalid writableType is specified`);
    const rh = markOf(r, 0), wh = markOf(w, 1), started = pair();
    const t = this[S] = { readable: null, writable: null, back: undefined, change: null, c: null };
    const iface = Object.create(TransformStreamDefaultController.prototype);
    iface[C] = t;
    const c = t.c = {
      transform: promised(transform ? chunk => transform(chunk, iface) : chunk => transformPut(t, chunk)),
      flush: promised(flush && (() => flush(iface))), cancel, finish: null,
    };
    const run = chunk => after(c.transform(chunk), undefined, e => { failBoth(t, e); throw e; });
    // The last step, by whichever side ends first.
    const finish = (p, good, bad) => {
      const d = c.finish = pair();
      quiet(d.promise);
      const q = p();
      forgetTransformer(c);
      after(q, () => { const e = good(); if (e) d.reject(e[0]); else d.resolve(); }, e => { bad(e); d.reject(e); });
      return d.promise;
    };
    t.writable = Object.create(WritableStream.prototype);
    const ws = t.writable[S] = blankWritable();
    sinkController(ws, () => started.promise, chunk => {
      if (!t.back) return run(chunk);
      return after(t.change.promise, () => { if (ws.state === 'erroring') throw ws.stored; return run(chunk); });
    }, () => (c.finish ? c.finish.promise : finish(c.flush, () => { if (rs.state === 'errored') return [rs.stored]; defaultClose(rs.c); }, e => rs.c.fail(e))),
    reason => (c.finish ? c.finish.promise : finish(() => c.cancel(reason), () => { if (rs.state === 'errored') return [rs.stored]; rs.c.fail(reason); }, e => rs.c.fail(e))), wh, w.size);
    t.readable = newReadable(() => started.promise, () => { setBack(t, false); return t.change.promise; }, reason => {
      if (c.finish) return c.finish.promise;
      const stopWriting = e => { wsFail(ws, e); if (t.back) setBack(t, false); };
      return finish(() => c.cancel(reason), () => { if (ws.state === 'errored') return [ws.stored]; stopWriting(reason); }, stopWriting);
    }, rh, r.size);
    const rs = t.readable[S];
    setBack(t, true);
    started.resolve(start ? start(iface) : undefined);
  }
  get readable() { return this[S].readable; }
  get writable() { return this[S].writable; }
}

// --- Queuing strategies ----------------------------------------------------------
const markArg = (init, C) => { if (init === undefined || !isObject(init) || init.highWaterMark === undefined) throw typeErr(`Failed to construct '${C}': ${isObject(init) ? "Failed to read the 'highWaterMark' property from 'QueuingStrategyInit': Required member is undefined." : "The provided value is not of type 'QueuingStrategyInit'."}`); return Number(init.highWaterMark); };
const { size: byteSize } = { size(chunk) { return chunk.byteLength; } }, { size: countSize } = { size() { return 1; } };
class ByteLengthQueuingStrategy {
  constructor(init) { this[KEY] = markArg(init, 'ByteLengthQueuingStrategy'); }
  get highWaterMark() { return this[KEY]; }
  get size() { return byteSize; }
}
class CountQueuingStrategy {
  constructor(init) { this[KEY] = markArg(init, 'CountQueuingStrategy'); }
  get highWaterMark() { return this[KEY]; }
  get size() { return countSize; }
}

// --- encoders / decoders as streams -------------------------------------------------
class TextEncoderStream {
  constructor() {
    if (typeof I.ours.TextEncoder === 'undefined') I.loadChunk('url');
    const enc = new TextEncoder();
    const pending = { high: '' };
    const ts = new TransformStream({
      transform(chunk, c) {
        let s = String(chunk);
        if (pending.high) { s = pending.high + s; pending.high = ''; }
        if (s.length && /[\uD800-\uDBFF]/.test(s[s.length - 1])) { pending.high = s[s.length - 1]; s = s.slice(0, -1); }
        const bytes = enc.encode(s);
        if (bytes.byteLength) c.enqueue(bytes);
      },
      flush(c) {
        if (pending.high) { const b = enc.encode('\uFFFD'); c.enqueue(b); pending.high = ''; }
      },
    });
    this[ENDS] = ts;
  }
  get encoding() { return 'utf-8'; }
}
class TextDecoderStream {
  constructor(label = 'utf-8', options = {}) {
    if (typeof I.ours.TextDecoder === 'undefined') I.loadChunk('url');
    const dec = new TextDecoder(label, options);
    const ts = new TransformStream({
      transform(chunk, c) {
        const s = dec.decode(chunk, { stream: true });
        if (s.length) c.enqueue(s);
      },
      flush(c) {
        const s = dec.decode();
        if (s.length) c.enqueue(s);
      },
    });
    this[ENDS] = ts;
    this[KEY] = dec;
  }
  get encoding() { return this[KEY].encoding; }
  get fatal() { return this[KEY].fatal; }
  get ignoreBOM() { return this[KEY].ignoreBOM; }
}

// --- compression -------------------------------------------------------------------
const FORMATS = ['gzip', 'deflate', 'deflate-raw'];
// Gzip decompression: strip the (variable-length) header in JS; the raw
// deflate payload goes to the Rust inflater and the trailer is ignored once
// the deflate stream ends.
function gzipHeader() {
  let buf = new Uint8Array(0), done = false;
  return {
    push(chunk) {
      if (done) return chunk;
      const b = chunk instanceof Uint8Array ? chunk : toBytes(chunk);
      const all = new Uint8Array(buf.length + b.length);
      all.set(buf); all.set(b, buf.length); buf = all;
      if (buf.length < 10) return null;
      if (buf[0] !== 0x1f || buf[1] !== 0x8b || buf[2] !== 8) throw typeErr('The compressed data is not gzip');
      const flg = buf[3];
      let i = 10;
      const skipZ = () => { const j = buf.indexOf(0, i); if (j < 0) { i = buf.length; return false; } i = j + 1; return true; };
      if (flg & 4) { if (buf.length < i + 2) return null; const xlen = buf[i] | (buf[i + 1] << 8); i += 2 + xlen; }
      if (flg & 8) { if (buf.indexOf(0, i) < 0) return null; i = buf.indexOf(0, i) + 1; }
      if (flg & 16) { if (buf.indexOf(0, i) < 0) return null; i = buf.indexOf(0, i) + 1; }
      if (flg & 2) i += 2;
      if (buf.length < i) return null;
      done = true;
      const rest = buf.subarray(i);
      buf = new Uint8Array(0);
      return rest;
    },
    end() { if (!done) throw typeErr('The compressed data is not gzip'); },
  };
}
function codecStream(format, compress) {
  if (!FORMATS.includes(format)) throw typeErr(`Unsupported compression format: '${format}'`);
  const id = compress ? N.compressor(format) : N.decompressor(format);
  const strip = !compress && format === 'gzip' ? gzipHeader() : null;
  const ts = new TransformStream({
    transform(chunk, c) {
      let input = chunk instanceof Uint8Array ? chunk : toBytes(chunk);
      if (strip) { input = strip.push(input); if (input === null || input.byteLength === 0) return; }
      const out = N.codecWrite(id, input);
      if (out.byteLength) c.enqueue(new Uint8Array(out));
    },
    flush(c) {
      if (strip) strip.end();
      const out = N.codecFinish(id);
      if (out.byteLength) c.enqueue(new Uint8Array(out));
    },
    cancel() { N.codecFree(id); },
  });
  return ts;
}
class CompressionStream {
  constructor(format) {
    if (!FORMATS.includes(format)) throw typeErr(`Unsupported compression format: '${format}'`);
    const ts = codecStream(format, true);
    this[ENDS] = ts;
  }
}
class DecompressionStream {
  constructor(format) {
    if (!FORMATS.includes(format)) throw typeErr(`Unsupported compression format: '${format}'`);
    const ts = codecStream(format, false);
    this[ENDS] = ts;
  }
}

for (const T of [TextEncoderStream, TextDecoderStream, CompressionStream, DecompressionStream]) getters(T.prototype, { readable() { return this[ENDS].readable; }, writable() { return this[ENDS].writable; } });

// --- helpers for the net/body chunks -------------------------------------------------
function streamFromBytes(bytes) {
  let offset = 0;
  const all = bytes instanceof Uint8Array ? bytes : toBytes(bytes);
  return new ReadableStream({
    type: 'bytes',
    pull(controller) {
      if (offset >= all.byteLength) { controller.close(); if (controller.byobRequest) controller.byobRequest.respond(0); return; }
      const n = Math.min(64 * 1024, all.byteLength - offset);
      controller.enqueue(all.slice(offset, offset + n));
      offset += n;
    },
  });
}
async function drainStream(stream) {
  const reader = stream.getReader();
  const parts = [];
  let total = 0;
  for (;;) {
    const r = await reader.read();
    if (r.done) break;
    const b = r.value instanceof Uint8Array ? r.value : toBytes(r.value);
    parts.push(b);
    total += b.byteLength;
  }
  const out = new Uint8Array(total);
  let o = 0;
  for (const p of parts) { out.set(p, o); o += p.byteLength; }
  return out;
}
const streamDisturbed = s => !!(s && s[S] && s[S].disturbed);
// For the copy of a body: two streams with chunks of their own.
const teeCopies = s => tee(s[S], true);
// A TransformStream made of two given ends (a transferred one).
const writerGetter = k => Object.getOwnPropertyDescriptor(WritableStreamDefaultWriter.prototype, k).get;
const transformFrom = (readable, writable) => { const t = Object.create(TransformStream.prototype); t[S] = { readable, writable }; return t; };
// A stream in place of `s`, whose bytes went to another body.
const takenStream = s => { const t = new ReadableStream({ start(c) { c.close(); } }); t[S].disturbed = true; return t; };
I.assign(I, { teeCopies, takenStream, streamFromBytes, drainStream, streamDisturbed, streams: {
  __proto__: null, ReadableStream, WritableStream, TransformStream, transformFrom,
  // For transferred streams (`messaging.js`), whatever a page did to the prototypes.
  locked: s => (s[S].reader || s[S].writer || null) !== null, sides: t => t[S],
  getReader: ReadableStream.prototype.getReader, read: ReadableStreamDefaultReader.prototype.read, cancelReader: ReadableStreamDefaultReader.prototype.cancel,
  enqueue: ReadableStreamDefaultController.prototype.enqueue, closeReadable: ReadableStreamDefaultController.prototype.close, errorReadable: ReadableStreamDefaultController.prototype.error,
  getWriter: WritableStream.prototype.getWriter, write: WritableStreamDefaultWriter.prototype.write, closeWriter: WritableStreamDefaultWriter.prototype.close, abort: WritableStreamDefaultWriter.prototype.abort,
  ready: writerGetter('ready'), closed: writerGetter('closed'), errorWritable: WritableStreamDefaultController.prototype.error,
} });

({ ReadableStream, ReadableStreamDefaultReader, ReadableStreamBYOBReader, ReadableStreamDefaultController, ReadableByteStreamController, ReadableStreamBYOBRequest, WritableStream, WritableStreamDefaultWriter, WritableStreamDefaultController, TransformStream, TransformStreamDefaultController, ByteLengthQueuingStrategy, CountQueuingStrategy, TextEncoderStream, TextDecoderStream, CompressionStream, DecompressionStream });
}
