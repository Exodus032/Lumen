//# chunk wasm
"use strict";
{
const { I, N } = this;
const G = globalThis;
// The WebAssembly namespace (see wasm.rs for the wasmi-backed natives).
const W = N.wasm();
// Break persistent↔closure cycles before QuickJS frees the context.
I.__lumenWasmRelease = W.release;
// i64 <-> BigInt: wasm parameters/results are JS BigInts. The helper is
// compiled in the global scope so the realm's state does not hold a closure
// over this chunk (and thus back to the state).
N.evalPass();
W.setBigIntHelper((I.trustedFunction || I.NativeFunction)('', "return (v => { if (typeof v !== 'bigint') throw new TypeError('Cannot convert ' + typeof v + ' to a BigInt'); const u = BigInt.asUintN(64, v); return [Number(u & 0xffffffffn), Number(u >> 32n)] })")());
const define = (o, k, v) => Object.defineProperty(o, k, { value: v, writable: true, enumerable: true, configurable: true });
const bytesOf = b => b instanceof ArrayBuffer ? new Uint8Array(b)
  : (ArrayBuffer.isView(b) ? new Uint8Array(b.buffer, b.byteOffset, b.byteLength) : b);

class CompileError extends Error { constructor(message) { super(message); this.name = 'CompileError'; } }
class LinkError extends Error { constructor(message) { super(message); this.name = 'LinkError'; } }
class RuntimeError extends Error { constructor(message) { super(message); this.name = 'RuntimeError'; } }

// (`bytes` may be compiled; `member` starts the error.)
const permit = member => { const e = N.cspWasm(); if (e !== null) throw new CompileError(`WebAssembly.${member}(): ${e}`); };
class Module {
  constructor(bytes) {
    if (new.target !== Module) throw new TypeError("Constructor WebAssembly.Module requires 'new'");
    permit('Module');
    this.__id = W.compile(bytesOf(bytes));
  }
  // Spec statics plus the instance getters sites commonly expect.
  static exports(module) { return W.moduleInfo(module.__id).exports; }
  static imports(module) { return W.moduleInfo(module.__id).imports; }
  static customSections(module, name) { return W.customSections(module.__id, String(name)); }
  get exports() { return W.moduleInfo(this.__id).exports; }
  get imports() { return W.moduleInfo(this.__id).imports; }
  customSections(name) { return W.customSections(this.__id, String(name)); }
}

// (The policies answer before the promise's job runs.)
const later = (member, then) => {
  try { permit(member); } catch (e) { return Promise.reject(e); }
  // (At once: the bytes count as they are now.)
  return new Promise(done => done(then()));
};
const compiled = bytes => {
  const m = Object.create(Module.prototype);
  m.__id = W.compile(bytesOf(bytes));
  return m;
};

// Large modules take a while: they are compiled aside.
const ASIDE = 1 << 18;
const { setTimeout } = G;
const compiling = bytes => {
  const data = bytesOf(bytes);
  const job = data && data.byteLength >= ASIDE && setTimeout ? W.compileStart(data) : null;
  if (job == null) return compiled(bytes);
  return new Promise((done, failed) => {
    const poll = () => {
      try {
        const id = W.compilePoll(job);
        // (Nothing yet is `undefined` here.)
        if (id == null) return void setTimeout(poll, 5);
        const m = Object.create(Module.prototype);
        m.__id = id;
        done(m);
      } catch (e) { failed(e); }
    };
    poll();
  });
};

const buffers = new WeakMap();
// Externs re-exported by a module must be the same JS object as the one that
// was imported (or constructed), so wrappers are interned per handle.
const handles = new Map();
const remember = (kind, id, value) => {
  handles.set(kind + ':' + id, value);
  return value;
};
const wrap = (kind, id) => {
  const existing = handles.get(kind + ':' + id);
  if (existing) return existing;
  const C = kind === 'memory' ? Memory : kind === 'table' ? Table : Global;
  const value = Object.create(C.prototype);
  Object.defineProperty(value, '__id', { value: id });
  Object.defineProperty(value, '__wasmKind', { value: kind[0].toUpperCase() + kind.slice(1) });
  return remember(kind, id, value);
};
function wrapExports(raw) {
  const out = {};
  for (const name of Object.keys(raw)) {
    const d = raw[name];
    let value;
    if (d.kind === 'func') {
      value = d.fn;
      Object.defineProperty(value, '__lumenWasmFunc', { value: d.id, configurable: true });
    } else value = wrap(d.kind, d.id);
    define(out, name, value);
  }
  return out;
}

class Instance {
  constructor(module, imports) {
    if (!(module instanceof Module)) throw new TypeError('WebAssembly.Instance: first argument must be a Module');
    this.exports = wrapExports(W.instantiate(module.__id, imports));
  }
}

class Memory {
  constructor(desc) {
    if (new.target !== Memory) throw new TypeError("Constructor WebAssembly.Memory requires 'new'");
    if (!desc || typeof desc !== 'object') throw new TypeError('WebAssembly.Memory: descriptor must be an object');
    const initial = desc.initial >>> 0, maximum = desc.maximum === undefined ? undefined : desc.maximum >>> 0;
    this.__id = W.memoryNew({ initial, maximum, shared: !!desc.shared });
    Object.defineProperty(this, '__wasmKind', { value: 'Memory' });
    remember('memory', this.__id, this);
  }
  get buffer() {
    // Internal growth (wasm `memory.grow`) reallocates the bytes; the native
    // sync detaches the old ArrayBuffers and bumps the generation, so a new
    // one is handed out here exactly like a browser does.
    const gen = W.memoryGeneration(this.__id);
    const cached = buffers.get(this);
    if (cached && cached.gen === gen) return cached.buffer;
    const buffer = W.memoryBuffer(this.__id);
    buffers.set(this, { gen, buffer });
    return buffer;
  }
  grow(delta) {
    // A successful growth moves the bytes and detaches the aliases; the
    // generation check in `buffer` hands out a fresh ArrayBuffer. Growing by
    // zero leaves the buffer object unchanged, as in a browser.
    return W.memoryGrow(this.__id, Number(delta));
  }
}

class Table {
  constructor(desc) {
    if (new.target !== Table) throw new TypeError("Constructor WebAssembly.Table requires 'new'");
    if (!desc || typeof desc !== 'object') throw new TypeError('WebAssembly.Table: descriptor must be an object');
    const initial = desc.initial >>> 0, maximum = desc.maximum === undefined ? undefined : desc.maximum >>> 0;
    this.__id = W.tableNew({ element: String(desc.element), initial, maximum });
    Object.defineProperty(this, '__wasmKind', { value: 'Table' });
    remember('table', this.__id, this);
  }
  get length() { return W.tableLength(this.__id); }
  get(index) { return W.tableGet(this.__id, Number(index)); }
  set(index, value) { W.tableSet(this.__id, Number(index), value); }
  grow(delta, value) { return W.tableGrow(this.__id, Number(delta), value); }
}

class Global {
  constructor(desc, value) {
    if (new.target !== Global) throw new TypeError("Constructor WebAssembly.Global requires 'new'");
    if (!desc || typeof desc !== 'object') throw new TypeError('WebAssembly.Global: descriptor must be an object');
    this.__id = W.globalNew({ value: String(desc.value), mutable: !!desc.mutable }, value);
    Object.defineProperty(this, '__wasmKind', { value: 'Global' });
    remember('global', this.__id, this);
  }
  get value() { return W.globalGet(this.__id); }
  set value(v) { W.globalSet(this.__id, v); }
  valueOf() { return W.globalGet(this.__id); }
}

const responseOf = async source => {
  const response = await source;
  if (!response || typeof response.arrayBuffer !== 'function')
    throw new TypeError('WebAssembly streaming compile: argument is not a Response');
  const headers = response.headers;
  const type = headers && typeof headers.get === 'function' ? headers.get('content-type') : null;
  if (type && type.split(';')[0].trim().toLowerCase() !== 'application/wasm')
    throw new TypeError("WebAssembly streaming compile: response MIME type is not 'application/wasm'");
  return response.arrayBuffer();
};

const WebAssembly = {
  compile(bytes) { return later('compile', () => compiling(bytes)); },
  validate(bytes) { try { return W.validate(bytesOf(bytes)); } catch (e) { return false; } },
  instantiate(source, imports) {
    if (source instanceof Module) return Promise.resolve().then(() => new Instance(source, imports));
    return later('instantiate', () => compiling(source)).then(module => ({ module, instance: new Instance(module, imports) }));
  },
  compileStreaming(source) { return later('compileStreaming', () => responseOf(source)).then(compiling); },
  instantiateStreaming(source, imports) {
    return later('instantiateStreaming', () => responseOf(source)).then(compiling)
      .then(module => ({ module, instance: new Instance(module, imports) }));
  },
  Module, Instance, Memory, Table, Global, CompileError, LinkError, RuntimeError,
};
Object.defineProperty(WebAssembly, Symbol.toStringTag, { value: 'WebAssembly' });
for (const C of [Module, Instance, Memory, Table, Global]) {
  Object.defineProperty(C.prototype, Symbol.toStringTag, { value: 'WebAssembly.' + C.name, configurable: true });
}
({ WebAssembly });
}
