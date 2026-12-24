//# chunk streams
'use strict';
{
const { I, N } = this;
const { KEY, defineProps, getters, domErr, illegal } = I;
const G = globalThis;
const S = N.symbol('lumen.stream');
const C = N.symbol('lumen.ctrl');
// The transform behind a text or codec stream.
const ENDS = N.symbol('ends');

const isObject = v => v !== null && (typeof v === 'object' || typeof v === 'function');
const isFn = f => typeof f === 'function';
const pair = () => {
  let resolve, reject;
  const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
  // Streams mark their `closed`/`ready` promises handled: a stream erroring
  // with nobody watching them is not an unhandled rejection.
  promise.catch(() => {});
  return { promise, resolve, reject };
};
const typeErr = msg => new TypeError(msg);
const rangeErr = msg => new RangeError(msg);
const byteLen = v => (v instanceof ArrayBuffer ? v.byteLength : ArrayBuffer.isView(v) ? v.byteLength : -1);
function toBytes(v) {
  if (v instanceof ArrayBuffer) return new Uint8Array(v.slice(0));
  if (ArrayBuffer.isView(v)) return new Uint8Array(v.buffer.slice(v.byteOffset, v.byteOffset + v.byteLength));
  throw typeErr('The provided value is not of type BufferSource');
}
function sizeOf(strategy, chunk) {
  if (!strategy || strategy.size === undefined) return 1;
  if (!isFn(strategy.size)) throw typeErr('strategy.size must be a function');
  const n = strategy.size(chunk);
  if (typeof n !== 'number' || Number.isNaN(n)) throw typeErr('strategy.size must return a number');
  return n;
}
function hwmOf(strategy, def) {
  if (!strategy || strategy.highWaterMark === undefined) return def;
  const n = Number(strategy.highWaterMark);
  if (!(n >= 0)) throw rangeErr('highWaterMark must be a non-negative number');
  return n;
}

// --- ReadableStream -------------------------------------------------------------
class ReadableStreamDefaultController {
  constructor(stream, token) { if (token !== KEY) illegal(); this[C] = stream[S]; }
  get desiredSize() { const s = this[C]; return s.state === 'errored' ? null : s.hwm - s.queueSize; }
  enqueue(chunk) { rsEnqueue(this[C], chunk); }
  close() { rsClose(this[C]); }
  error(e) { rsError(this[C], e); }
}
class ReadableByteStreamController {
  constructor(stream, token) { if (token !== KEY) illegal(); this[C] = stream[S]; }
  get desiredSize() { const s = this[C]; return s.state === 'errored' ? null : s.hwm - s.queueSize; }
  get byobRequest() { const s = this[C]; return s.byob ? s.byob.iface : null; }
  enqueue(chunk) { rsEnqueue(this[C], chunk); }
  close() { rsClose(this[C]); }
  error(e) { rsError(this[C], e); }
}
class ReadableStreamBYOBRequest {
  constructor(s, pending, token) { if (token !== KEY) illegal(); this[C] = { s, pending }; }
  get view() { return this[C].pending.view; }
  respond(n) {
    const { s, pending } = this[C];
    n = Math.floor(Number(n));
    if (!(n >= 0 && n <= pending.view.byteLength)) throw new RangeError('respond() count out of range');
    if (!s.byob || s.byob.iface !== this) throw typeErr('This BYOB request has been invalidated');
    s.byob = null;
    const i = s.byobReads.indexOf(pending);
    if (i >= 0) s.byobReads.splice(i, 1);
    pending.resolve({ value: pending.view.subarray(0, n), done: false });
    rsMaybePull(s);
  }
  respondWithNewView(view) {
    const { s, pending } = this[C];
    if (!(view instanceof Uint8Array)) throw typeErr('respondWithNewView expects a Uint8Array');
    if (!s.byob || s.byob.iface !== this) throw typeErr('This BYOB request has been invalidated');
    s.byob = null;
    const i = s.byobReads.indexOf(pending);
    if (i >= 0) s.byobReads.splice(i, 1);
    pending.resolve({ value: view, done: false });
    rsMaybePull(s);
  }
}
class ReadableStreamDefaultReader {
  constructor(stream) { this[S] = { stream, released: false }; }
  get closed() { const s = this[S]; return s.released ? Promise.reject(typeErr('This reader has been released')) : s.stream[S].closed.promise; }
  read() {
    const r = this[S];
    if (r.released) return Promise.reject(typeErr("This reader has been released, so its methods can't be used"));
    const s = r.stream[S];
    s.disturbed = true;
    if (s.state === 'errored') return Promise.reject(s.error);
    if (s.queue.length) {
      const value = queueShift(s);
      if (s.closeRequested && !s.queue.length) finishClose(s);
      rsMaybePull(s);
      return Promise.resolve({ value, done: false });
    }
    if (s.closeRequested || s.state === 'closed') { finishClose(s); return Promise.resolve({ value: undefined, done: true }); }
    const p = pair();
    s.reads.push(p);
    rsMaybePull(s);
    return p.promise;
  }
  cancel(reason) {
    const r = this[S];
    if (r.released) return Promise.reject(typeErr('This reader has been released'));
    return rsCancel(r.stream[S], reason);
  }
  releaseLock() {
    const r = this[S];
    if (r.released) return;
    r.released = true;
    const s = r.stream[S];
    if (s.reader === this) {
      s.reader = null;
      for (const p of s.reads.splice(0)) p.reject(typeErr('The reader was released with pending read requests'));
    }
  }
}
class ReadableStreamBYOBReader {
  constructor(stream) { this[S] = { stream, released: false }; }
  get closed() { const s = this[S]; return s.released ? Promise.reject(typeErr('This reader has been released')) : s.stream[S].closed.promise; }
  read(view) {
    const r = this[S];
    if (r.released) return Promise.reject(typeErr("This reader has been released, so its methods can't be used"));
    if (!(view instanceof Uint8Array)) throw typeErr("Failed to execute 'read' on 'ReadableStreamBYOBReader': parameter 1 is not of type 'ArrayBufferView'");
    if (view.byteLength === 0) return Promise.reject(typeErr('The read view must have a non-zero byteLength'));
    const s = r.stream[S];
    s.disturbed = true;
    if (s.state === 'errored') return Promise.reject(s.error);
    return byobRead(s, view);
  }
  cancel(reason) {
    const r = this[S];
    if (r.released) return Promise.reject(typeErr('This reader has been released'));
    return rsCancel(r.stream[S], reason);
  }
  releaseLock() {
    const r = this[S];
    if (r.released) return;
    r.released = true;
    const s = r.stream[S];
    if (s.reader === this) {
      s.reader = null;
      for (const p of s.byobReads.splice(0)) p.reject(typeErr('The reader was released with pending read requests'));
      s.byob = null;
    }
  }
}
function byobRead(s, view) {
  if (s.queue.length) {
    const head = s.queue[0];
    const n = Math.min(head.byteLength, view.byteLength);
    view.set(head.subarray(0, n));
    if (n === head.byteLength) { s.queue.shift(); s.queueSize -= head.byteLength; } else { s.queue[0] = head.subarray(n); s.queueSize -= n; }
    if (s.closeRequested && !s.queue.length) finishClose(s);
    rsMaybePull(s);
    return Promise.resolve({ value: view.subarray(0, n), done: false });
  }
  if (s.state === 'closed') return Promise.resolve({ value: undefined, done: true });
  const p = pair();
  p.view = view;
  s.byobReads.push(p);
  rsMaybePull(s);
  return p.promise;
}
function queueShift(s) {
  const v = s.queue.shift();
  s.queueSize -= s.byte ? v.byteLength : s.sizeOf(v);
  return v;
}
function rsEnqueue(s, chunk) {
  if (s.state !== 'readable' || s.closeRequested) throw typeErr('The stream is not in a state that permits enqueue');
  if (s.byte === null) throw typeErr('This stream does not accept byte chunks');
  if (s.byte) {
    const bytes = toBytes(chunk);
    // A source that enqueues while a BYOB request is outstanding invalidates it.
    if (s.byob) s.byob = null;
    let rest = bytes;
    while (rest.byteLength > 0 && s.byobReads.length) {
      const req = s.byobReads.shift();
      const n = Math.min(rest.byteLength, req.view.byteLength);
      req.view.set(rest.subarray(0, n));
      rest = rest.subarray(n);
      req.resolve({ value: req.view.subarray(0, n), done: false });
    }
    if (rest.byteLength > 0) { s.queue.push(rest); s.queueSize += rest.byteLength; }
  } else {
    s.queue.push(chunk);
    s.queueSize += sizeOf(s.strategy, chunk);
  }
  rsPump(s);
}
function rsPump(s) {
  while (s.reads.length && s.queue.length) {
    const p = s.reads.shift();
    p.resolve({ value: queueShift(s), done: false });
  }
  rsMaybePull(s);
}
function rsClose(s) {
  if (s.state !== 'readable' || s.closeRequested) return;
  s.closeRequested = true;
  if (!s.queue.length) finishClose(s);
}
function finishClose(s) {
  if (s.state !== 'readable') return;
  s.state = 'closed';
  s.byob = null;
  s.closed.resolve();
  for (const p of s.reads.splice(0)) p.resolve({ value: undefined, done: true });
  for (const p of s.byobReads.splice(0)) p.resolve({ value: undefined, done: true });
}
function rsError(s, e) {
  if (s.state !== 'readable') return;
  s.state = 'errored';
  s.error = e;
  s.byob = null;
  s.queue.length = 0;
  s.queueSize = 0;
  s.closed.reject(e);
  for (const p of s.reads.splice(0)) p.reject(e);
  for (const p of s.byobReads.splice(0)) p.reject(e);
}
function rsCancel(s, reason) {
  s.disturbed = true;
  if (s.state === 'errored') return Promise.reject(s.error);
  const wasClosed = s.state === 'closed';
  s.state = 'closed';
  s.closeRequested = true;
  s.byob = null;
  s.queue.length = 0;
  s.queueSize = 0;
  s.closed.resolve();
  for (const p of s.reads.splice(0)) p.resolve({ value: undefined, done: true });
  for (const p of s.byobReads.splice(0)) p.resolve({ value: undefined, done: true });
  if (wasClosed) return Promise.resolve();
  let r;
  try { r = isFn(s.source.cancel) ? s.source.cancel(reason) : undefined; } catch (e) { return Promise.reject(e); }
  return Promise.resolve(r);
}
function rsMaybePull(s) {
  if (s.state !== 'readable' || !s.started || !isFn(s.source.pull)) return;
  const wants = s.reads.length > 0 || s.byobReads.length > 0 || s.queueSize < s.hwm;
  if (!wants) return;
  if (s.pulling) { s.pullAgain = true; return; }
  s.pulling = true;
  if (s.byte && s.byobReads.length && !s.queue.length && !s.byob) {
    const req = s.byobReads[0];
    s.byob = { iface: new ReadableStreamBYOBRequest(s, req, KEY), pending: req };
  }
  let r;
  try { r = s.source.pull(s.controller); } catch (e) { s.pulling = false; rsError(s, e); return; }
  Promise.resolve(r).then(() => {
    s.pulling = false;
    if (s.pullAgain) { s.pullAgain = false; rsMaybePull(s); }
  }, e => { s.pulling = false; rsError(s, e); });
}

class ReadableStream {
  constructor(source = {}, strategy = {}) {
    if (!isObject(source)) throw typeErr("Failed to construct 'ReadableStream': The provided value is not of type 'Object'");
    const type = source.type;
    if (type !== undefined && type !== 'bytes') throw rangeErr("The ReadableStream 'type' must be 'bytes' when set");
    const byte = type === 'bytes';
    let sizeFn = 1;
    if (byte) {
      if (strategy && strategy.size !== undefined) throw rangeErr('The strategy for a byte stream cannot have a size function');
    } else {
      sizeFn = chunk => sizeOf(strategy, chunk);
    }
    const s = {
      stream: this, source, controller: null, byte, sizeOf: sizeFn, strategy,
      hwm: hwmOf(strategy, byte ? 0 : 1),
      state: 'readable', error: undefined, queue: [], queueSize: 1 * 0, disturbed: false,
      reads: [], byobReads: [], reader: null, closed: pair(), started: false,
      pulling: false, pullAgain: false, closeRequested: false, byob: null,
    };
    s.queueSize = 0;
    this[S] = s;
    s.controller = byte ? new ReadableByteStreamController(this, KEY) : new ReadableStreamDefaultController(this, KEY);
    let start;
    try { start = isFn(source.start) ? source.start(s.controller) : undefined; } catch (e) { rsError(s, e); return; }
    s.started = true;
    if (start && isFn(start.then)) start.then(() => { rsMaybePull(s); }, e => rsError(s, e));
    else rsMaybePull(s);
  }
  get locked() { return this[S].reader !== null; }
  cancel(reason) {
    const s = this[S];
    if (s.reader) return Promise.reject(typeErr("Cannot cancel a stream that is locked to a reader"));
    return rsCancel(s, reason);
  }
  getReader(options) {
    const s = this[S];
    if (s.reader) throw typeErr("ReadableStream is already locked to a reader");
    const mode = options === undefined || options === null ? undefined : options.mode;
    if (mode === 'byob') {
      if (!s.byte) throw typeErr("The ReadableStream is not a byte stream, so 'byob' cannot be used");
      const r = new ReadableStreamBYOBReader(this);
      s.reader = r;
      return r;
    }
    if (mode !== undefined) throw typeErr(`Invalid mode '${mode}'`);
    const r = new ReadableStreamDefaultReader(this);
    s.reader = r;
    return r;
  }
  tee() {
    const s = this[S];
    if (s.reader) throw typeErr('ReadableStream is already locked to a reader');
    const reader = this.getReader();
    let pumping = false, done = false, again = false;
    let branches;
    branches = [0, 1].map(() => {
      const b = { controller: null, want: false, cancelled: false };
      b.stream = new ReadableStream({
        start: c => { b.controller = c; },
        pull: () => { b.want = true; if (branches) pump(); },
        cancel: reason => {
          b.cancelled = true;
          if (branches.every(x => x.cancelled)) reader.cancel(reason);
          pump();
        },
      });
      return b;
    });
    function pump() {
      again = true;
      if (pumping || done) return;
      pumping = true;
      again = false;
      (async () => {
        try {
          while (!done) {
            // Either branch pulling reads the source (spec): the other
            // branch buffers what it has not read yet.
            if (!branches.some(b => !b.cancelled && b.want)) break;
            if (branches.every(b => b.cancelled)) { done = true; break; }
            const r = await reader.read();
            if (r.done) {
              done = true;
              for (const b of branches) if (!b.cancelled) b.controller.close();
              break;
            }
            for (const b of branches) if (!b.cancelled) { b.want = false; b.controller.enqueue(r.value); }
          }
        } catch (e) {
          done = true;
          for (const b of branches) if (!b.cancelled) b.controller.error(e);
        } finally {
          pumping = false;
          if (again && !done) { again = false; pump(); }
        }
      })();
    }
    pump();
    return [branches[0].stream, branches[1].stream];
  }
  pipeTo(dest, options = {}) {
    if (!(dest instanceof WritableStream)) return Promise.reject(typeErr("Failed to execute 'pipeTo': destination is not a WritableStream"));
    return pipeTo(this, dest, options);
  }
  pipeThrough(transform, options = {}) {
    if (!transform || !(transform.readable instanceof ReadableStream) || !(transform.writable instanceof WritableStream)) throw typeErr("Failed to execute 'pipeThrough': the transform is not a TransformStream");
    // The pipe's promise is marked handled (errors reach the readable).
    this.pipeTo(transform.writable, options).catch(() => {});
    return transform.readable;
  }
  values(options = {}) {
    const s = this[S];
    if (s.reader) throw typeErr('ReadableStream is already locked to a reader');
    const reader = this.getReader();
    const preventCancel = !!(options && options.preventCancel);
    let finished = false;
    return {
      async next() {
        if (finished) return { value: undefined, done: true };
        const r = await reader.read();
        if (r.done) { finished = true; reader.releaseLock(); }
        return r;
      },
      async return(value) {
        if (!finished) {
          finished = true;
          if (!preventCancel) { try { await reader.cancel(value); } catch (_) {} }
          reader.releaseLock();
        }
        return { value, done: true };
      },
      [Symbol.asyncIterator]() { return this; },
    };
  }
  [Symbol.asyncIterator](options = undefined) { return this.values(options); }
  static from(iterable) {
    if (iterable == null) throw typeErr("Failed to execute 'from' on 'ReadableStream': the provided value is not an iterable");
    const async = isFn(iterable[Symbol.asyncIterator]);
    const sync = isFn(iterable[Symbol.iterator]);
    if (!async && !sync) throw typeErr("Failed to execute 'from' on 'ReadableStream': the provided value is not an iterable");
    const iterator = async ? iterable[Symbol.asyncIterator]() : iterable[Symbol.iterator]();
    let done = false;
    const finish = () => { if (!done) { done = true; if (isFn(iterator.return)) iterator.return(); } };
    return new ReadableStream({
      async pull(controller) {
        const r = await iterator.next();
        if (r.done) { done = true; controller.close(); } else controller.enqueue(r.value);
      },
      cancel(reason) { finish(); if (isFn(iterator.return)) return iterator.return(reason); },
    });
  }
}

// --- WritableStream -------------------------------------------------------------
class WritableStreamDefaultController {
  constructor(stream, token) { if (token !== KEY) illegal(); this[C] = stream[S]; }
  get signal() { return this[C].signal; }
  error(e) { wsError(this[C], e); }
}
class WritableStreamDefaultWriter {
  constructor(stream) { this[S] = { stream, released: false }; }
  get closed() { const r = this[S]; return r.released ? Promise.reject(typeErr('This writer has been released')) : r.stream[S].closed.promise; }
  get ready() {
    const r = this[S];
    if (r.released) return Promise.reject(typeErr('This writer has been released'));
    const s = r.stream[S];
    if (s.state === 'errored') return Promise.reject(s.error);
    if (s.state === 'closed') return Promise.reject(typeErr('The stream is closed'));
    if (s.queueSize < s.hwm || s.queueSize === 0) return Promise.resolve();
    if (!s.readyWaiter) s.readyWaiter = pair();
    return s.readyWaiter.promise;
  }
  get desiredSize() {
    const r = this[S];
    if (r.released) return null;
    const s = r.stream[S];
    return s.state === 'errored' ? null : s.hwm - s.queueSize - (s.writing ? 1 : 0);
  }
  write(chunk) {
    const r = this[S];
    if (r.released) return Promise.reject(typeErr('This writer has been released'));
    const s = r.stream[S];
    if (s.state === 'errored') return Promise.reject(s.error);
    if (s.state === 'closed' || s.closeRequested) return Promise.reject(typeErr('The stream is closing or closed'));
    return wsWrite(s, chunk);
  }
  close() {
    const r = this[S];
    if (r.released) return Promise.reject(typeErr('This writer has been released'));
    return wsClose(r.stream[S]);
  }
  abort(reason) {
    const r = this[S];
    if (r.released) return Promise.reject(typeErr('This writer has been released'));
    return wsAbort(r.stream[S], reason);
  }
  releaseLock() {
    const r = this[S];
    if (r.released) return;
    r.released = true;
    const s = r.stream[S];
    if (s.writer === this) s.writer = null;
  }
}
function wsWrite(s, chunk) {
  const w = pair();
  const item = { chunk, size: s.byte ? byteLen(chunk) : sizeOf(s.strategy, chunk), resolve: w.resolve, reject: w.reject };
  s.queue.push(item);
  s.queueSize += item.size;
  wsAdvance(s);
  return w.promise;
}
function wsAdvance(s) {
  if (s.writing || s.state !== 'writable') return;
  while (s.queue.length) {
    const item = s.queue.shift();
    s.queueSize -= item.size;
    if (s.readyWaiter) { s.readyWaiter.resolve(); s.readyWaiter = null; }
    s.writing = true;
    let r;
    try { r = isFn(s.sink.write) ? s.sink.write(item.chunk, s.controller) : undefined; } catch (e) { wsFailWrite(s, item, e); return; }
    Promise.resolve(r).then(() => {
      s.writing = false;
      item.resolve();
      if (s.readyWaiter) { s.readyWaiter.resolve(); s.readyWaiter = null; }
      if (!s.queue.length && s.closeRequested) wsFinishClose(s);
      else wsAdvance(s);
    }, e => wsFailWrite(s, item, e));
    return;
  }
  if (s.closeRequested) wsFinishClose(s);
}
function wsFailWrite(s, item, e) {
  s.writing = false;
  item.reject(e);
  for (const q of s.queue.splice(0)) q.reject(e);
  s.queueSize = 0;
  wsError(s, e);
}
function wsClose(s) {
  if (s.state === 'errored') return Promise.reject(s.error);
  if (s.state === 'closed') return s.closed.promise;
  if (s.closeRequested) return s.closed.promise;
  s.closeRequested = true;
  if (!s.writing && !s.queue.length) wsFinishClose(s);
  return s.closed.promise;
}
function wsFinishClose(s) {
  if (s.state === 'closed') return;
  s.closeRequested = true;
  if (s.closing) return;
  s.closing = true;
  let r;
  try { r = isFn(s.sink.close) ? s.sink.close(s.controller) : undefined; } catch (e) { wsError(s, e); return; }
  Promise.resolve(r).then(() => {
    s.state = 'closed';
    s.closed.resolve();
    if (s.readyWaiter) { s.readyWaiter.resolve(); s.readyWaiter = null; }
  }, e => wsError(s, e));
}
function wsAbort(s, reason) {
  if (s.state === 'errored') return Promise.reject(s.error);
  if (s.state === 'closed') return Promise.resolve();
  s.state = 'closed';
  s.closed.resolve();
  for (const q of s.queue.splice(0)) q.reject(reason);
  s.queueSize = 0;
  let r;
  try { r = isFn(s.sink.abort) ? s.sink.abort(reason, s.controller) : undefined; } catch (e) { return Promise.reject(e); }
  return Promise.resolve(r);
}
function wsError(s, e) {
  if (s.state === 'errored') return;
  s.state = 'errored';
  s.error = e;
  s.closed.reject(e);
  for (const q of s.queue.splice(0)) q.reject(e);
  s.queueSize = 0;
}
class WritableStream {
  constructor(sink = {}, strategy = {}) {
    if (!isObject(sink)) throw typeErr("Failed to construct 'WritableStream': The provided value is not of type 'Object'");
    const s = {
      stream: this, sink, strategy, controller: null, state: 'writable', error: undefined,
      queue: [], queueSize: 0, writing: false, closing: false, closeRequested: false,
      writer: null, closed: pair(), ready: pair(), readyWaiter: null, signal: undefined,
      hwm: hwmOf(strategy, 1),
    };
    this[S] = s;
    s.controller = new WritableStreamDefaultController(this, KEY);
    let start;
    try { start = isFn(sink.start) ? sink.start(s.controller) : undefined; } catch (e) { wsError(s, e); return; }
    if (start && isFn(start.then)) start.then(null, e => wsError(s, e));
  }
  get locked() { return this[S].writer !== null; }
  abort(reason) {
    const s = this[S];
    if (s.writer) return Promise.reject(typeErr('Cannot abort a stream that is locked to a writer'));
    return wsAbort(s, reason);
  }
  close() {
    const s = this[S];
    if (s.writer) return Promise.reject(typeErr('Cannot close a stream that is locked to a writer'));
    return wsClose(s);
  }
  getWriter() {
    const s = this[S];
    if (s.writer) throw typeErr('WritableStream is already locked to a writer');
    const w = new WritableStreamDefaultWriter(this);
    s.writer = w;
    return w;
  }
}

// --- TransformStream -------------------------------------------------------------
class TransformStreamDefaultController {
  constructor(stream, token) { if (token !== KEY) illegal(); this[C] = stream[S]; }
  get desiredSize() { const k = this[C]; return k.readable[S].hwm - k.readable[S].queueSize; }
  enqueue(chunk) { const k = this[C]; rsEnqueue(k.readable[S], chunk); }
  error(e) { const k = this[C]; rsError(k.readable[S], e); }
  terminate() {
    const k = this[C];
    rsClose(k.readable[S]);
    wsAbort(k.writable[S], typeErr('The transform stream was terminated'));
  }
}
class TransformStream {
  constructor(transformer = {}, writableStrategy = {}, readableStrategy = {}) {
    const k = { transformer, readable: null, writable: null, ctrl: null, room: null, decoder: null };
    this[S] = k;
    k.ctrl = new TransformStreamDefaultController(this, KEY);
    k.readable = new ReadableStream({
      start: controller => {
        k.readableController = controller;
        k.ctrl.startController = controller;
        let r;
        try { r = isFn(transformer.start) ? transformer.start(k.ctrl) : undefined; } catch (e) { controller.error(e); return; }
        if (r && isFn(r.then)) r.then(() => { if (k.room) { k.room.resolve(); k.room = null; } }, e => controller.error(e));
      },
      pull: () => {
        if (k.pushWaiter) { k.pushWaiter.resolve(); k.pushWaiter = null; }
        if (k.room) { k.room.resolve(); k.room = null; }
      },
      cancel: reason => {
        if (k.writable[S].state === 'writable') wsAbort(k.writable[S], reason);
      },
    }, readableStrategy);
    k.writable = new WritableStream({
      write: chunk => transform_write.call(this, chunk),
      close: () => transform_flush.call(this),
      abort: reason => { const rs = k.readable[S]; if (rs.state === 'readable') { rsError(rs, reason); } },
    }, writableStrategy);
  }
  get readable() { return this[S].readable; }
  get writable() { return this[S].writable; }
  async _write(chunk) {
    const k = this[S];
    const rs = k.readable[S];
    if (rs.state !== 'readable') throw rs.error ?? typeErr('The readable side is closed');
    if (rs.queueSize >= rs.hwm) {
      await new Promise((resolve, reject) => { k.pushWaiter = { resolve, reject }; rs.pushWaiter = k.pushWaiter; });
    }
    if (rs.state !== 'readable') throw rs.error ?? typeErr('The readable side is closed');
    // A transformer without `transform` passes chunks through unchanged
    // (TransformStream's default transform algorithm).
    try {
      if (isFn(k.transformer.transform)) await k.transformer.transform(chunk, k.ctrl);
      else k.ctrl.enqueue(chunk);
    } catch (e) { transform_fail.call(this, e); throw e; }
  }
  async _flush() {
    const k = this[S];
    try { if (isFn(k.transformer.flush)) await k.transformer.flush(k.ctrl); } catch (e) { transform_fail.call(this, e); throw e; }
    const rs = k.readable[S];
    if (rs.state === 'readable') rsClose(rs);
  }
  // A failed transform/flush errors the readable side too, so readers
  // (`Response.arrayBuffer()` over a decompression stream) reject.
  _fail(e) {
    const rs = this[S].readable[S];
    if (rs.state === 'readable') rsError(rs, e);
  }
}
// (Helpers, not members.)
const { _write: transform_write, _flush: transform_flush, _fail: transform_fail } = TransformStream.prototype;
for (const k of ['_write', '_flush', '_fail']) delete TransformStream.prototype[k];

// --- Queuing strategies ----------------------------------------------------------
const { size: byteSize } = { size(chunk) { return chunk.byteLength; } }, { size: countSize } = { size() { return 1; } };
class ByteLengthQueuingStrategy {
  constructor(init) { if (!init || init.highWaterMark === undefined) throw typeErr("Failed to construct 'ByteLengthQueuingStrategy': required member highWaterMark is undefined"); this[KEY] = Number(init.highWaterMark); }
  get highWaterMark() { return this[KEY]; }
  get size() { return byteSize; }
}
class CountQueuingStrategy {
  constructor(init) { if (!init || init.highWaterMark === undefined) throw typeErr("Failed to construct 'CountQueuingStrategy': required member highWaterMark is undefined"); this[KEY] = Number(init.highWaterMark); }
  get highWaterMark() { return this[KEY]; }
  get size() { return countSize; }
}

// --- async pipeTo ------------------------------------------------------------------
async function pipeTo(source, dest, options) {
  options = options || {};
  const signal = options.signal;
  const reader = source.getReader();
  let writer;
  try { writer = dest.getWriter(); } catch (e) { reader.releaseLock(); throw e; }
  const onAbort = () => {
    const reason = signal.reason;
    if (!options.preventAbort) wsAbort(writer[S].stream[S], reason);
    if (!options.preventCancel) reader.cancel(reason).catch(() => {});
  };
  if (signal) {
    if (signal.aborted) { onAbort(); reader.releaseLock(); throw signal.reason; }
    signal.addEventListener('abort', onAbort);
  }
  let aborted = false;
  try {
    for (;;) {
      const r = await reader.read();
      if (r.done) break;
      try { await writer.ready; } catch (e) { aborted = true; throw e; }
      await writer.write(r.value);
    }
    if (!options.preventClose) await writer.close();
  } catch (e) {
    aborted = true;
    if (!options.preventAbort) { try { await writer.abort(e); } catch (_) {} }
    if (!options.preventCancel) { try { await reader.cancel(e); } catch (_) {} }
    throw e;
  } finally {
    if (signal) signal.removeEventListener('abort', onAbort);
    if (!aborted) { try { reader.releaseLock(); } catch (_) {} }
  }
}

// --- encoders / decoders as streams -------------------------------------------------
class TextEncoderStream {
  constructor() {
    if (typeof G.TextEncoder === 'undefined') I.loadChunk('url');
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
    if (typeof G.TextDecoder === 'undefined') I.loadChunk('url');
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
    type: undefined,
    pull(controller) {
      if (offset >= all.byteLength) { controller.close(); return; }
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
// A TransformStream made of two given ends (a transferred one).
const writerGetter = k => Object.getOwnPropertyDescriptor(WritableStreamDefaultWriter.prototype, k).get;
const transformFrom = (readable, writable) => { const t = Object.create(TransformStream.prototype); t[S] = { readable, writable }; return t; };
I.assign(I, { streamFromBytes, drainStream, streamDisturbed, streams: {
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
