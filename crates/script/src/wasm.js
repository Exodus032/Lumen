//# chunk wasm
"use strict";
{
const { I, N } = this;
const G = globalThis;
// The WebAssembly namespace (see wasm.rs for the natives).
const W = N.wasm();
// Break persistent↔closure cycles before QuickJS frees the context.
I.__lumenWasmRelease = W.release;
const { setTimeout, WeakRef, FinalizationRegistry } = G;
const isObject = v => typeof v === 'object' ? v !== null : typeof v === 'function';
const isBuffer = v => { const t = Object.prototype.toString.call(v); return t === '[object ArrayBuffer]' || t === '[object SharedArrayBuffer]'; };
const bytesOf = b => ArrayBuffer.isView(b) ? new Uint8Array(b.buffer, b.byteOffset, b.byteLength) : isBuffer(b) ? new Uint8Array(b) : null;

const errorClass = name => {
  const C = { [name]: class extends Error { constructor(message, options) { super(message, options); } } }[name];
  Object.defineProperty(C.prototype, 'name', { value: name, writable: true, enumerable: false, configurable: true });
  return C;
};
const CompileError = errorClass('CompileError'), LinkError = errorClass('LinkError'), RuntimeError = errorClass('RuntimeError');
const ERRORS = { __proto__: null, CompileError, LinkError, RuntimeError, RangeError, TypeError };

// What each object of the API stands for: its number in wasm.rs.
const numbers = new WeakMap();
const KINDS = new WeakMap();
const numberOf = (v, kind) => isObject(v) && KINDS.get(v) === kind ? numbers.get(v) : undefined;
const brand = (o, kind, id) => { numbers.set(o, id); KINDS.set(o, kind); return o; };
const receiver = (o, kind, member) => {
  const id = numberOf(o, kind);
  if (id === undefined) throw new TypeError(`WebAssembly.${member}: Receiver is not a WebAssembly.${kind}`);
  return id;
};
// An extern that is exported twice is the same JS object.
const known = { Memory: new Map(), Table: new Map(), Global: new Map(), Tag: new Map() };
const wrap = (kind, id, target) => {
  const map = known[kind], own = map.get(id);
  if (own) return own;
  const o = brand(target || Object.create(CLASSES[kind].prototype), kind, id);
  map.set(id, o);
  return o;
};

// --- objects of the collected heap, by their number -------------------------
const objects = new Map(), opaque = new WeakMap();
const gone = new FinalizationRegistry(held => { if (objects.get(held.slot) === held.ref) { objects.delete(held.slot); W.letGo(held.slot); } });
const standsFor = (slot, make) => {
  const own = objects.get(slot), old = own && own.deref();
  if (old) return old;
  const made = make(), ref = new WeakRef(made);
  objects.set(slot, ref);
  gone.register(made, { slot, ref });
  return made;
};
const no = () => { throw new TypeError('WebAssembly objects are opaque'); };
const OPAQUE = { __proto__: null, set: no, defineProperty: no, deleteProperty: no, setPrototypeOf: no, preventExtensions: () => true };

// Errors wasm cannot catch.
const traps = new WeakSet();
W.helpers({
  error(name, message, trap, frames) {
    const e = new ERRORS[name](message);
    if (trap) traps.add(e);
    if (frames && typeof e.stack === 'string') {
      const line = e.stack.indexOf('\n') + 1;
      Object.defineProperty(e, 'stack', { value: line ? e.stack.slice(0, line) + frames + e.stack.slice(line) : `${e.stack}\n${frames.slice(0, -1)}`, writable: true, enumerable: false, configurable: true });
    }
    return e;
  },
  kindOf(v) {
    const slot = numberOf(v, 'Exception');
    return slot !== undefined ? -1 - slot : isObject(v) && traps.has(v) ? 1 : 0;
  },
  object: slot => standsFor(slot, () => { const o = new Proxy(Object.freeze({ __proto__: null }), OPAQUE); opaque.set(o, slot); return o; }),
  slotOf(v) { const slot = opaque.get(v); return slot === undefined ? null : slot; },
  exception: slot => standsFor(slot, () => brand(Object.create(Exception.prototype), 'Exception', slot)),
  bigint: v => BigInt.asIntN(64, v),
  list(v, n) {
    if (!isObject(v) || typeof v[Symbol.iterator] !== 'function') throw new TypeError('multi-return value must be iterable');
    const l = [...v];
    if (l.length !== n) throw new TypeError('multi-return length mismatch');
    return l;
  },
});

// --- arguments ---------------------------------------------------------------
const asNumber = (v, what, bound) => {
  const n = typeof v === 'bigint' ? NaN : Number(v);
  if (typeof v === 'bigint') Number.prototype.valueOf.call(+v);
  if (n !== n || n === Infinity || n === -Infinity) throw new TypeError(`${what} must be convertible to a valid number`);
  const t = Math.trunc(n);
  if (t < 0) throw new TypeError(`${what} must be non-negative`);
  if (t > bound) throw new TypeError(`${what} must be in the unsigned long range`);
  return t;
};
const U32 = 0xffffffff, MAX = Number.MAX_SAFE_INTEGER;
// An index or a size: a BigInt where addresses have 64 bits.
const address = (v, wide, what) => {
  if (!wide) return asNumber(v, what, U32);
  const n = BigInt.asUintN(65, BigInt.asIntN(65, v));
  if (n < 0n || n > 0xffffffffffffffffn) throw new TypeError(`${what} must be in the u64 range`);
  return n > MAX ? MAX : Number(n);
};
const outward = (n, wide) => wide ? BigInt(n) : n;
const isWide = (desc, where) => {
  const given = desc.address === undefined ? desc.index : desc.address, a = String(given);
  if (given === undefined || a === 'i32') return false;
  if (a === 'i64') return true;
  throw new TypeError(`${where}: Unknown address type '${a}'; pass 'i32' or 'i64'`);
};
const limit = (desc, name, wide, where, low, high) => {
  const v = desc[name];
  if (v === undefined) return undefined;
  const n = address(v, wide, `${where}: Property '${name}'`);
  if (n < low) throw new RangeError(`${where}: Property '${name}': value ${n} is below the lower bound ${low}`);
  if (n > high) throw new RangeError(`${where}: Property '${name}': value ${n} is above the upper bound ${high}`);
  return n;
};
const constructed = (target, name) => { if (target === undefined) throw new TypeError(`WebAssembly.${name}(): WebAssembly.${name} must be invoked with 'new'`); };
const own = (target, C) => Object.create(target === C || !isObject(target.prototype) ? C.prototype : target.prototype);

// --- modules -----------------------------------------------------------------
// (`bytes` may be compiled; `where` starts the error.)
const permit = where => { const e = N.cspWasm(); if (e !== null) throw new CompileError(`${where}: ${e}`); };
const source = (bytes, where, more = '') => {
  const b = bytesOf(bytes);
  if (b === null) throw new TypeError(`${where}: Argument 0 must be a buffer source${more}`);
  if (b.byteLength === 0) throw new CompileError(`${where}: BufferSource argument is empty`);
  return b;
};
// The imports a module's options say the browser has: module name -> the
// functions, or `null` for strings.
const settle = options => {
  if (!isObject(options)) return null;
  const out = { __proto__: null };
  let any = false;
  if (options.builtins !== undefined) for (const b of options.builtins) if (String(b) === 'js-string') { out['wasm:js-string'] = BUILTINS; any = true; }
  const strings = options.importedStringConstants;
  if (typeof strings === 'string') { out[strings] = null; any = true; }
  return any ? out : null;
};
const settings = new WeakMap();
const moduleObject = (id, options, target) => {
  const m = brand(target || Object.create(Module.prototype), 'Module', id);
  if (options) settings.set(m, options);
  return m;
};
const provided = (m, module, name) => {
  const s = settings.get(m);
  if (!s || !(module in s)) return undefined;
  return s[module] === null ? { value: name } : Object.hasOwn(s[module], name) ? { value: s[module][name] } : undefined;
};
const moduleArgument = (m, where) => {
  const id = numberOf(m, 'Module');
  if (id === undefined) throw new TypeError(`${where}: Argument 0 must be a WebAssembly.Module`);
  return id;
};
function Module(bytes, options) {
  constructed(new.target, 'Module');
  const where = 'WebAssembly.Module()', b = source(bytes, where);
  permit(where);
  return moduleObject(W.compile(b, where), settle(options), own(new.target, Module));
}
Object.assign(Module, {
  imports(module) {
    const id = moduleArgument(module, 'WebAssembly.Module.imports()');
    return W.imports(id).filter(i => !provided(module, i[0], i[1])).map(i => ({ module: i[0], name: i[1], kind: i[2] }));
  },
  exports(module) { return W.exports(moduleArgument(module, 'WebAssembly.Module.exports()')).map(e => ({ name: e[0], kind: e[1] })); },
  customSections(module, name) {
    const where = 'WebAssembly.Module.customSections()', id = moduleArgument(module, where);
    if (name === undefined) throw new TypeError(`${where}: Argument 1 is required`);
    return W.customSections(id, String(name));
  },
});

// Large modules take a while: they are compiled aside.
const ASIDE = 1 << 16;
const compiling = (b, where) => {
  const job = b.byteLength >= ASIDE && setTimeout ? W.compileStart(b) : null;
  if (job === null) return W.compile(b, where);
  return new Promise((done, failed) => {
    const poll = () => {
      try {
        const id = W.compilePoll(job, where);
        if (id === null) setTimeout(poll, 5); else done(id);
      } catch (e) { failed(e); }
    };
    poll();
  });
};
// The arguments are checked at once, the rest comes later.
const compiled = (bytes, options, where, more) => {
  let b, s;
  try { b = source(bytes, where, more); permit(where); s = settle(options); } catch (e) { return Promise.reject(e); }
  return Promise.resolve().then(() => compiling(b, where)).then(id => moduleObject(id, s));
};

// --- instances ---------------------------------------------------------------
const KIND = { __proto__: null, memory: 'Memory', table: 'Table', global: 'Global', tag: 'Tag' };
const instantiate = (module, imports, where, target) => {
  const id = numbers.get(module), list = W.imports(id), ids = [], values = [];
  if (imports !== undefined && !isObject(imports)) throw new TypeError(`${where}: Argument 1 must be an object`);
  for (let i = 0; i < list.length; i++) {
    const [name, field, kind] = list[i], given = provided(module, name, field);
    let value;
    if (given) value = given.value;
    else {
      if (imports === undefined) throw new TypeError(`${where}: Imports argument must be present and must be an object`);
      const space = imports[name];
      if (!isObject(space)) throw new TypeError(`${where}: Import #${i} "${name}": module is not an object or function`);
      value = space[field];
    }
    const known = kind in KIND ? numberOf(value, KIND[kind]) : undefined;
    ids.push(known === undefined ? -1 : known);
    values.push(value);
  }
  const exports = { __proto__: null };
  for (const [name, kind, value] of W.instantiate(id, ids, values, where)) {
    Object.defineProperty(exports, name, { __proto__: null, value: kind in KIND ? wrap(KIND[kind], value) : value, enumerable: true });
  }
  const instance = brand(target || Object.create(Instance.prototype), 'Instance', Object.freeze(exports));
  return instance;
};
function Instance(module, imports) {
  constructed(new.target, 'Instance');
  moduleArgument(module, 'WebAssembly.Instance()');
  return instantiate(module, imports, 'WebAssembly.Instance()', own(new.target, Instance));
}

// --- memories, tables, globals -------------------------------------------------
const descriptor = (desc, where, what) => { if (!isObject(desc)) throw new TypeError(`${where}: Argument 0 must be a ${what}`); };
const PAGES = 65536, PAGES64 = 262144;
function Memory(desc) {
  constructed(new.target, 'Memory');
  const where = 'WebAssembly.Memory()';
  descriptor(desc, where, 'memory descriptor');
  const wide = isWide(desc, where), high = wide ? PAGES64 : PAGES;
  const initial = limit(desc, 'initial', wide, where, 0, high);
  if (initial === undefined) throw new TypeError(`${where}: Property 'initial' is required`);
  const maximum = limit(desc, 'maximum', wide, where, initial, high), shared = !!desc.shared;
  if (shared && maximum === undefined) throw new TypeError(`${where}: If shared is true, maximum property should be defined.`);
  return wrap('Memory', W.memoryNew(initial, maximum, wide, shared), own(new.target, Memory));
}
const buffers = new Map();
const bufferOf = id => {
  // (A memory that grew inside wasm has another one.)
  const now = W.memoryGeneration(id), cached = buffers.get(id);
  if (cached && cached.now === now) return cached.buffer;
  const buffer = W.memoryBuffer(id);
  if (Object.prototype.toString.call(buffer) === '[object SharedArrayBuffer]') Object.freeze(buffer);
  buffers.set(id, { now, buffer });
  return buffer;
};
// Memories whose buffers grow with them, and the memories of those buffers.
const resizable = new Set(), sources = new WeakMap();
let wrapped = false;
const growWithMemory = () => {
  if (wrapped) return;
  wrapped = true;
  const resize = ArrayBuffer.prototype.resize;
  Object.defineProperty(ArrayBuffer.prototype, 'resize', { value: { resize(length) {
    const id = sources.get(this);
    if (id === undefined) return Reflect.apply(resize, this, [length]);
    const more = Math.trunc(+length) - this.byteLength;
    if (!(more >= 0) || more % 65536 || W.memoryGrow(id, more / 65536) === null) throw new RangeError('ArrayBuffer.prototype.resize: Invalid length parameter');
  } }.resize });
};
const methods = (C, members) => {
  for (const k of Object.getOwnPropertyNames(members)) {
    const d = Object.getOwnPropertyDescriptor(members, k);
    d.enumerable = true;
    Object.defineProperty(C.prototype, k, d);
  }
};
methods(Memory, {
  grow(delta) {
    const where = 'WebAssembly.Memory.grow()', id = receiver(this, 'Memory', 'Memory.grow()'), wide = W.memoryType(id)[0];
    const n = address(delta, wide, `${where}: Argument 0`), old = W.memoryGrow(id, n);
    if (old === null || old === undefined) throw new RangeError(`${where}: Maximum memory size exceeded`);
    return outward(old, wide);
  },
  get buffer() { return bufferOf(receiver(this, 'Memory', 'Memory.buffer')); },
  toFixedLengthBuffer() {
    const id = receiver(this, 'Memory', 'Memory.toFixedLengthBuffer()');
    if (resizable.has(id)) { resizable.delete(id); W.memoryResizable(id, null); }
    return bufferOf(id);
  },
  toResizableBuffer() {
    const where = 'WebAssembly.Memory.toResizableBuffer()', id = receiver(this, 'Memory', 'Memory.toResizableBuffer()'), [, shared, maximum] = W.memoryType(id);
    if (maximum === null || maximum === undefined) throw new TypeError(`${where}: Memory must have a maximum`);
    if (shared) throw new TypeError(`${where}: Shared memories are not supported`);
    if (!resizable.has(id)) {
      growWithMemory();
      resizable.add(id);
      W.memoryResizable(id, maximum * 65536);
      sources.set(bufferOf(id), id);
    }
    return bufferOf(id);
  },
});

const NOT_A_FUNCTION = 'function-typed object must be null (if nullable) or a Wasm function object';
const NOT_FITTING = 'type incompatibility when transforming from/to JS';
const FUNCTIONS = new Set(['anyfunc', 'funcref', 'nullfuncref']);
const REFERENCES = new Set([...FUNCTIONS, 'externref', 'nullexternref', 'anyref', 'eqref', 'i31ref', 'structref', 'arrayref', 'nullref']);
const TYPES = new Set([...REFERENCES, 'i32', 'i64', 'f32', 'f64', 'v128']);
const misfit = type => FUNCTIONS.has(type) ? NOT_A_FUNCTION : NOT_FITTING;
// The value of an entry nobody gave one for.
const blank = type => type === 'externref' ? undefined : null;
function Table(desc, init) {
  constructed(new.target, 'Table');
  const where = 'WebAssembly.Table()';
  descriptor(desc, where, 'table descriptor');
  const element = String(desc.element);
  if (!REFERENCES.has(element)) throw new TypeError(`${where}: Descriptor property 'element' must be a WebAssembly reference type`);
  const wide = isWide(desc, where), initial = limit(desc, 'initial', wide, where, 0, 10000000);
  if (initial === undefined) throw new TypeError(`${where}: Property 'initial' is required`);
  const maximum = limit(desc, 'maximum', wide, where, initial, wide ? MAX : U32);
  let id;
  try { id = W.tableNew(element, initial, maximum, wide, init === undefined ? blank(element) : init); } catch (e) {
    if (e instanceof RangeError && init !== undefined && FUNCTIONS.has(element)) throw new TypeError(`${where}: Argument 2 must be undefined or a value of type compatible with the type of the new table: ${misfit(element)}.`);
    throw e;
  }
  return wrap('Table', id, own(new.target, Table));
}
methods(Table, {
  get length() { const id = receiver(this, 'Table', 'Table.length'); return outward(W.tableLength(id), W.tableType(id)[0]); },
  grow(delta, init) {
    const where = 'WebAssembly.Table.grow()', id = receiver(this, 'Table', 'Table.grow()'), [wide, type] = W.tableType(id);
    const n = address(delta, wide, `${where}: Argument 0`), old = W.tableGrow(id, n, init === undefined ? blank(type) : init);
    if (old === false) throw new TypeError(`${where}: Argument 1 is invalid: ${misfit(type)}`);
    if (old === null) throw new RangeError(`${where}: failed to grow table by ${n}`);
    return outward(old, wide);
  },
  set(index, value) {
    const where = 'WebAssembly.Table.set()', id = receiver(this, 'Table', 'Table.set()'), [wide, type] = W.tableType(id);
    const n = address(index, wide, `${where}: Argument 0`), size = W.tableLength(id);
    if (n >= size) throw new RangeError(`${where}: invalid address ${n} in ${type} table of size ${size}`);
    if (!W.tableSet(id, n, arguments.length < 2 ? blank(type) : value)) throw new TypeError(`${where}: Argument 1 is invalid for table: ${misfit(type)}`);
  },
  get(index) {
    const where = 'WebAssembly.Table.get()', id = receiver(this, 'Table', 'Table.get()'), [wide, type] = W.tableType(id);
    const n = address(index, wide, `${where}: Argument 0`), size = W.tableLength(id);
    if (n >= size) throw new RangeError(`${where}: invalid address ${n} in ${type} table of size ${size}`);
    return W.tableGet(id, n);
  },
});

const ZERO = { __proto__: null, i32: 0, i64: 0n, f32: 0, f64: 0 };
function Global(desc, value) {
  constructed(new.target, 'Global');
  const where = 'WebAssembly.Global()';
  descriptor(desc, where, 'global descriptor');
  const mutable = !!desc.mutable, type = String(desc.value);
  if (!TYPES.has(type)) throw new TypeError(`${where}: Descriptor property 'value' must be a WebAssembly type`);
  if (type === 'v128') throw new TypeError(`${where}: A global of type 'v128' cannot be created in JavaScript`);
  if (value === undefined) value = type in ZERO ? ZERO[type] : arguments.length < 2 ? blank(type) : FUNCTIONS.has(type) ? null : undefined;
  const id = W.globalNew(type, mutable, value);
  if (id === null || id === undefined) throw new TypeError(`${where}: ${misfit(type)}`);
  return wrap('Global', id, own(new.target, Global));
}
methods(Global, {
  valueOf() { return W.globalGet(receiver(this, 'Global', 'Global.valueOf()')); },
  get value() { return W.globalGet(receiver(this, 'Global', 'get WebAssembly.Global.value').valueOf()); },
  set value(v) {
    const where = 'set WebAssembly.Global.value)', id = numberOf(this, 'Global');
    if (id === undefined) throw new TypeError(`${where}: Receiver is not a WebAssembly.Global`);
    if (arguments.length === 0) throw new TypeError(`${where}: Argument 0 is required`);
    const done = W.globalSet(id, v);
    if (done === 1) throw new TypeError(`${where}: Can't set the value of an immutable global.`);
    if (done === 2) throw new TypeError(`${where}: ${NOT_FITTING}`);
  },
});

// --- exceptions ----------------------------------------------------------------
function Tag(desc) {
  constructed(new.target, 'Tag');
  const where = 'WebAssembly.Tag()';
  descriptor(desc, where, 'tag type');
  const list = desc.parameters;
  if (!isObject(list) || list.length === undefined) throw new TypeError(`${where}: Argument 0 must be a tag type with 'parameters'`);
  const types = Array.from(list, String), wrong = types.findIndex(t => !TYPES.has(t));
  if (wrong >= 0) throw new TypeError(`${where}: Argument 0 parameter type at index #${wrong} must be a value type`);
  return wrap('Tag', W.tagNew(types), own(new.target, Tag));
}
let jsTag;
function Exception(tag, values, options) {
  constructed(new.target, 'Exception');
  const where = 'WebAssembly.Exception()', id = numberOf(tag, 'Tag');
  if (id === undefined) throw new TypeError(`${where}: Argument 0 must be a WebAssembly tag`);
  if (tag === jsTag) throw new TypeError(`${where}: Argument 0 cannot be WebAssembly.JSTag`);
  if (!isObject(values) || typeof values[Symbol.iterator] !== 'function') throw new TypeError(`${where}: Exception values must be an iterable object`);
  const list = [...values];
  if (list.length !== W.tagLength(id)) throw new TypeError(`${where}: Number of exception values does not match signature length`);
  const slot = W.exceptionNew(id, list), target = own(new.target, Exception);
  if (isObject(options) && options.traceStack) {
    const stack = new Error().stack;
    Object.defineProperty(target, 'stack', { value: stack, writable: true, enumerable: false, configurable: true });
  }
  return standsFor(slot, () => brand(target, 'Exception', slot));
}
const tagArgument = (tag, where, first) => {
  const id = numberOf(tag, 'Tag');
  if (id === undefined) throw new TypeError(`${where}: Argument 0 must be a WebAssembly.Tag`);
  return id;
};
methods(Exception, {
  is(tag) {
    const slot = receiver(this, 'Exception', 'Exception.is()');
    return W.exceptionIs(slot, tagArgument(tag, 'WebAssembly.Exception.is()'));
  },
  getArg(tag, index) {
    const where = 'WebAssembly.Exception.getArg()', slot = receiver(this, 'Exception', 'Exception.getArg()'), id = tagArgument(tag, where);
    const n = asNumber(index, `${where}: Index`, U32);
    if (!W.exceptionIs(slot, id)) throw new TypeError(`${where}: First argument does not match the exception tag`);
    if (n >= W.tagLength(id)) throw new RangeError(`${where}: Index out of range`);
    return W.exceptionArg(slot, n);
  },
});
Object.defineProperty(Exception.prototype, 'stack', { value: undefined, writable: true, enumerable: false, configurable: true });

// --- `js-string` -----------------------------------------------------------------
const trap = message => { const e = new RuntimeError(message); traps.add(e); throw e; };
const text = s => typeof s === 'string' ? s : trap('illegal cast');
const arrayOf = a => a === null ? trap('dereferencing a null pointer') : opaque.get(a);
const BUILTINS = {
  __proto__: null,
  cast: text,
  test: s => typeof s === 'string' ? 1 : 0,
  fromCharCodeArray(array, from, to) {
    const chars = W.charsOf(arrayOf(array), from >>> 0, to >>> 0) || trap('array element access out of bounds');
    let out = '';
    for (let i = 0; i < chars.length; i += 4096) out += String.fromCharCode(...chars.slice(i, i + 4096));
    return out;
  },
  intoCharCodeArray(s, array, from) {
    const chars = Array.from({ length: text(s).length }, (_, i) => s.charCodeAt(i));
    if (!W.charsInto(arrayOf(array), from >>> 0, chars)) trap('array element access out of bounds');
    return chars.length;
  },
  fromCharCode: c => String.fromCharCode(c),
  fromCodePoint: c => (c >>>= 0) > 0x10ffff ? trap(`Invalid code point ${c}`) : String.fromCodePoint(c),
  charCodeAt: (s, i) => (i >>> 0) < text(s).length ? s.charCodeAt(i >>> 0) : trap('string offset out of bounds'),
  codePointAt: (s, i) => (i >>> 0) < text(s).length ? s.codePointAt(i >>> 0) : trap('string offset out of bounds'),
  length: s => text(s).length,
  concat: (a, b) => text(a) + text(b),
  substring: (s, from, to) => (from >>>= 0) > (to >>>= 0) || from > text(s).length ? (text(s), '') : text(s).substring(from, to),
  equals: (a, b) => (a === null || text(a), b === null || text(b), a === b ? 1 : 0),
  compare: (a, b) => text(a) < text(b) ? -1 : a > b ? 1 : 0,
};

// --- the namespace ---------------------------------------------------------------
const STREAM = "Failed to execute 'compile' on 'WebAssembly': ";
const streamed = async (given, where) => {
  const response = await given, type = response && response.headers && typeof response.arrayBuffer === 'function' ? response.headers.get('content-type') : undefined;
  if (type === undefined) throw new TypeError(`${STREAM}An argument must be provided, which must be a Response or Promise<Response> object`);
  if (!response.ok) throw new TypeError(`${STREAM}HTTP status code is not ok`);
  if (type === null || type.toLowerCase() !== 'application/wasm') throw new TypeError(`${STREAM}Incorrect response MIME type. Expected 'application/wasm'.`);
  const bytes = await response.arrayBuffer();
  if (bytes.byteLength === 0) throw new CompileError(`${STREAM}Empty WebAssembly module`);
  return bytes;
};
const streaming = (given, options, where) => {
  try { permit(where); } catch (e) { return Promise.reject(e); }
  return streamed(given, where).then(bytes => compiled(bytes, options, where));
};
const both = (imports, where) => module => ({ module, instance: instantiate(module, imports, where) });
const WebAssembly = {
  compile(bytes) { return compiled(bytes, arguments[1], 'WebAssembly.compile()'); },
  validate(bytes) {
    const b = bytesOf(bytes);
    if (b === null) throw new TypeError('WebAssembly.validate(): Argument 0 must be a buffer source');
    return W.validate(b);
  },
  instantiate(given) {
    const where = 'WebAssembly.instantiate()', imports = arguments[1];
    if (imports !== undefined && !isObject(imports)) return Promise.reject(new TypeError(`${where}: Argument 1 must be an object`));
    if (numberOf(given, 'Module') !== undefined) return Promise.resolve().then(() => instantiate(given, imports, where));
    return compiled(given, arguments[2], where, ' or a WebAssembly.Module object').then(both(imports, where));
  },
  compileStreaming(given) { return streaming(given, arguments[1], 'WebAssembly.compileStreaming()'); },
  instantiateStreaming(given) {
    const where = 'WebAssembly.instantiateStreaming()';
    return streaming(given, arguments[2], where).then(both(arguments[1], where));
  },
};
const CLASSES = { Module, Instance, Table, Memory, Global, Tag, Exception };
Object.defineProperty(Instance.prototype, 'exports', { get: { exports() { return receiver(this, 'Instance', 'Instance.exports'); } }.exports, set: undefined, enumerable: true, configurable: true });
for (const name in CLASSES) {
  const C = CLASSES[name];
  Object.defineProperty(C, 'prototype', { writable: false });
  Object.defineProperty(C, 'length', { value: name === 'Exception' ? 2 : 1, configurable: true });
  Object.defineProperty(C.prototype, Symbol.toStringTag, { value: 'WebAssembly.' + name, configurable: true });
}
const hidden = (k, value) => Object.defineProperty(WebAssembly, k, { value, writable: true, enumerable: false, configurable: true });
for (const name in CLASSES) hidden(name, CLASSES[name]);
hidden('CompileError', CompileError); hidden('LinkError', LinkError); hidden('RuntimeError', RuntimeError);
Object.defineProperty(WebAssembly, 'JSTag', { get: () => jsTag || (jsTag = wrap('Tag', W.jsTag())), enumerable: false, configurable: true });
Object.defineProperty(WebAssembly, Symbol.toStringTag, { value: 'WebAssembly', configurable: true });

// --- messages to other realms -----------------------------------------------------
// The wire form of a module or a shared memory (see messaging.js).
// (`null`: `v` is none of ours, `false`: it stays here, as everything does
// without a `ticket`: the message is for storage or for many.)
I.wasmWire = (v, ticket, fail) => {
  const kind = KINDS.get(v), id = numbers.get(v);
  if (kind === undefined) return null;
  if (ticket && kind === 'Module') {
    const t = ticket(), s = settings.get(v);
    W.moduleSend(id, t);
    return JSON.stringify(['WM', t, s ? Object.keys(s).map(k => [k, s[k] === null ? 0 : 1]) : 0]);
  }
  if (kind === 'Memory' && W.memoryType(id)[1]) {
    if (!I.isolated) fail('SharedArrayBuffer transfer requires self.crossOriginIsolated.');
    if (!ticket) return false;
    const t = ticket();
    W.memorySend(id, t);
    return JSON.stringify(['WX', t]);
  }
  return false;
};
I.wasmFrom = w => {
  if (w[0] === 'WX') return wrap('Memory', W.memoryTake(w[1]));
  let s = null;
  if (w[2]) { s = { __proto__: null }; for (const [k, builtin] of w[2]) s[k] = builtin ? BUILTINS : null; }
  return moduleObject(W.moduleTake(w[1]), s);
};
({ WebAssembly });
}
