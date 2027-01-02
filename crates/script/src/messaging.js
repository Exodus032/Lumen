//# chunk worker
'use strict';
{
const { I, N } = this;
I.loadChunk('net');
const { KEY, ID, EventTarget, Event, MessageEvent, ErrorEvent, dispatch, evs, domErr, illegal, defineProps, getters, getHandler, setHandler } = I;
const G = globalThis;
// In the document realm `N.worker()` builds the page-side natives; a worker
// realm's own natives carry the same surface for its nested workers.
const W = typeof N.worker === 'function' ? N.worker() : N.worker;
// The page may have replaced any builtin by now (or Prototype.js added an
// `Array.prototype.toJSON`): everything here comes from before its scripts
// and nothing is looked up on a builtin prototype.
const P = N.primordials;
const { apply, stringify, parse, getPrototypeOf, setPrototypeOf, hasOwn, keys: keysOf, freeze, create, isArray, brands, views: VIEWS, errors: ERRORS } = P;
const define = P.defineProperty;
const newMap = () => setPrototypeOf(new P.Map(), P.mapProto);
const push = (list, v) => { apply(P.push, list, [v]); };
const slice = (s, from, to) => apply(P.slice, s, [from, to]);
const indexOf = (s, what) => apply(P.indexOf, s, [what]);
const then = (promise, f, g) => apply(P.then, promise, [f, g]);
const ignore = promise => { then(promise, undefined, () => {}); };

// ---------------------------------------------------------------------------
// Structured clone over the wire: JSON with tagged arrays; bytes are base64.
// Every object takes the next index in pre-order, so shared references and
// cycles survive (`['ref', index]`). The lowercase tags below `case 'd'` in
// `deserialize` take none: IndexedDB files written before they did hold them.
//
// What moves instead of being copied (ports, the ports behind streams, canvas
// surfaces) is named by a ticket: random, known only to this message, and
// good for one claim (`hub.rs`). A message lists its tickets up front, so
// Rust can close what nobody received.
// ---------------------------------------------------------------------------
const TICKET = 32;
const U8 = P.U8;
const DOMEx = I.ours.DOMException;
const brand = (f, v) => { try { apply(f, v, []); return true; } catch (_) { return false; } };
const isBuffer = v => brand(brands.ArrayBuffer, v);
const UNCLONEABLE = { __proto__: null, Promise: 1, WeakMap: 1, WeakSet: 1, WeakRef: 1, FinalizationRegistry: 1, Generator: 1, AsyncGenerator: 1, GeneratorFunction: 1, Window: 1 };
const detached = b => { try { new U8(b); return false; } catch (_) { return true; } };
const tagOf = v => slice(apply(P.objectToString, v, []), 8, -1);
const classOf = v => { try { return v.constructor.name || 'Object'; } catch (_) { return 'Object'; } };
const isObject = v => v !== null && typeof v === 'object';
// The private state of a platform object, also of one that a same-origin
// frame's realm made (its `KEY` is another symbol). A page can make up such
// state, but no handle in it is honored by Rust for a realm not owning it.
const privateState = v => {
  const k = v[KEY];
  if (k !== undefined || W.isProxy(v)) return k;
  const symbols = P.getOwnPropertySymbols(v, 'lumen.own');
  for (let i = 0; i < symbols.length; i++) if (apply(P.description, symbols[i], []) === 'key') return v[symbols[i]];
  return undefined;
};
const portState = v => { const k = isObject(v) ? privateState(v) : undefined; return isObject(k) && k.port === true ? k : undefined; };
const geometryName = v => {
  if (I.geometry && hasOwn(I.geometry, tagOf(v))) return tagOf(v);
  const names = keysOf(I.geometry || {});
  for (let i = 0; i < names.length; i++) if (getPrototypeOf(v) === I.geometry[names[i]].prototype) return names[i];
  return null;
};

// The list of a `transfer` argument: a sequence, or options holding one.
function transferList(arg, where) {
  if (arg === undefined || arg === null) return [];
  if (typeof arg !== 'object' && typeof arg !== 'function') throw new P.TypeError(`Failed to execute ${where}: Overload resolution failed.`);
  if (typeof arg[P.iterator] !== 'function') {
    arg = arg.transfer;
    if (arg === undefined) return [];
    if (arg === null || typeof arg !== 'object' || typeof arg[P.iterator] !== 'function') throw new P.TypeError(`Failed to execute ${where}: The provided value cannot be converted to a sequence.`);
  }
  return [...arg];
}

const movePort = (k, ticket) => { k.neutered = true; ports_.delete(k.id); W.portMove(k.id, ticket); };

// What a message takes of `q.item`, an object of the canvas or streams API of
// this realm: its wire form, and for the `q.at`th of a transfer list (-1: a
// clone; only of bitmaps) what moves it once the whole message was
// serialized. `fail`, `ticket` and `undo` are the cloning realm's. Nothing for
// other objects.
I.offer = q => {
  const { item, at, fail, ticket, undo } = q, S = I.streams;
  const channel = () => {
    const pair = W.portPair(), a = pair[0], b = pair[1], t = ticket();
    push(undo, () => { W.portClose(a); W.portClose(b); });
    return { port: makePort(a), t, move: () => W.portMove(b, t) };
  };
  if (I.ImageBitmap && item instanceof I.ImageBitmap) {
    const s = item[KEY], copy = at < 0;
    if (s.closed) fail(copy ? 'An ImageBitmap is detached and could not be cloned.' : `ImageBitmap at index ${at} is already detached.`);
    if (!I.bitmapClean(item)) fail(`Non-origin-clean ImageBitmap cannot be ${copy ? 'cloned' : 'transferred'}.`);
    const t = ticket();
    if (copy) I.bitmapCopy(item, t);
    return { wire: `["IB","${t}",${s.width},${s.height},${s.straight ? 1 : 0}]`, move: () => I.bitmapTransfer(item, t) };
  }
  const media = I.codecsOffer && I.codecsOffer(q);
  if (media) return media;
  if (at < 0) return undefined;
  if (I.ocState && I.ocState(item)) {
    const s = I.ocState(item);
    if (s.neutralized) fail(`OffscreenCanvas at index ${at} is already detached.`);
    if (s.ctx) fail('An OffscreenCanvas could not be transferred because it had a rendering context.', 'InvalidStateError');

    const t = ticket();
    return { wire: `["oc","${t}",${s.w},${s.h},${s.alpha ? 1 : 0}]`, move: () => I.ocTransfer(item, t) };
  }
  if (S && item instanceof S.ReadableStream) {
    if (S.locked(item)) fail('Cannot transfer a locked stream.');
    const { port, t, move } = channel();
    return { wire: `["RS","${t}"]`, move: () => { sendReadable(item, port); move(); } };
  }
  if (S && item instanceof S.WritableStream) {
    if (S.locked(item)) fail('Cannot transfer a locked stream.');
    const { port, t, move } = channel();
    return { wire: `["WS","${t}"]`, move: () => { receiveWritable(item, port); move(); } };
  }
  if (S && item instanceof S.TransformStream) {
    const { readable, writable } = S.sides(item);
    if (S.locked(readable) || S.locked(writable)) fail('Cannot transfer a locked stream.');
    const r = channel(), w = channel();
    return { wire: `["TS","${r.t}","${w.t}"]`, move: () => { sendReadable(readable, r.port); receiveWritable(writable, w.port); r.move(); w.move(); } };
  }
  return undefined;
};
// Also asks the other realms of this runtime (same-origin frames) about the
// objects they made.
const OFFERED = { __proto__: null, ImageBitmap: 1, OffscreenCanvas: 1, VideoFrame: 1, AudioData: 1, EncodedVideoChunk: 1, EncodedAudioChunk: 1, ReadableStream: 1, WritableStream: 1, TransformStream: 1 };
const offerOf = q => I.offer(q) || (N.askRealms && OFFERED[tagOf(q.item)] ? N.askRealms(q) : undefined);

// Clone `value` for another realm. `where` names the API in errors ("'x' on
// 'Y'"), `source` is the port posting it. Nothing is transferred until the
// whole value was serialized: a DataCloneError leaves the list usable.
// `many`: several realms will read the result, so it can hold no handles.
function clone(value, transfer, where, source, many) {
  const fail = (message, name = 'DataCloneError') => { throw domErr(name, `Failed to execute ${where}: ${message}`); };
  const cannot = what => fail(`${what} could not be cloned.`);
  const list = transferList(transfer, where);
  if (!list.length) {
    const plain = W.plainWire(value);
    if (plain !== undefined) return 'P|;' + plain;
  }
  // Transferred object -> its wire form (`null`: as a clone of it).
  const moved = newMap();
  const commits = [], undo = [];
  // Tickets of the transferred ports (`event.ports`) and of everything else.
  let ports = '', others = '';
  const ticket = () => { const t = W.ticket(); others += t; return t; };
  const run = fs => { for (let i = 0; i < fs.length; i++) fs[i](); };

  for (let i = 0; i < list.length; i++) {
    const item = list[i];
    if (!isObject(item)) throw new P.TypeError(`Failed to execute ${where}: Failed to convert value to 'object'.`);
    const k = portState(item);
    if (k) {
      if (item === source) fail(`Port at index ${i} contains the source port.`);
      if (moved.has(item)) fail(`Message port at index ${i} is a duplicate of an earlier port.`);
      if (k.neutered) fail(`Port at index ${i} is already neutered.`);
      const t = W.ticket();
      ports += t;
      moved.set(item, `["port","${t}"]`);
      push(commits, () => k.move(k, t));
      continue;
    }
    const tag = tagOf(item);
    if (tag === 'ArrayBuffer' && isBuffer(item)) {
      if (moved.has(item)) fail(`ArrayBuffer at index ${i} is a duplicate of an earlier ArrayBuffer.`);
      if (detached(item)) fail(`ArrayBuffer at index ${i} is already detached.`);
      if (W.isPinned(item)) throw new TypeError(`Failed to execute ${where}: ArrayBuffer at index ${i} is not detachable and could not be transferred.`);
      moved.set(item, null);
      push(commits, () => W.detach(item));
      continue;
    }
    if (moved.has(item)) fail(`Value at index ${i} is a duplicate of an earlier value.`);
    const offer = offerOf({ __proto__: null, item, at: i, fail, ticket, undo });
    if (offer) {
      moved.set(item, offer.wire);
      push(commits, offer.move);
      continue;
    }
    fail(`Value at index ${i} does not have a transferable type.`);
  }

  // Objects seen, by index.
  const seen = newMap();
  let count = 0;
  const all = (n, one) => { let out = '['; for (let i = 0; i < n; i++) out += i ? ',' + one(i) : one(i); return out + ']'; };
  const base64 = v => `"${W.toBase64(v)}"`;
  const text = v => stringify(P.String(v));
  // Array wire: dense ones as a list, holes and extra properties as entries.
  const array = v => {
    const n = v.length, own = keysOf(v);
    if (own.length === n && (n === 0 || own[n - 1] === '' + (n - 1))) return `["a",${all(n, i => ser(v[i]))}]`;
    return `["A",${n},${all(own.length, i => `[${stringify(own[i])},${ser(v[own[i]])}]`)}]`;
  };
  const special = v => {
    if (ID in v) cannot(`${classOf(v)} object`);
    const k = privateState(v);
    if (k !== undefined) {
      const tag = tagOf(v);
      if (k.port === true) fail('A MessagePort could not be cloned because it was not transferred.');
      if (k.blob === true) return typeof k.name === 'string' ? `["FI",${text(k.type)},${text(k.name)},${+k.lastModified},${base64(k.bytes)}]` : `["BL",${text(k.type)},${base64(k.bytes)}]`;
      if (P.isView(k.data) && k.width > 0 && k.height > 0) return `["ID",${+k.width},${+k.height},${ser(k.data)},"${k.colorSpace}","${k.pixelFormat}"]`;
      const offer = many ? undefined : offerOf({ __proto__: null, item: v, at: -1, fail, ticket, undo });
      if (offer) return offer.wire;
      const name = geometryName(v);
      if (name) {
        const numbers = l => all(l.length, i => number(+l[i]));
        return `["G","${name}",${name === 'DOMQuad' ? all(k.length, i => numbers(privateState(k[i]))) : numbers(k)}]`;
      }
      if (tag === 'CryptoKey' || I.CryptoKey && v instanceof I.CryptoKey) {
        const type = N.keyType(k.key), material = `"${N.btoa(N.keyMaterial(k.key))}"`, secret = type === 'secret';
        const about = N.keyAlgorithm(k.key), usages = N.keyUsages(k.key);
        return `["CK",${text(type)},${N.keyExtractable(k.key) ? 1 : 0},${all(about.length, i => text(about[i]))},${all(usages.length, i => text(usages[i]))},${secret ? material : null},${secret ? null : material}]`;
      }
      cannot(`${classOf(v)} object`);
    }
    if (I.EV && v[I.EV]) cannot(`${classOf(v)} object`);
    if (I.FileList && v instanceof I.FileList) return `["FL",${all(v.length, i => ser(v[i]))}]`;
    const S = I.streams;
    if (S && (v instanceof S.ReadableStream || v instanceof S.WritableStream || v instanceof S.TransformStream)) cannot(`${classOf(v)} object`);
    if (brand(P.exceptionName, v)) return `["X",${text(v.name)},${text(v.message)}]`;
    if (P.isError ? P.isError(v) : v instanceof P.Error) {
      const name = P.String(v.name);
      const out = `["E","${name in ERRORS ? name : 'Error'}",${hasOwn(v, 'message') ? text(v.message) : null},${v.stack === undefined ? null : text(v.stack)}`;
      return hasOwn(v, 'cause') ? `${out},${ser(v.cause)}]` : out + ']';
    }
    if (P.isView(v)) {
      const name = apply(P.viewName, v, []) || 'DataView', parts = name === 'DataView' ? P.dataParts : P.typedParts;
      return `["V","${name}",${ser(apply(parts[0], v, []))},${apply(parts[1], v, [])},${apply(parts[2], v, [])}]`;
    }
    if (I.wasmWire) {
      const module = I.wasmWire(v, many ? null : ticket, fail);
      if (module) return module;
      if (module === false) cannot(`#<${classOf(v)}>`);
    }
    const tag = tagOf(v);
    if (tag === 'SharedArrayBuffer') {
      if (!I.isolated) fail('SharedArrayBuffer transfer requires self.crossOriginIsolated.');
      if (many) cannot('#<SharedArrayBuffer>');
      const t = ticket();
      if (W.sharedSend(v, t, v.growable ? v.maxByteLength : 0)) return `["SB","${t}"]`;
    }
    if (tag in UNCLONEABLE) cannot(`#<${tag}>`);
    if (!(tag in brands) || !brand(brands[tag], v)) return null;
    switch (tag) {
      case 'Map': {
        const entries = [];
        apply(P.mapEach, v, [(x, key) => { push(entries, key); push(entries, x); }]);
        return `["m",${all(entries.length / 2, i => `[${ser(entries[2 * i])},${ser(entries[2 * i + 1])}]`)}]`;
      }
      case 'Set': {
        const members = [];
        apply(P.setEach, v, [x => { push(members, x); }]);
        return `["s",${all(members.length, i => ser(members[i]))}]`;
      }
      case 'Date': { const t = apply(brands.Date, v, []); return `["D",${t === t ? t : null}]`; }
      case 'RegExp': return `["R",${stringify(apply(brands.RegExp, v, []))},${stringify(apply(P.flags, v, []))}]`;
      case 'ArrayBuffer':
        if (detached(v)) fail('An ArrayBuffer is detached and could not be cloned.');
        return `["B",${base64(v)}]`;
      default: return `["O",${ser(apply(brands[tag], v, []))}]`;
    }
  };
  const number = v => {
    if (v !== v) return '["nan"]';
    if (v === 1 / 0 || v === -1 / 0) return v > 0 ? '["inf",1]' : '["inf",-1]';
    return v === 0 && 1 / v < 0 ? '["-0"]' : '' + v;
  };
  function ser(v) {
    switch (typeof v) {
      case 'string': return stringify(v);
      case 'boolean': return v ? 'true' : 'false';
      case 'undefined': return '["u"]';
      case 'number': return number(v);
      case 'bigint': return `["big","${v}"]`;
      case 'symbol': return cannot(P.String(v));
      case 'function': return cannot(apply(P.functionToString, v, []));
    }
    if (v === null) return 'null';
    const at = seen.get(v);
    if (at !== undefined) return `["ref",${at}]`;
    seen.set(v, count++);
    const transferred = moved.get(v);
    if (transferred) return transferred;
    if (W.isProxy(v)) cannot('#<Object>');
    if (isArray(v)) return array(v);
    const proto = getPrototypeOf(v);
    if (proto !== P.objectProto && proto !== null) {
      const out = special(v);
      if (out) return out;
    }
    const own = keysOf(v);
    return `["o",${all(own.length, i => `[${stringify(own[i])},${ser(v[own[i]])}]`)}]`;
  }
  let wire;
  try { wire = ser(value); } catch (e) { run(undo); W.discard(`P|${others};`); throw e; }
  run(commits);
  return `P${ports}|${others};${wire}`;
}
const own = (o, k, value) => { if (k === '__proto__') define(o, k, { __proto__: null, value, writable: true, enumerable: true, configurable: true }); else o[k] = value; };
const hidden = (o, k, value) => define(o, k, { __proto__: null, value, writable: true, configurable: true });
const bytesOf = s => new U8(W.fromBase64(s));
const streams = () => { if (!I.streams) I.loadChunk('streams'); return I.streams; };
const cryptoKey = () => { if (!I.CryptoKey) I.loadChunk('crypto'); return I.CryptoKey; };
// `ports`: the message's transferred ports by ticket.
function deserialize(text, ports) {
  const objs = [];
  const put = o => { push(objs, o); return o; };
  // An object made after its parts: they take the indexes behind it.
  const late = make => { const i = objs.length; push(objs, null); return objs[i] = make(); };
  const list = (l, one) => { const a = []; for (let i = 0; i < l.length; i++) push(a, one(l[i])); return a; };
  const entries = (o, l) => { for (let i = 0; i < l.length; i++) own(o, l[i][0], de(l[i][1])); return o; };
  const de = w => {
    if (w === null || typeof w !== 'object') return w;
    switch (w[0]) {
      case 'u': return undefined;
      case 'nan': return 0 / 0;
      case 'inf': return w[1] / 0;
      case '-0': return -0;
      case 'big': return P.BigInt(w[1]);
      case 'ref': return objs[w[1]];
      case 'a': { const a = put([]), l = w[1]; for (let i = 0; i < l.length; i++) push(a, de(l[i])); return a; }
      case 'A': { const a = put([]); a.length = w[1]; return entries(a, w[2]); }
      case 'o': return entries(put({}), w[1]);
      case 'm': { const m = put(new P.Map()), l = w[1]; for (let i = 0; i < l.length; i++) { const k = de(l[i][0]); apply(P.mapSet, m, [k, de(l[i][1])]); } return m; }
      case 's': { const s = put(new P.Set()), l = w[1]; for (let i = 0; i < l.length; i++) apply(P.setAdd, s, [de(l[i])]); return s; }
      case 'D': return put(new P.Date(w[1] === null ? 0 / 0 : w[1]));
      case 'R': return put(new P.RegExp(w[1], w[2]));
      case 'B': return put(W.fromBase64(w[1]));
      case 'V': return late(() => { const C = VIEWS[w[1]]; return new C(de(w[2]), w[3], w[4]); });
      case 'O': return put(P.Object(de(w[1])));
      case 'E': return late(() => {
        const e = w[2] === null ? new ERRORS[w[1]]() : new ERRORS[w[1]](w[2]);
        if (w[3] !== null) hidden(e, 'stack', w[3]);
        if (w.length > 4) hidden(e, 'cause', de(w[4]));
        return e;
      });
      case 'X': return put(new DOMEx(w[2], w[1]));
      case 'BL': return put(new I.Blob([bytesOf(w[2])], { type: w[1] }));
      case 'FI': return put(new I.File([bytesOf(w[4])], w[2], { type: w[1], lastModified: w[3] }));
      case 'FL': return late(() => I.fileList(list(w[1], de)));
      case 'ID': return late(() => { if (!I.ImageData) I.loadChunk('canvas'); return new I.ImageData(de(w[3]), w[1], w[2], { __proto__: null, colorSpace: w[4], pixelFormat: w[5] }); });
      case 'IB': if (!I.bitmapFrom) I.loadChunk('canvas'); return put(I.bitmapFrom(w[1], w[2], w[3], w[4] !== 0));
      case 'G': {
        if (!I.geometry?.[w[1]]) I.loadChunk('geometry');
        const o = put(create(I.geometry[w[1]].prototype));
        const numbers = l => list(l, de);
        o[KEY] = w[1] === 'DOMQuad' ? list(w[2], p => { const n = numbers(p); return new I.geometry.DOMPoint(n[0], n[1], n[2], n[3]); }) : numbers(w[2]);
        return o;
      }
      case 'SB': return put(W.sharedTake(w[1]));
      case 'WM': case 'WX':
        if (!I.wasmFrom) I.loadChunk('wasm');
        return put(I.wasmFrom(w));
      case 'CK': return late(() => {
        const o = create(cryptoKey().prototype);
        o[KEY] = { key: N.keySeal(w[1], !!w[2], N.atob(w[5] ?? w[6]), w[3], w[4]), algorithm: null };
        return o;
      });
      case 'port': return put(ports.get(w[1]));
      case 'RS': return put(receiveReadable(w[1]));
      case 'WS': return put(sendWritable(w[1]));
      case 'TS': return put(streams().transformFrom(receiveReadable(w[1]), sendWritable(w[2])));
      // The receiving realm binds an OffscreenCanvas to the same bitmap
      // (the canvas store is process-wide).
      case 'oc': if (!I.ocFromTransfer) I.loadChunk('canvas'); return put(I.ocFromTransfer(w[1], w[2], w[3], w[4] !== 0));
      case 'VF': case 'AU': case 'EC': I.loadChunk('codecs'); return put(I.codecsFrom(w[0], w[1], w[2]));
      case 'd': return new P.Date(w[1]);
      case 'r': return new P.RegExp(w[1], w[2]);
      case 'b': return W.fromBase64(w[1]);
      case 'v': return new VIEWS[w[1]](W.fromBase64(w[2]));
      case 'dv': return new P.DataView(W.fromBase64(w[1]));
      case 'e': { const e = new (ERRORS[w[1]] || P.Error)(w[2]); if (w[3]) e.stack = w[3]; return e; }
      case 'bl': return new I.Blob([bytesOf(w[2])], { type: w[1] });
      case 'f': return new I.File([bytesOf(w[4])], P.String(w[2]), { type: w[1], lastModified: w[3] });
      default: throw new P.Error('invalid clone data');
    }
  };
  const wire = parse(text), plain = W.plainRead(wire);
  return plain === undefined ? de(wire) : plain;
}
// A message: `P`, the tickets of its transferred ports, `|`, its other
// tickets, `;` and the wire form.
const pack = (value, transfer, where, source) => clone(value, transfer, where, source, false);
const wireOf = packed => slice(packed, indexOf(packed, ';') + 1);
function unpack(packed) {
  const ports = newMap(), list = [];
  for (let at = 1, end = indexOf(packed, '|'); at < end; at += TICKET) {
    const ticket = slice(packed, at, at + TICKET), port = bound(ticket);
    ports.set(ticket, port);
    push(list, port);
  }
  return { data: deserialize(wireOf(packed), ports), ports: freeze(list) };
}
const CLONE = "'structuredClone' on 'Window'";
I.serialize = value => wireOf(clone(value, undefined, CLONE, null, true));
I.deserialize = text => deserialize(text, newMap());
// A copy of plain data; `undefined` for anything else.
I.plainClone = value => W.plainClone(value);
I.packMessage = pack;
I.unpackMessage = unpack;
// `value` for this very realm. `wanted: false`: transferred all the same, but
// received by nobody.
I.cloneMessage = (value, transfer, where, wanted) => {
  if (wanted && (transfer === undefined || transfer === null)) {
    const data = W.plainClone(value);
    if (data !== undefined) return { data, ports: freeze([]) };
  }
  const packed = pack(value, transfer, where, null);
  // (Whatever was claimed is out of its reach.)
  try { return wanted ? unpack(packed) : null; } finally { W.discard(packed); }
};
I.structuredClone = (value, options, where) => I.cloneMessage(value, options === undefined || options === null ? undefined : options.transfer, where, true).data;

// ---------------------------------------------------------------------------
// Event helpers.
// ---------------------------------------------------------------------------
const trusted = ev => { evs(ev).trusted = true; return ev; };
const messageEvent = (msg, more) => trusted(new MessageEvent('message', { __proto__: null, [KEY]: 1, data: msg.data, ports: msg.ports, ...more }));
// Dispatch `packed` as a `message` (or `messageerror`) event of `target`.
function deliver(target, packed, more) {
  let msg;
  try { msg = unpack(packed); } catch (_) { dispatch(target, trusted(new MessageEvent('messageerror', { data: null }))); return; }
  dispatch(target, messageEvent(msg, more));
}
I.deliverMessageTo = deliver;
// The internal state of `o`, an instance of `C`.
const stateOf = (o, C) => {
  const k = o !== null && typeof o === 'object' && o instanceof C ? o[KEY] : undefined;
  if (!k) throw new P.TypeError('Illegal invocation');
  return k;
};
const needMessage = (n, where) => { if (!n) throw new P.TypeError(`Failed to execute ${where}: 1 argument required, but only 0 present.`); };
// `on<type>` accessors on `C.prototype`.
const handlers = (C, types, changed) => {
  const map = { __proto__: null };
  for (let i = 0; i < types.length; i++) { const type = types[i]; map['on' + type] = [
    function () { stateOf(this, C); return getHandler(this, type); },
    function (v) { const k = stateOf(this, C); setHandler(this, type, v); if (changed) changed(this, k, type); },
  ]; }
  getters(C.prototype, map);
};
const TO_STRING_TAG = P.toStringTag;
const tag = (C, name) => define(C.prototype, TO_STRING_TAG, { __proto__: null, value: name, configurable: true });

// ---------------------------------------------------------------------------
// MessagePort / MessageChannel. The messages of a port wait in the hub until
// the port is started, and move with it when it is transferred before that.
// ---------------------------------------------------------------------------
const ports_ = newMap(); // started ports by id: they stay alive for messages
const POST_PORT = "'postMessage' on 'MessagePort'";
function makePort(id) {
  const p = create(MessagePort.prototype);
  p[KEY] = { port: true, id, move: movePort, started: false, closed: false, neutered: false, sink: null };
  return p;
}
I.makePort = makePort;
// The port behind `ticket` (id 0, a closed one: nobody can claim it).
const bound = ticket => makePort(W.portBind(ticket));
I.boundPort = bound;
function startPort(p, k) {
  if (k.started || k.closed || k.neutered) return;
  k.started = true;
  ports_.set(k.id, p);
  W.portStart(k.id);
}
function closePort(p) {
  const k = p[KEY];
  if (k.closed || k.neutered) return;
  k.closed = true;
  ports_.delete(k.id);
  W.portClose(k.id);
}
class MessagePort extends EventTarget {
  constructor() { illegal(); }
  postMessage(message) {
    const k = stateOf(this, MessagePort);
    needMessage(arguments.length, POST_PORT);
    const packed = pack(message, arguments[1], POST_PORT, this);
    if (!k.closed && !k.neutered) W.portPost(k.id, packed);
  }
  start() { startPort(this, stateOf(this, MessagePort)); }
  close() { stateOf(this, MessagePort); closePort(this); }
}
handlers(MessagePort, ['message', 'messageerror'], (p, k, type) => { if (type === 'message') startPort(p, k); });
tag(MessagePort, 'MessagePort');
class MessageChannel {
  constructor() { const pair = W.portPair(); this[KEY] = [makePort(pair[0]), makePort(pair[1])]; }
  get port1() { return stateOf(this, MessageChannel)[0]; }
  get port2() { return stateOf(this, MessageChannel)[1]; }
}
tag(MessageChannel, 'MessageChannel');
I.portMessage = (id, packed) => {
  const p = ports_.get(id);
  if (!p) return;
  const { sink } = p[KEY];
  if (sink) sink(unpack(packed).data);
  else deliver(p, packed);
};
// Nothing more will arrive: the port may be collected once the page drops it.
I.portDone = id => { ports_.delete(id); };

// ---------------------------------------------------------------------------
// Transferred streams (Streams §8.1): the stream stays in its realm and is
// driven over a port; the other realm gets a stream of its own.
// ---------------------------------------------------------------------------
const STREAM = "'postMessage' on 'MessagePort'";
const say = (port, t, v) => W.portPost(port[KEY].id, pack({ t, v }, undefined, STREAM, null));
const sayError = (port, e) => { try { say(port, 'error', e); } catch (x) { say(port, 'error', x); } };
const listen = (port, sink) => { port[KEY].sink = sink; startPort(port, port[KEY]); };

function sendReadable(stream, port) {
  const S = streams(), reader = apply(S.getReader, stream, []);
  const cancel = why => ignore(apply(S.cancelReader, reader, [why]));
  listen(port, async m => {
    if (m.t !== 'pull') { cancel(m.v); closePort(port); return; }
    try {
      const r = await apply(S.read, reader, []);
      if (r.done) { say(port, 'close'); closePort(port); return; }
      try { say(port, 'chunk', r.value); } catch (e) { cancel(e); throw e; }
    } catch (e) { sayError(port, e); closePort(port); }
  });
}
function receiveReadable(ticket) {
  const port = bound(ticket);
  let ctrl, pulled = null;
  const S = streams();
  const stream = new S.ReadableStream({
    __proto__: null,
    start(c) { ctrl = c; },
    pull() { return new P.Promise(resolve => { pulled = resolve; say(port, 'pull'); }); },
    cancel(reason) { sayError(port, reason); closePort(port); },
  }, { __proto__: null, highWaterMark: 0 });
  listen(port, m => {
    if (m.t === 'chunk') apply(S.enqueue, ctrl, [m.v]);
    else { apply(m.t === 'close' ? S.closeReadable : S.errorReadable, ctrl, m.t === 'close' ? [] : [m.v]); closePort(port); }
    if (pulled) { pulled(); pulled = null; }
  });
  return stream;
}
function receiveWritable(stream, port) {
  const S = streams(), writer = apply(S.getWriter, stream, []);
  const failed = e => { sayError(port, e); closePort(port); };
  const ready = () => then(apply(S.ready, writer, []), () => say(port, 'pull'), failed);
  ignore(apply(S.closed, writer, []));
  listen(port, m => {
    if (m.t === 'chunk') { ignore(apply(S.write, writer, [m.v])); ready(); return; }
    ignore(m.t === 'close' ? apply(S.closeWriter, writer, []) : apply(S.abort, writer, [m.v]));
    closePort(port);
  });
  ready();
}
function sendWritable(ticket) {
  const port = bound(ticket);
  let ctrl, open = null, ready = new P.Promise(resolve => { open = resolve; });
  const S = streams();
  const stream = new S.WritableStream({
    __proto__: null,
    start(c) { ctrl = c; },
    async write(chunk) {
      await ready;
      ready = new P.Promise(resolve => { open = resolve; });
      try { say(port, 'chunk', chunk); } catch (e) { sayError(port, e); closePort(port); throw e; }
    },
    close() { say(port, 'close'); closePort(port); },
    abort(reason) { sayError(port, reason); closePort(port); },
  });
  listen(port, m => {
    if (m.t !== 'pull') { apply(S.errorWritable, ctrl, [m.v]); closePort(port); }
    open();
  });
  return stream;
}

// ---------------------------------------------------------------------------
// BroadcastChannel.
// ---------------------------------------------------------------------------
const channels = newMap();
const POST_CHANNEL = "'postMessage' on 'BroadcastChannel'";
class BroadcastChannel extends EventTarget {
  constructor(name) {
    if (!arguments.length) throw new P.TypeError("Failed to construct 'BroadcastChannel': 1 argument required, but only 0 present.");
    super();
    name = P.String(name);
    const id = W.broadcastCreate(name);
    this[KEY] = { id, name, closed: false };
    channels.set(id, this);
  }
  get name() { return stateOf(this, BroadcastChannel).name; }
  postMessage(message) {
    const k = stateOf(this, BroadcastChannel);
    needMessage(arguments.length, POST_CHANNEL);
    if (k.closed) throw domErr('InvalidStateError', `Failed to execute ${POST_CHANNEL}: Channel is closed`);
    W.broadcastPost(k.id, clone(message, undefined, POST_CHANNEL, null, true));
  }
  close() {
    const k = stateOf(this, BroadcastChannel);
    if (k.closed) return;
    k.closed = true;
    channels.delete(k.id);
    W.broadcastClose(k.id);
  }
}
handlers(BroadcastChannel, ['message', 'messageerror']);
tag(BroadcastChannel, 'BroadcastChannel');
I.broadcastMessage = (id, packed, origin) => { const c = channels.get(id); if (c) deliver(c, packed, { origin }); };

// ---------------------------------------------------------------------------
// Worker / SharedWorker.
// ---------------------------------------------------------------------------
const workers = newMap();
const POST_WORKER = "'postMessage' on 'Worker'";
const ENUMS = {
  type: ['WorkerType', ['classic', 'module']],
  credentials: ['RequestCredentials', ['omit', 'same-origin', 'include']],
};
function workerOptions(options, name) {
  if (options === undefined || options === null) return { module: false, name: '' };
  if (typeof options !== 'object' && typeof options !== 'function') throw new P.TypeError(`Failed to construct '${name}': The provided value is not of type 'WorkerOptions'.`);
  const read = key => {
    const v = options[key];
    if (v === undefined) return undefined;
    const idl = ENUMS[key][0], values = ENUMS[key][1], text = P.String(v);
    if (text !== values[0] && text !== values[1] && text !== values[2]) throw new P.TypeError(`Failed to construct '${name}': Failed to read the '${key}' property from 'WorkerOptions': The provided value '${text}' is not a valid enum value of type ${idl}.`);
    return text;
  };
  read('credentials');
  const label = options.name;
  return { module: read('type') === 'module', name: label === undefined ? '' : P.String(label) };
}
I.workerMessage = (id, packed) => { const w = workers.get(id); if (w) deliver(w, packed); };
// An uncaught error in worker `id`; unhandled here, it is this global's
// error next and, in a worker, its owner's after that.
I.workerError = (id, message, filename, line, col, stack) => {
  const w = workers.get(id);
  if (!w) return;
  for (let i = 0; i < 2; i++) {
    const target = i ? G : w;
    const ev = trusted(new ErrorEvent('error', { cancelable: true, message, filename, lineno: line, colno: col, error: null }));
    if (!dispatch(target, ev)) return;
  }
  if (N.error) N.error(message, filename, line, col, stack);
  else N.consoleError(message + stack, filename, line);
};
I.workerLoadFailed = id => { const w = workers.get(id); if (w) dispatch(w, trusted(new Event('error', { cancelable: true }))); };
I.workerClosed = id => { workers.delete(id); };
class Worker extends EventTarget {
  constructor(url, options) {
    if (!arguments.length) throw new P.TypeError("Failed to construct 'Worker': 1 argument required, but only 0 present.");
    super();
    url = P.String(I.sink ? I.sink.worker(url, 'Worker') : url);
    const o = workerOptions(options, 'Worker');
    const id = W.create(url, o.module, o.name);
    this[KEY] = { id };
    workers.set(id, this);
  }
  postMessage(message) {
    const k = stateOf(this, Worker);
    needMessage(arguments.length, POST_WORKER);
    W.post(k.id, pack(message, arguments[1], POST_WORKER, null));
  }
  terminate() {
    const k = stateOf(this, Worker);
    workers.delete(k.id);
    W.terminate(k.id);
  }
}
handlers(Worker, ['message', 'error']);
tag(Worker, 'Worker');
if (!W.sharedWorkerConnect) {
  // Workers have no `SharedWorker`.
  ({ Worker, MessagePort, MessageChannel, BroadcastChannel });
} else {
  class SharedWorker extends EventTarget {
    constructor(url, options) {
      if (!arguments.length) throw new P.TypeError("Failed to construct 'SharedWorker': 1 argument required, but only 0 present.");
      super();
      url = P.String(I.sink ? I.sink.worker(url, 'SharedWorker') : url);
      const o = typeof options === 'string' ? { module: false, name: options } : workerOptions(options, 'SharedWorker');
      const connected = W.sharedWorkerConnect(url, o.module, o.name), id = connected[0];
      this[KEY] = { port: makePort(connected[1]) };
      workers.set(id, this);
    }
    get port() { return stateOf(this, SharedWorker).port; }
  }
  handlers(SharedWorker, ['error']);
  tag(SharedWorker, 'SharedWorker');
  ({ Worker, SharedWorker, MessagePort, MessageChannel, BroadcastChannel });
}
}
