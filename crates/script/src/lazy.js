//# chunk net
'use strict';
{
const { I, N } = this;
I.loadChunk('win');
I.loadChunk('streams');
const { ID, KEY, EventTarget, Event, ProgressEvent, dispatch, evs, domErr, defineProps, getters, report, illegal } = I;
const G = globalThis;
// (Defined by the `win` chunk; workers have none.)
const needArgs = I.needArgs || (I.needArgs = (got, n, m, iface) => {
  if (got < n) throw new TypeError(`Failed to ${iface ? `execute '${m}' on '${iface}'` : `construct '${m}'`}: ${n} argument${n > 1 ? 's' : ''} required, but only ${got} present.`);
});

function toLatin1(u8) {
  let s = '';
  for (let i = 0; i < u8.length; i += 8192) s += String.fromCharCode.apply(null, u8.subarray(i, i + 8192));
  return s;
}
const utf8 = s => new Uint8Array(N.utf8Encode(String(s)));
// (What a detached buffer holds: nothing.)
function bytesOf(v) {
  if ((v instanceof ArrayBuffer ? v : v.buffer)?.detached) return new Uint8Array(0);
  if (v instanceof ArrayBuffer) return new Uint8Array(v.slice(0));
  if (ArrayBuffer.isView(v)) return new Uint8Array(v.buffer.slice(v.byteOffset, v.byteOffset + v.byteLength));
  if (v instanceof Blob) return v[KEY].bytes;
  return utf8(v);
}
function concat(parts) {
  let n = 0;
  for (const p of parts) n += p.length;
  const out = new Uint8Array(n);
  let o = 0;
  for (const p of parts) { out.set(p, o); o += p.length; }
  return out;
}

// The members of a dictionary argument, and one that is an enumeration.
const dictionary = (v, what) => {
  if (v === undefined || v === null) return {};
  if (typeof v !== 'object' && typeof v !== 'function') throw new TypeError(`${what}: The provided value is not of type '${what.includes('Response') ? 'ResponseInit' : what.includes('Request') ? 'RequestInit' : what.includes('File') ? 'FilePropertyBag' : 'BlobPropertyBag'}'.`);
  return v;
};
const oneOf = (v, list, member, what, type) => {
  v = String(v);
  if (!list.includes(v)) throw new TypeError(`${what}: Failed to read the '${member}' property from '${type}': The provided value '${v}' is not a valid enum value of type ${member[0].toUpperCase() + member.slice(1)}.`);
  return v;
};
// `text` of bytes in the encoding a byte order mark, else `label`, names.
const decodeAs = (bytes, label) => {
  const mark = bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf ? 'utf-8' : bytes[0] === 0xfe && bytes[1] === 0xff ? 'utf-16be' : bytes[0] === 0xff && bytes[1] === 0xfe ? 'utf-16le' : null;
  return ((!mark && label && N.textDecoder(label, false, false)) || N.textDecoder(mark || 'utf-8', false, false))[1](bytes, false);
};
const charsetOf = type => { const m = /;\s*charset\s*=\s*(?:"((?:[^"\\]|\\.)*)"|([^;\s]*))/i.exec(type || ''); return m ? m[1] ?? m[2] : null; };

// --- AbortController / AbortSignal ------------------------------------------
class AbortSignal extends EventTarget {
  constructor() { illegal(); }
  static abort(reason) { const s = newSignal(); signalAbort(s, reason); return s; }
  static timeout(ms) { const s = newSignal(); setTimeout(() => signalAbort(s, domErr('TimeoutError', 'signal timed out')), +ms || 0); return s; }
  static any(signals) {
    const s = newSignal();
    for (const x of signals) {
      if (x.aborted) { signalAbort(s, x.reason); return s; }
      I.listen.call(x, 'abort', () => signalAbort(s, x.reason));
    }
    return s;
  }
}
I.lateHandlers(AbortSignal, type => type === 'abort');
function newSignal() {
  const s = Object.create(AbortSignal.prototype);
  s[KEY] = { aborted: false, reason: undefined };
  return s;
}
function signalAbort(s, reason) {
  const k = s[KEY];
  if (k.aborted) return;
  k.aborted = true;
  k.reason = reason === undefined ? domErr('AbortError', 'signal is aborted without reason') : reason;
  dispatch(s, new Event('abort'));
}
getters(AbortSignal.prototype, { aborted() { return this[KEY].aborted; }, reason() { return this[KEY].reason; } });
defineProps(AbortSignal.prototype, { throwIfAborted() { if (this[KEY].aborted) throw this[KEY].reason; } });
class AbortController {
  constructor() { this[KEY] = newSignal(); }
  get signal() { return this[KEY]; }
  abort(reason) { signalAbort(this[KEY], reason); }
}

// --- Blob / File / FileReader -------------------------------------------------
const mediaType = t => (t = String(t), /[^\x20-\x7e]/.test(t) ? '' : t.toLowerCase());
class Blob {
  constructor(parts = [], opts = undefined, what = "Failed to construct 'Blob'") {
    if (parts === null || (typeof parts !== 'object' && typeof parts !== 'function') || typeof parts[Symbol.iterator] !== 'function') throw new TypeError(`${what}: The provided value cannot be converted to a sequence.`);
    const list = [...parts].map(p => (p instanceof Blob || p instanceof ArrayBuffer || ArrayBuffer.isView(p) ? p : String(p)));
    opts = dictionary(opts, what);
    const { endings } = opts, native = endings !== undefined && oneOf(endings, ['transparent', 'native'], 'endings', what, 'BlobPropertyBag') === 'native';
    const { type } = opts;
    const bytes = concat(list.map(p => (typeof p !== 'string' ? bytesOf(p) : utf8(native ? p.replace(/\r\n?|\n/g, '\r\n') : p))));
    this[KEY] = { bytes, type: type === undefined ? '' : mediaType(type), blob: true };
  }
  get size() { const k = this[KEY]; return k.size ?? k.bytes.length; }
  get type() { return this[KEY].type; }
  slice(start = 0, end = this.size, type = '') {
    const b = new Blob(), whole = v => { v = Number(v); return v !== v ? 0 : Math.round(Math.max(-Number.MAX_SAFE_INTEGER, Math.min(Number.MAX_SAFE_INTEGER, v))); };
    b[KEY] = { bytes: this[KEY].bytes.slice(whole(start), whole(end)), type: mediaType(type), blob: true };
    return b;
  }
  text() { return Promise.resolve(N.utf8Decode(toLatin1(this[KEY].bytes), false, false)); }
  arrayBuffer() { const b = this[KEY].bytes; return Promise.resolve(b.buffer.slice(b.byteOffset, b.byteOffset + b.length)); }
  bytes() { return Promise.resolve(this[KEY].bytes.slice()); }
  stream() { return I.streamFromBytes(this[KEY].bytes); }
  textStream() { return this.stream().pipeThrough(new I.ours.TextDecoderStream()); }
}
class File extends Blob {
  constructor(parts, name, opts = undefined) {
    const what = "Failed to construct 'File'";
    if (arguments.length < 2) throw new TypeError(`${what}: 2 arguments required, but only ${arguments.length} present.`);
    if (parts === undefined) parts = null;
    super(parts, opts, what);
    this[KEY].name = String(name);
    const { lastModified } = opts ?? {};
    this[KEY].lastModified = lastModified === undefined ? Date.now() : Math.trunc(Number(lastModified)) || 0;
  }
  get name() { return this[KEY].name; }
  get lastModified() { return this[KEY].lastModified; }
  get webkitRelativePath() { return this[KEY].rel ?? ''; }
  get lastModifiedDate() { return new Date(this[KEY].lastModified); }
}
// A `File` over a file the user chose or dropped (an `F` handle): the
// metadata snapshot now, the bytes read from disk on first use.
const hostFiles = new Map();
I.hostFile = h => {
  const known = hostFiles.get(h)?.deref();
  if (known) return known;
  const F = I.F || (I.F = N.forms());
  const [name, type, size, lastModified, rel] = F.fileInfo(h);
  const f = Object.create(File.prototype);
  let bytes = null;
  f[KEY] = { get bytes() { return bytes || (bytes = new Uint8Array(F.fileBytes(h))); }, size, type, blob: true, name, lastModified, rel, handle: h };
  hostFiles.set(h, new WeakRef(f));
  return f;
};
// `input.files = files`: files script made become the input's too. Returns
// the handles.
I.assignFiles = (id, files) => {
  const hs = I.F.addFiles(id, files.map(f => f[KEY]));
  files.forEach((f, i) => { if (f[KEY].handle !== hs[i]) { f[KEY].handle = hs[i]; hostFiles.set(hs[i], new WeakRef(f)); } });
  return hs;
};
// FileList: an array-like snapshot (`input.files`, `DataTransfer.files`).
class FileList {
  constructor() { illegal(); }
  get length() { return this[KEY]; }
  item(i) { return this[i >>> 0] ?? null; }
}
FileList.prototype[Symbol.iterator] = Array.prototype.values;
Object.defineProperty(FileList.prototype, Symbol.toStringTag, { value: 'FileList', configurable: true });
// Array-like, not an Array (Chrome's `Array.isArray(input.files)` is false).
const fileList = files => {
  const list = {};
  for (let i = 0; i < files.length; i++) list[i] = files[i];
  Object.defineProperty(list, KEY, { value: files.length });
  return Object.setPrototypeOf(list, FileList.prototype);
};
const dataUrlOf = blob => `data:${blob.type || 'application/octet-stream'};base64,${N.btoa(toLatin1(blob[KEY].bytes))}`;
class FileReader extends EventTarget {
  constructor() { super(); this[KEY] = { state: 0, result: null, error: null, run: 0 }; }
  get readyState() { return this[KEY].state; }
  get result() { return this[KEY].result; }
  get error() { return this[KEY].error; }
  abort() {
    const k = this[KEY];
    k.result = null;
    if (k.state !== 1) return;
    k.state = 2;
    k.error = domErr('AbortError', 'An ongoing read was aborted.');
    k.run++;
    dispatch(this, new ProgressEvent('abort'));
    if (k.state !== 1) dispatch(this, new ProgressEvent('loadend'));
  }
}
I.lateHandlers(FileReader, type => ' loadstart progress abort error load loadend '.includes(` ${type} `));
for (const [m, conv] of [['readAsText', (b, label) => decodeAs(b[KEY].bytes, label !== undefined && N.textDecoder(String(label), false, false) ? String(label) : charsetOf(b.type))], ['readAsDataURL', dataUrlOf], ['readAsArrayBuffer', b => b[KEY].bytes.slice().buffer], ['readAsBinaryString', b => toLatin1(b[KEY].bytes)]]) {
  FileReader.prototype[m] = { [m](blob, label = undefined) {
    const k = this[KEY], failed = `Failed to execute '${m}' on 'FileReader': `;
    if (!(blob instanceof Blob)) throw new TypeError(failed + "parameter 1 is not of type 'Blob'.");
    if (k.state === 1) throw domErr('InvalidStateError', failed + 'The object is already busy reading Blobs.');
    k.state = 1;
    k.result = k.error = null;
    const run = ++k.run, size = blob.size, tell = type => dispatch(this, new ProgressEvent(type, { lengthComputable: true, loaded: type === 'loadstart' ? 0 : size, total: size }));
    // (`false`: a listener aborted it or began another.)
    const say = type => { tell(type); return k.run === run; };
    setTimeout(() => { if (k.run === run) say('loadstart'); }, 0);
    setTimeout(() => {
      if (k.run !== run || (size && !say('progress'))) return;
      k.result = conv(blob, label);
      k.state = 2;
      if (say('load') && k.state !== 1) tell('loadend');
    }, 0);
  } }[m];
}
for (const o of [FileReader, FileReader.prototype]) for (const [k, value] of [['EMPTY', 0], ['LOADING', 1], ['DONE', 2]]) Object.defineProperty(o, k, { value, enumerable: true });

// --- FormData -------------------------------------------------------------------
class FormData {
  constructor(form, submitter) {
    this[KEY] = [];
    if (form === undefined) return;
    if (form === null || typeof form !== 'object' || !(ID in form) || N.kind(form[ID]) !== 1 || N.name(form[ID]) !== 'form') throw new TypeError("Failed to construct 'FormData': parameter 1 is not of type 'HTMLFormElement'.");
    const F = I.F || (I.F = N.forms());
    let sid = null;
    if (submitter != null) {
      sid = I.idOf(submitter);
      if (!F.isSubmitButton(sid)) throw new TypeError("Failed to construct 'FormData': The specified element is not a submit button.");
      if (F.owner(sid) !== form[ID]) throw domErr('NotFoundError', "Failed to construct 'FormData': The specified element is not owned by this form element.");
    }
    I.loadChunk('forms');
    fillFormData(this, form, sid);
    I.fireFormData(form, this);
  }
  append(k, v, name) { this[KEY].push([String(k), entryValue(arguments, 'append')]); }
  set(k, v, name) {
    const val = entryValue(arguments, 'set'), l = this[KEY], i = l.findIndex(e => e[0] === String(k));
    k = String(k);
    if (i < 0) { l.push([k, val]); return; }
    l[i] = [k, val];
    for (let j = l.length - 1; j > i; j--) if (l[j][0] === k) l.splice(j, 1);
  }
  get(k) { needArgs(arguments.length, 1, 'get', 'FormData'); const e = this[KEY].find(e => e[0] === String(k)); return e ? e[1] : null; }
  getAll(k) { needArgs(arguments.length, 1, 'getAll', 'FormData'); return this[KEY].filter(e => e[0] === String(k)).map(e => e[1]); }
  has(k) { needArgs(arguments.length, 1, 'has', 'FormData'); return this[KEY].some(e => e[0] === String(k)); }
  delete(k) { needArgs(arguments.length, 1, 'delete', 'FormData'); k = String(k); const l = this[KEY]; for (let i = l.length - 1; i >= 0; i--) if (l[i][0] === k) l.splice(i, 1); }
  forEach(cb, t) { for (const [k, v] of this.entries()) cb.call(t, v, k, this); }
  // (Each step looks at the list as it is then.)
  *entries() { const l = this[KEY]; for (let i = 0; i < l.length; i++) yield [l[i][0], l[i][1]]; }
  *keys() { for (const [k] of this.entries()) yield k; }
  *values() { for (const [, v] of this.entries()) yield v; }
  [Symbol.iterator]() { return this.entries(); }
}
// File entries come as handles (-1: a file input without files) or as the
// `[name, type, bytes]` of a file script made.
function fillFormData(data, form, sid) {
  const flat = I.F.entries(form[ID], sid);
  for (let i = 0; i + 1 < flat.length; i += 2) {
    const v = flat[i + 1];
    data[KEY].push([flat[i], typeof v === 'string' ? v : typeof v === 'object' ? new File([v[2]], v[0], { type: v[1] }) : v < 0 ? new File([], '', { type: 'application/octet-stream' }) : I.hostFile(v)]);
  }
}
I.formDataOf = (form, sid) => { const data = new FormData(); fillFormData(data, form, sid); return data; };
// The entries in the form the page takes them (see `forms.rs`).
I.formValue = v => (typeof v === 'string' ? v : v[KEY].handle !== undefined ? v[KEY].handle : [v.name, v.type, v[KEY].bytes.slice().buffer]);
I.formEntries = data => data[KEY].flatMap(([k, v]) => [k, I.formValue(v)]);
function entryValue(args, member) {
  const [, v, name] = args;
  needArgs(args.length, 2, member, 'FormData');
  if (v instanceof Blob) {
    if (v instanceof File && args.length < 3) return v;
    return new File([v], args.length < 3 ? 'blob' : String(name), v instanceof File ? { type: v.type, lastModified: v.lastModified } : { type: v.type });
  }
  if (args.length > 2) throw new TypeError(`Failed to execute '${member}' on 'FormData': parameter 2 is not of type 'Blob'.`);
  return String(v);
}

// --- Headers ------------------------------------------------------------------------
const TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
const badHeader = (member, why) => { throw new TypeError(`Failed to ${member === 'construct' ? "construct 'Headers'" : `execute '${member}' on 'Headers'`}: ${why}`); };
const normName = (n, member = 'append') => {
  n = String(n);
  if (!TOKEN.test(n)) badHeader(member, `Invalid name`);
  return n.toLowerCase();
};
// HTTP whitespace around a value does not count; line breaks and NUL never pass.
const headerValue = (v, member) => {
  v = String(v).replace(/^[\t\n\r ]+|[\t\n\r ]+$/g, '');
  if (/[^\0-\xff]/.test(v)) badHeader(member, 'String contains non ISO-8859-1 code point.');
  if (/[\0\r\n]/.test(v)) badHeader(member, 'Invalid value');
  return v;
};
const FORBIDDEN = /^(?:accept-(?:charset|encoding)|access-control-request-(?:headers|method|private-network)|connection|content-length|cookie2?|date|dnt|expect|host|keep-alive|origin|referer|set-cookie|te|trailer|transfer-encoding|upgrade|via|(?:proxy|sec)-.*)$/;
const forbidden = (n, v) => FORBIDDEN.test(n) || (/^x-(?:http-method(?:-override)?|method-override)$/.test(n) && v.split(',').some(m => /^(?:connect|trace|track)$/i.test(m.trim())));
const SIMPLE_TYPES = /^(?:application\/x-www-form-urlencoded|multipart\/form-data|text\/plain)$/i;
const safelisted = (n, v) => {
  if (v.length > 128) return false;
  if (n === 'accept') return !/[\0-\x08\x0a-\x1f"():<>?@[\\\]{}\x7f]/.test(v);
  if (n === 'accept-language' || n === 'content-language') return /^[0-9A-Za-z *,\-.;=]*$/.test(v);
  if (n === 'content-type') return !/[\0-\x08\x0a-\x1f"():<>?@[\\\]{}\x7f]/.test(v) && SIMPLE_TYPES.test(v.split(';')[0].trim());
  return n === 'range' && /^bytes=\d+-\d*$/.test(v);
};
// Whether a list with this guard takes the change (it throws if it takes none).
const guarded = (list, member, n, v) => {
  switch (list.guard) {
    case 'immutable': return badHeader(member, 'Headers are immutable');
    case 'request': return !forbidden(n, v);
    case 'request-no-cors': return !forbidden(n, v) && (member === 'delete' ? /^(?:accept|accept-language|content-language|content-type|range)$/.test(n) : n !== 'range' && safelisted(n, v));
    case 'response': return n !== 'set-cookie' && n !== 'set-cookie2';
    default: return true;
  }
};
const joined = (list, n) => { let out = null; for (const e of list) if (e[0] === n) out = out === null ? e[1] : `${out}, ${e[1]}`; return out; };
const add = (list, n, v, member) => {
  n = normName(n, member); v = headerValue(v, member);
  if (list.guard === 'request-no-cors') { const had = joined(list, n); if (!guarded(list, member, n, had === null ? v : `${had}, ${v}`)) return; } else if (!guarded(list, member, n, v)) return;
  list.push([n, v]);
};
const sorted = list => {
  const out = [];
  for (const n of [...new Set(list.map(e => e[0]))].sort()) {
    if (n === 'set-cookie') for (const e of list) { if (e[0] === n) out.push([n, e[1]]); } else out.push([n, joined(list, n)]);
  }
  return out;
};
function fill(list, init) {
  if (init instanceof Headers && init[Symbol.iterator] === Headers.prototype[Symbol.iterator]) { for (const [k, v] of sorted(init[KEY])) add(list, k, v, 'construct'); return; }
  if (init === null || (typeof init !== 'object' && typeof init !== 'function')) badHeader('construct', "The provided value is not of type '(record<ByteString, ByteString> or sequence<sequence<ByteString>>)'.");
  const each = init[Symbol.iterator];
  if (each !== undefined && each !== null) {
    if (typeof each !== 'function') badHeader('construct', 'The object must have a callable @@iterator property.');
    for (const p of { [Symbol.iterator]: () => each.call(init) }) {
      if (p === null || typeof p !== 'object' || typeof p[Symbol.iterator] !== 'function') badHeader('construct', 'The provided value cannot be converted to a sequence.');
      const a = [...p];
      if (a.length !== 2) badHeader('construct', 'Invalid value');
      add(list, a[0], a[1], 'construct');
    }
    return;
  }
  const pairs = [];
  for (const k of Reflect.ownKeys(init)) {
    const d = Reflect.getOwnPropertyDescriptor(init, k);
    if (!d || !d.enumerable) continue;
    if (typeof k === 'symbol') throw new TypeError('Cannot convert a Symbol value to a string');
    if (/[^\0-\xff]/.test(k)) badHeader('construct', 'String contains non ISO-8859-1 code point.');
    pairs.push([k, String(init[k])]);
  }
  for (const [k, v] of pairs) add(list, k, v, 'construct');
}
// Its list: `[name, value]` pairs, and who may change it (`guard`).
class Headers {
  constructor(init = undefined) {
    this[KEY] = [];
    if (init !== undefined) fill(this[KEY], init);
  }
  append(k, v) { needArgs(arguments.length, 2, 'append', 'Headers'); add(this[KEY], k, v, 'append'); }
  set(k, v) {
    needArgs(arguments.length, 2, 'set', 'Headers');
    k = normName(k, 'set'); v = headerValue(v, 'set');
    const list = this[KEY];
    if (!guarded(list, 'set', k, v)) return;
    const at = list.findIndex(e => e[0] === k);
    if (at < 0) { list.push([k, v]); return; }
    list[at] = [k, v];
    for (let i = list.length - 1; i > at; i--) if (list[i][0] === k) list.splice(i, 1);
  }
  get(k) { needArgs(arguments.length, 1, 'get', 'Headers'); return joined(this[KEY], normName(k, 'get')); }
  getSetCookie() { return this[KEY].filter(e => e[0] === 'set-cookie').map(e => e[1]); }
  has(k) { needArgs(arguments.length, 1, 'has', 'Headers'); k = normName(k, 'has'); return this[KEY].some(e => e[0] === k); }
  delete(k) {
    needArgs(arguments.length, 1, 'delete', 'Headers');
    k = normName(k, 'delete');
    const list = this[KEY];
    if (!guarded(list, 'delete', k, '')) return;
    for (let i = list.length - 1; i >= 0; i--) if (list[i][0] === k) list.splice(i, 1);
  }
  forEach(cb, t) {
    needArgs(arguments.length, 1, 'forEach', 'Headers');
    if (typeof cb !== 'function') throw new TypeError("Failed to execute 'forEach' on 'Headers': parameter 1 is not of type 'Function'.");
    for (const [k, v] of this.entries()) cb.call(t, v, k, this);
  }
  // (Each step looks at the list as it is then.)
  *entries() { for (let i = 0, l; i < (l = sorted(this[KEY])).length; i++) yield l[i]; }
  *keys() { for (const [k] of this.entries()) yield k; }
  *values() { for (const [, v] of this.entries()) yield v; }
}
Object.defineProperty(Headers.prototype, Symbol.iterator, { value: Headers.prototype.entries, writable: true, configurable: true });
const flatHeaders = h => h[KEY].flat();
const headersFrom = (flat, guard = 'immutable') => { const h = new Headers(), l = h[KEY]; for (let i = 0; i < flat.length; i += 2) l.push([flat[i].toLowerCase(), flat[i + 1]]); l.guard = guard; return h; };
const headersWith = (guard, init) => { const h = new Headers(); h[KEY].guard = guard; if (init !== undefined) fill(h[KEY], init); return h; };
const copyHeaders = h => { const to = new Headers(); to[KEY].push(...h[KEY]); to[KEY].guard = h[KEY].guard; return to; };

// Body extraction: [bytes or string, default content type, ReadableStream?].
function extractBody(body) {
  if (body == null) return [null, null];
  if (body instanceof I.ours.ReadableStream) {
    if (body.locked || I.streamDisturbed(body)) throw new TypeError('The provided ReadableStream is ' + (body.locked ? 'locked' : 'disturbed'));
    return [null, null, body];
  }
  if (typeof body === 'string') return [body, 'text/plain;charset=UTF-8'];
  if (body instanceof I.ours.URLSearchParams) return [body.toString(), 'application/x-www-form-urlencoded;charset=UTF-8'];
  if (body instanceof Blob) return [body[KEY].bytes, body.type || null];
  if (body instanceof ArrayBuffer || ArrayBuffer.isView(body)) return [bytesOf(body), null];
  if (body instanceof FormData) {
    const boundary = '----LumenFormBoundary' + Array.from(new Uint8Array(N.random(8)), b => b.toString(16).padStart(2, '0')).join('');
    const parts = [];
    const lines = s => s.replace(/\r\n?|\n/g, '\r\n');
    const esc = s => s.replace(/"/g, '%22').replace(/\r/g, '%0D').replace(/\n/g, '%0A');
    for (const [k, v] of body[KEY]) {
      if (v instanceof File) {
        parts.push(utf8(`--${boundary}\r\nContent-Disposition: form-data; name="${esc(lines(k))}"; filename="${esc(v.name)}"\r\nContent-Type: ${v.type || 'application/octet-stream'}\r\n\r\n`), v[KEY].bytes, utf8('\r\n'));
      } else {
        parts.push(utf8(`--${boundary}\r\nContent-Disposition: form-data; name="${esc(lines(k))}"\r\n\r\n${lines(String(v))}\r\n`));
      }
    }
    parts.push(utf8(`--${boundary}--\r\n`));
    return [concat(parts), 'multipart/form-data; boundary=' + boundary];
  }
  return [String(body), 'text/plain;charset=UTF-8'];
}
// A ReadableStream over a buffered Rust body id (net-fetched response).
function streamFromBodyId(id) {
  let all = null, offset = 0, freed = false;
  return new I.ours.ReadableStream({
    pull(c) {
      if (all === null) all = new Uint8Array(N.bodyBytes(id));
      if (offset >= all.length) { c.close(); return; }
      const n = Math.min(64 * 1024, all.length - offset);
      c.enqueue(all.subarray(offset, offset + n));
      offset += n;
    },
    cancel() { if (!freed) { freed = true; N.bodyFree(id); } },
  });
}
// Body state: {stream: ReadableStream | null, bytes, text, used}.
function consumeReader(o, member) {
  const b = o[KEY].body;
  if (b.used || (b.stream != null && I.streamDisturbed(b.stream))) return { error: Promise.reject(new TypeError(`Failed to execute '${member}' on '${o instanceof Request ? 'Request' : 'Response'}': body stream already read`)) };
  if (!b.stream) return { reader: null };
  b.used = true;
  try { return { reader: b.stream.getReader() }; }
  catch (e) { b.used = false; return { error: Promise.reject(new TypeError(`Failed to execute '${member}' on '${o instanceof Request ? 'Request' : 'Response'}': body stream is locked`)) }; }
}
function readAll(reader) {
  const parts = [];
  let total = 0;
  return (async () => {
    for (;;) {
      const r = await reader.read();
      if (r.done) break;
      if (!(r.value instanceof Uint8Array)) throw new TypeError('Received a chunk that is not a Uint8Array');
      const b = r.value;
      parts.push(b);
      total += b.length;
    }
    if (parts.length === 1 && total === parts[0].buffer.byteLength) return parts[0];
    const out = new Uint8Array(total);
    let o = 0;
    for (const p of parts) { out.set(p, o); o += p.length; }
    return out;
  })();
}
// What `f` makes of all the bytes of the body of `o`.
const consume = (o, member, f) => {
  const c = consumeReader(o, member);
  if (c.error) return c.error;
  return c.reader ? readAll(c.reader).then(f) : new Promise(done => done(f(new Uint8Array(0))));
};
const plainText = bytes => decodeAs(bytes[0] === 0xef ? bytes : bytes[0] >= 0xfe ? concat([new Uint8Array([0xef, 0xbb, 0xbf]), bytes]) : bytes, null);
const exactBuffer = bytes => (bytes.byteLength === bytes.buffer.byteLength ? bytes.buffer : bytes.slice().buffer);
// The entries of a `multipart/form-data` body.
function parseMultipart(bytes, boundary) {
  const fail = () => { throw new TypeError('Failed to fetch'); };
  const s = toLatin1(bytes), mark = `--${boundary}`, out = new FormData(), utf = t => N.utf8Decode(t, false, true);
  // (What was escaped in a name stays so, as in Chromium.)
  const name = utf;
  let at = s.startsWith('\r\n') ? 2 : 0;
  if (!s.startsWith(mark, at)) fail();
  for (;;) {
    at += mark.length;
    if (s.startsWith('--', at)) return out;
    while (s[at] === ' ' || s[at] === '\t') at++;
    if (!s.startsWith('\r\n', at)) fail();
    at += 2;
    let entry = null, type = 'text/plain';
    for (;;) {
      const end = s.indexOf('\r\n', at);
      if (end < 0) fail();
      const line = s.slice(at, end), colon = line.indexOf(':');
      at = end + 2;
      if (!line) break;
      if (colon < 1) fail();
      const key = line.slice(0, colon).trim().toLowerCase(), value = line.slice(colon + 1).trim();
      if (key === 'content-type') type = value;
      if (key !== 'content-disposition') continue;
      const m = /^form-data\s*;\s*name="([^"]*)"(?:\s*;\s*filename="([^"]*)")?/i.exec(value);
      if (!m) fail();
      entry = [name(m[1]), m[2] === undefined ? undefined : name(m[2])];
    }
    const end = s.indexOf(`\r\n${mark}`, at);
    if (!entry || end < 0) fail();
    if (entry[1] === undefined) out[KEY].push([entry[0], utf(s.slice(at, end))]);
    else out[KEY].push([entry[0], new File([bytes.subarray(at, end)], entry[1], { type })]);
    at = end + 2;
  }
}
const bodyMixin = {
  text() { return consume(this, 'text', plainText); },
  json() { return consume(this, 'json', bytes => JSON.parse(plainText(bytes))); },
  arrayBuffer() { return consume(this, 'arrayBuffer', exactBuffer); },
  bytes() { return consume(this, 'bytes', bytes => (bytes.byteLength === bytes.buffer.byteLength ? bytes : bytes.slice())); },
  textStream() {
    const { stream } = this[KEY].body;
    if (this.bodyUsed || (stream && stream.locked)) throw new TypeError(`Failed to execute 'textStream' on '${this instanceof Request ? 'Request' : 'Response'}': body stream ${this.bodyUsed ? 'already read' : 'is locked'}`);
    return (this.body || new I.ours.ReadableStream({ start(c) { c.close(); } })).pipeThrough(new I.ours.TextDecoderStream());
  },
  blob() { const type = joined(this[KEY].headers[KEY], 'content-type') || ''; return consume(this, 'blob', bytes => new Blob([bytes], { type })); },
  formData() {
    const type = joined(this[KEY].headers[KEY], 'content-type') || '', essence = type.split(';')[0].trim().toLowerCase();
    return consume(this, 'formData', bytes => {
      if (essence === 'multipart/form-data') {
        const m = /;\s*boundary\s*=\s*(?:"([^"]*)"|([^;\s]+))/i.exec(type);
        if (m) return parseMultipart(bytes, m[1] ?? m[2]);
      }
      if (essence !== 'application/x-www-form-urlencoded') throw new TypeError(`Failed to execute 'formData' on '${this instanceof Request ? 'Request' : 'Response'}': Invalid MIME type`);
      const fd = new FormData();
      for (const [k, v] of new I.ours.URLSearchParams(N.utf8Decode(toLatin1(bytes), false, true))) fd.append(k, v);
      return fd;
    });
  },
};
function bodyGetters(C) {
  getters(C.prototype, {
    bodyUsed() { const b = this[KEY].body; return b.used || (b.stream != null && I.streamDisturbed(b.stream)); },
    body() { return this[KEY].body.stream; },
  });
  defineProps(C.prototype, bodyMixin);
}
function makeBody(init) {
  const [data, , stream] = init;
  if (stream) return { stream, bytes: null, text: null, used: false };
  if (data == null) return { stream: null, bytes: null, text: null, used: false };
  if (typeof data === 'string') {
    const bytes = utf8(data);
    return { stream: I.streamFromBytes(bytes), bytes, text: data, used: false };
  }
  return { stream: I.streamFromBytes(data), bytes: data, text: null, used: false };
}


// --- Request / Response -----------------------------------------------------
// (`patch` is not one that is written in capitals.)
const METHODS = /^(GET|HEAD|POST|PUT|DELETE|OPTIONS)$/i;
const NO_METHODS = /^(CONNECT|TRACE|TRACK)$/i;
const POLICIES = '  no-referrer no-referrer-when-downgrade same-origin origin strict-origin origin-when-cross-origin strict-origin-when-cross-origin unsafe-url ';
class Request {
  constructor(input, init = undefined) {
    const what = "Failed to construct 'Request'", fail = why => { throw new TypeError(`${what}: ${why}`); };
    needArgs(arguments.length, 1, 'Request');
    const from = input instanceof Request ? input[KEY] : null, href = from ? null : N.resolve(String(input), true);
    init = dictionary(init, what);
    let base = from;
    if (!from) {
      if (href == null) fail(`Failed to parse URL from ${input}`);
      if (/^[a-z][a-z0-9+.-]*:\/\/[^/?#]*@/i.test(href)) fail(`Request cannot be constructed from a URL that includes credentials: ${input}`);
      base = { url: href, method: 'GET', headers: null, mode: 'cors', credentials: 'same-origin', cache: 'default', redirect: 'follow', body: makeBody([null]), destination: '', referrerPolicy: '', keepalive: false };
    }
    const has = k => init[k] !== undefined, enumOf = (k, list) => (has(k) ? oneOf(init[k], list, k, what, 'RequestInit') : base[k]);
    if (init.window !== undefined && init.window !== null) fail("RequestInit's window must be null");
    const changed = ['body', 'cache', 'credentials', 'headers', 'integrity', 'keepalive', 'method', 'mode', 'redirect', 'referrer', 'referrerPolicy', 'signal'].some(has);
    let referrer = changed ? undefined : base.referrer;
    if (has('referrer')) {
      const text = String(init.referrer);
      if (text === '') referrer = '';
      else {
        const url = N.resolve(text, true);
        if (url == null) fail(`Referrer '${text}' is not a valid URL.`);
        referrer = url === 'about:client' || new I.ours.URL(url).origin !== G.origin ? undefined : url;
      }
    }
    const method = has('method') ? String(init.method) : base.method;
    if (has('method')) {
      if (!TOKEN.test(method)) fail(`'${method}' is not a valid HTTP method.`);
      if (NO_METHODS.test(method)) fail(`'${method}' HTTP method is unsupported.`);
    }
    const signal = has('signal') ? init.signal : from ? from.follows || from.signal : null;
    if (signal != null && !(signal instanceof AbortSignal)) fail("Failed to read the 'signal' property from 'RequestInit': Failed to convert value to 'AbortSignal'.");
    if (has('priority')) oneOf(init.priority, ['high', 'low', 'auto'], 'priority', what, 'RequestInit');
    if (has('duplex')) oneOf(init.duplex, ['half'], 'duplex', what, 'RequestInit');
    const mode = enumOf('mode', ['same-origin', 'no-cors', 'cors', 'navigate']);
    if (has('mode') && mode === 'navigate') fail('Cannot construct a Request with a RequestInit whose mode member is set as \'navigate\'.');
    const k = {
      url: base.url,
      method: METHODS.test(method) ? method.toUpperCase() : method,
      headers: null,
      mode: !has('mode') && base.mode === 'navigate' && changed ? 'same-origin' : mode,
      credentials: enumOf('credentials', ['omit', 'same-origin', 'include']),
      cache: enumOf('cache', ['default', 'no-store', 'reload', 'no-cache', 'force-cache', 'only-if-cached']),
      redirect: enumOf('redirect', ['follow', 'error', 'manual']),
      // (What aborts it; the signal of its own is made when asked for.)
      follows: signal ?? null, signal: null,
      body: base.body,
      integrity: has('integrity') ? String(init.integrity) : base.integrity || '',
      referrer,
      referrerPolicy: has('referrerPolicy') ? String(init.referrerPolicy) : base.referrerPolicy,
      keepalive: has('keepalive') ? !!init.keepalive : base.keepalive,
      history: !changed && base.history, reload: !changed && base.reload, destination: '',
    };
    if (!POLICIES.includes(` ${k.referrerPolicy} `)) fail(`Failed to read the 'referrerPolicy' property from 'RequestInit': The provided value '${k.referrerPolicy}' is not a valid enum value of type ReferrerPolicy.`);
    if (k.cache === 'only-if-cached' && k.mode !== 'same-origin') fail("'only-if-cached' can be set only with 'same-origin' mode");
    if (k.mode === 'no-cors' && !/^(GET|HEAD|POST)$/.test(k.method)) fail(`'${k.method}' is unsupported in no-cors mode.`);
    k.headers = headersWith(k.mode === 'no-cors' ? 'request-no-cors' : 'request', has('headers') ? init.headers : from ? from.headers : undefined);
    const own = init.body !== undefined && init.body !== null;
    if ((own || base.body.stream) && (k.method === 'GET' || k.method === 'HEAD')) fail('Request with GET/HEAD method cannot have body.');
    if (own) {
      const ex = extractBody(init.body);
      if (ex[2] && !has('duplex')) fail("The 'duplex' member must be specified for a request with a streaming body");
      if (ex[2] && k.keepalive) fail("Keepalive request cannot have a ReadableStream body.");
      k.body = makeBody(ex);
      if (ex[1] && joined(k.headers[KEY], 'content-type') === null) add(k.headers[KEY], 'content-type', ex[1], 'append');
    } else if (from) {
      const b = from.body;
      if (b.stream) {
        if (b.used || b.stream.locked || I.streamDisturbed(b.stream)) fail('Cannot construct a Request with a Request object that has already been used.');
        // (It takes the body: the other one's is used up.)
        k.body = { ...b };
        b.used = true;
        b.stream = I.takenStream(b.stream);
      }
    }
    this[KEY] = k;
  }
  get url() { return this[KEY].url; }
  get method() { return this[KEY].method; }
  get headers() { return this[KEY].headers; }
  get mode() { return this[KEY].mode; }
  get credentials() { return this[KEY].credentials; }
  get cache() { return this[KEY].cache; }
  get redirect() { return this[KEY].redirect; }
  get integrity() { return this[KEY].integrity || ''; }
  get signal() { const k = this[KEY]; return k.signal || (k.signal = k.follows ? AbortSignal.any([k.follows]) : newSignal()); }
  get referrer() { return this[KEY].referrer ?? 'about:client'; }
  get destination() { return this[KEY].destination || ''; }
  get duplex() { return 'half'; }
  get referrerPolicy() { return this[KEY].referrerPolicy || ''; }
  get keepalive() { return !!this[KEY].keepalive; }
  get isHistoryNavigation() { return !!this[KEY].history; }
  get isReloadNavigation() { return !!this[KEY].reload; }
  clone() {
    const k = this[KEY];
    const b = k.body;
    if (b.used || (b.stream && (b.stream.locked || I.streamDisturbed(b.stream)))) throw new TypeError("Failed to execute 'clone' on 'Request': Request body is already used");
    let body;
    if (b.stream) {
      const [a, c] = I.teeCopies(b.stream);
      k.body = { stream: c, bytes: b.bytes, text: b.text, used: false };
      body = { stream: a, bytes: b.bytes, text: b.text, used: false };
    } else body = { stream: null, bytes: b.bytes, text: b.text, used: false };
    const r = Object.create(Request.prototype);
    r[KEY] = Object.assign({}, k, { headers: copyHeaders(k.headers), body, follows: k.follows || this.signal, signal: null });
    return r;
  }
}
bodyGetters(Request);
class Response {
  constructor(body = null, init = undefined) {
    const what = "Failed to construct 'Response'";
    init = dictionary(init, what);
    const { headers: given } = init, status = init.status === undefined ? 200 : Number(init.status) & 0xffff, { statusText } = init;
    if (status < 200 || status > 599) throw new RangeError(`${what}: The status provided (${status}) is outside the range [200, 599].`);
    const text = statusText === undefined ? '' : String(statusText);
    if (!/^[\t\x20-\x7e\x80-\xff]*$/.test(text)) throw new TypeError(`${what}: Invalid statusText`);
    const headers = headersWith('response', given), ex = extractBody(body);
    if (body !== null && body !== undefined && [204, 205, 304].includes(status)) throw new TypeError(`${what}: Response with null body status cannot have body`);
    if (ex[1] && joined(headers[KEY], 'content-type') === null) headers[KEY].push(['content-type', ex[1]]);
    this[KEY] = { status, statusText: text, headers, url: '', type: 'default', redirected: false, body: makeBody(ex) };
  }
  static error() { const r = new Response(); Object.assign(r[KEY], { status: 0, type: 'error' }); r[KEY].headers[KEY].guard = 'immutable'; return r; }
  static redirect(url, status = 302) {
    needArgs(arguments.length, 1, 'redirect', 'Response');
    const to = N.resolve(String(url), true), failed = "Failed to execute 'redirect' on 'Response': ";
    if (to == null) throw new TypeError(`${failed}Failed to parse URL from ${url}`);
    status = Number(status) & 0xffff;
    if (![301, 302, 303, 307, 308].includes(status)) throw new RangeError(`${failed}Invalid status code`);
    const r = new Response(null, { status });
    r[KEY].headers = headersFrom(['location', to]);
    return r;
  }
  static json(data, init = undefined) {
    const text = JSON.stringify(data);
    if (text === undefined) throw new TypeError("Failed to execute 'json' on 'Response': The data is not JSON serializable");
    const r = new Response(text, init), list = r[KEY].headers[KEY];
    // (Its own type, not that of text.)
    if (init == null || init.headers === undefined || joined(headersWith('response', init.headers)[KEY], 'content-type') === null) list.find(e => e[0] === 'content-type')[1] = 'application/json';
    return r;
  }
  get status() { return this[KEY].status; }
  get ok() { return this[KEY].status >= 200 && this[KEY].status < 300; }
  get statusText() { return this[KEY].statusText; }
  get headers() { return this[KEY].headers; }
  get url() { const { url } = this[KEY], at = url.indexOf('#'); return at < 0 ? url : url.slice(0, at); }
  get type() { return this[KEY].type; }
  get redirected() { return this[KEY].redirected; }
  clone() {
    const k = this[KEY];
    const b = k.body;
    if (b.used || (b.stream && (b.stream.locked || I.streamDisturbed(b.stream)))) throw new TypeError("Failed to execute 'clone' on 'Response': Response body is already used");
    let body;
    if (b.stream) {
      const [a, c] = I.teeCopies(b.stream);
      k.body = { stream: c, bytes: b.bytes, text: b.text, used: false };
      body = { stream: a, bytes: b.bytes, text: b.text, used: false };
    } else body = { stream: null, bytes: b.bytes, text: b.text, used: false };
    const r = Object.create(Response.prototype);
    r[KEY] = Object.assign({}, k, { headers: copyHeaders(k.headers), body });
    return r;
  }
}
bodyGetters(Response);
function responseFrom(res) {
  const r = Object.create(Response.prototype);
  const body = res.body != null
    ? { stream: streamFromBodyId(res.body), bytes: null, text: null, used: false }
    : { stream: null, bytes: null, text: null, used: false };
  r[KEY] = { status: res.status, statusText: res.statusText, headers: headersFrom(res.headers), url: res.url, type: res.type, redirected: res.redirected, body };
  return r;
}
I.responseFrom = responseFrom;
// What a navigation preload fetched.
I.preloadedResponse = ({ status, headers, url, body }) => {
  const redirect = status >= 300 && status < 400 && status !== 304;
  const r = responseFrom({ status: redirect ? 0 : status, statusText: '', headers: redirect ? [] : headers, url, type: redirect ? 'opaqueredirect' : 'basic', redirected: false, body: null });
  if (!redirect) { const bytes = new Uint8Array(body); r[KEY].body = { stream: I.streamFromBytes(bytes), bytes, text: null, used: false }; }
  return r;
};
// A Request built from a native descriptor (a service worker `fetch` event).
I.requestFrom = d => {
  const r = Object.create(Request.prototype);
  const headers = headersFrom(d.headers);
  const body = d.body ? new Uint8Array(d.body) : null;
  r[KEY] = { url: d.url, method: d.method, headers, mode: d.mode,
    credentials: d.credentials, cache: d.cache, redirect: d.redirect, referrer: d.referrer, referrerPolicy: '', keepalive: false, signal: null,
    body: makeBody([body]), destination: d.destination || '' };
  return r;
};
// Serialize a Response for `respondWith` (status, statusText, flat headers,
// body bytes).
I.responseInfo = async res => {
  const buf = await res.arrayBuffer();
  return [res.status, res.statusText, flatHeaders(res.headers), buf];
};

// Net plumbing shared by fetch and XHR.
const pending = new Map();
I.netDone = (id, res) => {
  const cb = pending.get(id);
  if (!cb) { if (res.body != null) N.bodyFree(res.body); return; }
  pending.delete(id);
  cb(res);
};
function describe(k, extra) {
  const b = k.body;
  let body = null, bodyBytes = null;
  if (b.text != null) body = b.text;
  else if (b.bytes) bodyBytes = b.bytes;
  return Object.assign({ url: k.url, method: k.method, headers: flatHeaders(k.headers), body, bodyBytes, mode: k.mode, credentials: k.credentials, cache: k.cache, redirect: k.redirect, integrity: k.integrity || undefined, referrerPolicy: k.referrerPolicy || undefined, referrer: k.referrer, keepalive: k.keepalive || undefined }, extra);
}
// `navigator.sendBeacon`: whether the request is on its way. (Another
// origin's server is asked first about a type a form could not send.)
I.beacon = (url, data) => {
  const fail = why => { throw new TypeError(`Failed to execute 'sendBeacon' on 'Navigator': ${why}`); };
  const href = N.resolve(String(url), true);
  if (href == null) fail('The URL argument is ill-formed or unsupported.');
  if (!/^https?:/.test(href)) fail('Beacons are only supported over HTTP(S).');
  const ex = extractBody(data === undefined ? null : data);
  if (ex[2]) fail('sendBeacon cannot have a ReadableStream body.');
  const headers = new Headers();
  if (ex[1]) headers.set('content-type', ex[1]);
  const plain = !ex[1] || /^(text\/plain|multipart\/form-data|application\/x-www-form-urlencoded)\s*(;|$)/i.test(ex[1]);
  return N.beacon(describe({ url: href, method: 'POST', headers, body: makeBody(ex), mode: plain ? 'no-cors' : 'cors', credentials: 'include', cache: 'default', redirect: 'follow', keepalive: true }));
};

// Streaming fetches (main realm only; workers fall back to `N.netStart`).
const pendingStreams = new Map();
function netBodyStream(id, signal) {
  let ended = false, to = null;
  // (Aborted while the body still comes.)
  const stop = () => { if (!ended) { ended = true; N.netCancel(id); to.error(signal.reason); } };
  if (signal) signal.addEventListener('abort', stop, { once: true });
  return new I.ours.ReadableStream({
    type: 'bytes',
    start(c) { to = c; },
    async pull(controller) {
      for (;;) {
        if (ended) return;
        const r = N.netRead(id);
        if (r === undefined) { await new Promise(res => setTimeout(res, 4)); continue; }
        if (r === null) { ended = true; if (signal) signal.removeEventListener('abort', stop); controller.close(); if (controller.byobRequest) controller.byobRequest.respond(0); return; }
        if (!r.byteLength) continue;
        controller.enqueue(new Uint8Array(r));
        return;
      }
    },
    cancel() { if (!ended) { ended = true; N.netCancel(id); } },
  });
}
function responseFromHead(id, head, signal) {
  const r = Object.create(Response.prototype);
  const opaque = head.type.startsWith('opaque');
  if (opaque) N.netCancel(id);
  const body = { stream: opaque ? null : netBodyStream(id, signal), bytes: null, text: null, used: false };
  r[KEY] = { status: head.status, statusText: head.statusText, headers: headersFrom(head.headers), url: head.url, type: head.type, redirected: head.redirected, body };
  return r;
}
I.netHead = (id, head) => {
  const p = pendingStreams.get(id);
  if (!p) { N.netCancel(id); return; }
  pendingStreams.delete(id);
  if (p.signal) I.unlisten.call(p.signal, 'abort', p.onAbort);
  p.resolve(responseFromHead(id, head, p.signal));
};
I.netFail = id => {
  const p = pendingStreams.get(id);
  if (!p) { N.netCancel(id); return; }
  pendingStreams.delete(id);
  if (p.signal) I.unlisten.call(p.signal, 'abort', p.onAbort);
  // Why is for the console only: it may name where a redirect led.
  p.reject(new TypeError('Failed to fetch'));
};

async function fetch(input, init = undefined) {
  const scope = G.document ? 'Window' : 'WorkerGlobalScope';
  needArgs(arguments.length, 1, 'fetch', scope);
  let req;
  try { req = new Request(input, init); } catch (e) { if (e instanceof TypeError) e.message = e.message.replace("construct 'Request'", `execute 'fetch' on '${scope}'`); throw e; }
  const k = req[KEY];
  const signal = k.follows;
  if (/^about:/.test(k.url)) throw new TypeError('Failed to fetch');
  if (signal && signal.aborted) { if (k.body.stream) { k.body.used = true; k.body.stream.cancel(signal.reason).catch(() => {}); } throw signal.reason; }
  if (k.body && k.body.stream) {
    if (k.body.bytes == null && k.body.text == null) {
      const c = consumeReader(req);
      if (c.error) await c.error;
      k.body.bytes = await readAll(c.reader);
    } else {
      k.body.used = true;
    }
  }
  const desc = describe(k, {});
  // (What `integrity` checks is the whole body.)
  const startStream = !k.integrity && N.netStreamStart;
  return new Promise((resolve, reject) => {
    if (startStream) {
      const id = N.netStreamStart(desc);
      const entry = { resolve, reject, signal, onAbort: null };
      if (signal) {
        entry.onAbort = () => { if (pendingStreams.delete(id)) { N.netCancel(id); reject(signal.reason); } };
        I.listen.call(signal, 'abort', entry.onAbort);
      }
      pendingStreams.set(id, entry);
      return;
    }
    const id = N.netStart(desc);
    let onAbort = null;
    if (signal) {
      onAbort = () => { if (pending.delete(id)) { N.netCancel(id); reject(signal.reason); } };
      I.listen.call(signal, 'abort', onAbort);
    }
    pending.set(id, res => {
      if (signal) I.unlisten.call(signal, 'abort', onAbort);
      if (res.error != null) reject(new TypeError('Failed to fetch'));
      else resolve(responseFrom(res));
    });
  });
}

// A `<track>`'s file (`media-src` decides); `cors`: the media element's `crossOrigin`.
I.fetchTrack = (url, cors) => new Promise((resolve, reject) => {
  const init = { mode: cors === null ? 'same-origin' : 'cors', credentials: cors === 'use-credentials' ? 'include' : 'same-origin' };
  pending.set(N.netStart(describe(new Request(url, init)[KEY], { track: true })), res => (res.error != null ? reject(res.error) : resolve(responseFrom(res))));
});
// A web font for `FontFace` (`font-src` decides, not `connect-src`).
I.fetchFont = url => new Promise((resolve, reject) => {
  pending.set(N.netStart(describe(new Request(url)[KEY], { font: true })), res => (res.error != null ? reject(res.error) : resolve(responseFrom(res))));
});

// --- XMLHttpRequest ---------------------------------------------------------
class XMLHttpRequestEventTarget extends EventTarget { constructor(token = null) { if (token !== KEY) illegal(); super(); } }
class XMLHttpRequestUpload extends XMLHttpRequestEventTarget { constructor() { illegal(); } }
I.lateHandlers(XMLHttpRequestEventTarget, type => ' loadstart progress abort error load timeout loadend '.includes(` ${type} `));
// The document of an XML response, or of an HTML one asked for with
// `responseType = 'document'`; null for other types and broken markup.
function responseDocument(k) {
  if (k.doc !== undefined) return k.doc;
  k.doc = null;
  const given = k.mime || headersFrom(k.res.headers).get('content-type') || 'text/xml', type = given.split(';')[0].trim().toLowerCase();
  const html = type === 'text/html';
  if (!I.ours.DOMParser || (!k.bytes && !k.text) || (html ? k.responseType !== 'document' : !/^(?:text|application)\/xml$|\+xml$/.test(type))) return null;
  const text = k.text ?? decodeAs(k.bytes, charsetOf(k.mime) ?? charsetOf(headersFrom(k.res.headers).get('content-type')));
  I.loadChunk('extra');
  if (html) k.doc = new I.ours.DOMParser().parseFromString(text, 'text/html');
  else { I.loadChunk('xml'); k.doc = I.parseXml(text, type, true); }
  if (k.doc) for (const p of ['URL', 'documentURI']) Object.defineProperty(k.doc, p, { value: k.res.url.split('#')[0], configurable: true });
  return k.doc;
}
const XHR_STATES = { UNSENT: 0, OPENED: 1, HEADERS_RECEIVED: 2, LOADING: 3, DONE: 4 };
class XMLHttpRequest extends XMLHttpRequestEventTarget {
  constructor() {
    super(KEY);
    this[KEY] = { state: 0, method: 'GET', url: '', async: true, headers: new Headers(), res: null, text: null, id: null, send: false, responseType: '', timeout: 0, withCredentials: false, upload: Object.create(XMLHttpRequestUpload.prototype), mime: null, error: false, timer: 0, cache: undefined };
  }
  get readyState() { return this[KEY].state; }
  get status() { const r = this[KEY].res; return r && !this[KEY].error ? r.status : 0; }
  get statusText() { const r = this[KEY].res; return r && !this[KEY].error ? r.statusText : ''; }
  get responseURL() { const r = this[KEY].res; return r && !this[KEY].error ? r.url.split('#')[0] : ''; }
  get upload() { return this[KEY].upload; }
  get timeout() { return this[KEY].timeout; }
  set timeout(v) {
    const k = this[KEY];
    if (k.state && !k.async && G.document) throw domErr('InvalidAccessError', "Failed to set the 'timeout' property on 'XMLHttpRequest': Timeouts cannot be set for synchronous requests made from a document.");
    k.timeout = v >>> 0;
    if (k.timer !== undefined && k.id != null) armTimeout(this);
  }
  get withCredentials() { return this[KEY].withCredentials; }
  set withCredentials(v) {
    const k = this[KEY];
    if (k.state > 1 || k.send) throw domErr('InvalidStateError', "Failed to set the 'withCredentials' property on 'XMLHttpRequest': The value may only be set if the object's state is UNSENT or OPENED.");
    k.withCredentials = !!v;
  }
  get responseType() { return this[KEY].responseType; }
  set responseType(v) {
    v = String(v);
    const k = this[KEY], failed = "Failed to set the 'responseType' property on 'XMLHttpRequest': ";
    if (!['', 'text', 'json', 'arraybuffer', 'blob', 'document'].includes(v) || (v === 'document' && !G.document)) return;
    if (k.state >= 3) throw domErr('InvalidStateError', failed + "The response type cannot be set if the object's state is LOADING or DONE.");
    if (k.state && !k.async && G.document) throw domErr('InvalidAccessError', failed + 'The response type cannot be changed for synchronous requests made from a document.');
    k.responseType = v;
  }
  get responseText() {
    const k = this[KEY];
    if (k.responseType !== '' && k.responseType !== 'text') throw domErr('InvalidStateError', `Failed to read the 'responseText' property from 'XMLHttpRequest': The value is only accessible if the object's 'responseType' is '' or 'text' (was '${k.responseType}').`);
    return k.state >= 3 && k.text != null ? k.text : '';
  }
  get responseXML() {
    const k = this[KEY];
    if (k.responseType !== '' && k.responseType !== 'document') throw domErr('InvalidStateError', `Failed to read the 'responseXML' property from 'XMLHttpRequest': The value is only accessible if the object's 'responseType' is '' or 'document' (was '${k.responseType}').`);
    return k.state === 4 && !k.error ? responseDocument(k) : null;
  }
  get response() {
    const k = this[KEY];
    if (k.responseType === '' || k.responseType === 'text') return this.responseText;
    if (k.state !== 4 || k.error) return null;
    if (k.cache !== undefined) return k.cache;
    const bytes = k.bytes || new Uint8Array(0);
    switch (k.responseType) {
      case 'json': try { k.cache = JSON.parse(N.utf8Decode(toLatin1(bytes), false, false)); } catch (_) { k.cache = null; } break;
      case 'arraybuffer': k.cache = bytes.slice().buffer; break;
      case 'blob': k.cache = new Blob([bytes], { type: k.mime || (k.res && headersFrom(k.res.headers).get('content-type')) || 'text/xml' }); break;
      default: k.cache = responseDocument(k);
    }
    return k.cache;
  }
  open(method, url, async = true, user = null, password = null) {
    const failed = "Failed to execute 'open' on 'XMLHttpRequest': ";
    needArgs(arguments.length, 2, 'open', 'XMLHttpRequest');
    const k = this[KEY];
    method = String(method); url = String(url);
    async = arguments.length < 3 || !!async;
    if (!TOKEN.test(method)) throw domErr('SyntaxError', `${failed}'${method}' is not a valid HTTP method.`);
    if (NO_METHODS.test(method)) throw domErr('SecurityError', `${failed}'${method}' HTTP method is unsupported.`);
    let href = N.resolve(url, true);
    if (href == null) throw domErr('SyntaxError', `${failed}Invalid URL`);
    if (user != null || password != null) { const u = new I.ours.URL(href); if (u.host) { if (user != null) u.username = String(user); if (password != null) u.password = String(password); href = u.href; } }
    if (!async && G.document && (k.timeout || k.responseType)) throw domErr('InvalidAccessError', `${failed}Synchronous requests from a document must not set a ${k.timeout ? 'timeout' : 'response type'}.`);
    abortPending(this);
    const state = k.state;
    Object.assign(k, { method: METHODS.test(method) ? method.toUpperCase() : method, url: href, async, headers: headersWith('request'), res: null, text: null, bytes: null, send: false, error: false, cache: undefined, doc: undefined });
    if (state === 1) k.state = 1; else setState(this, 1);
  }
  setRequestHeader(name, value) {
    needArgs(arguments.length, 2, 'setRequestHeader', 'XMLHttpRequest');
    const k = this[KEY], failed = "Failed to execute 'setRequestHeader' on 'XMLHttpRequest': ";
    name = String(name); value = String(value);
    if (/[^\0-\xff]/.test(name + value)) throw new TypeError(failed + 'String contains non ISO-8859-1 code point.');
    if (k.state !== 1 || k.send) throw domErr('InvalidStateError', failed + "The object's state must be OPENED.");
    if (!TOKEN.test(name)) throw domErr('SyntaxError', `${failed}'${name}' is not a valid HTTP header field name.`);
    if (/[\0\r\n]/.test(value.replace(/^[\t\n\r ]+|[\t\n\r ]+$/g, ''))) throw domErr('SyntaxError', `${failed}'${value}' is not a valid HTTP header field value.`);
    if (forbidden(name.toLowerCase(), value)) { if (G.document) G.console.error(`Refused to set unsafe header "${name}"`); return; }
    add(k.headers[KEY], name, value, 'append');
  }
  overrideMimeType(m) {
    const k = this[KEY];
    needArgs(arguments.length, 1, 'overrideMimeType', 'XMLHttpRequest');
    if (k.state >= 3) throw domErr('InvalidStateError', "Failed to execute 'overrideMimeType' on 'XMLHttpRequest': MimeType cannot be overridden when the state is LOADING or DONE.");
    m = String(m).trim();
    k.mime = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+\/[!#$%&'*+\-.^_`|~0-9A-Za-z]+\s*(?:;|$)/.test(m) ? m : 'application/octet-stream';
  }
  getResponseHeader(name) { const k = this[KEY]; if (!k.res || k.error) return null; name = String(name); return TOKEN.test(name) ? headersFrom(k.res.headers).get(name) : null; }
  getAllResponseHeaders() {
    const k = this[KEY];
    if (!k.res || k.error) return '';
    let s = '';
    for (const [n, v] of headersFrom(k.res.headers)) s += `${n}: ${v}\r\n`;
    return s;
  }
  send(body = undefined) {
    const k = this[KEY];
    if (k.state !== 1 || k.send) throw domErr('InvalidStateError', "The object's state must be OPENED.");
    if (k.method === 'GET' || k.method === 'HEAD') body = null;
    let ex;
    if (I.ours.Document && body instanceof I.ours.Document) {
      const html = body.contentType === 'text/html';
      ex = [html ? (I.loadChunk('dom'), (body.doctype ? '<!DOCTYPE html>' : '') + (body.documentElement ? body.documentElement.outerHTML : '')) : new I.ours.XMLSerializer().serializeToString(body), html ? 'text/html;charset=UTF-8' : 'application/xml;charset=UTF-8'];
    } else ex = extractBody(body instanceof I.ours.ReadableStream ? String(body) : body);
    const list = k.headers[KEY], type = joined(list, 'content-type');
    if (ex[1] && type === null) list.push(['content-type', ex[1]]);
    // (Text always goes out as UTF-8, whatever its type says.)
    else if (typeof ex[0] === 'string' && type !== null) { const named = charsetOf(type); if (named !== null && !/^utf-8$/i.test(named)) k.headers.set('content-type', type.replace(/(;\s*charset\s*=\s*)(?:"[^"]*"|[^;\s]*)/i, '$1UTF-8')); }
    const desc = describe({ url: k.url, method: k.method, headers: k.headers, body: makeBody(ex), mode: 'cors', credentials: k.withCredentials ? 'include' : 'same-origin', cache: 'default' }, {});
    k.send = true;
    if (!k.async) {
      if (N.dismissing && N.dismissing()) throw domErr('NetworkError', `Failed to execute 'send' on 'XMLHttpRequest': Failed to load '${k.url}': Synchronous XHR in page dismissal. See https://www.chromestatus.com/feature/4664843055398912 for more details.`);
      finish(this, N.netSync(desc));
      return;
    }
    const size = ex[0] == null ? 0 : typeof ex[0] === 'string' ? utf8(ex[0]).length : ex[0].length;
    // (Nobody hears of the upload who did not ask before.)
    k.uploads = size && k.upload[I.LS] && k.upload[I.LS].size ? size : 0;
    fire(this, 'loadstart');
    if (k.uploads) fire(k.upload, 'loadstart', 0, size);
    // (A listener opened or aborted it.)
    if (k.state !== 1 || !k.send) return;
    const id = N.netStart(desc);
    k.id = id;
    pending.set(id, res => { k.id = null; finish(this, res); });
    k.began = N.now();
    armTimeout(this);
  }
  abort() {
    const k = this[KEY];
    const sending = abortPending(this) || (k.send && k.state >= 1 && k.state < 4);
    if (sending) failRequest(this, 'abort');
    if (k.state === 4) { k.state = 0; k.res = null; k.text = k.bytes = null; k.error = true; }
  }
}
I.lateHandlers(XMLHttpRequest, type => type === 'readystatechange');
for (const [n, v] of Object.entries(XHR_STATES)) { XMLHttpRequest[n] = v; XMLHttpRequest.prototype[n] = v; }
function abortPending(x) {
  const k = x[KEY];
  if (k.id == null) return false;
  pending.delete(k.id);
  N.netCancel(k.id);
  k.id = null;
  clearTimeout(k.timer);
  return true;
}
// The end of a request without an answer.
function failRequest(x, type) {
  const k = x[KEY], up = k.uploads;
  k.error = true;
  k.res = k.text = k.bytes = null;
  k.send = false;
  setState(x, 4);
  if (up) { k.uploads = 0; fire(k.upload, type); fire(k.upload, 'loadend'); }
  fire(x, type);
  fire(x, 'loadend');
}
function armTimeout(x) {
  const k = x[KEY];
  clearTimeout(k.timer);
  k.timer = null;
  if (!k.timeout) return;
  k.timer = setTimeout(() => {
    if (k.id == null) return;
    pending.delete(k.id);
    N.netCancel(k.id);
    k.id = null;
    failRequest(x, 'timeout');
  }, Math.max(0, k.timeout - (N.now() - k.began)));
}
function fire(x, type, loaded = 0, total = 0) {
  dispatch(x, new ProgressEvent(type, { lengthComputable: total > 0, loaded, total }));
}
function setState(x, s) {
  x[KEY].state = s;
  dispatch(x, new Event('readystatechange'));
}
function finish(x, res) {
  const k = x[KEY];
  clearTimeout(k.timer);
  if (res.error != null) {
    if (!k.async) { k.error = true; k.res = null; k.state = 4; throw domErr('NetworkError', `Failed to execute 'send' on 'XMLHttpRequest': Failed to load '${k.url}'.`); }
    failRequest(x, 'error');
    return;
  }
  k.res = res;
  if (k.async && k.uploads) {
    const n = k.uploads;
    k.uploads = 0;
    for (const type of ['progress', 'load', 'loadend']) fire(k.upload, type, n, n);
  }
  if (res.body != null) {
    const wide = k.responseType === '' || k.responseType === 'text' ? charsetOf(k.mime) ?? charsetOf(headersFrom(res.headers).get('content-type')) : '';
    if (wide === null || /^utf-?8$/i.test(wide)) k.text = N.bodyText(res.body);
    else if (wide) k.text = decodeAs(new Uint8Array(N.bodyBytes(res.body)), wide);
    else k.bytes = new Uint8Array(N.bodyBytes(res.body));
  } else k.text = '';
  const loaded = k.text != null ? k.text.length : k.bytes.length, total = joined(headersFrom(res.headers)[KEY], 'content-length') === null ? 0 : loaded;
  if (!k.async) { k.send = false; k.state = 4; dispatch(x, new Event('readystatechange')); fire(x, 'load', loaded, total); fire(x, 'loadend', loaded, total); return; }
  // (Each only if the listeners before left the request alone.)
  const going = state => k.res === res && k.state === state;
  setState(x, 2);
  if (!going(2)) return;
  if (loaded) { setState(x, 3); if (!going(3)) return; fire(x, 'progress', loaded, total); if (!going(3)) return; }
  k.send = false;
  setState(x, 4);
  if (going(4)) fire(x, 'load', loaded, total);
  if (going(4)) fire(x, 'loadend', loaded, total);
}
for (const C of [Blob, File, FileReader, FormData, Headers, Request, Response, AbortController, AbortSignal, XMLHttpRequest, XMLHttpRequestUpload, XMLHttpRequestEventTarget]) if (!Object.hasOwn(C.prototype, Symbol.toStringTag)) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });

I.fileList = fileList;
I.FileList = FileList;
for (const C of [AbortSignal, FileReader, XMLHttpRequestEventTarget]) Object.setPrototypeOf(C.prototype, I.handlerProxy);
// Prioritized task scheduling: tasks run as timers (priority only orders
// nothing here), `yield()` resumes after pending work.
class TaskSignal extends AbortSignal {
  constructor() { illegal(); }
  // Aborted by any of `signals`; `init.priority` fixes the priority or
  // follows another signal's.
  static any(signals, init = {}) {
    const s = Object.setPrototypeOf(AbortSignal.any(signals), TaskSignal.prototype), from = init && init.priority;
    if (from instanceof TaskSignal) {
      s[TASK_PRIORITY] = from.priority;
      I.listen.call(from, 'prioritychange', () => {
        const previousPriority = s[TASK_PRIORITY];
        if (previousPriority === from.priority) return;
        s[TASK_PRIORITY] = from.priority;
        dispatch(s, new I.TaskPriorityChangeEvent('prioritychange', { previousPriority }));
      });
    } else if (from !== undefined) {
      if (!['user-blocking', 'user-visible', 'background'].includes(String(from))) throw new TypeError(`Failed to execute 'any' on 'TaskSignal': Failed to read the 'priority' property from 'TaskSignalAnyInit': The provided value '${from}' is not a valid enum value of type TaskPriority.`);
      s[TASK_PRIORITY] = String(from);
    }
    return s;
  }
  get priority() { return this[TASK_PRIORITY] || 'user-visible'; }
  get onprioritychange() { return I.getHandler(this, 'prioritychange'); }
  set onprioritychange(f) { I.setHandler(this, 'prioritychange', f); }
}
const TASK_PRIORITY = Symbol('priority');
class TaskController extends AbortController {
  constructor(init) {
    super();
    const sig = this.signal;
    Object.setPrototypeOf(sig, TaskSignal.prototype);
    sig[TASK_PRIORITY] = (init && init.priority) || 'user-visible';
  }
  setPriority(p) {
    const sig = this.signal;
    const previousPriority = sig.priority;
    if (previousPriority === p) return;
    sig[TASK_PRIORITY] = String(p);
    I.loadChunk('misc');
    dispatch(sig, new I.TaskPriorityChangeEvent('prioritychange', { previousPriority }));
  }
}
class Scheduler { constructor() { illegal(); } }
defineProps(Scheduler.prototype, {
  postTask(cb, opts) {
    const o = opts || {};
    const signal = o.signal;
    return new Promise((resolve, reject) => {
      if (signal && signal.aborted) { reject(signal.reason); return; }
      const t = setTimeout(() => {
        if (signal) I.unlisten.call(signal, 'abort', onAbort);
        try { resolve(cb()); } catch (e) { reject(e); }
      }, Math.max(0, Number(o.delay) || 0));
      const onAbort = () => { clearTimeout(t); reject(signal.reason); };
      if (signal) I.listen.call(signal, 'abort', onAbort, { once: true });
    });
  },
  yield() { return new Promise(r => setTimeout(r, 0)); },
});
Object.defineProperty(Scheduler.prototype, Symbol.toStringTag, { value: 'Scheduler', configurable: true });
const scheduler = Object.create(Scheduler.prototype);
// Cache API: process-wide per origin (native storage shared by the page and
// its service workers, so a worker's caches survive it being stopped and the
// page and worker see the same entries).
const cacheKey = (r, o) => {
  const req = r instanceof Request ? r : new Request(r);
  const u = new URL(req.url);
  if (o && o.ignoreSearch) u.search = '';
  u.hash = '';
  return [u.href, req];
};
const cacheResponse = row => {
  const bytes = new Uint8Array(row[4]);
  const r = Object.create(Response.prototype);
  r[KEY] = { status: row[1], statusText: row[2], headers: headersFrom(row[3]), url: row[0], type: 'basic', redirected: false,
             body: { stream: I.streamFromBytes(bytes), bytes, text: null, used: false } };
  return r;
};
class Cache {
  constructor() { illegal(); }
}
defineProps(Cache.prototype, {
  match(r, o) { return this.matchAll(r, o).then(l => l[0]); },
  matchAll(r, o) {
    const name = this[KEY];
    let url = null;
    if (r !== undefined) {
      const [k, req] = cacheKey(r, o);
      if (req.method !== 'GET' && !(o && o.ignoreMethod)) return Promise.resolve([]);
      url = k;
    }
    return Promise.resolve(N.cacheMatch(name, url, !!(o && o.ignoreSearch)).map(cacheResponse));
  },
  add(r) { return this.addAll([r]); },
  addAll(list) {
    return Promise.all([...list].map(r => G.fetch(r).then(res => {
      if (!res.ok) throw new TypeError(`Failed to execute 'addAll' on 'Cache': Request failed`);
      return [r, res];
    }))).then(pairs => Promise.all(pairs.map(([r, res]) => this.put(r, res)))).then(() => undefined);
  },
  put(r, res) {
    const [k, req] = cacheKey(r);
    const name = this[KEY];
    if (req.method !== 'GET') return Promise.reject(new TypeError(`Failed to execute 'put' on 'Cache': Request method '${req.method}' is unsupported`));
    if (!(res instanceof Response)) return Promise.reject(new TypeError("Failed to execute 'put' on 'Cache': parameter 2 is not of type 'Response'."));
    if (res.status === 206) return Promise.reject(new TypeError("Failed to execute 'put' on 'Cache': Partial response (status code 206) is unsupported"));
    if (res.bodyUsed) return Promise.reject(new TypeError("Failed to execute 'put' on 'Cache': Response body is already used"));
    return res.arrayBuffer().then(buf => {
      if (!N.cachePut(name, k, res.status, res.statusText, flatHeaders(res.headers), buf)) {
        throw domErr('QuotaExceededError', "Failed to execute 'put' on 'Cache': the storage quota was exceeded.");
      }
    });
  },
  delete(r, o) {
    const [k] = cacheKey(r, o);
    return Promise.resolve(N.cacheDeleteEntry(this[KEY], k));
  },
  keys(r, o) {
    const name = this[KEY];
    let url = null;
    if (r !== undefined) {
      const [k] = cacheKey(r, o);
      url = k;
    }
    return Promise.resolve(N.cacheKeys(name, url, !!(o && o.ignoreSearch)).map(u => new Request(u)));
  },
});
class CacheStorage {
  constructor() { illegal(); }
}
// Documents with an opaque origin have no caches.
const needCaches = () => { if (!N.cacheAllowed()) throw domErr('SecurityError', 'Cache storage is disabled because the context has an opaque origin.'); };
defineProps(CacheStorage.prototype, {
  async open(name) {
    needCaches();
    const c = Object.create(Cache.prototype);
    c[KEY] = String(name);
    return c;
  },
  async has(name) { needCaches(); return N.cacheHas(String(name)); },
  async delete(name) { needCaches(); return N.cacheDelete(String(name)); },
  async keys() { needCaches(); return N.cacheNames(); },
  async match(r, o) {
    needCaches();
    let key = null;
    if (r !== undefined) {
      const [k, req] = cacheKey(r, o);
      if (req.method !== 'GET' && !(o && o.ignoreMethod)) return undefined;
      key = k;
    }
    const names = o && o.cacheName !== undefined ? [String(o.cacheName)].filter(n => N.cacheHas(n)) : N.cacheNames();
    for (const n of names) {
      const found = N.cacheMatch(n, key, !!(o && o.ignoreSearch));
      if (found.length) return cacheResponse(found[0]);
    }
    return undefined;
  },
});
const caches = Object.create(CacheStorage.prototype);
for (const [C, tag] of [[Cache, 'Cache'], [CacheStorage, 'CacheStorage']]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: tag, configurable: true });
// The `win` chunk clones Blob/File values (IndexedDB, `structuredClone`)
// without knowing the constructors' names.
I.Blob = Blob;
I.File = File;
({ Cache, CacheStorage, caches, fetch, Headers, Request, Response, XMLHttpRequest, XMLHttpRequestEventTarget, XMLHttpRequestUpload, FormData, Blob, File, FileList, FileReader, AbortController, AbortSignal, TaskSignal, TaskController, Scheduler, scheduler });
}
//# chunk url
'use strict';
{
const { I, N } = this;
const { KEY, defineProps } = I;
const URLI = { href: 0, origin: 1, protocol: 2, username: 3, password: 4, host: 5, hostname: 6, port: 7, pathname: 8, search: 9, hash: 10 };
class URLSearchParams {
  constructor(init = '') {
    this[KEY] = { list: [], url: null };
    if (init instanceof URLSearchParams) this[KEY].list = init[KEY].list.map(e => e.slice());
    else if (typeof init === 'object' && init !== null) {
      if (typeof init[Symbol.iterator] === 'function') {
        for (const p of init) { const a = [...p]; if (a.length !== 2) throw new TypeError("Failed to construct 'URLSearchParams': Sequence initializer must only contain pair elements"); this[KEY].list.push([String(a[0]), String(a[1])]); }
      } else for (const k of Object.keys(init)) this[KEY].list.push([k, String(init[k])]);
    } else this[KEY].list = parsePairs(String(init).replace(/^\?/, ''));
  }
  get size() { return this[KEY].list.length; }
  append(k, v) { this[KEY].list.push([String(k), String(v)]); update(this); }
  delete(k, v) { k = String(k); this[KEY].list = this[KEY].list.filter(e => e[0] !== k || (v !== undefined && e[1] !== String(v))); update(this); }
  get(k) { const e = this[KEY].list.find(e => e[0] === String(k)); return e ? e[1] : null; }
  getAll(k) { return this[KEY].list.filter(e => e[0] === String(k)).map(e => e[1]); }
  has(k, v) { k = String(k); return this[KEY].list.some(e => e[0] === k && (v === undefined || e[1] === String(v))); }
  set(k, v) {
    k = String(k);
    const l = this[KEY].list;
    const i = l.findIndex(e => e[0] === k);
    if (i < 0) l.push([k, String(v)]);
    else { l[i][1] = String(v); this[KEY].list = l.filter((e, j) => e[0] !== k || j === i); }
    update(this);
  }
  sort() { this[KEY].list.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0)); update(this); }
  // Iteration walks the live list by index (a pair deleted mid-loop is
  // skipped, as in Chrome; core-js replaces URL when it is not).
  forEach(cb, t) { for (let i = 0; i < this[KEY].list.length; i++) { const e = this[KEY].list[i]; cb.call(t, e[1], e[0], this); } }
  *entries() { for (let i = 0; i < this[KEY].list.length; i++) { const e = this[KEY].list[i]; yield [e[0], e[1]]; } }
  *keys() { for (const e of this.entries()) yield e[0]; }
  *values() { for (const e of this.entries()) yield e[1]; }
  [Symbol.iterator]() { return this.entries(); }
  toString() { return N.formEncode(this[KEY].list.flat()); }
}
function parsePairs(s) {
  const flat = N.formDecode(s);
  const out = [];
  for (let i = 0; i < flat.length; i += 2) out.push([flat[i], flat[i + 1]]);
  return out;
}
function update(p) {
  const u = p[KEY].url;
  if (!u) return;
  const q = p.toString();
  const h = N.urlSet(u[KEY].href, 'search', q);
  if (h) { u[KEY].href = h; u[KEY].parts = null; }
}
function blobUrl() {
  const b = new Uint8Array(N.random(16));
  b[6] = (b[6] & 0x0f) | 0x40;
  b[8] = (b[8] & 0x3f) | 0x80;
  const id = Array.from(b, x => x.toString(16).padStart(2, '0')).join('').replace(/^(.{8})(.{4})(.{4})(.{4})/, '$1-$2-$3-$4-');
  return `blob:${N.origin()}/${id}`;
}
function dataUrlOf(blob) {
  let s = '';
  const b = blob[KEY].bytes;
  for (let i = 0; i < b.length; i += 8192) s += String.fromCharCode.apply(null, b.subarray(i, i + 8192));
  return `data:${blob.type || 'application/octet-stream'};base64,${N.btoa(s)}`;
}
class URL {
  constructor(url, base) {
    const parts = N.urlParse(String(url), base === undefined ? null : String(base));
    if (!parts) throw new TypeError(`Failed to construct 'URL': Invalid URL`);
    this[KEY] = { href: parts[0], parts, params: null };
  }
  static canParse(url, base) { return N.urlParse(String(url), base === undefined ? null : String(base)) != null; }
  static parse(url, base) { try { return new URL(url, base); } catch (_) { return null; } }
  static createObjectURL(blob) {
    if (I.msRegistry && I.msRegistry.isMediaSource && I.msRegistry.isMediaSource(blob)) return I.msRegistry.create(blob);
    if (typeof N.blobRegister !== 'function') return dataUrlOf(blob);
    const url = blobUrl();
    N.blobRegister(url, blob.type || '', blob[KEY].bytes);
    return url;
  }
  static revokeObjectURL(url) {
    if (I.msRegistry && I.msRegistry.revoke) I.msRegistry.revoke(String(url));
    if (typeof N.blobRevoke === 'function') N.blobRevoke(String(url));
  }
  get searchParams() {
    const k = this[KEY];
    if (!k.params) { k.params = new URLSearchParams(this.search); k.params[KEY].url = this; }
    return k.params;
  }
  toString() { return this[KEY].href; }
  toJSON() { return this[KEY].href; }
}
Object.defineProperty(URL, 'length', { value: 1 });
I.loadChunk('util');
// Internal hook for engines that create blob URLs for their own resources
// (the media engine registers MediaSource ids the same way).
I.blobRegistry = {
  create(type, bytes) {
    const url = blobUrl();
    if (typeof N.blobRegister === 'function') N.blobRegister(url, String(type || ''), bytes);
    return url;
  },
  register(url, type, bytes) {
    if (typeof N.blobRegister === 'function') N.blobRegister(String(url), String(type || ''), bytes);
  },
  revoke(url) {
    if (typeof N.blobRevoke === 'function') N.blobRevoke(String(url));
  },
};
const partsOf = u => { const k = u[KEY]; return k.parts || (k.parts = N.urlParse(k.href, null)); };
for (const part of Object.keys(URLI)) {
  Object.defineProperty(URL.prototype, part, {
    get() { return partsOf(this)[URLI[part]]; },
    set: part === 'origin' ? undefined : function (v) {
      const k = this[KEY];
      if (part === 'href') {
        const p = N.urlParse(String(v), null);
        if (!p) throw new TypeError(`Failed to set the 'href' property on 'URL': Invalid URL '${v}'`);
        k.href = p[0];
        k.parts = p;
      } else {
        const h = N.urlSet(k.href, part, String(v));
        if (h) { k.href = h; k.parts = null; }
      }
      if (k.params && (part === 'href' || part === 'search')) k.params[KEY].list = parsePairs(this.search.replace(/^\?/, ''));
    },
    configurable: true,
    enumerable: true,
  });
}
I.nameAccessors(URL.prototype);
class TextEncoder {
  get encoding() { return 'utf-8'; }
  encode(s = '') { return new Uint8Array(N.utf8Encode(String(s))); }
  encodeInto(s, dest) {
    const bytes = this.encode(s);
    let n = Math.min(bytes.length, dest.length);
    while (n > 0 && n < bytes.length && (bytes[n] & 0xc0) === 0x80) n--;
    dest.set(bytes.subarray(0, n));
    const read = N.utf8Decode(String.fromCharCode.apply(null, bytes.subarray(0, n)), false, true).length;
    return { read, written: n };
  }
}
class TextDecoder {
  constructor(label = 'utf-8', opts = {}) {
    const d = N.textDecoder(String(label), !!opts.fatal, !!opts.ignoreBOM);
    if (!d) throw new RangeError(`Failed to construct 'TextDecoder': The encoding label provided ('${label}') is invalid.`);
    this[KEY] = { fatal: !!opts.fatal, ignoreBOM: !!opts.ignoreBOM, enc: d[0], decode: d[1] };
  }
  get encoding() { return this[KEY].enc; }
  get fatal() { return this[KEY].fatal; }
  get ignoreBOM() { return this[KEY].ignoreBOM; }
  decode(input, opts = {}) {
    const bytes = input === undefined ? new Uint8Array(0) : input instanceof ArrayBuffer || (globalThis.SharedArrayBuffer && input instanceof globalThis.SharedArrayBuffer) ? new Uint8Array(input) : ArrayBuffer.isView(input) ? new Uint8Array(input.buffer, input.byteOffset, input.byteLength) : null;
    if (!bytes) throw new TypeError("Failed to execute 'decode' on 'TextDecoder': The provided value is not of type '(ArrayBuffer or ArrayBufferView)'");
    const s = this[KEY].decode(bytes, !!(opts && opts.stream));
    if (s === null) throw new TypeError("Failed to execute 'decode' on 'TextDecoder': The encoded data was not valid.");
    return s;
  }
}
({ URL, webkitURL: URL, URLSearchParams, TextEncoder, TextDecoder });
}
//# chunk extra
'use strict';
{
const { I, N } = this;
I.loadChunk('win');
const { KEY, EV, ID, EventTarget, MessageEvent, dispatch, domErr, idOf, wrap, structuredCloneLite, illegal } = I;
const G = globalThis;
let moSeq = 0;
class MutationObserver {
  constructor(cb) {
    if (typeof cb !== 'function') throw new TypeError("Failed to construct 'MutationObserver': parameter 1 is not of type 'MutationCallback'.");
    this[KEY] = { cb, records: [], seq: moSeq++ };
  }
  observe(target, opts = {}) {
    const id = idOf(target);
    const bad = what => { throw new TypeError(`Failed to execute 'observe' on 'MutationObserver': The options object may only set ${what}.`); };
    if (opts.attributes !== undefined && !opts.attributes) {
      if (opts.attributeOldValue) bad("'attributeOldValue' to true when 'attributes' is true or not present");
      if (opts.attributeFilter !== undefined) bad("'attributeFilter' when 'attributes' is true or not present");
    }
    if (opts.characterData !== undefined && !opts.characterData && opts.characterDataOldValue) bad("'characterDataOldValue' to true when 'characterData' is true or not present");
    const o = {
      childList: !!opts.childList,
      attributes: opts.attributes !== undefined ? !!opts.attributes : opts.attributeOldValue !== undefined || opts.attributeFilter !== undefined,
      characterData: opts.characterData !== undefined ? !!opts.characterData : opts.characterDataOldValue !== undefined,
      subtree: !!opts.subtree,
      attributeOldValue: !!opts.attributeOldValue,
      characterDataOldValue: !!opts.characterDataOldValue,
      attributeFilter: opts.attributeFilter ? [...opts.attributeFilter].map(String) : null,
    };
    if (!o.childList && !o.attributes && !o.characterData) throw new TypeError("Failed to execute 'observe' on 'MutationObserver': The options object must set at least one of 'attributes', 'characterData', or 'childList' to true.");
    I.observe(this, id, o);
  }
  disconnect() { I.disconnect(this); this[KEY].records.length = 0; }
  takeRecords() { return this[KEY].records.splice(0); }
}
// `f` runs after children of `el` came or went.
I.watchChildren = (el, f) => { new MutationObserver(f).observe(el, { childList: true }); };
class MutationRecord { constructor() { illegal(); } }
I.getters(MutationRecord.prototype, Object.fromEntries(['type', 'target', 'addedNodes', 'removedNodes', 'previousSibling', 'nextSibling', 'attributeName', 'attributeNamespace', 'oldValue'].map(k => [k, function () { return this[KEY][k]; }])));
let moQueued = false;
const pendingMOs = new Set();
I.notify = (regs, rec) => {
  // One record per observer, with the old value if any of its options ask.
  const wants = new Map();
  for (const { mo, opts: o } of regs) wants.set(mo, wants.get(mo) || (rec.type === 'attributes' && o.attributeOldValue) || (rec.type === 'characterData' && o.characterDataOldValue));
  for (const [mo, old] of wants) {
    const copy = Object.create(MutationRecord.prototype);
    const fields = copy[KEY] = Object.assign({ __proto__: null, previousSibling: null, nextSibling: null, attributeName: null, attributeNamespace: null, oldValue: null }, rec);
    fields.addedNodes ||= I.staticList([]);
    fields.removedNodes ||= I.staticList([]);
    if (!old) fields.oldValue = null;
    mo[KEY].records.push(copy);
    pendingMOs.add(mo);
  }
  tellSoon();
};
function tellSoon() {
  if (!moQueued) {
    moQueued = true;
    queueMicrotask(() => {
      moQueued = false;
      const list = [...pendingMOs].sort((a, b) => a[KEY].seq - b[KEY].seq);
      pendingMOs.clear();
      I.left.clear();
      for (const mo of list) {
        const recs = mo[KEY].records.splice(0);
        if (recs.length) {
          try { mo[KEY].cb.call(mo, recs, mo); } catch (e) { I.report(e); }
        }
      }
    });
  }
};
// Nodes that left `parent` stay observed by those that observe all below it
// until their callbacks ran (DOM "transient registered observers").
I.keepWatching = (parent, ids) => {
  let above = null;
  const regs = I.observers.filter(r => r.opts.subtree && (r.target === parent || (above ||= N.ancestors(parent)).includes(r.target)));
  for (const [id, more] of I.left) if (id === parent || (above ||= N.ancestors(parent)).includes(id)) regs.push(...more);
  if (!regs.length) return;
  for (const id of ids) I.left.set(id, [...I.left.get(id) || [], ...regs]);
  tellSoon();
};
I.interestedStill = (type, id, attr, out) => {
  const above = N.ancestors(id);
  for (const [root, regs] of I.left) {
    if (root !== id && !above.includes(root)) continue;
    for (const r of regs) if (r.opts[type] && (type !== 'attributes' || !r.opts.attributeFilter || r.opts.attributeFilter.includes(attr))) (out ||= []).push(r);
  }
  return out;
};
I.attributeRecord = (id, name, ns) => {
  if (!N.ns(id)) name = name.toLowerCase();
  ns ||= name.includes(':') || name === 'xmlns' ? (I.X ||= N.xml()).attributeNamespace(id, name) : '';
  const local = ns ? name.slice(name.indexOf(':') + 1) : name;
  // (Filters name attributes without a namespace.)
  const regs = I.interested('attributes', id, ns ? null : local);
  if (regs) I.notify(regs, { type: 'attributes', target: wrap(id), attributeName: local, attributeNamespace: ns || null, oldValue: N.getAttr(id, name) });
};
I.observe = (mo, target, opts) => {
  const existing = I.observers.find(r => r.mo === mo && r.target === target);
  if (existing) { existing.opts = opts; stopWatching(r => r === existing); } else I.observers.push({ mo, target, opts });
};
const stopWatching = f => { for (const [id, regs] of I.left) { const rest = regs.filter(r => !f(r)); if (rest.length) I.left.set(id, rest); else I.left.delete(id); } };
I.disconnect = mo => {
  stopWatching(r => r.mo === mo);
  for (let i = I.observers.length - 1; i >= 0; i--) if (I.observers[i].mo === mo) I.observers.splice(i, 1);
};


// `innerHTML` set without the page's accessor: script that wraps the
// setter and parses with `DOMParser` inside it (Fox News' ad proxy) must
// not see the parser's own writes (it recursed until the stack overflowed).
const rawInnerHTML = (el, v) => { const id = N.content(I.nid(el)); I.replaceChildrenWith(id, () => N.setInnerHTML(id, v)); };
class DOMParser {
  parseFromString(str, type) {
    if (arguments.length < 2) throw new TypeError(`Failed to execute 'parseFromString' on 'DOMParser': 2 arguments required, but only ${arguments.length} present.`);
    if (I.sink) str = I.sink.html(str, 'DOMParser', 'parseFromString');
    type = String(type);
    I.loadChunk('dom');
    if (type === 'text/xml' || type === 'application/xml' || type === 'application/xhtml+xml' || type === 'image/svg+xml') { I.loadChunk('xml'); return I.parseXml(String(str), type); }
    if (type !== 'text/html') throw new TypeError(`Failed to execute 'parseFromString' on 'DOMParser': The provided value '${type}' is not a valid enum value of type SupportedType.`);
    const doc = I.liteDocument();
    rawInnerHTML(doc.documentElement, String(str));
    return doc;
  }
}
class XMLSerializer {
  serializeToString(node) {
    if (node instanceof I.ours.Attr) return node.value;
    if (node === null || typeof node !== 'object' || !(ID in node)) throw new TypeError("Failed to execute 'serializeToString' on 'XMLSerializer': parameter 1 is not of type 'Node'.");
    I.loadChunk('xml');
    return I.X.serialize(node[ID]);
  }
}
// --- resize and intersection observers -------------------------------------
// `observe.rs` knows their targets and what each was last told; after a
// layout it calls `I.resized` and `I.sighted` with what changed. An observer
// lives for as long as script or one of its targets does: the target holds it
// (`WATCHED`, by its number), the observer knows its targets by number only.
const WATCHED = Symbol('watched');
let observerSerial = 0;
// Targets outside the document, which nothing else may hold: until observers
// have been told of that.
const loose = new Set();
const hold = (target, id, o, box) => {
  (target[WATCHED] || (target[WATCHED] = new Map())).set(id, { o, box });
  if (!target.isConnected) I.holdWatched(target);
};
I.holdWatched = w => { if (w[WATCHED]?.size) { loose.add(w); N.observersHold(); } };
I.looked = () => loose.clear();
// `gone`: node numbers.
const release = (gone, id) => { for (const n of gone) { const m = wrap(n)?.[WATCHED]; if (m) m.delete(id); } };
const observerOf = (target, id) => target?.[WATCHED]?.get(id)?.o;
// The element's number was `id`; it moves to another realm's document, whose
// observers go on.
I.moveWatched = (w, id) => {
  const watched = w[WATCHED];
  if (!watched) return;
  w[WATCHED] = undefined;
  for (const [n, { o, box }] of watched) {
    (box ? N.roUnobserve : N.ioUnobserve)(n, id);
    queueMicrotask(() => o.observe(w, { box }));
  }
};
const rectOf = (v, at) => new (I.DOMRectReadOnly || (I.loadChunk('dom'), I.DOMRectReadOnly))(v[at], v[at + 1], v[at + 2], v[at + 3]);
const needElement = (type, count, target) => {
  if (!count) throw new TypeError(`Failed to execute 'observe' on '${type}': 1 argument required, but only 0 present.`);
  if (!target || target.nodeType !== 1 || !(ID in target)) throw new TypeError(`Failed to execute 'observe' on '${type}': parameter 1 is not of type 'Element'.`);
};
const needCallback = (type, count, cb) => {
  if (!count) throw new TypeError(`Failed to construct '${type}': 1 argument required, but only 0 present.`);
  if (typeof cb !== 'function') throw new TypeError(`Failed to construct '${type}': parameter 1 is not of type 'Function'.`);
};
// A target of another same-origin realm's document (a frame watching its
// `frameElement`) is observed by an observer of that document's window,
// reporting to this one's callback.
function foreignObserve(self, target, make, opts) {
  if (target[I.OWNER] == null || target[I.OWNER] === I.DOCID) return false;
  const win = target.ownerDocument && target.ownerDocument.defaultView;
  if (!win || win === G) return false;
  const s = self[KEY], shadows = s.shadows || (s.shadows = new Map());
  let o = shadows.get(win);
  if (!o) shadows.set(win, (o = make(win, entries => s.cb.call(self, entries, self))));
  o.observe(target, opts);
  return true;
}
const foreignForget = (self, target) => { const m = self[KEY].shadows; if (m) for (const o of m.values()) target ? o.unobserve(target) : o.disconnect(); };

const INCHES = { px: 1 / 96, in: 1, cm: 1 / 2.54, mm: 1 / 25.4, q: 1 / 101.6, pt: 1 / 72, pc: 1 / 6 };
// `[value, percentage]` of the four sides.
function parseMargin(v, name) {
  const fail = why => { throw I.domErr('SyntaxError', "Failed to construct 'IntersectionObserver': " + why); };
  const parts = String(v).trim().split(/\s+/).filter(Boolean);
  const out = parts.slice(0, 4).map(p => {
    const m = /^([-+]?(?:\d+\.?\d*|\.\d+)(?:e[-+]?\d+)?)(px|in|cm|mm|q|pt|pc|%)$/i.exec(p) || (/^[-+]?0*\.?0*$/.test(p) && /0/.test(p) && [p, 0, 'px']);
    if (!m) fail(`${name} must be specified in absolute length units or percent.`);
    const unit = m[2].toLowerCase();
    return unit === '%' ? [+m[1], true] : [unit === 'px' ? +m[1] : +m[1] * INCHES[unit] * 96, false];
  });
  if (parts.length > 4) fail(`Extra text found at the end of ${name}.`);
  const [t = [0, false], r = t, b = t, l = r] = out;
  return [t, r, b, l];
}
const marginText = m => m.map(v => v[0] + (v[1] ? '%' : 'px')).join(' ');
class IntersectionObserver {
  constructor(callback, options = {}) {
    needCallback('IntersectionObserver', arguments.length, callback);
    const what = "Failed to construct 'IntersectionObserver': ", o = options ?? {}, read = k => `${what}Failed to read the '${k}' property from 'IntersectionObserverInit': `;
    const delay = o.delay === undefined ? 0 : Number(o.delay), margin = o.rootMargin === undefined ? '0px' : String(o.rootMargin), root = o.root ?? null;
    if (!Number.isFinite(delay)) throw new TypeError(read('delay') + 'The provided double value is non-finite.');
    if (root !== null && (typeof root !== 'object' || !(ID in root) || root.nodeType !== 1 && root.nodeType !== 9)) throw new TypeError(read('root') + "The provided value is not of type '(Document or Element)'.");
    const scroll = o.scrollMargin === undefined ? '0px' : String(o.scrollMargin), asked = o.threshold;
    const thresholds = (asked === undefined ? [0] : asked !== null && typeof asked === 'object' && asked[Symbol.iterator] ? [...asked] : [asked]).map(Number);
    if (!thresholds.every(Number.isFinite)) throw new TypeError(read('threshold') + 'The provided double value is non-finite.');
    const track = !!o.trackVisibility;
    if (track && delay < 100) throw I.domErr('NotSupportedError', what + "To enable the 'trackVisibility' option, you must also use a 'delay' option with a value of at least 100. Visibility is more expensive to compute than the basic intersection; enabling this option may negatively affect your page's performance. Please make sure you *really* need visibility tracking before enabling the 'trackVisibility' option.");
    const s = this[KEY] = { cb: callback, id: ++observerSerial, root, margin: parseMargin(margin, 'rootMargin'), scroll: parseMargin(scroll, 'scrollMargin'), track, delay: Math.trunc(delay), records: [] };
    if (thresholds.some(t => t < 0 || t > 1)) throw new RangeError(what + 'Threshold values must be numbers between 0 and 1');
    if (!thresholds.length) thresholds.push(0);
    s.thresholds = Object.freeze(thresholds.sort((a, b) => a - b));
  }
  get root() { return this[KEY].root; }
  get rootMargin() { return marginText(this[KEY].margin); }
  get scrollMargin() { return marginText(this[KEY].scroll); }
  get thresholds() { return this[KEY].thresholds; }
  get delay() { return this[KEY].delay; }
  get trackVisibility() { return this[KEY].track; }
  disconnect() { foreignForget(this); release(N.ioUnobserve(this[KEY].id), this[KEY].id); }
  observe(target) {
    needElement('IntersectionObserver', arguments.length, target);
    const s = this[KEY];
    if (foreignObserve(this, target, (w, cb) => new w.IntersectionObserver(cb, { threshold: [...s.thresholds], rootMargin: this.rootMargin, scrollMargin: this.scrollMargin, trackVisibility: s.track, delay: s.delay }))) return;
    if (!N.ioObserve(s.id, target[ID])) {
      // (Known to `observe.rs` only while it has targets.)
      const margins = [...s.margin, ...s.scroll].flatMap(v => [v[0], +v[1]]);
      N.ioAdd(s.id, s.root === null ? null : s.root.nodeType === 9 ? -1 : s.root[ID], margins, [...s.thresholds], s.track ? s.delay : null);
      N.ioObserve(s.id, target[ID]);
    }
    hold(target, s.id, this);
  }
  takeRecords() { const [at, ...rows] = N.ioNews(); note(at, rows); return this[KEY].records.splice(0); }
  unobserve(target) { needElement('IntersectionObserver', arguments.length, target); foreignForget(this, target); release(N.ioUnobserve(this[KEY].id, target[ID]), this[KEY].id); }
}
// Observers with records to deliver.
const told = new Set();
// `rows`: see `observe::seen`.
function note(time, rows) {
  for (let i = 0; i < rows.length; i += 18) {
    const target = wrap(rows[i + 1]), o = observerOf(target, rows[i]);
    if (!o) continue;
    const e = Object.create(IntersectionObserverEntry.prototype);
    e[KEY] = {
      time, target, isIntersecting: rows[i + 2] !== 0, intersectionRatio: rows[i + 3], isVisible: rows[i + 4] !== 0,
      boundingClientRect: rectOf(rows, i + 5), intersectionRect: rectOf(rows, i + 9), rootBounds: rows[i + 13] ? rectOf(rows, i + 14) : null,
    };
    o[KEY].records.push(e);
    told.add(o);
  }
}
I.sighted = (time, rows) => {
  note(time, rows);
  const due = [...told];
  told.clear();
  for (const o of due) {
    const entries = o[KEY].records.splice(0);
    if (entries.length) try { o[KEY].cb.call(o, entries, o); } catch (e) { I.report(e); }
  }
};
// For the browser itself (videos play only on screen): `seen(element, bool)`
// at first and on every change. Page script cannot get at the observer.
{
  const { observe, unobserve } = IntersectionObserver.prototype;
  I.watchSeen = seen => {
    const o = new IntersectionObserver(entries => { for (const e of entries) seen(e[KEY].target, e[KEY].isIntersecting); });
    return { add: el => observe.call(o, el), remove: el => unobserve.call(o, el) };
  };
}
function IntersectionObserverEntry() { illegal(); }
I.getters(IntersectionObserverEntry.prototype, Object.fromEntries(
  ['time', 'rootBounds', 'boundingClientRect', 'intersectionRect', 'isIntersecting', 'isVisible', 'intersectionRatio', 'target'].map(k => [k, function () { return this[KEY][k]; }])));

const BOXES = ['content-box', 'border-box', 'device-pixel-content-box'];
class ResizeObserver {
  constructor(callback) {
    needCallback('ResizeObserver', arguments.length, callback);
    this[KEY] = { cb: callback, id: ++observerSerial };
  }
  disconnect() { foreignForget(this); release(N.roUnobserve(this[KEY].id), this[KEY].id); }
  observe(target, options = {}) {
    needElement('ResizeObserver', arguments.length, target);
    const s = this[KEY], box = options?.box === undefined ? 'content-box' : String(options.box);
    if (!BOXES.includes(box)) throw new TypeError(`Failed to execute 'observe' on 'ResizeObserver': Failed to read the 'box' property from 'ResizeObserverOptions': The provided value '${box}' is not a valid enum value of type ResizeObserverBoxOptions.`);
    if (foreignObserve(this, target, (w, cb) => new w.ResizeObserver(cb), { box })) return;
    N.roObserve(s.id, target[ID], BOXES.indexOf(box));
    hold(target, s.id, this, box);
  }
  unobserve(target) { needElement('ResizeObserver', arguments.length, target); foreignForget(this, target); release(N.roUnobserve(this[KEY].id, target[ID]), this[KEY].id); }
}
// `rows`: see `observe::Resized`.
I.resized = rows => {
  const due = new Map();
  for (let i = 0; i < rows.length; i += 11) {
    const target = wrap(rows[i + 1]), o = observerOf(target, rows[i]);
    if (!o) continue;
    const e = Object.create(ResizeObserverEntry.prototype), turned = rows[i + 10] !== 0;
    const size = at => { const s = Object.create(ResizeObserverSize.prototype); s[KEY] = turned ? [rows[at + 1], rows[at]] : [rows[at], rows[at + 1]]; return Object.freeze([s]); };
    e[KEY] = { target, contentRect: rectOf(rows, i + 2), contentBoxSize: size(i + 4), borderBoxSize: size(i + 6), devicePixelContentBoxSize: size(i + 8) };
    if (due.has(o)) due.get(o).push(e); else due.set(o, [e]);
  }
  for (const [o, entries] of due) try { o[KEY].cb.call(o, entries, o); } catch (e) { I.report(e); }
};
I.resizeLoop = () => {
  I.loadChunk('win');
  const message = 'ResizeObserver loop completed with undelivered notifications.';
  const ev = new I.ErrorEvent('error', { cancelable: true, message, filename: N.docUrl() });
  ev[I.EV].trusted = true;
  if (I.dispatch(G, ev)) N.consoleError(message, N.docUrl(), 0);
};
I.shapeBox = id => { I.loadChunk('svg'); return I.svgShapeBox(wrap(id)); };
class ResizeObserverSize { constructor() { illegal(); } }
I.getters(ResizeObserverSize.prototype, { inlineSize() { return this[KEY][0]; }, blockSize() { return this[KEY][1]; } });
function ResizeObserverEntry() { illegal(); }
I.getters(ResizeObserverEntry.prototype, Object.fromEntries(
  ['target', 'contentRect', 'contentBoxSize', 'borderBoxSize', 'devicePixelContentBoxSize'].map(k => [k, function () { return this[KEY][k]; }])));
// --- PerformanceObserver ---------------------------------------------------
// Entries are queued and the callback runs in a microtask (Chrome delivers
// them after the task that recorded the entry).
// Chrome's supported entry types. `long-animation-frame` is accepted, but
// never recorded.
// (`vitals` may be here already: a page touched `LayoutShift` first.)
I.observeVitals ??= types => { I.loadChunk('vitals'); I.observeVitals(types); };
//# part observer
const PERF_TYPES = ['element', 'event', 'first-input', 'largest-contentful-paint', 'layout-shift',
  'long-animation-frame', 'longtask', 'mark', 'measure', 'navigation', 'paint', 'resource', 'visibility-state'];
const VITAL_TYPES = ['element', 'event', 'first-input', 'largest-contentful-paint', 'layout-shift', 'longtask', 'visibility-state'];
const OBS = Symbol('perf-observer');
const observerStates = new Set();
let observerScheduled = false;
const scheduleObservers = () => { if (!observerScheduled) { observerScheduled = true; queueMicrotask(deliverObservers); } };
function deliverObservers() {
  observerScheduled = false;
  for (const o of [...observerStates]) {
    const s = o[OBS];
    if (!s.records.length) continue;
    const records = s.records;
    s.records = [];
    try { s.cb(Object.assign(Object.create(PerformanceObserverEntryList.prototype), { [OBS]: { entries: records } }), o); } catch (e) { I.report(e); }
  }
}
I.perfNotify = entry => {
  let any = false;
  for (const o of observerStates) {
    const s = o[OBS];
    if (s.types.includes(entry.entryType) && !(entry.entryType === 'event' && entry.duration < (s.threshold || 104))) { s.records.push(entry); any = true; }
  }
  if (any) scheduleObservers();
};
// An unknown type is skipped with a console warning, as in Chrome (reddit
// observes `long-animation-frame` and other future types).
const perfType = t => {
  const s = String(t);
  if (PERF_TYPES.includes(s)) return s;
  N.console(3, `The entry type '${s}' does not exist or isn't supported.`);
  return null;
};
class PerformanceObserver {
  constructor(cb) {
    if (typeof cb !== 'function') throw new TypeError("Failed to construct 'PerformanceObserver': The callback provided as parameter 1 is not a function.");
    this[OBS] = { cb, types: [], records: [] };
  }
  observe(opts) {
    if (opts === null || typeof opts !== 'object') opts = {};
    const s = this[OBS];
    if ((opts.entryTypes === undefined) === (opts.type === undefined)) throw new TypeError("Failed to execute 'observe' on 'PerformanceObserver': An observe() call must include either entryTypes or type arguments, but not both.");
    let types;
    if (opts.type !== undefined) {
      types = [perfType(opts.type)];
    } else {
      const list = opts.entryTypes;
      if (list == null || typeof list === 'string' || typeof list[Symbol.iterator] !== 'function') {
        throw new TypeError("Failed to execute 'observe' on 'PerformanceObserver': The provided value cannot be converted to a sequence.");
      }
      types = [...list].map(perfType);
    }
    types = types.filter(t => t !== null);
    if (!types.length) return;
    // (`type` adds to what is observed; `entryTypes` replaces it.)
    s.types = opts.type !== undefined ? [...new Set([...s.types, ...types])] : types;
    const threshold = Number(opts.durationThreshold);
    if (opts.type === 'event') s.threshold = Math.max(16, opts.durationThreshold === undefined ? 104 : threshold || 0);
    observerStates.add(this);
    const vital = types.some(t => VITAL_TYPES.includes(t)) && 'observeVitals' in I;
    if (vital) I.observeVitals(types);
    if (opts.buffered && opts.type !== undefined) {
      const buffered = [];
      for (const e of vital ? I.vitalEntries(types[0]) : I.performance.getEntriesByType(types[0])) buffered.push(e);
      s.records = s.records.concat(buffered.filter(e => !s.records.includes(e)));
      if (s.records.length) scheduleObservers();
    }
  }
  disconnect() { observerStates.delete(this); this[OBS].records = []; this[OBS].types = []; }
  takeRecords() { const r = this[OBS].records; this[OBS].records = []; return r; }
  static get supportedEntryTypes() { return PERF_TYPES.slice(); }
}
class PerformanceObserverEntryList {
  constructor() { illegal(); }
  getEntries() { return this[OBS].entries.slice(); }
  getEntriesByType(type) { const t = String(type); return this[OBS].entries.filter(e => e.entryType === t); }
  getEntriesByName(name, type) { const n = String(name); return this[OBS].entries.filter(e => e.name === n && (type === undefined || e.entryType === type)); }
}
for (const C of [PerformanceObserver, PerformanceObserverEntryList]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });

//# end part
// Gamepad (no device support: the interface exists so polyfills and feature
// detection work; `navigator.getGamepads()` is empty).
class GamepadHapticActuator {
  constructor() { illegal(); }
  playEffect() { return Promise.resolve('complete'); }
  pulse() { return Promise.resolve(false); }
  reset() { return Promise.resolve('complete'); }
}
class GamepadButton {
  constructor() { illegal(); }
  get pressed() { return false; }
  get touched() { return false; }
  get value() { return 0; }
}
class GamepadPose {
  constructor() { illegal(); }
  get hasOrientation() { return false; }
  get hasPosition() { return false; }
}
class Gamepad {
  constructor() { illegal(); }
  get id() { return ''; }
  get index() { return -1; }
  get connected() { return false; }
  get timestamp() { return 0; }
  get mapping() { return ''; }
  get axes() { return []; }
  get buttons() { return []; }
  get vibrationActuator() { return null; }
  get hapticActuators() { return []; }
  get pose() { return null; }
  get touchEvents() { return []; }
}
class GamepadEvent extends Event {
  constructor(type, init) { super(type, init); this[EV].gamepad = (init && init.gamepad) || null; }
  get gamepad() { return this[EV].gamepad; }
}
for (const [C, tag] of [[GamepadHapticActuator, 'GamepadHapticActuator'], [GamepadButton, 'GamepadButton'], [GamepadPose, 'GamepadPose'], [Gamepad, 'Gamepad'], [GamepadEvent, 'GamepadEvent']]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: tag, configurable: true });

for (const C of [ResizeObserverSize, ResizeObserverEntry]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
I.IntersectionObserver = IntersectionObserver;
({ WebKitMutationObserver: MutationObserver, ResizeObserverSize, MutationObserver, MutationRecord, DOMParser, XMLSerializer, IntersectionObserver, IntersectionObserverEntry, PerformanceObserver, PerformanceObserverEntryList, ResizeObserver, ResizeObserverEntry,
  Gamepad, GamepadButton, GamepadHapticActuator, GamepadPose, GamepadEvent });
}
//# chunk dom
'use strict';
{
const { I, N } = this;
const G = globalThis;
I.loadChunk('win');
const { ID, KEY, ST, EV, memo, getters, defineProps, illegal, domErr, nstr, toIndex, setAttr, removeAttr, nid, wrap, insertNode, removeNode,
  replaceChildrenWith, staticList, liveElements, scrollPos, scrollToPoint, document, dispatch, Event, PointerEvent, FocusEvent, SubmitEvent,
  ownState, navigate, HTMLElement, SVGElement, Element, DocumentFragment, HTML_CLASSES, URLI, Node } = I;
class DOMRectList {
  constructor() { illegal(); }
  get length() { return this[KEY]; }
  item(i) { return this[i >>> 0] ?? null; }
}
DOMRectList.prototype[Symbol.iterator] = Array.prototype.values;
// Array-like, not an Array, as in Chrome.
const rectList = I.rectList = rects => {
  const list = Object.assign(Object.create(DOMRectList.prototype), rects);
  Object.defineProperty(list, KEY, { value: rects.length });
  return list;
};
class DOMTokenList {
  constructor() { illegal(); }
}
function tokenList(el, attr) {
  const t = Object.create(DOMTokenList.prototype);
  t[KEY] = [el[ID], attr];
  return new Proxy(t, tokenTraps);
}
const tokenTraps = I.listTraps(t => tokens(t));
const tokens = t => { const v = N.getAttr(t[KEY][0], t[KEY][1]); return v ? [...new Set(v.split(/[ \t\n\f\r]+/).filter(Boolean))] : []; };
// The `<iframe sandbox>` keywords Chrome supports.
const SANDBOX_TOKENS = ' allow-downloads allow-forms allow-modals allow-orientation-lock allow-pointer-lock allow-popups allow-popups-to-escape-sandbox allow-presentation allow-same-origin allow-scripts allow-storage-access-by-user-activation allow-top-navigation allow-top-navigation-by-user-activation allow-top-navigation-to-custom-protocols ';
const setTokens = (t, list) => { const v = [...new Set(list)].join(' '); if (v || N.getAttr(t[KEY][0], t[KEY][1]) !== null) setAttr(t[KEY][0], t[KEY][1], v); };
// Attributes with a list of what they can be, but for `sandbox`.
const LINK_TYPES = { link: ' alternate dns-prefetch expect icon manifest modulepreload next pingback preconnect prefetch preload prerender prev search stylesheet compression-dictionary ', a: ' noreferrer noopener opener ' };
LINK_TYPES.area = LINK_TYPES.form = LINK_TYPES.a;
const checkToken = s => {
  s = String(s);
  if (s === '') throw domErr('SyntaxError', 'The token provided must not be empty.');
  if (/[ \t\n\f\r]/.test(s)) throw domErr('InvalidCharacterError', `The token provided ('${s}') contains HTML space characters, which are not valid in tokens.`);
  return s;
};
getters(DOMTokenList.prototype, {
  length() { return tokens(this).length; },
  value: [function () { return N.getAttr(this[KEY][0], this[KEY][1]) || ''; }, function (v) { setAttr(this[KEY][0], this[KEY][1], String(v)); }],
});
defineProps(DOMTokenList.prototype, {
  item(i) { return tokens(this)[i >>> 0] ?? null; },
  contains(s) {
    s = String(s);
    const v = N.getAttr(this[KEY][0], this[KEY][1]);
    if (!v || !s || /[ \t\n\f\r]/.test(s)) return false;
    // Hot in page loops: no array for plain space-separated values.
    if (!/[\t\n\f\r]/.test(v)) return (' ' + v + ' ').indexOf(' ' + s + ' ') >= 0;
    return tokens(this).includes(s);
  },
  add(...s) { s = s.map(checkToken); const t = tokens(this); setTokens(this, t.concat(s)); },
  remove(...s) { s = s.map(checkToken); const t = tokens(this); if (N.getAttr(this[KEY][0], this[KEY][1]) !== null) setTokens(this, t.filter(x => !s.includes(x))); },
  toggle(s, force) {
    s = checkToken(s);
    const has = tokens(this).includes(s);
    if (has && force !== true) { this.remove(s); return false; }
    if (!has && force !== false) { this.add(s); return true; }
    return has;
  },
  replace(a, b) {
    a = String(a); b = String(b);
    if (b === '') checkToken(b);
    checkToken(a); checkToken(b);
    const t = tokens(this);
    if (!t.includes(a)) return false;
    setTokens(this, t.map(x => (x === a ? b : x)));
    return true;
  },
  supports(s) {
    const [id, attr] = this[KEY], known = attr === 'sandbox' ? SANDBOX_TOKENS : attr === 'rel' ? LINK_TYPES[N.name(id)] : null;
    if (!known) throw new TypeError("Failed to execute 'supports' on 'DOMTokenList': DOMTokenList has no supported tokens.");
    return known.includes(' ' + String(s).toLowerCase() + ' ');
  },
  toString() { return this.value; },
});
I.arrayMethods(DOMTokenList);

class Attr extends Node {
  constructor() { illegal(); }
}
// An Attr is [owner element or null, name, value while detached, namespace
// while detached].
function attrNode(el, name, value = '', uri = '') {
  const a = Object.create(Attr.prototype);
  a[KEY] = [el, name, value, uri];
  return a;
}
// Namespace natives without the rest of the `xml` chunk.
const xmlN = () => I.X || (I.X = N.xml());
const attrUri = a => { const [el, name, , uri] = a[KEY]; return el ? xmlN().attributeNamespace(el[ID], name) : uri; };
getters(Attr.prototype, {
  name() { return this[KEY][1]; },
  localName() { const n = this[KEY][1]; return attrUri(this) ? n.slice(n.indexOf(':') + 1) : n; },
  nodeName() { return this[KEY][1]; },
  nodeType() { return 2; },
  namespaceURI() { return attrUri(this) || null; },
  prefix() { const n = this[KEY][1], i = n.indexOf(':'); return i > 0 && attrUri(this) ? n.slice(0, i) : null; },
  specified() { return true; },
  ownerElement() { return this[KEY][0]; },
  // (Node's members, for a node outside of the tree.)
  parentNode() { return null; },
  parentElement() { return null; },
  childNodes() { return memo(this, 'cn', () => staticList([])); },
  firstChild() { return null; },
  lastChild() { return null; },
  previousSibling() { return null; },
  nextSibling() { return null; },
  isConnected() { const el = this[KEY][0]; return !!el && el.isConnected; },
  ownerDocument() { const el = this[KEY][0]; return el ? el.ownerDocument : I.document; },
  value: [function () {
    const [el, name, value] = this[KEY];
    return el ? N.getAttr(el[ID], name) ?? '' : value;
  }, function (v) {
    const s = this[KEY];
    if (s[0]) s[0].setAttribute(s[1], v);
    else s[2] = String(v);
  }],
});
Object.defineProperty(Attr.prototype, 'nodeValue', Object.getOwnPropertyDescriptor(Attr.prototype, 'value'));
Object.defineProperty(Attr.prototype, 'textContent', Object.getOwnPropertyDescriptor(Attr.prototype, 'value'));
defineProps(Attr.prototype, {
  hasChildNodes() { return false; },
  getRootNode() { return this; },
  contains(other) { return other === this; },
  isSameNode(other) { return other === this; },
  isEqualNode(other) { return !!other && other.nodeType === 2 && other.localName === this.localName && other.namespaceURI === this.namespaceURI && other.value === this.value; },
  normalize() {},
  cloneNode() { return attrNode(null, this[KEY][1], this.value, attrUri(this)); },
  // (An element's declarations count for its attributes.)
  lookupNamespaceURI(prefix) { const e = this.ownerElement; return e && e.lookupNamespaceURI(prefix); },
  lookupPrefix(ns) { const e = this.ownerElement; return e && e.lookupPrefix(ns); },
  isDefaultNamespace(ns) { return this.lookupNamespaceURI(null) === (ns == null || ns === '' ? null : String(ns)); },
});
class NamedNodeMap {
  constructor() { illegal(); }
}
defineProps(NamedNodeMap.prototype, {
  item(i) { return this[i >>> 0] ?? null; },
  getNamedItem(n) { return this[KEY][0].getAttributeNode(n); },
  getNamedItemNS(ns, n) { return this[KEY][0].getAttributeNodeNS(ns, n); },
  removeNamedItem(n) { const a = this.getNamedItem(n); if (!a) throw domErr('NotFoundError'); I.removeAttr(a.ownerElement[ID], a.name); return a; },
  setNamedItem(a) { return this[KEY][0].setAttributeNode(a); },
  setNamedItemNS(a) { return this[KEY][0].setAttributeNode(a); },
  removeNamedItemNS(ns, n) { const a = this.getNamedItemNS(ns, n); if (!a) throw domErr('NotFoundError'); return a.ownerElement.removeAttributeNode(a); },
});
getters(NamedNodeMap.prototype, { length() { return attrMapNames(this[KEY]).length; } });
NamedNodeMap.prototype[Symbol.iterator] = Array.prototype.values;
// `el.attributes`: one live map per element, as in Chrome (not an Array, no
// own `length`; indices and legacy unenumerable named properties read the
// element's current attributes; Attr nodes keep their identity while the
// attribute exists; indices are read-only).
function attrMapNames(state) {
  const [el, nodes] = state;
  const names = N.attrs(nid(el)).filter((_, i) => i % 2 === 0);
  if (nodes.size > names.length) for (const n of nodes.keys()) if (!names.includes(n)) nodes.delete(n);
  return names;
}
function attrMapNode(state, name) {
  let a = state[1].get(name);
  if (!a) state[1].set(name, (a = attrNode(state[0], name)));
  return a;
}
const attrIndex = p => typeof p === 'string' && /^(0|[1-9]\d*)$/.test(p) ? +p : -1;
const ATTR_MAP_TRAPS = {
  get(t, p, r) {
    const i = attrIndex(p);
    if (i >= 0) { const names = attrMapNames(t[KEY]); return i < names.length ? attrMapNode(t[KEY], names[i]) : undefined; }
    if (typeof p === 'string' && !(p in t)) { const names = attrMapNames(t[KEY]); if (names.includes(p)) return attrMapNode(t[KEY], p); }
    return Reflect.get(t, p, r);
  },
  has(t, p) {
    const i = attrIndex(p);
    if (i >= 0) return i < attrMapNames(t[KEY]).length;
    return Reflect.has(t, p) || (typeof p === 'string' && attrMapNames(t[KEY]).includes(p));
  },
  set(t, p, v, r) { return attrIndex(p) < 0 && Reflect.set(t, p, v, r); },
  ownKeys(t) {
    const names = attrMapNames(t[KEY]), own = Reflect.ownKeys(t);
    return [...names.map((_, i) => String(i)), ...names.filter(n => !own.includes(n)), ...own];
  },
  getOwnPropertyDescriptor(t, p) {
    const i = attrIndex(p), names = typeof p === 'string' ? attrMapNames(t[KEY]) : [];
    if (i >= 0) return i < names.length ? { value: attrMapNode(t[KEY], names[i]), writable: false, enumerable: true, configurable: true } : undefined;
    if (names.includes(p) && !Reflect.getOwnPropertyDescriptor(t, p)) return { value: attrMapNode(t[KEY], p), writable: false, enumerable: false, configurable: true };
    return Reflect.getOwnPropertyDescriptor(t, p);
  },
};

// CSSOM declaration blocks (`el.style`, rule `style`) in the engine's model
// (`N.cssParse`/`cssExpand`/`cssText`/`cssValue`; Chrome's: shorthands
// expanded to longhands with canonical values, folded back into shorthands
// when serialized): arrays of [name, value, important] triples. A value set
// by a shorthand holding var() starts with \x01 and reads as ''; components
// a shorthand left out hold \x02<initial> and read as 'initial'.
const cssTriples = flat => {
  const out = [];
  for (let i = 0; i < flat.length; i += 3) out.push([flat[i], flat[i + 1], flat[i + 2] ? 'important' : '']);
  return out;
};
const cssFlat = list => {
  const out = [];
  for (const d of list) out.push(d[0], d[1], d[2] ? '1' : '');
  return out;
};
const cssShown = v => (v.charCodeAt(0) === 1 ? '' : v.indexOf('\x02') < 0 ? v : v.replace(/\x02[^,]*/g, 'initial'));
// The canonical longhand names a property name stands for (aliases
// resolved, a shorthand's longhands).
const cssNames = new Map();
function cssNamesOf(name) {
  let n = cssNames.get(name);
  if (!n) {
    const pairs = N.cssExpand(name, 'initial', false) || [name, ''];
    n = pairs.filter((_, i) => i % 2 === 0);
    if (cssNames.size > 512) cssNames.clear();
    cssNames.set(name, n);
  }
  return n;
}
// Chrome drops properties it does not know (`foo: 1`, `-moz-…`).
const knownCss = n => n.startsWith('--') || n.startsWith('-webkit-') || CSS_PROPERTIES.includes(' ' + n + ' ');
const cssBlock = {
  // `desc`: an at-rule's descriptor block (`@font-face`), kept as written.
  parse(text, desc) {
    const list = cssTriples(N.cssParse(text, !!desc));
    return desc ? list : list.filter(d => knownCss(d[0]));
  },
  text: list => N.cssText(cssFlat(list)),
  get(list, name) {
    const names = cssNamesOf(name);
    if (names.length > 1) return N.cssValue(cssFlat(list), name)[0];
    const d = list.find(x => x[0] === names[0]);
    return d ? cssShown(d[1]) : '';
  },
  priority(list, name) {
    const names = cssNamesOf(name);
    if (names.length > 1) return N.cssValue(cssFlat(list), name)[1] ? 'important' : '';
    const d = list.find(x => x[0] === names[0]);
    return d && d[2] ? 'important' : '';
  },
  // `setProperty`: false when nothing changed (unknown property, invalid
  // value). Existing longhands are replaced in place, new ones appended.
  set(list, name, value, important, desc) {
    if (!desc && !knownCss(name)) return false;
    const pairs = N.cssExpand(name, value, !!desc);
    if (!pairs) return false;
    for (let i = 0; i < pairs.length; i += 2) {
      const d = [pairs[i], pairs[i + 1], important ? 'important' : ''];
      const j = list.findIndex(x => x[0] === d[0]);
      if (j >= 0) list[j] = d; else list.push(d);
    }
    return true;
  },
  // `removeProperty`: [old value, whether anything was removed]. Chrome
  // returns '' for a shorthand.
  remove(list, name) {
    const names = cssNamesOf(name);
    const old = names.length > 1 ? '' : cssBlock.get(list, name);
    let changed = false;
    for (const n of names) {
      const j = list.findIndex(x => x[0] === n);
      if (j >= 0) { list.splice(j, 1); changed = true; }
    }
    return [old, changed];
  },
};
const cssName = n => { n = String(n); return n.startsWith('--') ? n : n.toLowerCase(); };
// The last parsed style attribute: React/Instagram set one property after
// another (hundreds of custom properties on one element), so each write
// must not re-parse the whole attribute. Callers that change the shared
// list write it right away (`declOps.write` makes it the memo's).
let declMemo = { text: null, list: null };
function inlineDecls(text) {
  if (declMemo.text !== text) declMemo = { text, list: cssBlock.parse(text) };
  return declMemo.list;
}
// A value's unclosed strings, `(` and `[` close at its end (CSS syntax
// EOF rules): `style.width = 'calc(100% - 1px'` stores `calc(100% - 1px)`
// instead of swallowing the declarations after it in the attribute.
function closeCss(v) {
  let quote = '', stack = '';
  for (let i = 0; i < v.length; i++) {
    const c = v[i];
    if (c === '\\') i++;
    else if (quote) { if (c === quote) quote = ''; }
    else if (c === '"' || c === "'") quote = c;
    else if (c === '(') stack += ')';
    else if (c === '[') stack += ']';
    else if ((c === ')' || c === ']') && stack.endsWith(c)) stack = stack.slice(0, -1);
  }
  if (!quote && !stack) return v;
  return v + quote + [...stack].reverse().join('');
}
const kebabs = new Map();
const kebab = s => {
  let name = kebabs.get(s);
  if (name === undefined) {
    name = s.startsWith('--') ? s : s === 'cssFloat' ? 'float' : s.replace(/^(webkit|moz|ms)(?=[A-Z])/, '-$1').replace(/[A-Z]/g, c => '-' + c.toLowerCase());
    if (kebabs.size < 1000) kebabs.set(s, name);
  }
  return name;
};
const camel = s => s.replace(/^-(webkit|moz|ms)-/, '$1-').replace(/-([a-z])/g, (_, c) => c.toUpperCase());
class CSSStyleDeclaration {
  constructor() { illegal(); }
}
const declOps = {
  list(t) { const k = t[KEY]; return k.onChange ? (k.decls ??= cssBlock.parse(k.text, k.desc)) : k.computed ? N.csAll(k.id, k.pseudo) : inlineDecls(N.inlineStyle(k.id) || ''); },
  write(t, list) {
    const k = t[KEY];
    if (k.computed) throw domErr('NoModificationAllowedError', 'computed style is read-only');
    if (k.onChange) { k.decls = list; k.onChange(); return; }
    const text = cssBlock.text(list);
    declMemo = { text, list };
    setAttr(k.id, 'style', text, true);
  },
  get(t, name) {
    const k = t[KEY];
    if (k.computed) { if (I.flushSheets) I.flushSheets(); return N.cs(k.id, k.pseudo, name); }
    return cssBlock.get(declOps.list(t), name);
  },
};
getters(CSSStyleDeclaration.prototype, {
  cssText: [function () { return this[KEY].computed ? '' : cssBlock.text(declOps.list(this)); }, function (v) { declOps.write(this, cssBlock.parse(v == null ? '' : String(v), this[KEY].desc)); }],
  length() { return declOps.list(this).length; },
  parentRule() { return null; },
  cssFloat: [function () { return declOps.get(this, 'float'); }, function (v) { this.setProperty('float', v); }],
});
defineProps(CSSStyleDeclaration.prototype, {
  getPropertyValue(name) { return declOps.get(this, cssName(name)); },
  getPropertyPriority(name) { return this[KEY].computed ? '' : cssBlock.priority(declOps.list(this), cssName(name)); },
  setProperty(name, value, priority) {
    name = cssName(name);
    const list = declOps.list(this);
    value = value == null ? '' : String(value).trim();
    if (value === '') { if (cssBlock.remove(list, name)[1]) declOps.write(this, list); return; }
    priority = String(priority ?? '').toLowerCase();
    if (priority !== '' && priority !== 'important') return;
    value = closeCss(value);
    // `;` inside strings and `url()` is data (`url(data:image/png;base64,…)`);
    // custom properties may hold `{}` blocks.
    const bare = value.replace(/(["'])(?:\\.|(?!\1).)*\1/g, '').replace(/url\((?:[^)\\]|\\.)*\)/gi, '');
    if ((name.startsWith('--') ? /;/ : /[;{}]/).test(bare)) return;
    if (cssBlock.set(list, name, value, priority === 'important', this[KEY].desc)) declOps.write(this, list);
  },
  removeProperty(name) {
    const list = declOps.list(this);
    const [old, changed] = cssBlock.remove(list, cssName(name));
    if (changed) declOps.write(this, list);
    return old;
  },
  item(i) { const d = declOps.list(this)[i]; return d ? d[0] : ''; },
});
CSSStyleDeclaration.prototype[Symbol.iterator] = Array.prototype.values;
// The properties `name in el.style` reports (Chrome's unprefixed list):
// libraries probe support this way (gsap's CSSPlugin skips a property
// that is not `in` the style; jQuery then tries vendor-prefixed names).
const CSS_PROPERTIES = ' ' +
  'accent-color additive-symbols align-content align-items align-self alignment-baseline all anchor-name anchor-scope animation animation-composition ' +
  'animation-delay animation-direction animation-duration animation-fill-mode animation-iteration-count animation-name animation-play-state ' +
  'animation-range animation-range-end animation-range-start animation-timeline animation-timing-function animation-trigger app-region appearance ' +
  'ascent-override aspect-ratio backdrop-filter backface-visibility background background-attachment background-blend-mode background-clip ' +
  'background-color background-image background-origin background-position background-position-x background-position-y background-repeat ' +
  'background-size base-palette baseline-shift baseline-source block-size border border-block border-block-color border-block-end ' +
  'border-block-end-color border-block-end-style border-block-end-width border-block-start border-block-start-color border-block-start-style ' +
  'border-block-start-width border-block-style border-block-width border-bottom border-bottom-color border-bottom-left-radius ' +
  'border-bottom-right-radius border-bottom-style border-bottom-width border-collapse border-color border-end-end-radius border-end-start-radius ' +
  'border-image border-image-outset border-image-repeat border-image-slice border-image-source border-image-width border-inline border-inline-color ' +
  'border-inline-end border-inline-end-color border-inline-end-style border-inline-end-width border-inline-start border-inline-start-color ' +
  'border-inline-start-style border-inline-start-width border-inline-style border-inline-width border-left border-left-color border-left-style ' +
  'border-left-width border-radius border-right border-right-color border-right-style border-right-width border-shape border-spacing ' +
  'border-start-end-radius border-start-start-radius border-style border-top border-top-color border-top-left-radius border-top-right-radius ' +
  'border-top-style border-top-width border-width bottom box-decoration-break box-shadow box-sizing break-after break-before break-inside ' +
  'buffered-rendering caption-side caret-animation caret-color caret-shape clear clip clip-path clip-rule color color-interpolation ' +
  'color-interpolation-filters color-rendering color-scheme column-count column-fill column-gap column-height column-rule column-rule-break ' +
  'column-rule-color column-rule-inset column-rule-inset-cap column-rule-inset-cap-end column-rule-inset-cap-start column-rule-inset-end ' +
  'column-rule-inset-junction column-rule-inset-junction-end column-rule-inset-junction-start column-rule-inset-start column-rule-style ' +
  'column-rule-visibility-items column-rule-width column-span column-width column-wrap columns contain contain-intrinsic-block-size ' +
  'contain-intrinsic-height contain-intrinsic-inline-size contain-intrinsic-size contain-intrinsic-width container container-name container-type ' +
  'content content-visibility corner-block-end-shape corner-block-start-shape corner-bottom-left-shape corner-bottom-right-shape corner-bottom-shape ' +
  'corner-end-end-shape corner-end-start-shape corner-inline-end-shape corner-inline-start-shape corner-left-shape corner-right-shape corner-shape ' +
  'corner-start-end-shape corner-start-start-shape corner-top-left-shape corner-top-right-shape corner-top-shape counter-increment counter-reset ' +
  'counter-set cursor cx cy d descent-override direction display dominant-baseline dynamic-range-limit empty-cells fallback field-sizing fill ' +
  'fill-opacity fill-rule filter flex flex-basis flex-direction flex-flow flex-grow flex-line-count flex-shrink flex-wrap float flood-color ' +
  'flood-opacity font font-display font-family font-feature-settings font-kerning font-language-override font-optical-sizing font-palette font-size ' +
  'font-size-adjust font-stretch font-style font-synthesis font-synthesis-small-caps font-synthesis-style font-synthesis-weight font-variant ' +
  'font-variant-alternates font-variant-caps font-variant-east-asian font-variant-emoji font-variant-ligatures font-variant-numeric ' +
  'font-variant-position font-variation-settings font-weight forced-color-adjust frame-sizing gap grid grid-area grid-auto-columns grid-auto-flow ' +
  'grid-auto-rows grid-column grid-column-end grid-column-gap grid-column-start grid-gap grid-row grid-row-end grid-row-gap grid-row-start ' +
  'grid-template grid-template-areas grid-template-columns grid-template-rows height hyphenate-character hyphenate-limit-chars hyphens ' +
  'image-orientation image-rendering inherits initial-letter initial-value inline-size inset inset-block inset-block-end inset-block-start ' +
  'inset-inline inset-inline-end inset-inline-start interactivity interest-delay interest-delay-end interest-delay-start interpolate-size isolation ' +
  'justify-content justify-items justify-self left letter-spacing lighting-color line-break line-gap-override line-height list-style list-style-image ' +
  'list-style-position list-style-type margin margin-block margin-block-end margin-block-start margin-bottom margin-inline margin-inline-end ' +
  'margin-inline-start margin-left margin-right margin-top margin-trim marker marker-end marker-mid marker-start mask mask-clip mask-composite ' +
  'mask-image mask-mode mask-origin mask-position mask-repeat mask-size mask-type math-depth math-shift math-style max-block-size max-height ' +
  'max-inline-size max-width min-block-size min-height min-inline-size min-width mix-blend-mode navigation negative object-fit object-position ' +
  'object-view-box offset offset-anchor offset-distance offset-path offset-position offset-rotate opacity order orphans outline outline-color ' +
  'outline-offset outline-style outline-width overflow overflow-anchor overflow-block overflow-clip-margin overflow-inline overflow-wrap overflow-x ' +
  'overflow-y overlay override-colors overscroll-behavior overscroll-behavior-block overscroll-behavior-inline overscroll-behavior-x ' +
  'overscroll-behavior-y pad padding padding-block padding-block-end padding-block-start padding-bottom padding-inline padding-inline-end ' +
  'padding-inline-start padding-left padding-right padding-top page page-break-after page-break-before page-break-inside page-margin-safety ' +
  'page-orientation paint-order perspective perspective-origin place-content place-items place-self pointer-events position position-anchor ' +
  'position-area position-try position-try-fallbacks position-try-order position-visibility prefix print-color-adjust quotes r range reading-flow ' +
  'reading-order resize result right rotate row-gap row-rule row-rule-break row-rule-color row-rule-inset row-rule-inset-cap row-rule-inset-cap-end ' +
  'row-rule-inset-cap-start row-rule-inset-end row-rule-inset-junction row-rule-inset-junction-end row-rule-inset-junction-start row-rule-inset-start ' +
  'row-rule-style row-rule-visibility-items row-rule-width ruby-align ruby-overhang ruby-position rule rule-break rule-color rule-inset rule-inset-cap ' +
  'rule-inset-end rule-inset-junction rule-inset-start rule-overlap rule-style rule-visibility-items rule-width rx ry scale scroll-axis-lock ' +
  'scroll-behavior scroll-initial-target scroll-margin scroll-margin-block scroll-margin-block-end scroll-margin-block-start scroll-margin-bottom ' +
  'scroll-margin-inline scroll-margin-inline-end scroll-margin-inline-start scroll-margin-left scroll-margin-right scroll-margin-top ' +
  'scroll-marker-group scroll-padding scroll-padding-block scroll-padding-block-end scroll-padding-block-start scroll-padding-bottom ' +
  'scroll-padding-inline scroll-padding-inline-end scroll-padding-inline-start scroll-padding-left scroll-padding-right scroll-padding-top ' +
  'scroll-snap-align scroll-snap-stop scroll-snap-type scroll-target-group scroll-timeline scroll-timeline-axis scroll-timeline-name scrollbar-color ' +
  'scrollbar-gutter scrollbar-width shape-image-threshold shape-margin shape-outside shape-rendering size size-adjust speak speak-as src stop-color ' +
  'stop-opacity stroke stroke-dasharray stroke-dashoffset stroke-linecap stroke-linejoin stroke-miterlimit stroke-opacity stroke-width suffix symbols ' +
  'syntax system tab-size table-layout text-align text-align-last text-anchor text-autospace text-box text-box-edge text-box-trim text-combine-upright ' +
  'text-decoration text-decoration-color text-decoration-inset text-decoration-line text-decoration-skip-ink text-decoration-style ' +
  'text-decoration-thickness text-emphasis text-emphasis-color text-emphasis-position text-emphasis-style text-fit text-indent text-justify ' +
  'text-orientation text-overflow text-rendering text-shadow text-size-adjust text-spacing-trim text-transform text-underline-offset ' +
  'text-underline-position text-wrap text-wrap-mode text-wrap-style timeline-scope timeline-trigger timeline-trigger-activation-range ' +
  'timeline-trigger-activation-range-end timeline-trigger-activation-range-start timeline-trigger-active-range timeline-trigger-active-range-end ' +
  'timeline-trigger-active-range-start timeline-trigger-name timeline-trigger-source top touch-action transform transform-box transform-origin ' +
  'transform-style transition transition-behavior transition-delay transition-duration transition-property transition-timing-function translate ' +
  'trigger-scope types unicode-bidi unicode-range user-select vector-effect vertical-align view-timeline view-timeline-axis view-timeline-inset ' +
  'view-timeline-name view-transition-class view-transition-group view-transition-name view-transition-scope visibility white-space ' +
  'white-space-collapse widows width will-change window-drag word-break word-spacing word-wrap writing-mode x y z-index zoom ';
// Those with a `-webkit-` prefix.
const WEBKIT_PROPERTIES = ' ' +
  'align-content align-items align-self animation animation-delay animation-direction animation-duration animation-fill-mode ' +
  'animation-iteration-count animation-name animation-play-state animation-timing-function app-region appearance backface-visibility ' +
  'background-clip background-origin background-size border-after border-after-color border-after-style border-after-width border-before ' +
  'border-before-color border-before-style border-before-width border-bottom-left-radius border-bottom-right-radius border-end border-end-color ' +
  'border-end-style border-end-width border-horizontal-spacing border-image border-radius border-start border-start-color border-start-style ' +
  'border-start-width border-top-left-radius border-top-right-radius border-vertical-spacing box-align box-decoration-break box-direction ' +
  'box-flex box-ordinal-group box-orient box-pack box-reflect box-shadow box-sizing clip-path column-break-after column-break-before ' +
  'column-break-inside column-count column-gap column-rule column-rule-color column-rule-style column-rule-width column-span column-width ' +
  'columns filter flex flex-basis flex-direction flex-flow flex-grow flex-shrink flex-wrap font-feature-settings font-smoothing ' +
  'hyphenate-character justify-content line-break line-clamp locale logical-height logical-width margin-after margin-before margin-end ' +
  'margin-start mask mask-box-image mask-box-image-outset mask-box-image-repeat mask-box-image-slice mask-box-image-source mask-box-image-width ' +
  'mask-clip mask-composite mask-image mask-origin mask-position mask-position-x mask-position-y mask-repeat mask-size max-logical-height ' +
  'max-logical-width min-logical-height min-logical-width opacity order padding-after padding-before padding-end padding-start perspective ' +
  'perspective-origin perspective-origin-x perspective-origin-y print-color-adjust rtl-ordering ruby-position shape-image-threshold ' +
  'shape-margin shape-outside tap-highlight-color text-combine text-decorations-in-effect text-emphasis text-emphasis-color ' +
  'text-emphasis-position text-emphasis-style text-fill-color text-orientation text-security text-size-adjust text-stroke text-stroke-color ' +
  'text-stroke-width transform transform-origin transform-origin-x transform-origin-y transform-origin-z transform-style transition ' +
  'transition-delay transition-duration transition-property transition-timing-function user-drag user-modify user-select writing-mode ';
const isProperty = name => name.startsWith('-webkit-') ? WEBKIT_PROPERTIES.includes(` ${name.slice(8)} `) : CSS_PROPERTIES.includes(` ${name} `);
// The properties are members of every declaration block of an element, by
// their IDL names in order.
let styleNames = null;
const styleKeys = () => styleNames || (styleNames = (CSS_PROPERTIES.trim() + ' ' + WEBKIT_PROPERTIES.trim().replace(/\S+/g, '-webkit-$&')).split(' ').filter(n => n !== 'float').map(n => camel(n).replace(/^Webkit/, 'webkit')).sort());
const styleHandler = {
  ownKeys(t) { return Array.from({ length: t.length }, (_, i) => String(i)).concat(styleKeys(), Reflect.ownKeys(t)); },
  getOwnPropertyDescriptor(t, k) {
    const own = Reflect.getOwnPropertyDescriptor(t, k);
    if (own || typeof k !== 'string') return own;
    const i = toIndex(k);
    if (i >= 0) return i < t.length ? { value: t.item(i), writable: false, enumerable: true, configurable: true } : undefined;
    return !(k in t) && this.has(t, k) ? { value: declOps.get(t, kebab(k)), writable: true, enumerable: true, configurable: true } : undefined;
  },
  get(t, k, r) {
    if (typeof k !== 'string' || k in t) return Reflect.get(t, k, r);
    // (Names start with no digit.)
    const i = k.charCodeAt(0) < 58 ? toIndex(k) : -1;
    if (i >= 0) return t.item(i) || undefined;
    // (What is no property is not there: `style.MozTransform`.)
    const name = kebab(k), value = name.startsWith('--') ? undefined : declOps.get(t, name);
    return value || (isProperty(name) ? value : undefined);
  },
  set(t, k, v) {
    if (typeof k !== 'string' || k in t) return Reflect.set(t, k, v);
    const name = kebab(k);
    // Not a CSS property (`style.foo = 1`): a plain expando, as in Chrome.
    if (!isProperty(name)) return Reflect.set(t, k, v);
    t.setProperty(name, v);
    return true;
  },
  has(t, k) {
    if (k in t) return true;
    const i = toIndex(k);
    if (i >= 0) return i < t.length;
    if (typeof k !== 'string' || k.startsWith('--') || /[^a-zA-Z-]/.test(k)) return false;
    const name = kebab(k);
    return isProperty(name) || declOps.get(t, name) !== '';
  },
};
I.styleBlock = state => {
  const t = Object.create(CSSStyleDeclaration.prototype);
  t[KEY] = state;
  return new Proxy(t, styleHandler);
};
const styleDecl = (id, computed, pseudo) => I.styleBlock({ id, computed, pseudo });

// dataset: data-* attributes, camelCased.
class DOMStringMap {
  constructor() { illegal(); }
}
function dataset(el) {
  const id = el[ID];
  const t = Object.create(DOMStringMap.prototype);
  const attrOf = k => 'data-' + k.replace(/[A-Z]/g, c => '-' + c.toLowerCase());
  return new Proxy(t, {
    get(o, k) { if (typeof k !== 'string') return o[k]; return N.getAttr(id, attrOf(k)) ?? o[k]; },
    set(o, k, v) { if (typeof k !== 'string') return false; if (/-[a-z]/.test(k)) throw domErr('SyntaxError'); setAttr(id, attrOf(k), v); return true; },
    deleteProperty(o, k) { if (typeof k === 'string') removeAttr(id, attrOf(k)); return true; },
    has(o, k) { return k in o || typeof k === 'string' && N.getAttr(id, attrOf(k)) !== null; },
    ownKeys() { return N.attrs(id).filter((_, i) => i % 2 === 0).filter(n => n.startsWith('data-')).map(n => n.slice(5).replace(/-([a-z])/g, (_, c) => c.toUpperCase())); },
    getOwnPropertyDescriptor(o, k) { const v = typeof k === 'string' ? N.getAttr(id, attrOf(k)) : null; return v === null ? undefined : { value: v, writable: true, enumerable: true, configurable: true }; },
  });
}

//# part geometry
class DOMRectReadOnly {
  constructor(x = 0, y = 0, width = 0, height = 0) { this[KEY] = [+x, +y, +width, +height]; }
  static fromRect(r) { r = r || {}; return new DOMRectReadOnly(r.x, r.y, r.width, r.height); }
  toJSON() { const { x, y, width, height, top, right, bottom, left } = this; return { x, y, width, height, top, right, bottom, left }; }
}
getters(DOMRectReadOnly.prototype, {
  x() { return this[KEY][0]; },
  y() { return this[KEY][1]; },
  width() { return this[KEY][2]; },
  height() { return this[KEY][3]; },
  top() { return Math.min(this[KEY][1], this[KEY][1] + this[KEY][3]); },
  bottom() { return Math.max(this[KEY][1], this[KEY][1] + this[KEY][3]); },
  left() { return Math.min(this[KEY][0], this[KEY][0] + this[KEY][2]); },
  right() { return Math.max(this[KEY][0], this[KEY][0] + this[KEY][2]); },
});
class DOMRect extends DOMRectReadOnly { static fromRect(r = {}) { return new DOMRect(r.x, r.y, r.width, r.height); } }
for (const [i, k] of ['x', 'y', 'width', 'height'].entries()) {
  Object.defineProperty(DOMRect.prototype, k, { get() { return this[KEY][i]; }, set(v) { this[KEY][i] = +v; }, configurable: true, enumerable: true });
}
class DOMPointReadOnly {
  constructor(x = 0, y = 0, z = 0, w = 1) { this[KEY] = [+x, +y, +z, +w]; }
  static fromPoint(p) { p = p || {}; return new DOMPointReadOnly(p.x, p.y, p.z, p.w); }
  matrixTransform(m) {
    const M = matrixInit(m, "Failed to execute 'matrixTransform' on 'DOMPointReadOnly': "), [x, y, z, w] = this[KEY];
    return new DOMPoint(
      M[0] * x + M[4] * y + M[8] * z + M[12] * w, M[1] * x + M[5] * y + M[9] * z + M[13] * w,
      M[2] * x + M[6] * y + M[10] * z + M[14] * w, M[3] * x + M[7] * y + M[11] * z + M[15] * w);
  }
  toJSON() { const { x, y, z, w } = this; return { x, y, z, w }; }
}
class DOMPoint extends DOMPointReadOnly { static fromPoint(p = {}) { p = p || {}; return new DOMPoint(p.x, p.y, p.z, p.w); } }
for (const [i, k] of ['x', 'y', 'z', 'w'].entries()) {
  Object.defineProperty(DOMPointReadOnly.prototype, k, { get() { return this[KEY][i]; }, configurable: true, enumerable: true });
  Object.defineProperty(DOMPoint.prototype, k, { get() { return this[KEY][i]; }, set(v) { this[KEY][i] = +v; }, configurable: true, enumerable: true });
}
class DOMQuad {
  constructor(p1, p2, p3, p4) { this[KEY] = [p1, p2, p3, p4].map(p => DOMPoint.fromPoint(p)); }
  static fromRect(r) { r = r || {}; const x = +r.x || 0, y = +r.y || 0, w = +r.width || 0, h = +r.height || 0; return new DOMQuad({ x, y }, { x: x + w, y }, { x: x + w, y: y + h }, { x, y: y + h }); }
  static fromQuad(q) { q = q || {}; return new DOMQuad(q.p1, q.p2, q.p3, q.p4); }
  get p1() { return this[KEY][0]; }
  get p2() { return this[KEY][1]; }
  get p3() { return this[KEY][2]; }
  get p4() { return this[KEY][3]; }
  getBounds() {
    const xs = this[KEY].map(p => p.x), ys = this[KEY].map(p => p.y);
    const x = Math.min(...xs), y = Math.min(...ys);
    return new DOMRect(x, y, Math.max(...xs) - x, Math.max(...ys) - y);
  }
  toJSON() { return { p1: this.p1, p2: this.p2, p3: this.p3, p4: this.p4 }; }
}
// DOMMatrix (column-major m11…m44 and `flat`: it is 2D). Animation libraries
// construct one from a computed transform and decompose it.
const M44 = ['m11', 'm12', 'm13', 'm14', 'm21', 'm22', 'm23', 'm24', 'm31', 'm32', 'm33', 'm34', 'm41', 'm42', 'm43', 'm44'];
const M2D = { a: 0, b: 1, c: 4, d: 5, e: 12, f: 13 };
const mat = (values, flat) => Object.assign(values, { flat });
const flatMat = (a, b, c, d, e, f) => mat([a, b, 0, 0, c, d, 0, 0, 0, 0, 1, 0, e, f, 0, 1], true);
const mul = (a, b) => {
  const r = new Array(16);
  for (let c = 0; c < 4; c++) for (let row = 0; row < 4; row++) {
    r[c * 4 + row] = a[row] * b[c * 4] + a[4 + row] * b[c * 4 + 1] + a[8 + row] * b[c * 4 + 2] + a[12 + row] * b[c * 4 + 3];
  }
  return mat(r, a.flat && b.flat);
};
// (Exact at right angles.)
const sinCos = deg => (deg % 90 ? [Math.sin(deg * Math.PI / 180), Math.cos(deg * Math.PI / 180)] : [[0, 1], [1, 0], [0, -1], [-1, 0]][((deg / 90) % 4 + 4) % 4]);
const number = (v, other) => (v === undefined ? other : Number(v));
const tangent = deg => { const [s, c] = sinCos(deg); return s / c; };
const spin = (x, y, z, deg) => {
  const length = Math.hypot(x, y, z), [s, c] = sinCos(deg), t = 1 - c;
  if (!length) return flatMat(1, 0, 0, 1, 0, 0);
  x /= length; y /= length; z /= length;
  return mat([t * x * x + c, t * x * y + s * z, t * x * z - s * y, 0, t * x * y - s * z, t * y * y + c, t * y * z + s * x, 0,
    t * x * z + s * y, t * y * z - s * x, t * z * z + c, 0, 0, 0, 0, 1], !x && !y);
};
const moved = (x, y, z) => mat([1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, x, y, z, 1], !z);
const around = (m, x, y, z) => (x || y || z ? mul(mul(moved(x, y, z), m), moved(-x, -y, -z)) : m);
// The matrices to multiply with, by method.
const MATRIX_OPS = {
  translate: (x, y, z) => moved(number(x, 0), number(y, 0), number(z, 0)),
  scale(x, y, z, ox, oy, oz) {
    x = number(x, 1); y = number(y, x); z = number(z, 1);
    return around(mat([x, 0, 0, 0, 0, y, 0, 0, 0, 0, z, 0, 0, 0, 0, 1], z === 1), number(ox, 0), number(oy, 0), number(oz, 0));
  },
  scale3d(s, ox, oy, oz) { s = number(s, 1); return around(mat([s, 0, 0, 0, 0, s, 0, 0, 0, 0, s, 0, 0, 0, 0, 1], s === 1), number(ox, 0), number(oy, 0), number(oz, 0)); },
  rotate(x, y, z) {
    x = number(x, 0);
    if (y === undefined && z === undefined) return spin(0, 0, 1, x);
    y = number(y, 0);
    const about = mul(spin(0, 0, 1, number(z, 0)), y ? spin(0, 1, 0, y) : flatMat(1, 0, 0, 1, 0, 0));
    return x ? mul(about, spin(1, 0, 0, x)) : about;
  },
  rotateFromVector: (x, y) => spin(0, 0, 1, Math.atan2(number(y, 0), number(x, 0)) * 180 / Math.PI),
  rotateAxisAngle: (x, y, z, deg) => spin(number(x, 0), number(y, 0), number(z, 0), number(deg, 0)),
  skewX: deg => flatMat(1, 0, tangent(number(deg, 0)), 1, 0, 0),
  skewY: deg => flatMat(1, tangent(number(deg, 0)), 0, 1, 0, 0),
  multiply: other => matrixInit(other, "Failed to execute 'multiply' on 'DOMMatrix': "),
};
// The inverse; all NaN without one.
const inverted = m => {
  if (m.flat) {
    const a = m[0], b = m[1], c = m[4], d = m[5], e = m[12], f = m[13], det = a * d - b * c;
    if (!det || !Number.isFinite(det)) return mat(new Array(16).fill(NaN), false);
    return flatMat(d / det, -b / det, -c / det, a / det, (c * f - d * e) / det, (b * e - a * f) / det);
  }
  // Gauss–Jordan on [m | 1], a row per column of `m`.
  const r = [0, 1, 2, 3].map(i => [0, 1, 2, 3].map(j => m[j * 4 + i]).concat([0, 1, 2, 3].map(j => +(i === j))));
  for (let i = 0; i < 4; i++) {
    let p = i;
    for (let k = i + 1; k < 4; k++) if (Math.abs(r[k][i]) > Math.abs(r[p][i])) p = k;
    if (!r[p][i]) return mat(new Array(16).fill(NaN), false);
    [r[i], r[p]] = [r[p], r[i]];
    const by = r[i][i];
    r[i] = r[i].map(v => v / by);
    for (let k = 0; k < 4; k++) if (k !== i && r[k][i]) { const f = r[k][i]; r[k] = r[k].map((v, j) => v - f * r[i][j]); }
  }
  const out = [];
  for (let j = 0; j < 4; j++) for (let i = 0; i < 4; i++) out.push(r[i][4 + j]);
  return mat(out, false);
};
// A transform list with absolute lengths.
const LENGTHS = { px: 1, in: 96, cm: 96 / 2.54, mm: 96 / 25.4, q: 96 / 101.6, pt: 4 / 3, pc: 16 }, ANGLES = { deg: 1, grad: 0.9, rad: 180 / Math.PI, turn: 360 };
const TRANSFORM_LIST = {
  translate: ['L', 1, 2, a => MATRIX_OPS.translate(...a)], translatex: ['L', 1, 1, a => MATRIX_OPS.translate(a[0])], translatey: ['L', 1, 1, a => MATRIX_OPS.translate(0, a[0])],
  translatez: ['L', 1, 1, a => mat(MATRIX_OPS.translate(0, 0, a[0]), false)], translate3d: ['L', 3, 3, a => mat(MATRIX_OPS.translate(...a), false)],
  scale: ['N', 1, 2, a => MATRIX_OPS.scale(...a)], scalex: ['N', 1, 1, a => MATRIX_OPS.scale(a[0], 1)], scaley: ['N', 1, 1, a => MATRIX_OPS.scale(1, a[0])],
  scalez: ['N', 1, 1, a => mat(MATRIX_OPS.scale(1, 1, a[0]), false)], scale3d: ['N', 3, 3, a => mat(MATRIX_OPS.scale(...a), false)],
  rotate: ['A', 1, 1, a => spin(0, 0, 1, a[0])], rotatez: ['A', 1, 1, a => spin(0, 0, 1, a[0])], rotatex: ['A', 1, 1, a => spin(1, 0, 0, a[0])], rotatey: ['A', 1, 1, a => spin(0, 1, 0, a[0])],
  rotate3d: ['NNNA', 4, 4, a => mat(spin(...a), false)],
  skew: ['A', 1, 2, a => flatMat(1, tangent(a[1] || 0), tangent(a[0]), 1, 0, 0)], skewx: ['A', 1, 1, a => MATRIX_OPS.skewX(a[0])], skewy: ['A', 1, 1, a => MATRIX_OPS.skewY(a[0])],
  perspective: ['L', 1, 1, a => mat([1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, -1 / Math.max(1, a[0]), 0, 0, 0, 1], false)],
  matrix: ['N', 6, 6, a => flatMat(...a)], matrix3d: ['N', 16, 16, a => mat(a, false)],
};
function parseTransform(text, on) {
  const s = text.trim(), fail = () => { throw domErr('SyntaxError', `${on}Failed to parse '${text}'.`); };
  let m = flatMat(1, 0, 0, 1, 0, 0);
  if (s === '' || s.toLowerCase() === 'none') return m;
  let rest = s;
  while (rest) {
    const head = /^([a-z0-9]+)\(((?:[^()]|\([^()]*\))*)\)\s*/i.exec(rest), f = head && TRANSFORM_LIST[head[1].toLowerCase()];
    if (!f) fail();
    const args = head[2].split(',').map((arg, i) => {
      arg = arg.trim().toLowerCase();
      const kind = f[0][i] || f[0][0], units = kind === 'L' ? LENGTHS : ANGLES;
      if (arg.startsWith('calc(')) {
        I.loadChunk('typed');
        try { return I.ours.CSSNumericValue.parse(arg).to(kind === 'L' ? 'px' : kind === 'A' ? 'deg' : 'number').value; } catch (_) { fail(); }
      }
      const v = /^([-+]?(?:\d+(?:\.\d*)?|\.\d+)(?:e[-+]?\d+)?)(%|[a-z]*)$/.exec(arg);
      if (!v) fail();
      const n = +v[1], unit = v[2];
      if (kind === 'N') { if (unit !== '' && unit !== '%') fail(); return unit ? n / 100 : n; }
      if (unit in units) return n * units[unit];
      if (unit === '' && n === 0) return 0;
      if (kind === 'L' && unit !== '' && !(unit in ANGLES)) throw domErr('SyntaxError', `${on}Values must be resolvable at parse time`);
      return fail();
    });
    if (args.length < f[1] || args.length > f[2]) fail();
    m = mul(m, f[3](args));
    rest = rest.slice(head[0].length);
  }
  return m;
}
const matrixValues = (v, on) => {
  v = Array.from(v, Number);
  if (v.length === 6) return flatMat(...v);
  if (v.length === 16) return mat(v, false);
  throw new TypeError(`${on}The sequence must contain 6 elements for a 2D matrix or 16 elements for a 3D matrix.`);
};
// A `DOMMatrixInit` dictionary.
function matrixInit(o, on) {
  if (o == null) return flatMat(1, 0, 0, 1, 0, 0);
  if (typeof o !== 'object') throw new TypeError(`${on}The provided value is not of type 'DOMMatrixInit'.`);
  if (KEY in o && o[KEY] && 'flat' in o[KEY]) return mat(o[KEY].slice(), o[KEY].flat);
  const out = flatMat(1, 0, 0, 1, 0, 0), same = (x, y) => Object.is(x, y) || x === y;
  for (const [i, k] of M44.entries()) if (o[k] !== undefined) out[i] = Number(o[k]);
  for (const [k, i] of Object.entries(M2D)) {
    if (o[k] === undefined) continue;
    if (o[M44[i]] !== undefined && !same(Number(o[k]), out[i])) throw new TypeError(`${on}Property mismatch on matrix initialization.`);
    out[i] = Number(o[k]);
  }
  const deep = [2, 3, 6, 7, 8, 9, 11, 14].some(i => out[i]) || out[10] !== 1 || out[15] !== 1;
  if (o.is2D && deep) throw new TypeError(`${on}The is2D member is set to true but the input matrix is a 3d matrix.`);
  out.flat = o.is2D === undefined ? !deep : !!o.is2D;
  return out;
}
const matrixOf = (C, m) => { const o = Object.create(C.prototype); o[KEY] = m; return o; };
class DOMMatrixReadOnly {
  constructor(init) {
    const on = `Failed to construct '${new.target === DOMMatrixReadOnly ? 'DOMMatrixReadOnly' : 'DOMMatrix'}': `;
    this[KEY] = init === undefined ? flatMat(1, 0, 0, 1, 0, 0) : init !== null && typeof init === 'object' && typeof init[Symbol.iterator] === 'function' ? matrixValues(init, on)
      : init !== null && typeof init === 'object' && KEY in init ? matrixInit(init, on) : parseTransform(String(init), on);
  }
  static fromMatrix(m) { return matrixOf(DOMMatrixReadOnly, matrixInit(m, "Failed to execute 'fromMatrix' on 'DOMMatrixReadOnly': ")); }
  static fromFloat32Array(a) { return matrixOf(DOMMatrixReadOnly, matrixValues(a, "Failed to execute 'fromFloat32Array' on 'DOMMatrixReadOnly': ")); }
  static fromFloat64Array(a) { return matrixOf(DOMMatrixReadOnly, matrixValues(a, "Failed to execute 'fromFloat64Array' on 'DOMMatrixReadOnly': ")); }
  toString() {
    const m = this[KEY];
    if (!m.every(Number.isFinite)) throw domErr('InvalidStateError', "Failed to execute 'toString' on 'DOMMatrixReadOnly': DOMMatrix cannot be serialized with NaN or Infinity values.");
    return m.flat ? `matrix(${Object.values(M2D).map(i => String(m[i])).join(', ')})` : `matrix3d(${m.map(String).join(', ')})`;
  }
  toFloat32Array() { return new Float32Array(this[KEY]); }
  toFloat64Array() { return new Float64Array(this[KEY]); }
  toJSON() { const o = {}; for (const k of [...Object.keys(M2D), ...M44, 'is2D', 'isIdentity']) o[k] = this[k]; return o; }
  transformPoint(p) {
    const m = this[KEY], x = number(p && p.x, 0), y = number(p && p.y, 0), z = number(p && p.z, 0), w = number(p && p.w, 1);
    return new DOMPoint(m[0] * x + m[4] * y + m[8] * z + m[12] * w, m[1] * x + m[5] * y + m[9] * z + m[13] * w, m[2] * x + m[6] * y + m[10] * z + m[14] * w, m[3] * x + m[7] * y + m[11] * z + m[15] * w);
  }
  scaleNonUniform(x, y) { return matrixOf(DOMMatrix, mul(this[KEY], MATRIX_OPS.scale(number(x, 1), number(y, 1)))); }
  flipX() { return matrixOf(DOMMatrix, mul(this[KEY], flatMat(-1, 0, 0, 1, 0, 0))); }
  flipY() { return matrixOf(DOMMatrix, mul(this[KEY], flatMat(1, 0, 0, -1, 0, 0))); }
  inverse() { return matrixOf(DOMMatrix, inverted(this[KEY])); }
}
class DOMMatrix extends DOMMatrixReadOnly {
  static fromMatrix(m) { return matrixOf(DOMMatrix, matrixInit(m, "Failed to execute 'fromMatrix' on 'DOMMatrix': ")); }
  static fromFloat32Array(a) { return matrixOf(DOMMatrix, matrixValues(a, "Failed to execute 'fromFloat32Array' on 'DOMMatrix': ")); }
  static fromFloat64Array(a) { return matrixOf(DOMMatrix, matrixValues(a, "Failed to execute 'fromFloat64Array' on 'DOMMatrix': ")); }
  invertSelf() { this[KEY] = inverted(this[KEY]); return this; }
  preMultiplySelf(other) { this[KEY] = mul(matrixInit(other, "Failed to execute 'preMultiplySelf' on 'DOMMatrix': "), this[KEY]); return this; }
  setMatrixValue(text) { this[KEY] = parseTransform(String(text), "Failed to execute 'setMatrixValue' on 'DOMMatrix': "); return this; }
}
for (const [k, op] of Object.entries(MATRIX_OPS)) {
  Object.defineProperty(DOMMatrixReadOnly.prototype, k, { value: { [k](...a) { return matrixOf(DOMMatrix, mul(this[KEY], op(...a))); } }[k], writable: true, enumerable: true, configurable: true });
  Object.defineProperty(DOMMatrix.prototype, `${k}Self`, { value: { [`${k}Self`](...a) { this[KEY] = mul(this[KEY], op(...a)); return this; } }[`${k}Self`], writable: true, enumerable: true, configurable: true });
}
for (const [k, i] of [...Object.entries(M2D), ...M44.map((n, i) => [n, i])]) {
  const get = function () { return this[KEY][i]; }, plane = Object.values(M2D).includes(i), rest = i === 10 || i === 15 ? 1 : 0;
  Object.defineProperty(DOMMatrixReadOnly.prototype, k, { get, enumerable: true, configurable: true });
  Object.defineProperty(DOMMatrix.prototype, k, { get, set(v) { v = Number(v); this[KEY][i] = v; if (!plane && v !== rest) this[KEY].flat = false; }, enumerable: true, configurable: true });
}
getters(DOMMatrixReadOnly.prototype, {
  is2D() { return this[KEY].flat; },
  isIdentity() { return this[KEY].every((v, i) => v === (i % 5 ? 0 : 1)); },
});
I.geometry = { DOMRectReadOnly, DOMRect, DOMPointReadOnly, DOMPoint, DOMQuad, DOMMatrixReadOnly, DOMMatrix };
//# end part
function rectsOf(id) {
  if (I.flushSheets) I.flushSheets();
  const f = N.rects(id);
  const out = [];
  for (let i = 0; i < f.length; i += 4) out.push([f[i], f[i + 1], f[i + 2], f[i + 3]]);
  return out;
}
// Inner scroll containers: [left, top, scrollWidth, scrollHeight,
// clientWidth, clientHeight] or null (the document scrolls through
// scrollPos()/scrollToPoint()).
function scrollInfoOf(el) {
  if (el === document.documentElement) return null;
  const a = N.scrollInfo(el[ID]);
  return a.length ? a : null;
}
function scrollArgs(a, b) {
  if (a && typeof a === 'object') return [a.left, a.top, a.behavior];
  return [a, b];
}
// --- Smooth scrolling: Blink's programmatic scroll, an ease-in-out whose time
// goes with the square root of the distance.
const GLIDES = new Map(); // scroller's node id (-1: the document) → how to end it
const offsetsOf = el => (el ? scrollInfoOf(el) : scrollPos());
const scrollEl = (el, x, y) => { if (el) N.setScroll(el[ID], x, y); else scrollToPoint(x, y); };
// Where a scroll of `el` to `x`, `y` ends.
function reach(el, x, y) {
  const a = el ? scrollInfoOf(el) : null, size = a ? [a[2], a[3], a[4], a[5]] : [...N.docSize(), ...N.viewport()];
  return [Math.max(0, Math.min(+x || 0, size[0] - size[2])), Math.max(0, Math.min(+y || 0, size[1] - size[3]))];
}
const easeInOut = t => N.easing('ease-in-out', t);
// Resolves to whether something else moved the scroller.
function glide(el, x, y) {
  const id = el ? el[ID] : -1, [x0, y0] = offsetsOf(el);
  if (GLIDES.has(id)) GLIDES.get(id)();
  [x, y] = reach(el, x, y);
  const far = Math.max(Math.abs(x - x0), Math.abs(y - y0));
  if (far < 1 || document.hidden || N.matchMedia('(prefers-reduced-motion: reduce)')) { scrollEl(el, x, y); return Promise.resolve(false); }
  const duration = Math.min(Math.sqrt(far), 43.2) / 60 * 1000;
  return new Promise(done => {
    const end = interrupted => { GLIDES.delete(id); done(interrupted); };
    let start = null, at = [x0, y0], over = false;
    GLIDES.set(id, () => { over = true; end(true); });
    const step = now => {
      if (over) return;
      const o = offsetsOf(el);
      if (!o || Math.abs(o[0] - at[0]) > 1 || Math.abs(o[1] - at[1]) > 1) { end(true); return; }
      start ??= now;
      const t = Math.min(1, (now - start) / duration), k = t < 1 ? easeInOut(t) : 1;
      scrollEl(el, x0 + (x - x0) * k, y0 + (y - y0) * k);
      const to = offsetsOf(el);
      at = [to[0], to[1]];
      if (t < 1) I.requestFrame(step); else end(false);
    };
    I.requestFrame(step);
  });
}
const smooth = (el, behavior) => behavior === 'smooth' || (behavior !== 'instant' && N.cs((el || document.documentElement)[ID], null, 'scroll-behavior') === 'smooth');
// A scroll to `x`, `y`; `el` null: of the document.
function scrollBox(el, x, y, behavior = 'auto', relative = false) {
  const snap = (I.wcN || (I.wcN = N.wc())).snapTarget(el ? el[ID] : -1, x, y, relative);
  if (snap.length) [x, y] = snap;
  if (smooth(el, behavior)) return glide(el, x, y);
  const id = el ? el[ID] : -1;
  if (GLIDES.has(id)) GLIDES.get(id)();
  scrollEl(el, x, y);
  return false;
}
const BEHAVIORS = ['auto', 'instant', 'smooth'], PLACES = ['center', 'end', 'nearest', 'start'];
const oneOf = (value, list, key, dictionary, type, on) => {
  if (value === undefined) return list[0];
  if (!list.includes(value = String(value))) throw new TypeError(`${on}Failed to read the '${key}' property from '${dictionary}': The provided value '${value}' is not a valid enum value of type ${type}.`);
  return value;
};
async function scrollApply(el, args, relative, method) {
  const on = `Failed to execute '${method}' on '${el ? 'Element' : 'Window'}': `;
  let [a, b] = args, behavior = 'auto';
  if (args.length < 2) {
    if (a !== undefined && a !== null && typeof a !== 'object' && typeof a !== 'function') throw new TypeError(`${on}The provided value is not of type 'ScrollToOptions'.`);
    const o = a ?? {};
    behavior = oneOf(o.behavior, BEHAVIORS, 'behavior', 'ScrollOptions', 'ScrollBehavior', on);
    a = o.left; b = o.top;
  } else { a = Number(a) || 0; b = Number(b) || 0; }
  const box = el && !isRootish(el) ? el : null, cur = offsetsOf(box);
  if (!cur) return { interrupted: false };
  // (What is no finite number does not move.)
  const to = (v, at) => (v === undefined ? at : (Number.isFinite(v = Number(v)) ? v : 0) + (relative ? at : 0));
  return { interrupted: await scrollBox(box, to(a, cur[0]), to(b, cur[1]), behavior, relative) };
}
// `getComputedStyle()`.
I.computedStyle = (el, pseudo) => {
  // An element of another same-origin realm's document (a frame's
  // `frameElement`) is styled by its own window.
  if (el !== null && typeof el === 'object' && el[I.OWNER] != null && el[I.OWNER] !== I.DOCID) { const w = el.ownerDocument.defaultView; if (w && w !== G) return w.getComputedStyle(el, pseudo); }
  if (el === null || typeof el !== 'object' || !(ID in el) || N.kind(el[ID]) !== 1) throw new TypeError("Failed to execute 'getComputedStyle' on 'Window': parameter 1 is not of type 'Element'.");
  const id = el[ID];
  let p = pseudo == null ? null : String(pseudo).replace(/^:+/, '');
  if (p === '') p = null;
  return I.styleDecl(id, true, p);
};
I.scrollWindow = (args, relative, method) => scrollApply(null, args, relative, method);
function px(v) { return parseFloat(v) || 0; }
// Entry `at` of `N.offsets` without the borders; Chrome's `client*` of a table
// includes them (`tables`).
// (Inline ones have a size, too.)
const isReplaced = el => /^(img|input|select|textarea|video|canvas|iframe|embed|object|audio)$/.test(el.localName) || el.localName === 'svg' && !el.ownerSVGElement;
function clientSize(el, at, from, to, tables) {
  const o = N.offsets(nid(el)), css = p => N.cs(el[ID], null, p), display = css('display');
  if (!o.length || display === 'inline' && !isReplaced(el)) return 0;
  if (tables && /table$/.test(display)) return Math.round(o[at]);
  return Math.round(o[at] - px(css(`border-${from}-width`)) - px(css(`border-${to}-width`)));
}
// `offsetX`/`Y`: from the border box of the nearest box at or above the
// target (an SVG image counts as one, an inline element not), less the
// target's own border, in that box's units.
I.offsetIn = (target, x, y) => {
  let el = target;
  for (let p; (p = el.parentElement); el = p) {
    if (N.ns(el[ID]) === 1 ? !el.ownerSVGElement : N.cs(el[ID], null, 'display') !== 'inline' || isReplaced(el)) break;
  }
  const r = el.getBoundingClientRect(), [, , , w, h] = N.offsets(el[ID]);
  const own = N.ns(target[ID]) === 1 ? el : target;
  const edge = side => px(N.cs(own[ID], null, `border-${side}-width`));
  return [(x - r.left) / (w ? r.width / w : 1) - edge('left'), (y - r.top) / (h ? r.height / h : 1) - edge('top')];
};
// `layerX`/`Y`: from the nearest positioned or transformed box.
I.layerIn = (target, x, y) => {
  for (let el = target; el; el = el.parentElement) {
    if (N.cs(el[ID], null, 'position') === 'static' && N.cs(el[ID], null, 'transform') === 'none') continue;
    const r = el.getBoundingClientRect(), [, , , w, h] = N.offsets(el[ID]);
    return [(x - r.left) / (w ? r.width / w : 1), (y - r.top) / (h ? r.height / h : 1)];
  }
  const s = scrollPos();
  return [x + s[0], y + s[1]];
};
const isRootish = el => el === document.documentElement || el === document.body;
// (The body measures itself, but in quirks mode.)
const measuresDocument = el => el === document.documentElement || (el === document.body && document.compatMode === 'BackCompat');

const FOCUSABLE = /^(button|input|select|textarea|iframe)$/;
// Elements whose `tabIndex` defaults to 0.
const TAB_STOPS = /^(a|area|audio|button|iframe|input|object|select|textarea|video)$/;
const firstSummary = el => {
  const p = el.localName === 'summary' && el.parentNode;
  if (!p || p.localName !== 'details') return false;
  for (let c = p.firstElementChild; c; c = c.nextElementSibling) if (c.localName === 'summary') return c === el;
};
// Of a focusable kind (`N.focusTarget` knows whether it is rendered).
function focusable(el) {
  const name = el.localName, control = FOCUSABLE.test(name);
  if (control && name !== 'iframe' && formDisabled(el[ID])) return false;
  if (!isNaN(parseInt(N.getAttr(el[ID], 'tabindex'), 10)) || control) return name !== 'input' || !/^\s*hidden\s*$/i.test(N.getAttr(el[ID], 'type'));
  if (name === 'dialog') return true;
  if (name === 'a' || name === 'area') return N.getAttr(el[ID], 'href') !== null || N.getAttr(el[ID], 'xlink:href') !== null;
  if ((name === 'video' || name === 'audio') && N.getAttr(el[ID], 'controls') !== null) return true;
  const edit = N.getAttr(el[ID], 'contenteditable');
  return edit !== null ? !/^false$/i.test(edit) : firstSummary(el);
}
// `el.focus()`; `false` when nothing can be focused there.
function focusElement(el, reveal) {
  const t = el.isConnected ? N.focusTarget(el[ID], focusable(el)) : null;
  if (t == null) return false;
  moveFocus(wrap(t), reveal);
  return true;
}
// The focused element is about to be removed with `id` (`inner`: only
// `id`'s children go): it loses focus first, so `blur`/`focusout` still
// reach the document (Chrome).
I.blurRemoved = (id, inner) => {
  const f = N.focused();
  if (inner && f === id) return;
  for (let n = f; n != null; n = N.parent(n) ?? popN().host(n)) {
    if (n === id) { moveFocus(null); return; }
  }
};
// Scroll `el` into view: its scroll containers, then the document.
function scrollInto(el, block, inline) {
  const p = N.scrollInto(el[ID], block, inline);
  if (p.length) scrollBox(null, p[0], p[1]);
}
// The same for script, which may ask for a motion.
async function scrollIntoSight(el, block, inline, behavior) {
  const boxes = [];
  for (let n = el.parentNode; n; n = n.parentNode || n.host) if (n.nodeType === 1 && !isRootish(n)) { const o = scrollInfoOf(n); if (o) boxes.push([n, o]); }
  const p = N.scrollInto(el[ID], block, inline), moves = [];
  for (const [box, o] of boxes) {
    const now = scrollInfoOf(box);
    if (!now || (now[0] === o[0] && now[1] === o[1])) continue;
    if (smooth(box, behavior)) scrollEl(box, o[0], o[1]);
    moves.push(scrollBox(box, now[0], now[1], behavior));
  }
  if (p.length) moves.push(scrollBox(null, p[0], p[1], behavior));
  let interrupted = false;
  for (const m of moves) if (await m) interrupted = true;
  return { interrupted };
}
// The rest of a fragment navigation `N.navigate` committed.
I.fragmentNavigated = replace => {
  I.loadChunk('win');
  if (I.navigated) I.navigated(replace ? 'replace' : 'push');
  const ev = new I.PopStateEvent('popstate', { state: null });
  ev[EV].trusted = true;
  dispatch(G, ev);
  const target = N.fragmentTarget();
  if (target != null) {
    const el = wrap(target);
    if (!focusElement(el)) moveFocus(null);
    N.focusStart(target);
  }
  const p = N.fragmentPoint();
  if (p.length) scrollBox(null, p[0], p[1]);
};
// The frame that has the focus because something in it does: no element here
// sees events for it.
let enteredFrame = null;
const isFrameElement = el => /^i?frame$/.test(el.localName);
// This document takes the focus from those around it.
const takeFocus = () => { if (N.fromParent('frameFocused') === undefined) N.focusOwnFrame(); };
I.enterFrame = id => { moveFocus(wrap(id), false, true); };
I.focusWindow = () => {
  const f = wrap(N.focused());
  if (f && isFrameElement(f)) moveFocus(null);
  takeFocus();
};
function moveFocus(to, reveal, entered = false) {
  const prevId = N.focused();
  const toId = to ? to[ID] : null;
  if (to) takeFocus();
  if (prevId === toId) return;
  const ring = N.focusRing();
  const prev = wrap(prevId);
  const fire = (t, type, bubbles, related) => {
    const ev = new FocusEvent(type, { bubbles, composed: true, relatedTarget: related, view: G });
    ev[EV].trusted = true;
    dispatch(t, ev);
  };
  if (prev) {
    // Nothing has focus while these run; a handler that focuses something
    // else (or removes `to`) wins, as in Chrome.
    N.setFocus(null, false);
    if (isFrameElement(prev)) N.unfocusFrame(prevId);
    if (enteredFrame !== prevId) { fire(prev, 'blur', false, to); fire(prev, 'focusout', true, to); }
    if (N.focused() != null || (to && !to.isConnected)) return;
  }
  if (to) N.setFocus(toId, ring);
  enteredFrame = entered ? toId : null;
  if (reveal) scrollInto(to, 'if-needed', 'if-needed');
  if (to && !entered) { fire(to, 'focus', false, prev); fire(to, 'focusin', true, prev); }
}

// `el.click()` and clicks script dispatches (the page handles trusted ones):
// the activation target is `el` or the nearest ancestor the event reaches
// with an activation behaviour. Checkboxes/radios toggle before the click is
// dispatched and revert when it is canceled (legacy pre-activation).
const clicking = new Set();
function activationTarget(id, ev) {
  for (const n of ev.bubbles ? N.path(id, ev.composed) : [id]) {
    if (N.kind(n) !== 1) continue;
    const name = N.name(n);
    if ((name === 'a' || name === 'area') && N.getAttr(n, 'href') !== null) return n;
    if (name === 'input' || name === 'button' || name === 'label') return n;
    if (name === 'summary') { const p = N.parent(n); if (p != null && N.kind(p) === 1 && N.name(p) === 'details') return n; }
  }
  return null;
}
// Form controls, labels and their activation live in the `forms` chunk.
const DISABLEABLE = /^(button|input|select|textarea|optgroup|option|fieldset)$/;
const FORM_TARGET = /^(input|button|label)$/;
const formDisabled = id => { I.loadChunk('forms'); return I.formDisabled(id); };
function activate(t, pre, origin) {
  const name = N.name(t);
  if (name === 'a' || name === 'area') followLink(wrap(t));
  else if (name === 'summary') { const p = N.parent(t); if (N.getAttr(p, 'open') === null) setAttr(p, 'open', ''); else removeAttr(p, 'open'); }
  else I.formActivate(t, pre, origin);
}
I.dispatchClick = (el, ev) => {
  const id = el[ID], target = activationTarget(id, ev);
  if (target === null) return dispatch(el, ev);
  const pre = FORM_TARGET.test(N.name(target)) ? (I.loadChunk('forms'), I.preActivate(target)) : null;
  const ok = dispatch(el, ev);
  if (ok) activate(target, pre, id);
  else if (pre) I.revertActivation(pre);
  return ok;
};
function followLink(a) {
  const href = a.href;
  if (!href) return;
  if (N.getAttr(a[ID], 'download') !== null && N.download(href, N.getAttr(a[ID], 'download'))) return;
  const target = N.getAttr(a[ID], 'target') ?? N.baseTarget();
  const rel = N.getAttr(a[ID], 'rel') || '';
  N.referWith(/(^|\s)noreferrer(\s|$)/i.test(rel) ? 'no-referrer' : N.getAttr(a[ID], 'referrerpolicy') || '');
  try {
    if (target === '' || /^javascript:/i.test(href)) navigate(href, false, true);
    else I.winOpen(href, target, (/^_blank$/i.test(target) && !/(^|\s)opener(\s|$)/i.test(rel)) || /(^|\s)(noopener|noreferrer)(\s|$)/i.test(rel) ? 'noopener' : '');
  } finally { N.referWith(''); }
}
const urlParts = p => {
  for (const part of ['protocol', 'host', 'hostname', 'port', 'pathname', 'search', 'hash', 'origin', 'username', 'password']) {
    Object.defineProperty(p, part, {
      get() { const u = N.urlParse(this.href, null); return u ? u[URLI[part]] : ''; },
      set: part === 'origin' ? undefined : function (v) { const h = N.urlSet(this.href, part, String(v)); if (h) this.href = h; },
      configurable: true,
      enumerable: true,
    });
  }
};
getters(Element.prototype, {
  classList: [function () { return memo(this, 'cl', () => tokenList(this, 'class')); }, function (v) { setAttr(nid(this), 'class', String(v)); }],
  slot: [function () { return N.getAttr(nid(this), 'slot') || ''; }, function (v) { setAttr(nid(this), 'slot', v); }],
  attributes() {
    return memo(this, 'nm', () => {
      const t = Object.create(NamedNodeMap.prototype);
      Object.defineProperty(t, KEY, { value: [this, new Map()] });
      return new Proxy(t, ATTR_MAP_TRAPS);
    });
  },
  elementTiming: [function () { return N.getAttr(nid(this), 'elementtiming') ?? ''; }, function (v) { setAttr(nid(this), 'elementtiming', String(v)); }],
  scrollTop: [function () {
    if (isRootish(this)) return scrollPos()[1];
    const s = scrollInfoOf(this);
    return s ? Math.round(s[1]) : 0;
  }, function (v) {
    const box = isRootish(this) ? null : this, s = offsetsOf(box);
    if (s) scrollBox(box, s[0], +v || 0);
  }],
  scrollLeft: [function () {
    if (isRootish(this)) return scrollPos()[0];
    const s = scrollInfoOf(this);
    return s ? Math.round(s[0]) : 0;
  }, function (v) {
    const box = isRootish(this) ? null : this, s = offsetsOf(box);
    if (s) scrollBox(box, +v || 0, s[1]);
  }],
  scrollWidth() {
    if (measuresDocument(this)) return Math.round(N.docSize()[0]);
    const s = scrollInfoOf(this);
    return s ? Math.round(s[2]) : Math.max(clientSize(this, 3, 'left', 'right'), N.overflowSize(this[ID])[0] || 0);
  },
  scrollHeight() {
    if (measuresDocument(this)) return Math.round(N.docSize()[1]);
    const s = scrollInfoOf(this);
    return s ? Math.round(s[3]) : Math.max(clientSize(this, 4, 'top', 'bottom'), N.overflowSize(this[ID])[1] || 0);
  },
  clientWidth() {
    if (this === document.documentElement) return I.frameHidden() ? 0 : N.viewport()[0];
    const s = scrollInfoOf(this);
    return s ? Math.round(s[4]) : clientSize(this, 3, 'left', 'right', true);
  },
  clientHeight() {
    if (this === document.documentElement) return I.frameHidden() ? 0 : N.viewport()[1];
    const s = scrollInfoOf(this);
    return s ? Math.round(s[5]) : clientSize(this, 4, 'top', 'bottom', true);
  },
  clientTop() { return rectsOf(nid(this)).length ? Math.round(px(N.cs(this[ID], null, 'border-top-width'))) : 0; },
  clientLeft() { return rectsOf(nid(this)).length ? Math.round(px(N.cs(this[ID], null, 'border-left-width'))) : 0; },
  shadowRoot() { return null; },
  assignedSlot() { return null; },
});
defineProps(Element.prototype, {
  computedStyleMap() { nid(this); I.loadChunk('typed'); return I.computedStyleMap(this); },
  // No box (display: none here or above), or hidden by opacity/visibility
  // when asked.
  checkVisibility(o = undefined) {
    o = o && typeof o === 'object' ? o : {};
    const id = nid(this);
    if (!this.isConnected || !rectsOf(id).length) return false;
    if ((o.checkVisibilityCSS || o.visibilityProperty) && N.cs(id, null, 'visibility') !== 'visible') return false;
    if (o.checkOpacity || o.opacityProperty) {
      for (let p = id; p != null && N.kind(p) === 1; p = N.parent(p)) if (N.cs(p, null, 'opacity') === '0') return false;
    }
    return true;
  },
  getAttributeNode(n) { return N.getAttr(nid(this), String(n)) !== null ? attrMapNode(this.attributes[KEY], N.ns(this[ID]) ? String(n) : String(n).toLowerCase()) : null; },
  getAttributeNodeNS(ns, n) { n = N.attrNS(nid(this), ns == null ? '' : String(ns), String(n)); return n === null ? null : attrMapNode(this.attributes[KEY], n); },
  // The Attr joins this element (its value becomes the attribute's) and
  // keeps its identity in `attributes`; the replaced Attr is detached.
  setAttributeNode(attr) {
    if (!(attr instanceof Attr)) throw new TypeError("Failed to execute 'setAttributeNode' on 'Element': parameter 1 is not of type 'Attr'.");
    const s = attr[KEY];
    if (s[0] === this) return attr;
    if (s[0]) throw domErr('InUseAttributeError', "Failed to execute 'setAttributeNode' on 'Element': The node provided is an attribute node that is already an attribute of another Element; attribute nodes must be explicitly cloned.");
    const state = this.attributes[KEY];
    const old = N.getAttr(this[ID], s[1]) !== null ? attrMapNode(state, s[1]) : null;
    if (old) old[KEY][2] = old.value, old[KEY][0] = null;
    if (s[3]) this.setAttributeNS(s[3], s[1], s[2]); else I.setAttr(this[ID], s[1], s[2]);
    s[0] = this;
    state[1].set(s[1], attr);
    return old;
  },
  setAttributeNodeNS(attr) { return this.setAttributeNode(attr); },
  removeAttributeNode(attr) {
    if (!(attr instanceof Attr) || attr[KEY][0] !== this) throw domErr('NotFoundError', "Failed to execute 'removeAttributeNode' on 'Element': The node provided is owned by another element.");
    const s = attr[KEY];
    s[2] = attr.value;
    s[3] = attrUri(attr);
    I.removeAttr(this[ID], s[1]);
    s[0] = null;
    this.attributes[KEY][1].delete(s[1]);
    return attr;
  },
  getHTML(options = {}) { return I.getHTML(this, options, 'Element'); },
  setHTMLUnsafe(html) { if (I.sink) html = I.sink.html(html, 'Element', 'setHTMLUnsafe'); I.setHTMLUnsafe(this, String(html)); },
  insertAdjacentHTML(pos, html) {
    const id = nid(this);
    const p = N.parent(id);
    const target = /^(beforebegin|afterend)$/i.test(pos) ? p : id;
    if (target == null) return;
    const added = N.insertHTML(id, String(pos).toLowerCase(), nstr(html));
    I.mark();
    if (added.length) {
      if (I.ceUpgrade) for (const a of added) I.ceUpgrade(a);
      if (I.ceIns) I.ceIns(target, added);
    }
    if (I.observed() && added.length) I.childListRecord(target, added, [], N.prev(added[0]), N.next(added[added.length - 1]));
  },
  insertAdjacentElement(pos, el) {
    switch (String(pos).toLowerCase()) {
      case 'beforebegin': if (!this.parentNode) return null; insertNode(this.parentNode, el, this); return el;
      case 'afterbegin': insertNode(this, el, this.firstChild); return el;
      case 'beforeend': insertNode(this, el, null); return el;
      case 'afterend': if (!this.parentNode) return null; insertNode(this.parentNode, el, this.nextSibling); return el;
      default: throw domErr('SyntaxError', `The value provided ('${pos}') is not one of 'beforeBegin', 'afterBegin', 'beforeEnd', or 'afterEnd'.`);
    }
  },
  insertAdjacentText(pos, text) { this.insertAdjacentElement(pos, document.createTextNode(text)); },
  getBoundingClientRect() {
    const rs = rectsOf(nid(this));
    if (!rs.length) return new DOMRect(0, 0, 0, 0);
    let x0 = Infinity, y0 = Infinity, x1 = -Infinity, y1 = -Infinity;
    for (const r of rs) { x0 = Math.min(x0, r[0]); y0 = Math.min(y0, r[1]); x1 = Math.max(x1, r[0] + r[2]); y1 = Math.max(y1, r[1] + r[3]); }
    const sp = scrollPos();
    return new DOMRect(x0 - sp[0], y0 - sp[1], x1 - x0, y1 - y0);
  },
  getClientRects() { const sp = scrollPos(); return rectList(rectsOf(nid(this)).map(r => new DOMRect(r[0] - sp[0], r[1] - sp[1], r[2], r[3]))); },
  async scrollIntoView(arg) {
    const on = "Failed to execute 'scrollIntoView' on 'Element': ";
    const o = arg !== null && typeof arg === 'object' ? arg : {};
    const behavior = oneOf(o.behavior, BEHAVIORS, 'behavior', 'ScrollOptions', 'ScrollBehavior', on);
    const block = o.block === undefined ? (arg === false ? 'end' : 'start') : oneOf(o.block, PLACES, 'block', 'ScrollIntoViewOptions', 'ScrollLogicalPosition', on);
    const inline = o.inline === undefined ? 'nearest' : oneOf(o.inline, PLACES, 'inline', 'ScrollIntoViewOptions', 'ScrollLogicalPosition', on);
    return scrollIntoSight(this, block, inline, behavior);
  },
  scrollIntoViewIfNeeded(center) {
    const align = center === false ? 'nearest' : 'if-needed';
    scrollInto(this, align, align);
  },
  async scroll(...args) { return scrollApply(this, args, false, 'scroll'); },
  async scrollTo(...args) { return scrollApply(this, args, false, 'scrollTo'); },
  async scrollBy(...args) { return scrollApply(this, args, true, 'scrollBy'); },
  // Shadow DOM, Web Animations: the `wc` chunk.
  attachShadow(init) { return wc().attachShadow(this, init); },
  animate(...args) { return wc().animate(this, ...args); },
  getAnimations(options = undefined) { return wc().animationsOf(this, options); },
  // Pointer capture for the mouse (pointerId 1): while a button is held,
  // pointer events (and their compatibility mouse events) target the
  // capturing element; pointerup releases it (Pointer Events §10).
  setPointerCapture(id) {
    if (Number(id) !== 1) throw domErr('NotFoundError', "Failed to execute 'setPointerCapture' on 'Element': No active pointer with the given id is found.");
    if (!this.isConnected) throw domErr('InvalidStateError', "Failed to execute 'setPointerCapture' on 'Element': InvalidStateError");
    if (!I.ptrButtons) return;
    const cap = I.capture;
    if (cap && cap.el === this) return;
    I.capture = { el: this, got: false, prev: cap && cap.got ? cap.el : null };
  },
  releasePointerCapture(id) {
    if (Number(id) !== 1) throw domErr('NotFoundError', "Failed to execute 'releasePointerCapture' on 'Element': No active pointer with the given id is found.");
    if (I.capture && I.capture.el === this) I.captureEnd();
  },
  hasPointerCapture(id) { return Number(id) === 1 && !!I.capture && I.capture.el === this; },
  requestFullscreen() { return requestFullscreen(this); },
  webkitRequestFullscreen() { return requestFullscreen(this); },
  webkitRequestFullScreen() { return requestFullscreen(this); },
});
// `:fullscreen` state and the `fullscreenchange` event (the UA stylesheet
// sizes the element to the viewport). `I.fullscreen` is the current element.
// The browser gives the screen (`N.askFullscreen`, `I.fullscreenTold`).
const FULL = { asked: [], left: [] };
const refuseFullscreen = (el, why) => {
  const at = el.isConnected ? el : document;
  setTimeout(() => {
    const ev = new Event('fullscreenerror', { bubbles: true });
    ev[EV].trusted = true;
    dispatch(at, ev);
  }, 0);
  return domErr('TypeError', why);
};
function requestFullscreen(el) {
  if (!el.isConnected) return Promise.reject(refuseFullscreen(el, 'Element is not connected'));
  if (!N.mayFill()) return Promise.reject(refuseFullscreen(el, 'Disallowed by permissions policy'));
  if (!N.activation()[1]) return Promise.reject(refuseFullscreen(el, 'Permissions check failed'));
  if (!N.askFullscreen(el[ID])) { setPageFullscreen(el); return Promise.resolve(); }
  return new Promise((resolve, reject) => { FULL.asked.push({ el, resolve, reject }); });
}
function exitFullscreen(doc) {
  if (doc !== document || !I.fullscreen) return Promise.reject(domErr('TypeError', "Failed to execute 'exitFullscreen' on 'Document': Document not active"));
  if (!N.askFullscreen(null)) { setPageFullscreen(null); return Promise.resolve(); }
  return new Promise(resolve => { FULL.left.push(resolve); });
}
I.fullscreenTold = ([on, frame]) => {
  if (!on) {
    setPageFullscreen(null);
    for (const { el, reject } of FULL.asked.splice(0)) reject(refuseFullscreen(el, 'Permissions check failed'));
    for (const resolve of FULL.left.splice(0)) resolve();
    return;
  }
  if (frame != null) { setPageFullscreen(wrap(frame)); return; }
  const asked = FULL.asked.shift();
  if (!asked) return;
  if (asked.el.isConnected) { setPageFullscreen(asked.el); asked.resolve(); }
  else asked.reject(refuseFullscreen(asked.el, 'Element is not connected'));
};
function setPageFullscreen(el) {
  const prev = I.fullscreen && I.fullscreen.isConnected ? I.fullscreen : null;
  if (prev === (el || null)) return;
  const id = e => (e ? e[ID] : null);
  N.fullscreen(id(prev), id(el || null));
  I.fullscreen = el || null;
  for (const type of ['fullscreenchange', 'webkitfullscreenchange']) {
    const ev = new Event(type, { bubbles: true });
    ev[EV].trusted = true;
    dispatch(el || (prev && prev.isConnected ? prev : document), ev);
  }
}
// Pointer lock: `N.lockPointer` asks the browser, `I.lockAnswered` hears.
// Who gave it up itself may have it back without a gesture.
const LOCK = { el: null, asked: [], freed: false };
const lockEvent = type => { const ev = new Event(type); ev[EV].trusted = true; dispatch(document, ev); };
defineProps(Element.prototype, {
  async requestPointerLock(options = {}) {
    if (options !== null && options !== undefined && typeof options !== 'object') throw new TypeError("Failed to execute 'requestPointerLock' on 'Element': The provided value is not of type 'PointerLockOptions'.");
    const refuse = (name, why) => { I.addTimer(() => lockEvent('pointerlockerror'), 0, [], false); return domErr(name, why); };
    if (!this.isConnected || this.ownerDocument !== document) throw refuse('WrongDocumentError', "Failed to execute 'requestPointerLock' on 'Element': Target Element removed from DOM");
    if (!LOCK.el && !LOCK.freed && !N.activation()[1]) throw refuse('NotAllowedError', 'A user gesture is required to request Pointer Lock.');
    if (!N.lockPointer(nid(this), !!(options && options.unadjustedMovement))) throw refuse('SecurityError', "Blocked pointer lock on an element because the element's frame is sandboxed and the 'allow-pointer-lock' permission is not set.");
    return new Promise((resolve, reject) => { LOCK.asked.push({ el: this, resolve, reject }); });
  },
});
defineProps(I.Document.prototype, { exitPointerLock() { if (this !== document || !LOCK.el) return; LOCK.freed = true; N.lockPointer(null, false); } });
I.lockAnswered = on => {
  const asked = LOCK.asked.shift();
  if (on) { if (!asked) return; LOCK.el = asked.el; LOCK.freed = false; lockEvent('pointerlockchange'); asked.resolve(); return; }
  if (asked) { lockEvent('pointerlockerror'); asked.reject(domErr('NotAllowedError', 'The user has exited the lock before this request was completed.')); }
  if (LOCK.el) { LOCK.el = null; lockEvent('pointerlockchange'); }
};
// The element as a document or shadow root sees it.
I.lockedIn = root => {
  const el = LOCK.el;
  if (!el || !el.isConnected) return null;
  const seen = wrap(wc().W.retarget(el[ID], nid(root)));
  return seen && seen.getRootNode() === root ? seen : null;
};
getters(I.Document.prototype, { pointerLockElement() { return I.lockedIn(this); } });
defineProps(I.Document.prototype, { async exitPictureInPicture() { I.loadChunk('media'); return I.exitPicture(this); } });
const reflect = (proto, names) => {
  for (const spec of names) {
    const [prop, attr, kind] = spec;
    const a = attr || prop.toLowerCase();
    let d;
    if (kind === 'bool') d = [function () { return N.getAttr(nid(this), a) !== null; }, function (v) { if (v) setAttr(nid(this), a, ''); else removeAttr(nid(this), a); }];
    else if (kind === 'url') d = [function () { const v = N.getAttr(nid(this), a); return v === null ? '' : N.resolve(v) ?? v; }, function (v) { setAttr(nid(this), a, v); }];
    else if (kind === 'int') d = [function () { const v = parseInt(N.getAttr(nid(this), a), 10); return isNaN(v) ? (spec[3] ?? 0) : v; }, function (v) { setAttr(nid(this), a, String(v | 0)); }];
    else if (kind === 'enum') d = [function () { const v = (N.getAttr(nid(this), a) || '').toLowerCase(); return spec[3].includes(v) ? v : spec[4]; }, function (v) { setAttr(nid(this), a, v); }];
    // `crossOrigin`: null without the attribute, unknown values are anonymous.
    else if (kind === 'cors') d = [function () { const v = N.getAttr(nid(this), a); return v === null ? null : v.toLowerCase() === 'use-credentials' ? 'use-credentials' : 'anonymous'; }, function (v) { if (v == null) removeAttr(nid(this), a); else setAttr(nid(this), a, v); }];
    else d = [function () { return N.getAttr(nid(this), a) ?? ''; }, function (v) { setAttr(nid(this), a, v); }];
    Object.defineProperty(d[0], 'name', { value: 'get ' + prop });
    Object.defineProperty(d[1], 'name', { value: 'set ' + prop });
    Object.defineProperty(proto, prop, { get: d[0], set: d[1], configurable: true, enumerable: true });
  }
};
// The `wc` chunk's helper object (loaded on first use).
function wc() { if (!I.WC) I.loadChunk('wc'); return I.WC; }
getters(Element.prototype, {
  shadowRoot() { return wc().shadowRootOf(this); },
  assignedSlot() { return wc().assignedSlotOf(this); },
  slot: [function () { return N.getAttr(nid(this), 'slot') ?? ''; }, function (v) { setAttr(nid(this), 'slot', v); }],
});
// ARIA reflection (ARIAMixin): nullable strings; `null` removes the
// attribute. MDN's table of contents marks its current heading through
// `ariaCurrent`.
for (const prop of ['role', 'ariaAtomic', 'ariaAutoComplete', 'ariaBrailleLabel', 'ariaBrailleRoleDescription', 'ariaBusy', 'ariaChecked', 'ariaColCount', 'ariaColIndex', 'ariaColIndexText', 'ariaColSpan', 'ariaCurrent', 'ariaDescription', 'ariaDisabled', 'ariaExpanded', 'ariaHasPopup', 'ariaHidden', 'ariaInvalid', 'ariaKeyShortcuts', 'ariaLabel', 'ariaLevel', 'ariaLive', 'ariaModal', 'ariaMultiLine', 'ariaMultiSelectable', 'ariaOrientation', 'ariaPlaceholder', 'ariaPosInSet', 'ariaPressed', 'ariaReadOnly', 'ariaRelevant', 'ariaRequired', 'ariaRoleDescription', 'ariaRowCount', 'ariaRowIndex', 'ariaRowIndexText', 'ariaRowSpan', 'ariaSelected', 'ariaSetSize', 'ariaSort', 'ariaValueMax', 'ariaValueMin', 'ariaValueNow', 'ariaValueText']) {
  const a = prop === 'role' ? 'role' : 'aria-' + prop.slice(4).toLowerCase();
  getters(Element.prototype, { [prop]: [function () { return N.getAttr(nid(this), a); }, function (v) { if (v === null) removeAttr(nid(this), a); else setAttr(nid(this), a, String(v)); }] });
}
getters(HTMLElement.prototype, { nonce: [function () { return N.nonce(nid(this)); }, function (v) { N.setNonce(nid(this), String(v)); }] });
reflect(HTMLElement.prototype, [['title'], ['lang'], ['dir'], ['accessKey', 'accesskey'], ['autofocus', 'autofocus', 'bool'], ['translate'], ['inert', 'inert', 'bool'], ['enterKeyHint', 'enterkeyhint'], ['inputMode', 'inputmode'], ['popover']]);
// `draggable`: the attribute's state, else true for images and links.
getters(HTMLElement.prototype, { draggable: [function () { const v = (N.getAttr(nid(this), 'draggable') || '').toLowerCase(); return v === 'true' || (v !== 'false' && (this.localName === 'img' || (this.localName === 'a' && N.getAttr(this[ID], 'href') !== null))); }, function (v) { I.setAttr(this[ID], 'draggable', v ? 'true' : 'false'); }] });
getters(HTMLElement.prototype, {
  hidden: [function () { const v = N.getAttr(nid(this), 'hidden'); return v === null ? false : v.toLowerCase() === 'until-found' ? 'until-found' : true; }, function (v) {
    if (typeof v === 'string' && v.toLowerCase() === 'until-found') setAttr(nid(this), 'hidden', 'until-found');
    else if (!v || v !== v) removeAttr(nid(this), 'hidden');
    else setAttr(nid(this), 'hidden', '');
  }],
  style: [function () { return memo(this, 'st', () => styleDecl(nid(this), false, null)); }, function (v) { this.style.cssText = nstr(v); }],
  dataset() { return memo(this, 'ds', () => dataset(this)); },
  tabIndex: [function () { const v = parseInt(N.getAttr(nid(this), 'tabindex'), 10); return isNaN(v) ? (TAB_STOPS.test(this.localName) || firstSummary(this) ? 0 : -1) : v; }, function (v) { setAttr(nid(this), 'tabindex', String(v | 0)); }],
  innerText: [function () { return N.innerText(nid(this)); }, function (v) {
    const id = nid(this), text = nstr(v);
    if (!/[\r\n]/.test(text)) { replaceChildrenWith(id, () => N.setText(id, text)); return; }
    const lines = document.createDocumentFragment();
    text.split(/\r\n|\n|\r/).forEach((line, i) => { if (i) lines.appendChild(I.make('br')); if (line) lines.appendChild(document.createTextNode(line)); });
    this.replaceChildren(lines);
  }],
  outerText: [function () { return this.innerText; }, function (v) {
    const parent = this.parentNode;
    if (!parent) throw domErr('NoModificationAllowedError', "Failed to set the 'outerText' property on 'HTMLElement': The element has no parent.");
    // Lines become `<br>`s; the text joins the text around it.
    const nodes = String(v ?? '').split(/\r\n|\n|\r/).flatMap((line, i) => [...(i ? [I.make('br')] : []), ...(line ? [document.createTextNode(line)] : [])]);
    if (!nodes.length) nodes.push(document.createTextNode(''));
    const join = (a, b) => { if (a && b && a.nodeType === 3 && b.nodeType === 3) { a.data += b.data; removeNode(b); } };
    const { previousSibling, nextSibling } = this;
    for (const n of nodes) insertNode(parent, n, this);
    removeNode(this);
    join(nodes[nodes.length - 1], nextSibling);
    join(previousSibling, nodes[0]);
  }],
  contentEditable: [function () { const v = N.getAttr(nid(this), 'contenteditable'); return v === null ? 'inherit' : v === '' ? 'true' : v; }, function (v) { setAttr(nid(this), 'contenteditable', v); }],
  isContentEditable() { for (let e = this; e; e = e.parentElement) { const v = N.getAttr(e[ID], 'contenteditable'); if (v !== null) return v !== 'false'; } return false; },
  offsetParent() { const o = N.offsets(nid(this)); return o.length && o[0] >= 0 ? wrap(o[0]) : null; },
  offsetLeft() { return N.offsets(nid(this))[1] || 0; },
  attributeStyleMap() { return memo(this, 'asm', () => { I.loadChunk('typed'); return I.styleMap(this); }); },
  offsetTop() { return N.offsets(nid(this))[2] || 0; },
  offsetWidth() { return N.offsets(nid(this))[3] || 0; },
  offsetHeight() { return N.offsets(nid(this))[4] || 0; },
});
// Popover API: the `:popover-open` state, beforetoggle/toggle events, the
// auto popover stack with light dismiss (outside click, Escape) and
// `popovertarget` buttons. No top layer (open popovers are fixed with a
// high z-index, UA sheet).
const ToggleEvent = I.evClass(Event, 'ToggleEvent', { oldState: '', newState: '', source: null });
I.ToggleEvent = ToggleEvent;
I.toggleInit = id => { const open = N.getAttr(id, 'open') !== null; return { oldState: open ? 'closed' : 'open', newState: open ? 'open' : 'closed' }; };
const popN = () => I.wcN || (I.wcN = N.wc());
const popoverOpen = el => popN().popover(el[ID], -1);
const popoverKind = el => {
  const v = N.getAttr(el[ID], 'popover');
  if (v === null) return null;
  const l = v.toLowerCase();
  return l === '' || l === 'auto' ? 'auto' : l === 'hint' ? 'hint' : 'manual';
};
const autoStack = [];
// The `toggle` event of a popover or dialog; opening and closing in one task
// makes one event, from the first state to the last.
function queueToggle(el, oldState, newState, source = null) {
  const st = ownState(el);
  if (st.toggle) clearTimeout(st.toggle.id);
  const t = st.toggle = { oldState: st.toggle ? st.toggle.oldState : oldState };
  t.id = setTimeout(() => { st.toggle = null; dispatch(el, new ToggleEvent('toggle', { oldState: t.oldState, newState, source })); }, 0);
}
function setPopover(el, open, strict, invoker) {
  if (popoverKind(el) === null) {
    if (strict) throw domErr('NotSupportedError', "Not supported on elements that do not have a valid value for the 'popover' attribute.");
    return;
  }
  if (popoverOpen(el) === open) return;
  if (open && !el.isConnected) {
    if (strict) throw domErr('InvalidStateError', 'Invalid on disconnected popover elements.');
    return;
  }
  const [oldState, newState] = open ? ['closed', 'open'] : ['open', 'closed'];
  if (!dispatch(el, new ToggleEvent('beforetoggle', { oldState, newState, cancelable: open, source: invoker || null })) && open) return;
  if (open && popoverKind(el) === 'auto') {
    for (let i = autoStack.length - 1; i >= 0; i--) if (!autoStack[i].contains(el)) setPopover(autoStack[i], false, false);
    autoStack.push(el);
  } else if (!open) {
    const i = autoStack.indexOf(el);
    if (i >= 0) for (const p of autoStack.splice(i).reverse()) if (p !== el) setPopover(p, false, false);
  }
  popN().popover(el[ID], open ? 1 : 0, invoker ? invoker[ID] : undefined);
  // Hiding a popover that holds focus returns it to the element focused
  // when it opened (the invoker, usually).
  const st = ownState(el);
  if (open) {
    st.popPrev = N.focused();
    const auto = N.getAttr(el[ID], 'autofocus') !== null ? el : [...el.getElementsByTagName('*')].find(e => N.getAttr(e[ID], 'autofocus') !== null);
    if (auto) focusElement(auto);
    else if (el.localName === 'dialog') dialogFocus(el);
  } else {
    const f = N.focused();
    if (f != null && el.contains(wrap(f))) {
      const prev = st.popPrev != null ? wrap(st.popPrev) : null;
      moveFocus(prev && prev.isConnected && !el.contains(prev) ? prev : null);
    }
    st.popPrev = null;
  }
  queueToggle(el, oldState, newState, invoker);
}
I.listen.call(document, 'click', e => {
  if (e.defaultPrevented) return;
  const t = e.target;
  let inv = t;
  while (inv && !(inv.nodeType === 1 && (inv.localName === 'button' || inv.localName === 'input') && inv.hasAttribute('popovertarget'))) inv = inv.parentNode;
  if (inv && !inv.hasAttribute('disabled') && (inv.localName === 'button' || /^(button|submit|reset|image)$/i.test(inv.getAttribute('type') || ''))) {
    const target = inv.popoverTargetElement;
    if (target && popoverKind(target) !== null) {
      const action = (inv.getAttribute('popovertargetaction') || '').toLowerCase();
      const open = popoverOpen(target);
      if (action === 'show' ? !open : action === 'hide' ? open : true) setPopover(target, !open, false, inv);
      return;
    }
  }
  let button = t;
  while (button && !(button.nodeType === 1 && button.localName === 'button' && N.getAttr(button[ID], 'commandfor') !== null)) button = button.parentNode;
  if (button && N.getAttr(button[ID], 'disabled') === null) { I.loadChunk('misc'); if (I.runCommand(button)) return; }
  for (let i = autoStack.length - 1; i >= 0; i--) {
    if (t && t.nodeType && autoStack[i].contains(t)) break;
    setPopover(autoStack[i], false, false);
  }
});
// Escape in a search field with something in it empties that first.
function emptiesSearch() {
  const el = wrap(N.focused());
  return !!el && el.localName === 'input' && el.type === 'search' && el.value !== '' && !el.readOnly;
}
I.listen.call(document, 'keydown', e => {
  if (e.key === 'Escape' && !emptiesSearch() && !(I.closeTopWatcher && I.closeTopWatcher(e)) && autoStack.length) setPopover(autoStack[autoStack.length - 1], false, false);
});
defineProps(HTMLElement.prototype, {
  focus(options = undefined) { focusElement(this, !(options && options.preventScroll)); },
  blur() { if (N.focused() === this[ID]) moveFocus(null); },
  click() {
    const id = this[ID];
    if (clicking.has(id)) return;
    if (DISABLEABLE.test(N.name(id)) && formDisabled(id)) return;
    clicking.add(id);
    try {
      I.dispatchClick(this, new PointerEvent('click', { bubbles: true, cancelable: true, composed: true, view: G, pointerId: -1 }));
    } finally {
      clicking.delete(id);
    }
  },
  showPopover(options = undefined) { setPopover(this, true, true, options && I.isA(options.source, 1) ? options.source : null); },
  hidePopover() { setPopover(this, false, true); },
  togglePopover(force) {
    let by;
    if (force !== null && typeof force === 'object') { by = force.source; force = 'force' in force ? !!force.force : undefined; }
    const open = popoverOpen(this);
    const want = force === undefined ? !open : !!force;
    if (want !== open) setPopover(this, want, true, by);
    return popoverOpen(this);
  },
});
// `SVGElement` and its tag-specific subclasses (getBBox, viewBox, CTM …)
// are the `svg` chunk's: every SVG wrapper loads it (see prelude's
// elementProto), so it is available before any member is read.
const htmlClass = (name, tags, init) => {
  if (!init) return;
  const all = I.htmlInits[name] = p => { init(p); if (I.moreMembers) I.moreMembers(name, p); };
  if (HTML_CLASSES[name]) all(HTML_CLASSES[name].prototype);
};
htmlClass('HTMLAnchorElement', ['a'], p => {
  reflect(p, [['href', 'href', 'url'], ['target'], ['download'], ['rel'], ['hreflang'], ['type'], ['referrerPolicy', 'referrerpolicy'], ['ping']]);
  urlParts(p);
  getters(p, { text: [function () { return this.textContent; }, function (v) { this.textContent = v; }], relList: [function () { return memo(this, 'rl', () => tokenList(this, 'rel')); }, function (v) { setAttr(nid(this), 'rel', String(v)); }] });
  defineProps(p, { toString() { return this.href; } });
});
htmlClass('HTMLTrackElement', ['track'], p => {
  reflect(p, [['src', 'src', 'url'], ['srclang'], ['label'], ['default', 'default', 'bool']]);
  getters(p, {
    kind: [function () { return this.track.kind; }, function (v) { setAttr(nid(this), 'kind', v); }],
    track() { I.loadChunk('media'); return I.trackOf(this); },
    readyState() { I.loadChunk('media'); return I.trackState(this); },
  });
  ['NONE', 'LOADING', 'LOADED', 'ERROR'].forEach((k, i) => {
    Object.defineProperty(p, k, { value: i, enumerable: true });
    Object.defineProperty(p.constructor, k, { value: i, enumerable: true });
  });
});
htmlClass('HTMLAreaElement', ['area'], p => { reflect(p, [['href', 'href', 'url'], ['target'], ['alt'], ['coords'], ['shape'], ['download'], ['rel']]); urlParts(p); defineProps(p, { toString() { return this.href; } }); });
htmlClass('HTMLImageElement', ['img'], p => {
  reflect(p, [['src', 'src', 'url'], ['alt'], ['srcset'], ['sizes'], ['useMap', 'usemap'], ['isMap', 'ismap', 'bool'], ['loading'], ['decoding'], ['crossOrigin', 'crossorigin', 'cors'], ['referrerPolicy', 'referrerpolicy'], ['fetchPriority', 'fetchpriority']]);
  getters(p, {
    // Rendered size; an image without a box reports its attribute or
    // natural size.
    width: [function () { const r = rectsOf(nid(this))[0]; if (r) return Math.round(r[2]); const v = parseInt(N.getAttr(nid(this), 'width'), 10); return isNaN(v) ? N.imgState(nid(this))[0] : v; }, function (v) { setAttr(nid(this), 'width', String(v | 0)); }],
    height: [function () { const r = rectsOf(nid(this))[0]; if (r) return Math.round(r[3]); const v = parseInt(N.getAttr(nid(this), 'height'), 10); return isNaN(v) ? N.imgState(nid(this))[1] : v; }, function (v) { setAttr(nid(this), 'height', String(v | 0)); }],
    naturalWidth() { return N.imgState(nid(this))[0]; },
    naturalHeight() { return N.imgState(nid(this))[1]; },
    complete() { return N.imgState(nid(this))[2] !== 1; },
    currentSrc() { return N.imgSource(nid(this)); },
  });
  defineProps(p, {
    // Settles with the current source's load: rejects for no source or a
    // broken one.
    decode() {
      const img = this;
      const settle = (resolve, reject) => {
        const st = N.imgState(nid(img))[2];
        if (st === 2) resolve();
        else if (st !== 1) reject(domErr('EncodingError', 'The source image cannot be decoded.'));
        else return false;
        return true;
      };
      return new Promise((resolve, reject) => queueMicrotask(() => {
        if (settle(resolve, reject)) return;
        const done = () => { I.unlisten.call(img, 'load', done); I.unlisten.call(img, 'error', done); settle(resolve, reject); };
        I.listen.call(img, 'load', done);
        I.listen.call(img, 'error', done);
      }));
    },
  });
});
htmlClass('HTMLScriptElement', ['script'], p => {
  reflect(p, [['src', 'src', 'url'], ['type'], ['defer', 'defer', 'bool'], ['noModule', 'nomodule', 'bool'], ['charset'], ['crossOrigin', 'crossorigin', 'cors'], ['integrity'], ['referrerPolicy', 'referrerpolicy'], ['event'], ['htmlFor', 'for']]);
  getters(p, {
    async: [function () { return N.getAttr(nid(this), 'async') !== null || !N.scriptInOrder(nid(this), false); }, function (v) { N.scriptInOrder(nid(this), true); if (v) setAttr(nid(this), 'async', ''); else removeAttr(nid(this), 'async'); }],
    text: [function () { return N.text(nid(this)); }, function (v) { this.textContent = v; }],
  });
  defineProps(p.constructor, { supports(t) { return t === 'classic' || t === 'module' || t === 'importmap'; } });
});
htmlClass('HTMLLinkElement', ['link'], p => {
  reflect(p, [['href', 'href', 'url'], ['rel'], ['type'], ['media'], ['as'], ['hreflang'], ['crossOrigin', 'crossorigin', 'cors'], ['integrity'], ['sizes'], ['disabled', 'disabled', 'bool'], ['referrerPolicy', 'referrerpolicy']]);
  getters(p, { relList: [function () { return memo(this, 'rl', () => tokenList(this, 'rel')); }, function (v) { setAttr(nid(this), 'rel', String(v)); }], sheet() { return wc().sheetOf(this); } });
});
htmlClass('HTMLStyleElement', ['style'], p => { reflect(p, [['media'], ['type'], ['disabled', 'disabled', 'bool']]); getters(p, { sheet() { return wc().sheetOf(this); } }); });
htmlClass('HTMLSlotElement', ['slot'], p => {
  reflect(p, [['name']]);
  defineProps(p, {
    assignedNodes(o) { return wc().assignedNodes(this, o, false); },
    assignedElements(o) { return wc().assignedNodes(this, o, true); },
    assign(...nodes) {
      for (const n of nodes) if (n === null || typeof n !== 'object' || !(ID in n) || (n.nodeType !== 1 && n.nodeType !== 3)) throw new TypeError("Failed to execute 'assign' on 'HTMLSlotElement': The provided value is not of type '(Element or Text)'.");
      wc().assignTo(this, nodes);
    },
  });
});
htmlClass('HTMLMetaElement', ['meta'], p => reflect(p, [['name'], ['content'], ['httpEquiv', 'http-equiv'], ['media']]));
htmlClass('HTMLBaseElement', ['base'], p => reflect(p, [['href', 'href', 'url'], ['target']]));
htmlClass('HTMLTitleElement', ['title'], p => getters(p, { text: [function () { return this.textContent; }, function (v) { this.textContent = v; }] }));
// The windows of the elements that hold a frame (`<object>` and `<embed>`
// only for PDFs), and the SVG document in one.
const framed = el => { const id = nid(el); return id != null && el.isConnected && N.frameList().some(e => e.element === id) ? wc().frameWindow(el) : null; };
const documentIn = w => { if (!w) return null; try { return w.document ?? null; } catch (_) { return null; } };
const svgDocument = { getSVGDocument() { const d = documentIn(this.localName === 'iframe' ? this.contentWindow : framed(this)); return d && d.documentElement && d.documentElement.namespaceURI === I.NS[1] ? d : null; } };
const frameMembers = { contentWindow() { return framed(this); }, contentDocument() { return documentIn(framed(this)); } };
I.frameMembers = p => getters(p, frameMembers);
htmlClass('HTMLFrameElement', ['frame'], p => getters(p, frameMembers));
htmlClass('HTMLIFrameElement', ['iframe'], p => {
  defineProps(p, svgDocument);
  reflect(p, [['src', 'src', 'url'], ['srcdoc'], ['name'], ['width'], ['height'], ['allow'], ['loading'], ['referrerPolicy', 'referrerpolicy'], ['allowFullscreen', 'allowfullscreen', 'bool']]);
  getters(p, { featurePolicy() { return policyOf(this, nid(this)); }, sandbox: [function () { return memo(this, 'sb', () => tokenList(this, 'sandbox')); }, function (v) { setAttr(nid(this), 'sandbox', String(v)); }], contentWindow() { return wc().frameWindow(this); }, contentDocument() { const w = wc().frameWindow(this); if (!w) return null; try { return w.document ?? null; } catch (_) { return null; } } });
});
htmlClass('HTMLCanvasElement', ['canvas'], p => {
  // Width/height reflect as unsigned long (the bitmap dimensions); setting
  // either resets the bitmap and the context state (HTML §4.12.5.1).
  const dim = (el, name, def) => { const raw = N.getAttr(nid(el), name); if (raw == null) return def; const m = /^[ \t\n\f\r]*\+?([0-9]+)/.exec(raw); return m && +m[1] <= 0x7fffffff ? +m[1] : def; };
  const size = (el, name, def, v) => { if (I.canvasOwned) I.canvasOwned(el, name); v = Math.trunc(+v) >>> 0; setAttr(nid(el), name, String(v > 0x7fffffff ? def : v)); };
  getters(p, {
    width: [function () { return dim(this, 'width', 300); }, function (v) { size(this, 'width', 300, v); }],
    height: [function () { return dim(this, 'height', 150); }, function (v) { size(this, 'height', 150, v); }],
  });
  defineProps(p, {
    getContext(type, opts) { I.loadChunk('canvas'); return I.canvasContext(this, arguments.length, type, opts); },
    toDataURL(type, quality) { I.loadChunk('canvas'); return I.canvasToDataURL(this, type, quality); },
    toBlob(cb, type, quality) { I.loadChunk('canvas'); return I.canvasToBlob(this, arguments.length, cb, type, quality); },
    transferControlToOffscreen() { I.loadChunk('canvas'); return I.canvasTransferControl(this); },
    captureStream(...args) { I.loadChunk('mstream'); return I.mstream.captureCanvas(this, args); },
  });
  I.fixLengths(p, 'getContext:1 toBlob:1 toDataURL:0');
});
// `<video>`/`<audio>` members live in the `media` chunk (loaded on first
// use; see `htmlClass` in the prelude).
htmlClass('HTMLSourceElement', ['source'], p => reflect(p, [['src', 'src', 'url'], ['srcset'], ['sizes'], ['media'], ['type']]));
htmlClass('HTMLTemplateElement', ['template'], p => {
  getters(p, { content() { return memo(this, 'tc', () => wrap(N.content(this[ID]))); } });
});
htmlClass('HTMLDetailsElement', ['details'], p => reflect(p, [['open', 'open', 'bool'], ['name']]));
// <dialog> (HTML §4.11.4): `showModal()` puts it in the top layer with a
// `::backdrop` that makes the rest of the document inert (layout + hit
// testing, `:modal`), moves focus into it and restores focus on close;
// Escape requests close (`cancel`); `<form method=dialog>` closes it.
const modalStack = [];
function dialogFocus(dlg) {
  // The first `autofocus` descendant, else the first that takes focus from a
  // click (`tabindex=-1` and what the user can scroll, too).
  let target = null, auto = null;
  for (const el of dlg.querySelectorAll('*')) {
    if (N.focusTarget(nid(el), focusable(el)) == null) continue;
    if (N.getAttr(el[ID], 'autofocus') !== null) { auto = el; break; }
    target ??= el;
  }
  target = auto || target;
  moveFocus(target || dlg);
}
function openDialog(dlg, modal) {
  if (N.getAttr(dlg[ID], 'open') !== null) {
    if (modal && !popN().modal(dlg[ID], -1)) throw domErr('InvalidStateError', "Failed to execute 'showModal' on 'HTMLDialogElement': The dialog is already open as a non-modal dialog, and therefore cannot be opened as a modal dialog.");
    return;
  }
  if (modal && !dlg.isConnected) throw domErr('InvalidStateError', "Failed to execute 'showModal' on 'HTMLDialogElement': The element is not in a Document.");
  if (!dispatch(dlg, new ToggleEvent('beforetoggle', { oldState: 'closed', newState: 'open', cancelable: true }))) return;
  const st = ownState(dlg);
  st.prevFocus = N.focused();
  I.setAttr(dlg[ID], 'open', '');
  if (modal) {
    popN().modal(dlg[ID], 1);
    modalStack.push(dlg);
    if (!I.dialogKeys) {
      I.dialogKeys = true;
      I.listen.call(document, 'keydown', e => {
        const top = modalStack[modalStack.length - 1];
        if (e.key !== 'Escape' || !top || e.defaultPrevented || emptiesSearch() || (I.closeTopWatcher && I.closeTopWatcher(e))) return;
        e.preventDefault();
        requestDialogClose(top, undefined);
      });
    }
  }
  queueToggle(dlg, 'closed', 'open');
  dialogFocus(dlg);
}
function closeDialog(dlg, rv) {
  if (N.getAttr(dlg[ID], 'open') === null) return;
  dispatch(dlg, new ToggleEvent('beforetoggle', { oldState: 'open', newState: 'closed' }));
  const st = ownState(dlg);
  const wasModal = popN().modal(dlg[ID], -1);
  I.removeAttr(dlg[ID], 'open');
  if (wasModal) popN().modal(dlg[ID], 0);
  const i = modalStack.indexOf(dlg);
  if (i >= 0) modalStack.splice(i, 1);
  if (rv !== undefined) st.rv = String(rv);
  // Focus returns to where it was when the dialog opened; from outside a
  // dialog that was not modal it stays where it is.
  const f = N.focused();
  const prev = st.prevFocus != null ? wrap(st.prevFocus) : null;
  st.prevFocus = null;
  if (wasModal || (f != null && (f === dlg[ID] || dlg.contains(wrap(f))))) {
    if (prev && prev.isConnected && prev !== dlg && !dlg.contains(prev)) moveFocus(prev);
    else moveFocus(null);
  }
  setTimeout(() => dispatch(dlg, new Event('close')), 0);
  queueToggle(dlg, 'open', 'closed');
}
function requestDialogClose(dlg, rv) {
  if (N.getAttr(dlg[ID], 'open') === null) return;
  if (dispatch(dlg, new Event('cancel', { cancelable: true }))) closeDialog(dlg, rv);
}
// The page submitted `form` with method=dialog (`submitter` may set the
// return value): close its dialog.
I.overlayActions = { setPopover, popoverOpen, popoverKind, openDialog, closeDialog, requestDialogClose, count: () => modalStack.length + autoStack.length };
I.dialogSubmit = (form, submitterId) => {
  const submitter = submitterId == null ? null : wrap(submitterId);
  const method = (submitter && submitter.getAttribute('formmethod')) || form.getAttribute('method') || '';
  if (method.toLowerCase() !== 'dialog') return;
  let d = form;
  while (d && !(d.nodeType === 1 && d.localName === 'dialog')) d = d.parentNode;
  if (!d) return;
  const rv = submitter && (submitter.localName === 'button' || submitter.localName === 'input') ? submitter.value : undefined;
  closeDialog(d, rv);
};
htmlClass('HTMLDialogElement', ['dialog'], p => {
  reflect(p, [['open', 'open', 'bool']]);
  getters(p, { returnValue: [function () { return ownState(this).rv || ''; }, function (v) { ownState(this).rv = String(v); }] });
  defineProps(p, {
    show() { openDialog(this, false); },
    showModal() { openDialog(this, true); },
    close(rv) { closeDialog(this, rv); },
    requestClose(rv) { requestDialogClose(this, rv); },
  });
});
htmlClass('HTMLTableCellElement', ['td', 'th'], p => reflect(p, [['colSpan', 'colspan', 'int', 1], ['rowSpan', 'rowspan', 'int', 1], ['headers'], ['scope'], ['abbr']]));
htmlClass('HTMLTableElement', ['table'], p => {
  getters(p, {
    rows() { const id = nid(this); return liveElements(() => N.byTag(id, 'tr')); },
    tBodies() { const id = nid(this); return liveElements(() => N.elementChildIds(id).filter(c => N.name(c) === 'tbody')); },
    tHead() { return this.querySelector(':scope > thead'); },
    tFoot() { return this.querySelector(':scope > tfoot'); },
    caption() { return this.querySelector(':scope > caption'); },
  });
});
htmlClass('HTMLTableRowElement', ['tr'], p => getters(p, {
  cells() { const id = nid(this); return liveElements(() => N.elementChildIds(id).filter(c => /^t[dh]$/.test(N.name(c)))); },
  rowIndex() { const t = this.closest('table'); return t ? [...t.rows].indexOf(this) : -1; },
}));
htmlClass('HTMLTableSectionElement', ['thead', 'tbody', 'tfoot'], p => getters(p, { rows() { const id = nid(this); return liveElements(() => N.elementChildIds(id).filter(c => N.name(c) === 'tr')); } }));
htmlClass('HTMLOListElement', ['ol'], p => reflect(p, [['start', 'start', 'int', 1], ['reversed', 'reversed', 'bool'], ['type']]));
htmlClass('HTMLLIElement', ['li'], p => reflect(p, [['value', 'value', 'int', 0]]));
htmlClass('HTMLProgressElement', ['progress'], p => reflect(p, [['value', 'value', 'int', 0], ['max', 'max', 'int', 1]]));
htmlClass('HTMLEmbedElement', ['embed'], p => { reflect(p, [['src', 'src', 'url'], ['type'], ['width'], ['height']]); defineProps(p, svgDocument); });
I.svgDocument = svgDocument;
htmlClass('HTMLQuoteElement', ['blockquote', 'q'], p => reflect(p, [['cite', 'cite', 'url']]));
htmlClass('HTMLModElement', ['ins', 'del'], p => reflect(p, [['cite', 'cite', 'url'], ['dateTime', 'datetime']]));
htmlClass('HTMLTimeElement', ['time'], p => reflect(p, [['dateTime', 'datetime']]));
htmlClass('HTMLDataElement', ['data'], p => reflect(p, [['value']]));
htmlClass('HTMLMeterElement', ['meter'], p => reflect(p, [['value', 'value', 'int', 0], ['min', 'min', 'int', 0], ['max', 'max', 'int', 1]]));
const { adopt, HTMLDocument, liveNodes, UIEvent, MouseEvent, KeyboardEvent, CustomEvent, ErrorEvent, PopStateEvent, HashChangeEvent, InputEvent,
  WheelEvent, MessageEvent, ProgressEvent, docScope } = I;
const Document = Object.getPrototypeOf(HTMLDocument.prototype).constructor;
// `[families, weight, style]` of a `font` shorthand.
const fontParts = font => {
  const style = I.make('i').style;
  style.font = font;
  if (!style.fontFamily) throw domErr('SyntaxError', `Could not resolve '${font}' as a font.`);
  return [style.fontFamily, { normal: 400, bold: 700, bolder: 700, lighter: 100 }[style.fontWeight] || +style.fontWeight || 400, style.fontStyle];
};
//# part fonts
// Script fonts (CSS Font Loading): a face's source (CSS `src` text or font
// bytes) loads on `load()` (or at once for bytes); the font takes effect
// for the document or worker once it is loaded and in its `fonts`.
const faceBody = k => `font-family: ${JSON.stringify(k.family)}; src: ${k.bytes || k.source == null ? 'url(data:,)' : k.source}; font-style: ${k.style}; font-weight: ${k.weight}; unicode-range: ${k.unicodeRange}`;
const fontFaces = new Set();
const registerFace = k => { if (k.data && !k.registered) k.registered = N.addFontFace(faceBody(k), k.data); };
async function loadFace(face) {
  const k = face[KEY];
  try {
    let data = k.bytes;
    if (!data) {
      const urls = N.fontFaceUrls(faceBody(k));
      I.loadChunk('net');
      if (!urls.length) throw domErr('SyntaxError', 'Could not parse the font source.');
      for (const u of urls) {
        try { const r = await I.fetchFont(u); if (r.ok) { data = await r.arrayBuffer(); break; } } catch (e) {}
      }
      if (!data) throw domErr('NetworkError', 'A network error occurred.');
    }
    k.data = data;
    if (fontFaces.has(face)) registerFace(k);
    k.status = 'loaded';
    k.resolve(face);
  } catch (e) {
    k.status = 'error';
    k.reject(e);
  }
  if (fontFaces.has(face)) { settledFaces.push(face); noteFonts(); }
}
class FontFace {
  constructor(family, source, descriptors) {
    if (arguments.length < 2) throw new TypeError("Failed to construct 'FontFace': 2 arguments required.");
    descriptors = descriptors || {};
    const bytes = typeof source === 'string' ? null : source instanceof ArrayBuffer || ArrayBuffer.isView(source) ? source : null;
    const k = this[KEY] = { family: String(family), source: bytes ? null : String(source), bytes, status: 'unloaded',
      style: descriptors.style || 'normal', weight: descriptors.weight || 'normal',
      stretch: descriptors.stretch || 'normal', unicodeRange: descriptors.unicodeRange || 'U+0-10FFFF',
      featureSettings: descriptors.featureSettings || 'normal', variationSettings: descriptors.variationSettings || 'normal',
      display: descriptors.display || 'auto', ascentOverride: descriptors.ascentOverride || 'normal',
      descentOverride: descriptors.descentOverride || 'normal', lineGapOverride: descriptors.lineGapOverride || 'normal', sizeAdjust: descriptors.sizeAdjust || '100%' };
    k.promise = new Promise((res, rej) => { k.resolve = res; k.reject = rej; });
    // A failed load rejects `loaded` without an unhandled rejection.
    k.promise.catch(() => {});
    if (bytes) { k.status = 'loading'; loadFace(this); }
  }
  load() {
    const k = this[KEY];
    if (k.status === 'unloaded') {
      if (k.css) {
        const first = parseInt(k.unicodeRange.slice(2), 16) || 32;
        N.matchFontFaces(k.family, parseInt(k.weight, 10) || 400, k.style, String.fromCodePoint(first), true);
        allFaces();
      } else { k.status = 'loading'; loadFace(this); }
    }
    return k.promise;
  }
}
// Descriptors: a value the `@font-face` rule would drop is a syntax error.
const FACE_FIELDS = { family: 'font-family', style: 'font-style', weight: 'font-weight', stretch: 'font-stretch', unicodeRange: 'unicode-range', featureSettings: 'font-feature-settings', variationSettings: 'font-variation-settings', display: 'font-display', ascentOverride: 'ascent-override', descentOverride: 'descent-override', lineGapOverride: 'line-gap-override', sizeAdjust: 'size-adjust' };
getters(FontFace.prototype, Object.fromEntries(Object.keys(FACE_FIELDS).map(k => [k, [function () { return this[KEY][k]; }, function (v) {
  const s = this[KEY];
  v = String(v);
  if (k !== 'family') {
    const text = v.trim();
    if (!text || /[;{}]/.test(text)) throw domErr('SyntaxError', `Failed to set the '${k}' property on 'FontFace': Failed to set '${v}' as a property value.`);
    v = text;
  }
  if (s[k] === v) return;
  s[k] = v;
  // A face in use is found by the new values.
  if (s.registered) { s.registered = false; registerFace(s); }
}]])));
getters(FontFace.prototype, {
  status() { return this[KEY].status; },
  loaded() { return this[KEY].promise; },
});
// The document's `@font-face` rules as (CSS-connected) faces, one object
// per rule, before the script-added ones.
const cssFaces = new Map();
const allFaces = () => {
  const out = [], seen = new Map();
  for (const [family, style, weight, unicodeRange, status] of N.cssFontFaces()) {
    let key = family + '|' + style + '|' + weight + '|' + unicodeRange;
    const n = seen.get(key) || 0;
    seen.set(key, n + 1);
    key += '|' + n;
    let f = cssFaces.get(key);
    if (!f) {
      f = Object.create(FontFace.prototype);
      const k = f[KEY] = { family, style, weight, unicodeRange, stretch: 'normal', featureSettings: 'normal', variationSettings: 'normal',
        display: 'auto', ascentOverride: 'normal', descentOverride: 'normal', lineGapOverride: 'normal', sizeAdjust: '100%', status: 'unloaded', css: true };
      k.promise = new Promise((res, rej) => { k.resolve = res; k.reject = rej; });
      k.promise.catch(() => {});
      cssFaces.set(key, f);
    }
    const k = f[KEY];
    if (k.status !== status) {
      k.status = status;
      if (status === 'loaded') k.resolve(f);
      if (status === 'error') k.reject(domErr('NetworkError', 'A network error occurred.'));
      if (status !== 'loading') settledFaces.push(f);
    }
    out.push(f);
  }
  for (const f of fontFaces) out.push(f);
  return out;
};
const FontFaceSetLoadEvent = I.evClass(Event, 'FontFaceSetLoadEvent', { fontfaces: [] });
class FontFaceSet extends EventTarget { constructor() { illegal(); } }
const anyLoading = () => allFaces().some(f => f[KEY].status === 'loading');
// Faces that loaded or failed since the last `loadingdone`.
let settledFaces = [];
// `ready`: a promise, and `done` once it is resolved.
let fontsReady = null;
// Tells the page when nothing loads any more.
const noteFonts = () => {
  if (anyLoading()) return;
  const settled = settledFaces;
  settledFaces = [];
  if (settled.length) {
    const tell = (type, status) => {
      const fontfaces = settled.filter(f => f[KEY].status === status);
      if (fontfaces.length || type === 'loadingdone') dispatch(fontFaceSet, new FontFaceSetLoadEvent(type, { fontfaces }));
    };
    tell('loadingdone', 'loaded');
    tell('loadingerror', 'error');
  }
  if (fontsReady && !fontsReady.done) { fontsReady.done = true; fontsReady.resolve(fontFaceSet); }
};
let fontsAsked = false;
I.fontsChanged = () => { if (fontsAsked) noteFonts(); };
getters(FontFaceSet.prototype, {
  status() { return anyLoading() ? 'loading' : 'loaded'; },
  size() { return N.cssFontFaces().length + fontFaces.size; },
  ready() {
    const busy = anyLoading();
    if (!fontsReady || (fontsReady.done && busy)) {
      fontsReady = { done: !busy };
      fontsReady.promise = new Promise(r => { fontsReady.resolve = r; });
      if (!busy) fontsReady.resolve(fontFaceSet);
    }
    return fontsReady.promise;
  },
});
// The faces of the set that `text` in `font` uses.
const facesFor = (font, text, load) => {
  const [families, weight, style] = fontParts(String(font));
  const used = N.matchFontFaces(families, weight, style, text === undefined ? ' ' : String(text), load);
  const names = families.split(',').map(n => n.trim().replace(/^["']|["']$/g, '').toLowerCase());
  const faces = allFaces();
  return used.map(i => faces[i]).concat([...fontFaces].filter(f => names.includes(f[KEY].family.toLowerCase())));
};
defineProps(FontFaceSet.prototype, {
  check(font, text) { return facesFor(font, text, false).every(f => f[KEY].status === 'loaded'); },
  async load(font, text) { return Promise.all(facesFor(font, text, true).map(f => f[KEY].css ? f[KEY].promise : f.load())); },
  add(face) {
    if (!(face instanceof FontFace)) throw new TypeError("Failed to execute 'add' on 'FontFaceSet': parameter 1 is not of type 'FontFace'.");
    if (face[KEY].css) return this;
    fontFaces.add(face);
    const k = face[KEY];
    if (k.status === 'loaded') registerFace(k);
    // Chrome loads an added face when text uses its family; load it now.
    else if (k.status === 'unloaded') face.load();
    return this;
  },
  delete(face) { return fontFaces.delete(face); },
  has(face) { return fontFaces.has(face) || (face instanceof FontFace && !!face[KEY].css && allFaces().includes(face)); },
  clear() { fontFaces.clear(); },
  forEach(cb, self) { for (const f of allFaces()) cb.call(self, f, f, this); },
  entries() { return allFaces().map(f => [f, f])[Symbol.iterator](); },
  keys() { return allFaces()[Symbol.iterator](); },
  values() { return allFaces()[Symbol.iterator](); },
});
Object.defineProperty(FontFaceSet.prototype, Symbol.iterator, { value: FontFaceSet.prototype.values, writable: true, configurable: true });
Object.defineProperty(FontFaceSet.prototype, Symbol.toStringTag, { value: 'FontFaceSet', configurable: true });
for (const ev of ['loading', 'loadingdone', 'loadingerror']) {
  Object.defineProperty(FontFaceSet.prototype, 'on' + ev, I.onAttr(ev));
}
const fontFaceSet = Object.create(FontFaceSet.prototype);
//# end part
// TreeWalker / NodeIterator (DOM §6.1–6.2) over wrappers.
const WALK = Symbol('walk');
function filterNode(w, n) {
  const s = w[WALK];
  if (s.active) throw domErr('InvalidStateError', 'The filter is already running.');
  if (!(s.whatToShow & (1 << (n.nodeType - 1)))) return 3;
  const f = s.filter;
  if (f === null) return 1;
  s.active = true;
  try { return Number(typeof f === 'function' ? f.call(null, n) : f.acceptNode(n)); } finally { s.active = false; }
}
function walkState(C, root, whatToShow, filter) {
  if (!I.isA(root)) throw new TypeError("parameter 1 is not of type 'Node'.");
  const w = Object.create(C.prototype);
  w[WALK] = { root, whatToShow: whatToShow >>> 0, filter: filter == null ? null : filter, active: false, current: root, ref: root, before: true };
  return w;
}
class TreeWalker {
  constructor() { illegal(); }
  get root() { return this[WALK].root; }
  get whatToShow() { return this[WALK].whatToShow; }
  get filter() { return this[WALK].filter; }
  get currentNode() { return this[WALK].current; }
  set currentNode(n) {
    if (!I.isA(n)) throw new TypeError("Failed to set the 'currentNode' property: not a Node.");
    this[WALK].current = n;
  }
  parentNode() {
    const s = this[WALK];
    let n = s.current;
    while (n && n !== s.root) {
      n = n.parentNode;
      if (n && filterNode(this, n) === 1) { s.current = n; return n; }
    }
    return null;
  }
  _children(first) {
    const s = this[WALK];
    let n = first ? s.current.firstChild : s.current.lastChild;
    while (n) {
      const r = filterNode(this, n);
      if (r === 1) { s.current = n; return n; }
      if (r === 3) {
        const c = first ? n.firstChild : n.lastChild;
        if (c) { n = c; continue; }
      }
      while (n) {
        const sib = first ? n.nextSibling : n.previousSibling;
        if (sib) { n = sib; break; }
        const p = n.parentNode;
        if (p === null || p === s.root || p === s.current) return null;
        n = p;
      }
    }
    return null;
  }
  firstChild() { return walker_children.call(this, true); }
  lastChild() { return walker_children.call(this, false); }
  _siblings(next) {
    const s = this[WALK];
    let n = s.current;
    if (n === s.root) return null;
    for (;;) {
      let sib = next ? n.nextSibling : n.previousSibling;
      while (sib) {
        n = sib;
        const r = filterNode(this, n);
        if (r === 1) { s.current = n; return n; }
        sib = next ? n.firstChild : n.lastChild;
        if (r === 2 || !sib) sib = next ? n.nextSibling : n.previousSibling;
      }
      n = n.parentNode;
      if (n === null || n === s.root) return null;
      if (filterNode(this, n) === 1) return null;
    }
  }
  nextSibling() { return walker_siblings.call(this, true); }
  previousSibling() { return walker_siblings.call(this, false); }
  previousNode() {
    const s = this[WALK];
    let n = s.current;
    while (n !== s.root) {
      let sib = n.previousSibling;
      while (sib) {
        n = sib;
        let r = filterNode(this, n);
        while (r !== 2 && n.lastChild) { n = n.lastChild; r = filterNode(this, n); }
        if (r === 1) { s.current = n; return n; }
        sib = n.previousSibling;
      }
      if (n === s.root || n.parentNode === null) return null;
      n = n.parentNode;
      if (filterNode(this, n) === 1) { s.current = n; return n; }
    }
    return null;
  }
  nextNode() {
    const s = this[WALK];
    let n = s.current, r = 1;
    for (;;) {
      while (r !== 2 && n.firstChild) {
        n = n.firstChild;
        r = filterNode(this, n);
        if (r === 1) { s.current = n; return n; }
      }
      let t = n;
      for (;;) {
        if (t === null || t === s.root) return null;
        if (t.nextSibling) { n = t.nextSibling; break; }
        t = t.parentNode;
      }
      r = filterNode(this, n);
      if (r === 1) { s.current = n; return n; }
    }
  }
}
class NodeIterator {
  constructor() { illegal(); }
  get root() { return this[WALK].root; }
  get whatToShow() { return this[WALK].whatToShow; }
  get filter() { return this[WALK].filter; }
  get referenceNode() { return this[WALK].ref; }
  get pointerBeforeReferenceNode() { return this[WALK].before; }
  _traverse(next) {
    const s = this[WALK];
    let n = s.ref, before = s.before;
    for (;;) {
      if (next) {
        if (!before) {
          let f = n.firstChild;
          if (!f) {
            let t = n;
            for (;;) {
              if (t === s.root || t === null) { f = null; break; }
              if (t.nextSibling) { f = t.nextSibling; break; }
              t = t.parentNode;
            }
          }
          if (!f) return null;
          n = f;
        } else before = false;
      } else if (before) {
        if (n === s.root) return null;
        let p = n.previousSibling;
        if (p) { while (p.lastChild) p = p.lastChild; n = p; } else n = n.parentNode;
        if (!n) return null;
      } else before = true;
      if (filterNode(this, n) === 1) break;
    }
    s.ref = n;
    s.before = before;
    return n;
  }
  nextNode() { return walker_traverse.call(this, true); }
  previousNode() { return walker_traverse.call(this, false); }
  detach() {}
}
// (Helpers, not members.)
const { _children: walker_children, _siblings: walker_siblings } = TreeWalker.prototype, { _traverse: walker_traverse } = NodeIterator.prototype;
delete TreeWalker.prototype._children; delete TreeWalker.prototype._siblings; delete NodeIterator.prototype._traverse;
I.TreeWalker = TreeWalker;
I.NodeIterator = NodeIterator;
function treeWalker(root, whatToShow, filter) { return walkState(TreeWalker, root, whatToShow, filter); }
function nodeIterator(root, whatToShow, filter) { return walkState(NodeIterator, root, whatToShow, filter); }
function NodeFilter() { illegal(); }
for (const [k, value] of Object.entries({ FILTER_ACCEPT: 1, FILTER_REJECT: 2, FILTER_SKIP: 3, SHOW_ALL: 0xffffffff, SHOW_ELEMENT: 1, SHOW_ATTRIBUTE: 2, SHOW_TEXT: 4, SHOW_CDATA_SECTION: 8, SHOW_PROCESSING_INSTRUCTION: 64, SHOW_COMMENT: 128, SHOW_DOCUMENT: 256, SHOW_DOCUMENT_TYPE: 512, SHOW_DOCUMENT_FRAGMENT: 1024 })) Object.defineProperty(NodeFilter, k, { value, enumerable: true });

// A document created by DOMImplementation/DOMParser: a detached fragment
// holding <html><head><body>, presented through the Document interface.
// (`type`: its content type, unless `text/html`.)
function liteDocument(title, type = '') {
  const f = N.createFragment();
  N.markDocument(f, type);
  N.wrap(f);
  const d = liteWrapper(f);
  if (title === null) return d;
  const html = N.createElement('html', 0);
  N.insert(f, html, null, false);
  N.insert(html, N.createElement('head', 0), null, false);
  N.insert(html, N.createElement('body', 0), null, false);
  if (title !== undefined) d.title = title;
  return d;
}
// The document object of the marked fragment `f` (again, when a node outlived
// the first one).
function liteWrapper(f) {
  const type = N.getAttr(f, '#doc');
  if (type) I.loadChunk('xml');
  const d = Object.create((type ? I.XMLDocument : HTMLDocument).prototype);
  adopt(f, d, false);
  if (!I.owners) I.owners = new WeakMap();
  // Nodes it creates are its own.
  const P = Document.prototype;
  const own = (k, f) => Object.defineProperty(d, k, { value(...a) { return I.own(d, f.apply(d, a)); }, writable: true, configurable: true });
  for (const k of ['createElementNS', 'createTextNode', 'createComment', 'createDocumentFragment', 'createCDATASection', 'createProcessingInstruction']) own(k, P[k]);
  // In an XML document `createElement` keeps the name's case.
  own('createElement', type ? name => I.createXmlElement(type, name) : P.createElement);
  const fixed = { readyState: 'complete', location: null };
  if (type) fixed.contentType = type;
  for (const k of Object.keys(fixed)) Object.defineProperty(d, k, { value: fixed[k], configurable: true });
  return d;
}
// Documents without a response or a string to parse.
I.blankDocument = d => { for (const k of ['URL', 'documentURI']) Object.defineProperty(d, k, { value: 'about:blank', configurable: true }); return d; };
I.setHTMLUnsafe = (node, html) => { const id = N.content(nid(node)); I.replaceChildrenWith(id, () => N.setInnerHTML(id, html, true)); if (I.shadowsMade) I.shadowsMade(); };
I.getHTML = (node, options, on) => {
  if (options === null || typeof options !== 'object') { if (options != null) throw new TypeError(`Failed to execute 'getHTML' on '${on}': The provided value is not of type 'GetHTMLOptions'.`); options = {}; }
  const { serializableShadowRoots = false, shadowRoots = [] } = options, roots = [];
  I.loadChunk('wc');
  for (const r of shadowRoots) {
    if (!I.isA(r, 11)) throw new TypeError(`Failed to execute 'getHTML' on '${on}': Failed to read the 'shadowRoots' property from 'GetHTMLOptions': Failed to convert value to 'ShadowRoot'.`);
    roots.push(nid(r));
  }
  return N.getHTML(N.content(nid(node)), !!serializableShadowRoots, roots);
};
I.parseHTML = html => {
  if (I.sink) html = I.sink.html(html, 'Document', 'parseHTMLUnsafe');
  const d = liteDocument(), root = N.elementChildIds(d[ID])[0];
  I.replaceChildrenWith(root, () => N.setInnerHTML(root, String(html), true));
  return d;
};
I.liteWrapper = liteWrapper;
// Node documents of script-created documents (`createDocument`,
// `DOMParser`, `createHTMLDocument`): the tree's document, else the one
// that created (or cloned/imported) the node.
I.own = (doc, w) => {
  if (doc && doc !== document) (I.owners || (I.owners = new WeakMap())).set(w, doc);
  else if (I.owners) I.owners.delete(w);
  return w;
};
I.ownerOf = (node, id) => {
  if (N.inTemplate(id)) return I.inertDoc || (I.inertDoc = liteDocument(null));
  const a = N.ancestors(id), root = a.length ? wrap(a[a.length - 1]) : node;
  if (root === document) return document;
  if (I.isA(root, 9)) return root;
  return I.owners && (I.owners.get(node) || I.owners.get(root)) || document;
};
I.liteDocument = liteDocument;
// The names an HTMLCollection has members for: ids, and `name`s of HTML
// elements.
I.namesOf = list => {
  const names = new Set();
  for (const el of list) {
    const id = N.getAttr(el, 'id'), name = !N.ns(el) && N.getAttr(el, 'name');
    if (id) names.add(id);
    if (name) names.add(name);
  }
  return [...names];
};
// The base URL of a node's document: its first `<base href>`, else its URL.
I.baseOf = node => {
  const doc = node.nodeType === 9 ? node : node.ownerDocument;
  if (!doc || doc === document) return N.baseUrl();
  const base = N.byTag(doc[ID], 'base').find(id => N.getAttr(id, 'href') !== null);
  if (base === undefined) return doc.URL;
  try { return new I.ours.URL(N.getAttr(base, 'href'), doc.URL).href; } catch { return doc.URL; }
};
// A copy of a document: its own of the same type, with copies of its children.
I.cloneDocument = (doc, deep) => {
  const type = doc.contentType, d = liteDocument(null, type === 'text/html' ? '' : type);
  for (const k of ['URL', 'documentURI']) Object.defineProperty(d, k, { value: doc.URL, configurable: true });
  if (deep) for (const c of N.childIds(doc[ID])) d.appendChild(wrap(N.clone(c, true)));
  return d;
};
// `new Document()`: an empty XML document that is no `XMLDocument`.
I.newDocument = () => Object.setPrototypeOf(I.blankDocument(liteDocument(null, 'application/xml')), Document.prototype);
// CSSOM and timeline of the document (`wc` chunk).
defineProps(Document.prototype, {
  getElementsByName(name) { const s = I.docScope(this); name = String(name); return I.liveNodes(() => N.byTag(s, '*').filter(id => N.getAttr(id, 'name') === name)); },
  hasFocus() { return I.hasFocus(); },
  // (The chunk with the animations puts its own here.)
  getAnimations() { wc(); return this.getAnimations(); },
});
// What script learns of text fragments: that there are any.
const fragmentDirectives = new WeakMap();
const policyOf = (o, id) => memo(o, 'fp', () => { I.loadChunk('misc'); return I.featurePolicyOf(id); });
getters(Document.prototype, { featurePolicy() { return policyOf(this, null); } });
getters(Document.prototype, { fragmentDirective() { let d = fragmentDirectives.get(this); if (!d) fragmentDirectives.set(this, d = Object.create(I.ours.FragmentDirective.prototype)); return d; } });
getters(Document.prototype, {
  // (An `about:blank` document has its creator's.)
  // Setting it changes nothing: documents share a realm by origin only
  // (Chrome's origin-keyed agent clusters).
  domain: [function () { const u = N.urlParse(N.origin(), null); return u ? u[I.URLI.hostname] : ''; }, function (v) {
    v = String(v).toLowerCase();
    const own = this.domain, fail = why => { throw domErr('SecurityError', `Failed to set the 'domain' property on 'Document': ${why}`); };
    if (!own) fail('Assignment is forbidden for this document.');
    if (v !== own && (!v || !own.endsWith('.' + v))) fail(`'${v}' is not a suffix of '${own}'.`);
    if (v !== own && !v.includes('.')) fail(`'${v}' is a top-level domain.`);
  }],
  referrer() { return this === I.document ? N.docReferrer() : ''; },
  ...Object.fromEntries(['characterSet', 'charset', 'inputEncoding'].map(k => [k, function () { return this === document ? N.charset() : 'UTF-8'; }])),
  contentType() { return this === document ? N.contentType() : 'text/html'; },
  styleSheets() { return wc().styleSheets(this); },
  adoptedStyleSheets: [function () { return wc().adopted(this); }, function (v) { wc().setAdopted(this, v); }],
  timeline() { return wc().timeline; },
});
class DOMImplementation { constructor() { illegal(); } }
Object.defineProperty(DOMImplementation.prototype, Symbol.toStringTag, { value: 'DOMImplementation', configurable: true });
// Members on the prototype, as in Chrome: Transcend's airgap.js (Notion)
// captures `DOMImplementation.prototype.createHTMLDocument` at startup.
defineProps(DOMImplementation.prototype, {
  createHTMLDocument(title) {
    const d = liteDocument(title === undefined ? undefined : String(title));
    N.insert(d[ID], xmlN().doctype('html', '', ''), N.first(d[ID]), false);
    return I.blankDocument(d);
  },
  // An XML document: no `<html>` skeleton, and the document element only
  // when a name is given (draw.io's `mxUtils.createXmlDocument`).
  createDocument(ns, qname, doctype) {
    I.loadChunk('xml');
    return I.createXmlDocument(ns, qname, doctype);
  },
  createDocumentType(name, publicId, systemId) { I.loadChunk('xml'); return I.createDoctype(this[KEY], name, publicId, systemId); },
  hasFeature() { return true; },
});
getters(Document.prototype, {
  compatMode() { return this === document && N.quirks() ? 'BackCompat' : 'CSS1Compat'; },
  // An all-elements collection carrying the [[IsHTMLDDA]] slot (HTML
  // §3.1.6): `typeof document.all === 'undefined'` and `document.all ==
  // null`, yet it is a distinct object. Library code compares against it to
  // preserve `undefined` values (YouTube's Safe Types DOM sanitizer replaces
  // every unset binding with a truthy safe string otherwise, leaving e.g.
  // search results `hidden`).
  all() {
    const id = docScope(this);
    return memo(this, 'all', () => {
      I.loadChunk('forms');
      const all = I.liveList(I.HTMLAllCollection.prototype, () => N.byTag(id, '*'));
      N.markHTMLDDA(all);
      return [all];
    })[0];
  },
  xmlVersion: [function () { return ownState(this).xmlVersion ?? (I.xmlDeclaration ? I.xmlDeclaration(this, 'version') : null); }, function (v) {
    v = v === null ? '' : String(v);
    if (v !== '1.0' || this instanceof HTMLDocument) throw domErr('NotSupportedError', `Failed to set the 'xmlVersion' property on 'Document': This document does not support the XML version '${v}'.`);
    ownState(this).xmlVersion = v;
  }],
  xmlEncoding() { return I.xmlDeclaration ? I.xmlDeclaration(this, 'encoding') : null; },
  xmlStandalone: [function () { return ownState(this).xmlStandalone ?? (!!I.xmlDeclaration && I.xmlDeclaration(this, 'standalone') === 'yes'); }, function (v) {
    if (this instanceof HTMLDocument) throw domErr('NotSupportedError', "Failed to set the 'xmlStandalone' property on 'Document': This document does not support XML.");
    ownState(this).xmlStandalone = !!v;
  }],
  doctype() { for (const c of N.childIds(docScope(this))) if (N.kind(c) === 10) return wrap(c); return null; },
  implementation() { return memo(this, 'im', () => { const im = Object.create(DOMImplementation.prototype); im[KEY] = this; return im; }); },
  scrollingElement() { return N.quirks() ? this.body : this.documentElement; },
  forms() { return this.getElementsByTagName('form'); },
  images() { return this.getElementsByTagName('img'); },
  scripts() { return this.getElementsByTagName('script'); },
  embeds() { return this.getElementsByTagName('embed'); },
  plugins() { return this.getElementsByTagName('embed'); },
  links() { const s = docScope(this); return liveElements(() => N.byTag(s, '*').filter(id => /^(a|area)$/.test(N.name(id)) && N.getAttr(id, 'href') !== null)); },
  anchors() { const s = docScope(this); return liveElements(() => N.byTag(s, 'a').filter(id => N.getAttr(id, 'name') !== null)); },
  dir: [function () { const h = this.documentElement; return h ? h.dir : ''; }, function (v) { const h = this.documentElement; if (h) h.dir = v; }],
  lastModified() { const d = new Date(); const p = n => String(n).padStart(2, '0'); return `${p(d.getMonth() + 1)}/${p(d.getDate())}/${d.getFullYear()} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`; },
  designMode: [function () { return 'off'; }, function () {}],
  // (Settable without effect, for old libraries: [LegacyLenientSetter].)
  fullscreenElement: [function () { const e = this === document && I.fullscreen; return e && e.isConnected ? I.WC ? wrap(I.WC.W.retarget(e[ID], 0)) : e : null; }, function () {}],
  fullscreenEnabled: [function () { return N.mayFill(); }, function () {}],
  fullscreen: [function () { return !!this.fullscreenElement; }, function () {}],
  // The colours are attributes of `<body>` by their old names.
  ...Object.fromEntries([['fgColor', 'text'], ['linkColor', 'link'], ['vlinkColor', 'vlink'], ['alinkColor', 'alink'], ['bgColor', 'bgcolor']].map(([k, a]) => [k, [
    function () { const b = this.body; return b && b.localName === 'body' ? b.getAttribute(a) ?? '' : ''; },
    function (v) { const b = this.body; if (b && b.localName === 'body') setAttr(nid(b), a, v === null ? '' : v); },
  ]])),
  applets() { nid(this); return memo(this, 'applets', () => liveElements(() => [])); },
  webkitHidden() { return this.hidden; },
  webkitVisibilityState() { return this.visibilityState; },
  wasDiscarded() { return this === document && N.wasDiscarded(); },
  // (No page is rendered before the user goes to it.)
  prerendering() { nid(this); return false; },
  rootElement() { const e = this.documentElement; return e && e.localName === 'svg' && e.namespaceURI === I.NS[1] ? e : null; },
  activeViewTransition() { return this === document && I.activeTransition ? I.activeTransition() : null; },
  webkitFullscreenElement() { return this.fullscreenElement; },
  webkitCurrentFullScreenElement() { return this.fullscreenElement; },
  webkitFullscreenEnabled() { return N.mayFill(); },
  webkitIsFullScreen() { return !!this.fullscreenElement; },
  pictureInPictureEnabled() { I.loadChunk('media'); return I.pictureAllowed(); },
  pictureInPictureElement() { return I.pictureOf ? I.pictureOf(this) : null; },
  fonts() { fontsAsked = true; return fontFaceSet; },
});
// Legacy initializers (`document.createEvent('UIEvents').initUIEvent(…)`;
// defined with `createEvent`, their only common source):
// arguments after `cancelable` set `fields`, converted like the current
// values (WebIDL: undefined → 0 / false / '' / null).
const legacyInit = fields => function (type, bubbles = false, cancelable = false, ...args) {
  this.initEvent(type, bubbles, cancelable);
  if (I.evs(this).dispatching) return;
  fields.forEach((k, i) => {
    const v = args[i], d = this[k];
    I.evs(this)['$' + k] = typeof d === 'boolean' ? !!v : typeof d === 'number' ? +v || 0 : typeof d === 'string' ? (v === undefined ? '' : String(v)) : v ?? null;
  });
};
I.legacyInit = legacyInit;
defineProps(UIEvent.prototype, { initUIEvent: legacyInit(['view', 'detail']) });
defineProps(MouseEvent.prototype, { initMouseEvent: legacyInit(['view', 'detail', 'screenX', 'screenY', 'clientX', 'clientY', 'ctrlKey', 'altKey', 'shiftKey', 'metaKey', 'button', 'relatedTarget']) });
defineProps(KeyboardEvent.prototype, { initKeyboardEvent: legacyInit(['view', 'key', 'location', 'ctrlKey', 'altKey', 'shiftKey', 'metaKey']) });
defineProps(Document.prototype, {
  createAttribute(n) { N.checkAttrName(n = String(n)); return I.own(this, attrNode(null, this.contentType === 'text/html' ? n.toLowerCase() : n)); },
  createAttributeNS(ns, n) { ns = ns == null ? '' : String(ns); n = String(n); I.loadChunk('xml'); I.checkAttrNS(ns, n); return I.own(this, attrNode(null, n, '', ns)); },
  createCDATASection(data) { I.loadChunk('xml'); return I.createCdata(this, String(data)); },
  createProcessingInstruction(target, data) { I.loadChunk('xml'); return I.createInstruction(this, String(target), String(data)); },
  evaluate(expression, contextNode) { I.loadChunk('xml'); return I.xpathEvaluate(this, 'Document', arguments); },
  createExpression(expression) { I.loadChunk('xml'); return I.xpathCompile('Document', arguments); },
  createNSResolver(nodeResolver) { return nodeResolver; },
  createEvent(kind) {
    const k = String(kind).toLowerCase();
    const C = { event: Event, events: Event, htmlevents: Event, svgevents: Event, uievent: UIEvent, uievents: UIEvent, mouseevent: MouseEvent, mouseevents: MouseEvent, keyboardevent: KeyboardEvent, focusevent: FocusEvent, customevent: CustomEvent, messageevent: MessageEvent, hashchangeevent: HashChangeEvent, compositionevent: I.ours.CompositionEvent, dragevent: I.ours.DragEvent, storageevent: I.ours.StorageEvent, touchevent: 'ontouchstart' in G && I.ours.TouchEvent, devicemotionevent: I.ours.DeviceMotionEvent, deviceorientationevent: I.ours.DeviceOrientationEvent }[k];
    const own = { textevent: I.ours.TextEvent, beforeunloadevent: I.BeforeUnloadEvent }[k];
    if (!C && !own) throw domErr('NotSupportedError', `The provided event type ('${kind}') is invalid.`);
    const ev = own ? new own('', { [KEY]: 1 }) : new C('');
    I.evs(ev).uninitialized = true;
    return ev;
  },
  createRange() { const r = new I.ours.Range(); if (this !== document) { r.setStart(this, 0); r.collapse(true); } return r; },
  createTreeWalker(root, whatToShow = 0xffffffff, filter = null) { return treeWalker(root, whatToShow, filter); },
  createNodeIterator(root, whatToShow = 0xffffffff, filter = null) { return nodeIterator(root, whatToShow, filter); },
  importNode(n, deep) {
    if (n instanceof Attr) return I.own(this, n.cloneNode());
    if (I.foreign(n)) return I.importForeign(n);
    const c = wrap(N.clone(nid(n), !!deep));
    I.mediaCloned(c[ID]);
    if (I.ceUpgrade && this === document) I.ceUpgrade(c[ID]);
    return I.owners ? I.own(this, c) : c;
  },
  adoptNode(n) {
    if (n instanceof Attr) {
      if (n.ownerElement) n.ownerElement.removeAttributeNode(n);
      return I.own(this, n);
    }
    if (n instanceof Document) throw domErr('NotSupportedError', "Failed to execute 'adoptNode' on 'Document': The node provided is of type '#document', which may not be adopted.");
    if (I.ShadowRoot && n instanceof I.ShadowRoot) throw domErr('HierarchyRequestError', "Failed to execute 'adoptNode' on 'Document': The node provided is a shadow root, which may not be adopted.");
    if (n.parentNode) removeNode(n);
    n = I.adoptForeign(n);
    // (The contents of a template stay in its document.)
    return N.inTemplate(idOf(n)) ? n : I.owners || this !== document ? I.own(this, n) : n;
  },
  // Editing commands live in the `editing` chunk.
  execCommand(cmd, ui, value) { if (I.sink && String(cmd).toLowerCase() === 'inserthtml') value = I.sink.html(value, 'Document', 'execCommand'); I.loadChunk('editing'); return I.execCommand(cmd, value); },
  queryCommandSupported(cmd) { I.loadChunk('editing'); return I.queryCommandSupported(cmd); },
  getSelection() { return this === document ? G.getSelection() : null; },
  elementFromPoint(x, y) { return hitElement(x, y, 0); },
  elementsFromPoint(x, y) { return hitElements(x, y, 0); },
  exitFullscreen() { return exitFullscreen(this); },
  webkitExitFullscreen() { return this.exitFullscreen(); },
  webkitCancelFullScreen() { return this.exitFullscreen(); },
  clear() {},
  captureEvents() {},
  releaseEvents() {},
  moveBefore(node, child) { moveNode(this, node, child, 'Document'); },
  // Whether this document reaches its cookies: always in its own site, in
  // another one unless the user blocks third-party cookies. (Nothing asks
  // the user for an exception.)
  hasStorageAccess() { return Promise.resolve(this === document && N.storageAccess()); },
  requestStorageAccess() {
    return this === document && N.storageAccess() ? Promise.resolve() : Promise.reject(domErr('NotAllowedError', 'requestStorageAccess not allowed'));
  },
  hasUnpartitionedCookieAccess() { return Promise.resolve(this === document && N.storageAccess()); },
  queryCommandEnabled(cmd) { I.loadChunk('editing'); return I.queryCommand(cmd, this).enabled; },
  queryCommandIndeterm(cmd) { I.loadChunk('editing'); return I.queryCommand(cmd, this).mixed; },
  queryCommandState(cmd) { I.loadChunk('editing'); return I.queryCommand(cmd, this).state; },
  queryCommandValue(cmd) { I.loadChunk('editing'); return I.queryCommand(cmd, this).value; },
  startViewTransition(options) { I.loadChunk('transition'); return I.startViewTransition(this, options); },
  caretPositionFromPoint(x, y) {
    const at = caretFrom(x, y, 'caretPositionFromPoint', arguments.length);
    if (!at) return null;
    I.loadChunk('misc');
    return I.caretPosition(at[0], at[1]);
  },
  caretRangeFromPoint(x = 0, y = 0) {
    const at = caretFrom(x, y, 'caretRangeFromPoint', 2);
    if (!at) return null;
    const r = this.createRange();
    r.setStart(at[0], at[1]);
    return r;
  },
});
// `moveBefore`: puts a node elsewhere in its tree without the steps of a
// removal and an insertion; frames, focus, animations and open popovers stay.
function moveNode(parent, node, child, iface) {
  const id = nid(parent), on = `Failed to execute 'moveBefore' on '${iface}': `;
  for (const [i, n] of [[1, node], [2, child]]) {
    if (i === 2 && (n === null || n === undefined)) continue;
    if (n === null || typeof n !== 'object' || !(ID in n)) throw new TypeError(`${on}parameter ${i} is not of type 'Node'.`);
  }
  const refuse = (why = 'State-preserving atomic move cannot be performed on nodes participating in an invalid hierarchy.') => domErr('HierarchyRequestError', on + why);
  if (I.foreign(node)) throw refuse();
  const root = n => { const W = popN(); for (let r = n; ;) { const a = N.ancestors(r), top = a.length ? a[a.length - 1] : r, host = W.host(top); if (host == null) return top; r = host; } };
  if (root(id) !== root(node[ID])) throw refuse();
  if (N.contains(node[ID], id)) throw refuse('The new child element contains the parent.');
  if (child && N.parent(child[ID]) !== id) throw domErr('NotFoundError', on + 'The node before which the new node is to be inserted is not a child of this node.');
  const kind = N.kind(node[ID]);
  if (![1, 3, 4, 7, 8].includes(kind) || (N.kind(id) === 9 && (kind === 3 || kind === 4))) throw refuse();
  if (N.kind(id) === 9 && kind === 1 && N.elementChildIds(id).some(c => c !== node[ID])) throw refuse('Only one element on document allowed.');
  const at = child === node ? N.next(node[ID]) : child ? child[ID] : null;
  const from = N.parent(node[ID]), before = [N.prev(node[ID]), N.next(node[ID])];
  const focused = N.focused(), ring = N.focusRing(), keeps = focused != null && N.contains(node[ID], focused);
  const moved = I.ceMoveList ? I.ceMoveList(node[ID]) : null;
  N.insert(id, node[ID], at, false);
  I.mark();
  if (keeps) N.setFocus(focused, ring);
  if (I.ceMoved) I.ceMoved(from, id, node[ID], moved);
  if (I.observed()) {
    I.childListRecord(from, [], [node[ID]], ...before);
    I.childListRecord(id, [node[ID]], [], N.prev(node[ID]), N.next(node[ID]));
  }
}
defineProps(Element.prototype, { moveBefore(node, child) { moveNode(this, node, child, 'Element'); } });
defineProps(DocumentFragment.prototype, { moveBefore(node, child) { moveNode(this, node, child, 'DocumentFragment'); } });
// The product of the zooms from the root to here; 1 without a box.
getters(Element.prototype, { currentCSSZoom() {
  if (!rectsOf(nid(this)).length) return 1;
  let z = 1;
  for (let e = this; e; e = e.parentElement || (I.WC && e.getRootNode().host) || null) z *= +N.cs(e[ID], null, 'zoom') || 1;
  return z;
} });
// Hit testing from a document or shadow root (`DocumentOrShadowRoot`): the
// hit is retargeted to the tree of `base` (0 = the document; shadow
// internals show as their host from outside).
// The text position under a viewport point: [node, offset] or null.
function caretFrom(x, y, member, given) {
  if (given < 2) throw new TypeError(`Failed to execute '${member}' on 'Document': 2 arguments required, but only ${given} present.`);
  x = Number(x); y = Number(y);
  const v = N.viewport();
  if (!(x >= 0 && y >= 0 && x <= v[0] && y <= v[1])) return null;
  const at = N.caretAt(x, y);
  return at && [wrap(at[0]), at[1]];
}
function hitElement(x, y, base) {
  x = Number(x); y = Number(y);
  const v = N.viewport();
  if (!(x >= 0 && y >= 0 && x <= v[0] && y <= v[1])) return null;
  const id = N.hitTest(x, y);
  return id == null ? null : wrap(N.wc().retarget(id, base));
}
function hitElements(x, y, base) {
  const out = [];
  for (let el = hitElement(x, y, base); el;) {
    out.push(el);
    const p = el.parentNode;
    el = p && p.nodeType === 1 ? p : p && p.host ? p.host : null;
  }
  return out;
}
I.hitElement = hitElement;
I.hitElements = hitElements;
const { CharacterData, Text, setData, idOf } = I;
function captureEvent(el, type) {
  const ev = new PointerEvent(type, { bubbles: true, composed: true, pointerId: 1, pointerType: 'mouse', isPrimary: true });
  ev[EV].trusted = true;
  dispatch(el, ev);
}
// The target of pointer event `ptype` under capture (null: suppressed, as
// boundary events are while captured); fires the pending got/lost events.
I.captureRoute = ptype => {
  const cap = I.capture;
  if (!cap.el.isConnected) { I.capture = null; if (cap.got) captureEvent(document, 'lostpointercapture'); return undefined; }
  if (!cap.got) {
    cap.got = true;
    if (cap.prev && cap.prev !== cap.el) captureEvent(cap.prev, 'lostpointercapture');
    captureEvent(cap.el, 'gotpointercapture');
  }
  return /over|out|enter|leave/.test(ptype) ? null : cap.el;
};
// A trusted mouse event while captured: the pointer event and its
// compatibility mouse event go to the capture target (boundary events are
// suppressed); mouseup ends the capture. Returns whether it was canceled.
I.captured = (target, type, ptype, bubbles, cancelable, init, makeTrusted) => {
  const pt = I.captureRoute(ptype);
  if (pt === null) return false;
  dispatch(pt || target, makeTrusted(PointerEvent, ptype, true, true, Object.assign({}, init, { detail: 0, composed: true })));
  init.composed = true;
  const ok = dispatch(pt || target, makeTrusted(MouseEvent, type, bubbles, cancelable, init));
  if (type === 'mouseup' && I.capture) I.captureEnd();
  return !ok;
};
I.captureEnd = () => {
  const cap = I.capture;
  I.capture = null;
  if (cap && cap.got) captureEvent(cap.el, 'lostpointercapture');
};
// Only in XML documents (`xml` chunk).
class CDATASection extends Text {
  constructor() { super(); illegal(); }
}
class ProcessingInstruction extends CharacterData {
  constructor() { super(); illegal(); }
}
getters(ProcessingInstruction.prototype, { target() { return N.name(nid(this)); }, sheet() { return null; } });
// The element whose declarations a node looks namespaces up in.
const namespaceScope = n => {
  const k = N.kind(nid(n));
  if (k === 1) return n[ID];
  const e = k === 9 ? n.documentElement : k === 10 || k === 11 ? null : n.parentElement;
  return e && e[ID];
};
const lookupUri = (n, prefix) => { const id = namespaceScope(n); return id == null ? null : xmlN().namespace(id, prefix == null || prefix === '' ? null : String(prefix)); };
defineProps(Node.prototype, {
  // Nodes of different documents: disconnected, implementation-specific,
  // following (Chrome orders such pairs consistently).
  compareDocumentPosition(other) { return idOf(other) !== undefined && other[I.OWNER] !== this[I.OWNER] ? 37 : N.position(nid(this), other[ID]); },
  isSameNode(other) { return this === other; },
  isEqualNode(other) { return other != null && ID in other && (other[I.OWNER] === this[I.OWNER] ? N.equal(nid(this), other[ID]) : equalTrees(this, other)); },
  normalize() {
    const isText = n => n && n.nodeType === 3 && !(n instanceof CDATASection);
    // (In a loop: a tree can be deeper than the stack.)
    for (let n = this.firstChild; n;) {
      let next;
      // (Empty ones go, the others into the first that is not.)
      if (isText(n) && n.data !== '') {
        const len = n.length, rest = [];
        for (let k = n.nextSibling; isText(k); k = k.nextSibling) rest.push(k);
        const more = rest.map(k => k.data).join('');
        if (more) setData(n[ID], n.data + more, len, 0, more.length);
        let at = len;
        for (const k of rest) { if (I.ranges) I.ranges.joined(k, n, at); at += k.length; removeNode(k); }
      }
      next = n.nodeType === 1 ? n.firstChild : null;
      for (let p = n; !next && p && p !== this; p = p.parentNode) next = p.nextSibling;
      if (isText(n) && n.data === '') removeNode(n);
      n = next;
    }
  },
  lookupNamespaceURI(prefix) { return lookupUri(this, prefix); },
  lookupPrefix(ns) { const id = namespaceScope(this); return id == null || ns == null || ns === '' ? null : xmlN().prefixOf(id, String(ns)); },
  isDefaultNamespace(ns) { return lookupUri(this, null) === (ns == null || ns === '' ? null : String(ns)); },
});
// `isEqualNode` for the nodes of two frames.
function equalTrees(a, b) {
  const type = a.nodeType;
  if (type !== b.nodeType || a.nodeName !== b.nodeName || a.nodeValue !== b.nodeValue || a.namespaceURI !== b.namespaceURI || a.childNodes?.length !== b.childNodes?.length) return false;
  if (type === 10) return a.publicId === b.publicId && a.systemId === b.systemId;
  if (type === 1) {
    if (a.prefix !== b.prefix || a.attributes.length !== b.attributes.length) return false;
    for (const x of a.attributes) if (b.getAttributeNS(x.namespaceURI, x.localName) !== x.value) return false;
  }
  for (let c = a.firstChild, d = b.firstChild; c; c = c.nextSibling, d = d.nextSibling) if (!equalTrees(c, d)) return false;
  return true;
}
// The text of `node` before offset `o`, `c` units from there, and the rest.
const cutData = (node, args, n, member, o, c) => {
  if (args.length < n) throw new TypeError(`Failed to execute '${member}' on 'CharacterData': ${n} argument${n > 1 ? 's' : ''} required, but only ${args.length} present.`);
  const d = node.data;
  o >>>= 0;
  if (o > d.length) throw domErr('IndexSizeError', `Failed to execute '${member}' on 'CharacterData': The offset ${o} is greater than the node's length (${d.length}).`);
  const end = Math.min(d.length, o + (c >>> 0));
  return [d.slice(0, o), d.slice(o, end), d.slice(end)];
};
defineProps(CharacterData.prototype, {
  appendData(s) { cutData(this, arguments, 1, 'appendData', 0, 0); const d = this.data; s = String(s); setData(this[ID], d + s, d.length, 0, s.length); },
  insertData(offset, data) { const [a, , b] = cutData(this, arguments, 2, 'insertData', offset, 0); data = String(data); setData(this[ID], a + data + b, a.length, 0, data.length); },
  deleteData(offset, count) { const [a, d, b] = cutData(this, arguments, 2, 'deleteData', offset, count); setData(this[ID], a + b, a.length, d.length); },
  replaceData(offset, count, data) { const [a, d, b] = cutData(this, arguments, 3, 'replaceData', offset, count); data = String(data); setData(this[ID], a + data + b, a.length, d.length, data.length); },
  substringData(offset, count) { return cutData(this, arguments, 2, 'substringData', offset, count)[1]; },
});
getters(Text.prototype, { assignedSlot() { return wc().assignedSlotOf(this); }, wholeText() {
  const text = n => n && (n.nodeType === 3 || n.nodeType === 4);
  let n = this, s = '';
  while (text(n.previousSibling)) n = n.previousSibling;
  for (; text(n); n = n.nextSibling) s += n.data;
  return s;
} });
defineProps(Text.prototype, {
  splitText(offset) {
    const d = this.data, p = this.parentNode;
    offset >>>= 0;
    if (offset > d.length) throw domErr('IndexSizeError', `Failed to execute 'splitText' on 'Text': The offset ${offset} is larger than the Text node's length.`);
    const rest = (this.ownerDocument || document).createTextNode(d.slice(offset));
    if (p) insertNode(p, rest, this.nextSibling);
    if (p && I.ranges) I.ranges.split(this, offset, rest);
    setData(this[ID], d.slice(0, offset), offset, d.length - offset);
    return rest;
  },
});
for (const [C, tag] of [[Attr, 'Attr'], [NamedNodeMap, 'NamedNodeMap'], [DOMTokenList, 'DOMTokenList'], [DOMRectList, 'DOMRectList'], [FontFaceSetLoadEvent, 'FontFaceSetLoadEvent'], [CSSStyleDeclaration, 'CSSStyleDeclaration'], [DOMStringMap, 'DOMStringMap'], [DOMRect, 'DOMRect'], [DOMRectReadOnly, 'DOMRectReadOnly'], [DOMMatrix, 'DOMMatrix'], [DOMMatrixReadOnly, 'DOMMatrixReadOnly'], [FontFace, 'FontFace'], [ToggleEvent, 'ToggleEvent'], [CDATASection, 'CDATASection'], [ProcessingInstruction, 'ProcessingInstruction']]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: tag, configurable: true });
I.assign(I, { CDATASection, ProcessingInstruction, styleDecl, cssBlock, cssName, cssNamesOf, knownCss, attrNode, liteDocument, reflect, defineHtmlClass: htmlClass, tokenList, DOMRectReadOnly });
// CSS animations and transitions (`I.motion` in the prelude, and
// `getAnimations()`): rows [change, node, name, transition, delay, duration,
// iterations, paused], times in seconds. Each run fires its events from a
// timer (`addTimer` is the prelude's queue).
const cssRuns = new Map(); // node -> Map(key -> run)
let runSeq = 0;
I.motionEvents = (rows, { addTimer, clearTimer, makeTrusted, dispatch }, later) => {
  const now = N.now(), fired = [];
  const drop = run => {
    clearTimer(run.timer);
    const runs = cssRuns.get(run.slot);
    if (runs && runs.get(run.key) === run && runs.delete(run.key) && !runs.size) cssRuns.delete(run.slot);
  };
  const event = (run, type, elapsed) => () => {
    const init = run.transition ? { propertyName: run.name } : { animationName: run.name };
    if (run.pseudo) init.pseudoElement = run.pseudo;
    init.elapsedTime = Math.max(0, elapsed);
    dispatch(run.el, makeTrusted(run.transition ? I.ours.TransitionEvent : I.ours.AnimationEvent, (run.transition ? 'transition' : 'animation') + type, true, false, init));
  };
  // The events due at `at` (milliseconds on the run's own clock), and the
  // next time there are any.
  const step = (run, at, out) => {
    clearTimer(run.timer);
    const active = run.duration * run.iterations || 0, done = at / 1000 - run.delay;
    if (!run.started && done >= 0) { run.started = true; run.iteration = 0; out.push(event(run, 'start', Math.min(-run.delay, active))); }
    if (run.started && done >= active) {
      out.push(event(run, 'end', active));
      run.over = true;
      if (run.js) run.js.ended();
      return drop(run);
    }
    // (Only listeners make a page wake up for every iteration.)
    const counts = !run.transition && I.iterationEvents && run.duration > 0;
    if (run.started && counts) {
      const i = Math.floor(done / run.duration);
      if (i > run.iteration) { run.iteration = i; out.push(event(run, 'iteration', i * run.duration)); }
    }
    if (run.paused !== null) return;
    const next = !run.started ? run.delay : counts ? run.delay + Math.min((run.iteration + 1) * run.duration, active) : run.delay + active;
    if (Number.isFinite(next)) run.timer = addTimer(() => { const due = []; run.step(run, run.time(), due); for (const f of due) f(); }, Math.max(0, next * 1000 - at), [], false);
  };
  const sorted = rows.filter(r => r[0] === 'start' && r[3]).map(r => r[2]).sort();
  if (sorted.length > 1) {
    // Transitions of one update come by name, after what it canceled; one
    // canceled here that started here ends the update.
    const order = r => (r[0] === 'cancel' ? -1 : r[3] ? sorted.indexOf(r[2]) : sorted.length);
    let update = 0, begun = new Set();
    rows = rows.map((r, i) => {
      const key = r[1] + (r[10] ?? '') + (r[3] ? ' t ' : ' a ') + r[2];
      if (r[0] === 'start') begun.add(key);
      else if (begun.has(key)) { update++; begun = new Set(); }
      return [r, i, update];
    }).sort(([a, i, u], [b, j, v]) => u - v || order(a) - order(b) || i - j).map(([r]) => r);
  }
  for (const [change, node, name, transition, delay, duration, iterations, paused, driven, owner, pseudo] of rows) {
    const key = (transition ? 't ' : 'a ') + name;
    // (Most pseudo-elements are no nodes of their own.)
    const slot = pseudo && owner === node ? node + pseudo : node;
    let runs = cssRuns.get(slot), run = runs && runs.get(key);
    if (change === 'start') {
      const el = wrap(owner ?? node);
      if (!el) continue;
      if (run) drop(run);
      run = { node, slot, key, el, pseudo: pseudo ?? null, name, transition, delay, duration, iterations, driven, start: now, paused: paused ? 0 : null, started: false, over: false, iteration: 0, timer: 0, step, js: null, seq: ++runSeq,
        time() { return this.paused === null ? N.now() - this.start : this.paused; } };
      if (!(runs = cssRuns.get(slot))) cssRuns.set(slot, (runs = new Map()));
      runs.set(key, run);
      if (transition) fired.push(event(run, 'run', Math.min(-delay, duration)));
      if (!driven) step(run, 0, fired);
    } else if (run && change === 'cancel') {
      const at = run.time() / 1000, done = at - run.delay;
      drop(run);
      run.over = true;
      if (!run.driven) fired.push(event(run, 'cancel', run.started ? done : run.transition ? 0 : at));
      if (run.js) run.js.canceled();
    } else if (run) {
      const at = run.time();
      Object.assign(run, { delay, duration, iterations, driven, paused: paused ? at : null, start: now - at });
      if (!driven) step(run, at, fired);
      if (run.js) run.js.retimed();
    }
  }
  if (!fired.length) return;
  if (later) addTimer(() => { for (const f of fired) f(); }, 0, [], false);
  else for (const f of fired) f();
};
// The runs of one element, or of a whole document.
I.cssRuns = node => {
  const rows = N.takeMotion();
  if (rows.length) I.motion(rows, true);
  const of = m => [...m.values()];
  return node === undefined ? [...cssRuns.values()].flatMap(of) : cssRuns.has(node) ? of(cssRuns.get(node)) : [];
};
I.loadChunk('util');
I.loadChunk('elements');
I.fixLengths(I.ours.Node.prototype, 'lookupNamespaceURI:1 lookupPrefix:1');
I.fixLengths(I.ours.Document.prototype, 'importNode:1 execCommand:1 queryCommandSupported:1 startViewTransition:0');
I.fixLengths(Element.prototype, 'animate:1 scroll:0 scrollTo:0 scrollBy:0 scrollIntoView:0 scrollIntoViewIfNeeded:0');
I.fixLengths(HTMLElement.prototype, 'togglePopover:0');
({ Attr, NamedNodeMap, DOMTokenList, DOMRectList, FontFaceSetLoadEvent, WebKitCSSMatrix: DOMMatrix, CSSStyleDeclaration, DOMStringMap, DOMRect, DOMRectReadOnly, DOMMatrix, DOMMatrixReadOnly, FontFace, NodeFilter, TreeWalker, NodeIterator, ToggleEvent, DOMImplementation, FontFaceSet, DOMPoint, DOMPointReadOnly, DOMQuad, CDATASection, ProcessingInstruction });
}
//# chunk media
'use strict';
{
const { I, N } = this;
I.loadChunk('dom');
const G = globalThis;
const { ID, KEY, memo, getters, defineProps, illegal, domErr, nstr, toIndex, setAttr, removeAttr, nid, wrap, ownState, reflect, dispatch, Event, EventTarget, defineHtmlClass: htmlClass, report } = I;
// Media players and MSE natives (`media.rs`), built on first use.
const M = I.M || (I.M = N.media());
const HTMLMediaElement = I.ours.HTMLMediaElement;
const HAVE_NOTHING = 0, HAVE_METADATA = 1, HAVE_CURRENT_DATA = 2, HAVE_FUTURE_DATA = 3, HAVE_ENOUGH_DATA = 4;
const NET_EMPTY = 0, NET_IDLE = 1, NET_LOADING = 2, NET_NO_SOURCE = 3;
// Element state by NodeId (wrappers may die and be recreated).
const states = new Map();
// player id -> NodeId (player events arrive with the id only).
const byPlayer = new Map();
// `blob:` URLs of MediaSources (`I.msRegistry`, used by URL.createObjectURL).
const msUrls = new Map();
const MESSAGE = Symbol('message');
const task = I.addTask;
// Events are tasks: script that calls a member gets them after it returned.
// What the player reports is one already (`onPlayerEvents`).
let reporting = false;
// (`type`: or what makes the event.)
function fire(el, type) {
  const s = stateOf(el);
  s.events.push(type);
  if (s.events.length === 1 && !reporting) task(() => flush(el, s));
}
function flush(el, s) {
  const outer = reporting;
  reporting = false;
  for (const type of s.events.splice(0)) {
    const e = typeof type === 'function' ? type() : new Event(type);
    e[I.EV].trusted = true;
    dispatch(el, e);
  }
  reporting = outer;
}
const has = (el, name) => N.getAttr(nid(el), name) !== null;
const need = (args, n, what) => { if (args.length < n) throw new TypeError(`${what}${n} argument${n > 1 ? 's' : ''} required, but only ${args.length} present.`); };
const double = (v, what) => {
  v = Number(v);
  if (!isFinite(v)) throw new TypeError(what + 'The provided double value is non-finite.');
  return v;
};
const setting = (name, owner = 'HTMLMediaElement') => `Failed to set the '${name}' property on '${owner}': `;

function isVideoNode(node) { return N.name(node) === 'video'; }
// `:muted`, `:seeking`, `:buffering` and `:stalled` look at custom states
// with names of ours. (`muted: null`: the selector looks at the attribute.)
const MEDIA_STATES = ['muted', 'seeking', 'networkState', 'readyState'];
function tellStates(s) {
  const names = [], waits = !s.paused && s.networkState === NET_LOADING && s.readyState <= HAVE_CURRENT_DATA;
  if (s.muted !== null) names.push(s.muted ? '-lumen-muted' : '-lumen-unmuted');
  if (s.seeking) names.push('-lumen-seeking');
  if (waits) names.push('-lumen-buffering');
  else s.stalled = false;
  if (s.stalled) names.push('-lumen-stalled');
  if (s.pictured) names.push('-lumen-picture');
  if (waits && !s.stalled && !s.stallTimer) watchStall(s);
  const told = names.join();
  if (told !== (s.states ?? '')) M.states(s.node, names);
  s.states = told;
}
// Nothing came for three seconds: `stalled`.
function watchStall(s) {
  const at = s.arrived = performance.now();
  s.stallTimer = setTimeout(() => {
    s.stallTimer = 0;
    const el = busy.get(s.node);
    if (s.arrived === at && !s.ms && el && !s.paused && s.networkState === NET_LOADING) { s.stalled = s.readyState <= HAVE_CURRENT_DATA; fire(el, 'stalled'); }
    tellStates(s);
  }, 3000);
}
function stateOf(el) {
  const node = nid(el);
  let s = states.get(node);
  if (!s) {
    s = { node, player: 0, ms: null, currentSrc: '',
      networkState: NET_EMPTY, readyState: HAVE_NOTHING, duration: NaN,
      videoWidth: 0, videoHeight: 0, paused: true, ended: false,
      // (`muted: null`: script has not set it, the attribute counts.)
      seeking: false, seekingTo: null, volume: 1, muted: null, rate: 1, defaultRate: 1,
      preservesPitch: true, events: [], shown: false, playPromises: [], playing: false, select: null, startAt: 0,
      tick: 0, current: 0, error: null, vfc: [], vfcSeq: 1, vfcTimer: 0, presented: 0, deferred: false,
      stream: null, unwatch: null, captures: null, captured: null,
      // The `MediaKeys`; `setMediaKeys()` is under way.
      keys: null, attaching: false,
      // Durations and a size known before the metadata.
      durations: [], sized: false,
      // Playing a `<source>`; the last one considered; an explicit `load()`.
      listed: false, tried: null, force: false,
      // On screen (`undefined`: not known yet); observed; the player that knows.
      seen: undefined, watched: false, told: 0,
      // `textTracks`, once asked for; the time of the last look at their cues.
      // `begun`: played or sought, only then cues show; `cuesShown`: the ones on screen.
      tracks: null, cueTimer: 0, cuesAt: 0, begun: false, cuesShown: '',
      // Played by `autoplay`, so only on screen; script or the user decided.
      auto: false, decided: false };
    let paused = true;
    Object.defineProperty(s, 'paused', { get: () => paused, set(v) { if (v !== paused) { M.playing(node, !(paused = v)); tellStates(s); } } });
    for (const k of MEDIA_STATES) { let value = s[k]; Object.defineProperty(s, k, { get: () => value, set(v) { if (v !== value) { value = v; tellStates(s); } } }); }
    states.set(node, s);
  }
  return s;
}
const isMuted = el => stateOf(el).muted ?? has(el, 'muted');
// An element outside the document lives as long as script can reach it, or as
// long as it has something to do: play, or report how loading goes.
const busy = new Map();
// The others with a player, which costs threads and buffers. An element is
// mostly in a cycle with its own listeners, so a page that plays many short
// sounds needs a collection long before its heap asks for one.
const resting = new Set();
let restLimit = 8, collecting = false;
function keep(el, s) {
  const loading = s.networkState === NET_LOADING && s.readyState < HAVE_ENOUGH_DATA;
  if (s.player && (!s.paused || s.seeking || loading)) {
    busy.set(s.node, el);
    resting.delete(s.node);
    return;
  }
  busy.delete(s.node);
  if (!s.player || N.connected(s.node)) return;
  resting.add(s.node);
  if (resting.size < restLimit || collecting) return;
  collecting = true;
  setTimeout(() => {
    M.collect();
    setTimeout(() => { collecting = false; restLimit = Math.max(8, resting.size * 2); }, 0);
  }, 1000);
}
function currentTimeOf(s) {
  if (s.startAt) return s.startAt;
  if (s.seeking && s.seekingTo !== null) return s.seekingTo;
  return s.player ? M.time(s.player) : s.current;
}
// (Before the metadata nobody learns it.)
function setDuration(el, s, d) {
  d = Number(d);
  // (Chrome counts microseconds in 64 bits: Twitch says "for ever" so.)
  if (d >= 9223372036854.775) d = Infinity;
  if (s.readyState < HAVE_METADATA) { s.durations.push(d); return; }
  if (d === s.duration || (isNaN(d) && isNaN(s.duration))) return;
  s.duration = d;
  fire(el, 'durationchange');
  // (A recording learns its end when a seek beyond it gets there.)
  if (!s.ms && currentTimeOf(s) > d) setCurrentTime(el, s, d);
}
function rejectPlays(el, s, name, message) {
  const list = s.playPromises;
  if (!list.length) return;
  s.playPromises = [];
  for (const p of list) p.reject(domErr(name, message));
}
function resolvePlays(s) {
  const list = s.playPromises;
  s.playPromises = [];
  for (const p of list) p.resolve();
}
function stopTick(s) {
  if (s.tick) { clearTimeout(s.tick); s.tick = 0; }
  if (s.cueTimer) { clearTimeout(s.cueTimer); s.cueTimer = 0; }
}
function startTick(el, s) {
  if (s.tick) return;
  const step = () => {
    s.tick = 0;
    if (s.paused) return;
    s.current = s.player ? M.time(s.player) : s.current;
    runCues(el, s);
    fire(el, 'timeupdate');
    flush(el, s);
    if (!s.paused) s.tick = setTimeout(step, 250);
  };
  s.begun = true;
  runCues(el, s);
  s.tick = setTimeout(step, 250);
}
// (At a rate of 0 the media stands still, but it is not paused.)
const run = s => { if (s.player && s.rate) M.play(s.player); };
function setRate(el, s, rate) {
  if (rate === s.rate) return;
  s.rate = rate;
  if (s.player) {
    if (rate) M.rate(s.player, rate);
    if (!s.paused) { if (rate) run(s); else M.pause(s.player); }
  }
  fire(el, 'ratechange');
}
// What a new player starts with.
function setUp(el, s) {
  M.volume(s.player, s.volume, isMuted(el));
  if (s.sink) M.sink(s.player, s.sink);
  if (s.rate) M.rate(s.player, s.rate);
  if (s.keys) I.eme.attach(s);
}
function stopVfc(s) {
  if (s.vfcTimer) { clearTimeout(s.vfcTimer); s.vfcTimer = 0; }
  s.vfc.length = 0;
}
function discard(s) {
  s.select = null;
  stopTick(s);
  releasePlayer(s);
  if (s.keys) I.eme.release(s);
  stopVfc(s);
  resting.delete(s.node);
  states.delete(s.node);
}
// --- MediaError ------------------------------------------------------------
class MediaError { constructor() { illegal(); } }
Object.assign(MediaError, { MEDIA_ERR_ABORTED: 1, MEDIA_ERR_NETWORK: 2, MEDIA_ERR_DECODE: 3, MEDIA_ERR_SRC_NOT_SUPPORTED: 4 });
Object.assign(MediaError.prototype, { MEDIA_ERR_ABORTED: 1, MEDIA_ERR_NETWORK: 2, MEDIA_ERR_DECODE: 3, MEDIA_ERR_SRC_NOT_SUPPORTED: 4 });
getters(MediaError.prototype, { code() { return this[KEY]; }, message() { return this[MESSAGE] || ''; } });
Object.defineProperty(MediaError.prototype, Symbol.toStringTag, { value: 'MediaError', configurable: true });
const mediaError = (code, message) => {
  const e = Object.create(MediaError.prototype);
  e[KEY] = code;
  e[MESSAGE] = message;
  return e;
};
// --- TimeRanges ------------------------------------------------------------
class TimeRanges { constructor() { illegal(); } }
getters(TimeRanges.prototype, { length() { return this[KEY].length >> 1; } });
defineProps(TimeRanges.prototype, {
  start(i) { return bound(this, 'start', arguments, 0); },
  end(i) { return bound(this, 'end', arguments, 1); },
});
function bound(list, method, args, side) {
  const what = `Failed to execute '${method}' on 'TimeRanges': `, r = list[KEY];
  need(args, 1, what);
  const i = args[0] >>> 0, n = r.length >> 1;
  if (i >= n) throw domErr('IndexSizeError', `${what}The index provided (${i}) is greater than or equal to the maximum bound (${n}).`);
  return r[i * 2 + side];
}
Object.defineProperty(TimeRanges.prototype, Symbol.toStringTag, { value: 'TimeRanges', configurable: true });
const ranges = flat => { const t = Object.create(TimeRanges.prototype); t[KEY] = flat || []; return t; };
// --- resource selection ----------------------------------------------------
// The element's `srcObject`, played as it changes: the first live video track
// and all sound.
function openStream(el, s) {
  const ms = s.stream, video = isVideoNode(s.node);
  const id = M.createStream(s.node, video);
  if (!id) { fail(el, s, 4, 'The media stream cannot be played.'); return; }
  s.player = id;
  byPlayer.set(id, s.node);
  M.volume(id, s.volume, isMuted(el));
  if (s.sink) M.sink(id, s.sink);
  const live = t => t.readyState === 'live';
  const update = () => {
    const shown = video ? ms.getVideoTracks().find(live) : null;
    M.streamTracks(id, shown ? I.mstream.handle(shown) : 0, ms.getAudioTracks().filter(live).map(I.mstream.handle));
  };
  s.unwatch = I.mstream.watch(ms, () => {
    update();
    if (!ms.active && s.networkState === NET_LOADING) { s.networkState = NET_IDLE; setTimeout(() => { if (s.player === id) fire(el, 'suspend'); }, 0); }
  });
  update();
}
// `captureStream()`: every stream has its own tracks of what the element
// plays, from the metadata to the end.
function fillCaptures(s) {
  if (!s.captures || !s.player || s.readyState < HAVE_METADATA || s.ended) return;
  if (!s.captured) s.captured = s.stream ? s.stream.getTracks() : I.mstream.capturePlayer(s.player) || [];
  for (const c of s.captures) if (!c.tracks) {
    c.tracks = s.captured.map(t => s.stream ? t : t.clone());
    for (const t of [...c.tracks].reverse()) I.mstream.add(c.stream, t);
  }
}
function endCaptures(s) {
  if (!s.captured) return;
  if (!s.stream) for (const t of s.captured) t.stop();
  s.captured = null;
  for (const c of s.captures) {
    const tracks = c.tracks || [];
    c.tracks = null;
    for (const t of tracks) { I.mstream.remove(c.stream, t); if (!s.stream) I.mstream.end(t); }
  }
}
function captureStream(el) {
  I.loadChunk('mstream');
  const s = stateOf(el);
  if (s.keys) throw domErr('NotSupportedError', "Failed to execute 'captureStream' on 'HTMLMediaElement': Stream capture not supported with EME");
  if (s.player && !s.stream && s.readyState >= HAVE_METADATA && !s.captured && !M.readable(s.player)) throw domErr('SecurityError', "Failed to execute 'captureStream' on 'HTMLMediaElement': Cannot capture from element with cross-origin data");
  const c = { stream: I.mstream.newStream([]), tracks: null };
  (s.captures || (s.captures = new Set())).add(c);
  fillCaptures(s);
  return c.stream;
}
function releasePlayer(s) {
  endCaptures(s);
  if (s.unwatch) { s.unwatch(); s.unwatch = null; }
  if (s.ms) {
    if (s.ms[KEY].player) M.detachElement(s.ms[KEY].player);
    closeSource(s.ms);
    s.ms = null;
  }
  if (s.player) {
    if (byPlayer.get(s.player) === s.node) byPlayer.delete(s.player);
    M.drop(s.player);
    s.player = 0;
  }
}
const sourcesOf = s => [...N.childIds(s.node)].filter(c => N.name(c) === 'source');
// (Nobody listens to a node that is gone since.)
const sourceError = id => task(() => { const el = wrap(id); if (el) dispatch(el, new Event('error')); });
// The URL of the next `<source>` that may play; those passed over get `error`.
function nextSource(s) {
  const all = sourcesOf(s);
  for (const c of all.slice(all.indexOf(s.tried) + 1)) {
    s.tried = c;
    const src = N.getAttr(c, 'src'), type = N.getAttr(c, 'type');
    const url = src && N.resolve(src);
    if (url && (!type || M.canPlayType(type))) return url;
    sourceError(c);
  }
  return null;
}
// What was selected cannot be played: on to the next `<source>`, if it was one.
function unplayable(el, s, message) {
  if (!s.listed) { fail(el, s, 4, message); return; }
  releasePlayer(s);
  sourceError(s.tried);
  openUrl(el, s, nextSource(s));
}
function fail(el, s, code, message) {
  const played = !s.paused;
  s.error = mediaError(code, message);
  s.networkState = code === 4 ? NET_NO_SOURCE : NET_IDLE;
  s.paused = true;
  s.playing = false;
  stopTick(s);
  if (code === 4) {
    // (Without a player its poster stays.)
    releasePlayer(s);
    s.readyState = HAVE_NOTHING;
    rejectPlays(el, s, 'NotSupportedError', 'Failed to load because no supported source was found.');
  } else {
    rejectPlays(el, s, 'AbortError', 'The play() request was interrupted by a call to pause().');
  }
  keep(el, s);
  fire(el, 'error');
  if (played) fire(el, 'pause');
}
function attachMse(el, s, ms) {
  const k = ms[KEY];
  // (It plays in one element at a time.)
  if (k.readyState !== 'closed') { unplayable(el, s, 'The MediaSource is attached to another element.'); return; }
  k.player = M.createMse(isVideoNode(s.node));
  if (!k.player) { unplayable(el, s, 'MediaSource is not supported.'); return; }
  k.el = s.node;
  s.ms = ms;
  s.player = k.player;
  byPlayer.set(k.player, s.node);
  M.attachElement(k.player, s.node);
  setUp(el, s);
  k.duration = NaN;
  openSourceBuffers(ms);
}
// The source takes appends (again).
function openSourceBuffers(ms) {
  ms[KEY].readyState = 'open';
  task(() => { if (ms[KEY].readyState === 'open') ms.dispatchEvent(new Event('sourceopen')); });
}
// Its element plays something else now.
function closeSource(ms) {
  const k = ms[KEY];
  for (const sb of k.buffers.splice(0)) sb[KEY].removed = true;
  for (const l of [k.list, k.active]) if (l) l[KEY].length = 0;
  k.live = null;
  k.player = k.el = 0;
  k.readyState = 'closed';
  k.duration = NaN;
  task(() => ms.dispatchEvent(new Event('sourceclose')));
}
function startLoad(el, force) {
  const s = stateOf(el);
  const had = s.networkState !== NET_EMPTY, loading = s.networkState === NET_LOADING || s.networkState === NET_IDLE;
  releasePlayer(s);
  stopTick(s);
  // (A `play()` that waits for its first source goes on with it.)
  if (had || !s.waits) {
    rejectPlays(el, s, 'AbortError', 'The play() request was interrupted by a new load request.');
    s.paused = true;
  }
  s.waits = false;
  s.playing = false;
  s.auto = false;
  s.decided = false;
  s.ended = false;
  s.seeking = false;
  s.seekingTo = null;
  s.error = null;
  s.shown = false;
  s.readyState = HAVE_NOTHING;
  s.durations.length = 0;
  s.sized = false;
  s.duration = NaN;
  s.videoWidth = 0;
  s.videoHeight = 0;
  s.presented = 0;
  s.current = 0;
  s.currentSrc = '';
  s.tried = null;
  s.cuesAt = 0;
  s.begun = false;
  runCues(el, s);
  setRate(el, s, s.defaultRate);
  if (had) {
    if (loading) fire(el, 'abort');
    fire(el, 'emptied');
  }
  // The script goes on first: attributes set after `src` count.
  s.networkState = NET_NO_SOURCE;
  const select = () => {
    if (s.select !== select) return;
    s.select = null;
    selectResource(el, s, force);
    keep(el, s);
  };
  s.select = select;
  queueMicrotask(select);
}
function selectResource(el, s, force) {
  if (s.stream) {
    s.networkState = NET_LOADING;
    fire(el, 'loadstart');
    openStream(el, s);
    return;
  }
  const src = N.getAttr(s.node, 'src');
  s.listed = src === null;
  if (s.listed) {
    const all = sourcesOf(s);
    if (!all.length) {
      // No `src` and no `<source>`: wait for one (no error).
      s.networkState = NET_EMPTY;
      s.readyState = HAVE_NOTHING;
      return;
    }
    if (all.at(-1) === s.tried) return;
  }
  s.networkState = NET_LOADING;
  s.force = force;
  fire(el, 'loadstart');
  if (src === '') { fail(el, s, 4, 'MEDIA_ELEMENT_ERROR: Empty src attribute'); return; }
  const url = s.listed ? nextSource(s) : N.resolve(src);
  if (!url && !s.listed) fail(el, s, 4, src === '' ? 'MEDIA_ELEMENT_ERROR: Empty src attribute' : 'MEDIA_ELEMENT_ERROR: Format error');
  else openUrl(el, s, url);
}
function openUrl(el, s, url) {
  if (!url) {
    // Every `<source>` failed: another one may come.
    s.networkState = NET_NO_SOURCE;
    keep(el, s);
    return;
  }
  s.networkState = NET_LOADING;
  s.currentSrc = url;
  // `preload="none"` (without `autoplay`) fetches nothing until play(). (What
  // the page itself holds is there already: `sourceopen` does not wait.)
  if (!s.force && s.paused && !url.startsWith('blob:') && N.getAttr(s.node, 'preload') === 'none' && !has(el, 'autoplay')) {
    s.deferred = true;
    s.networkState = NET_IDLE;
    fire(el, 'suspend');
    return;
  }
  s.deferred = false;
  openSource(el, s, url);
  if (!s.paused) run(s);
}
const waitsForSource = s => s.listed && s.networkState === NET_NO_SOURCE;
function openSource(el, s, url) {
  const ms = I.msRegistry && I.msRegistry.lookup(url);
  if (ms) { attachMse(el, s, ms); return; }
  const id = M.create(s.node, url, isVideoNode(s.node), el.crossOrigin);
  if (!id) { unplayable(el, s, 'MEDIA_ELEMENT_ERROR: Format error'); return; }
  s.player = id;
  byPlayer.set(id, s.node);
  setUp(el, s);
}
// --- players' events -------------------------------------------------------
function maybePlaying(el, s) {
  if (s.paused || s.playing || s.readyState < HAVE_FUTURE_DATA) return;
  s.playing = true;
  resolvePlays(s);
  runCues(el, s);
  fire(el, 'playing');
}
function setReady(el, s, r) {
  const old = s.readyState;
  if (r === old) return;
  s.readyState = r;
  if (r >= HAVE_METADATA && old < HAVE_METADATA) {
    for (const d of s.durations.splice(0)) setDuration(el, s, d);
    if (s.sized) fire(el, 'resize');
    s.sized = false;
    fire(el, 'loadedmetadata');
    const t = s.startAt;
    s.startAt = 0;
    if (t) setCurrentTime(el, s, t);
    fillCaptures(s);
  }
  if (r >= HAVE_CURRENT_DATA && !s.shown) { s.shown = true; fire(el, 'loadeddata'); }
  if (r >= HAVE_FUTURE_DATA && old < HAVE_FUTURE_DATA) fire(el, 'canplay');
  if (r < old && old >= HAVE_FUTURE_DATA) {
    s.playing = false;
    if (!s.paused) fire(el, 'waiting');
  }
  maybePlaying(el, s);
  if (r >= HAVE_ENOUGH_DATA && old < HAVE_ENOUGH_DATA) fire(el, 'canplaythrough');
  if (r > old) autoplay(el, s);
}
function onEnded(el, s) {
  // (Moved there while paused: nothing played to its end.)
  if (s.paused) { s.ended = !has(el, 'loop'); return; }
  if (has(el, 'loop')) {
    // A seek like any other: who feeds a `MediaSource` has to hear of it.
    setCurrentTime(el, s, 0);
    if (!s.paused) run(s);
    return;
  }
  s.paused = true;
  s.ended = true;
  endCaptures(s);
  s.playing = false;
  stopTick(s);
  fire(el, 'timeupdate');
  fire(el, 'pause');
  fire(el, 'ended');
}
// Videos on screen (Chrome): a muted one that `autoplay` started plays only
// there, and a player nobody sees lets its decoded frames go.
let seenWatch = null;
function track(el, s) {
  if (!s.player || !isVideoNode(s.node)) return;
  if (!N.connected(s.node)) onSeen(el, s, false);
  else if (!s.watched) {
    s.watched = true;
    if (!seenWatch) { I.loadChunk('extra'); seenWatch = I.watchSeen((el, seen) => onSeen(el, stateOf(el), seen)); }
    seenWatch.add(el);
  }
  if (s.seen === false && s.told !== s.player) tellSeen(s);
}
function tellSeen(s) {
  s.told = s.player;
  if (s.player) M.seen(s.player, s.seen !== false || s.vfc.length > 0);
}
function onSeen(el, s, seen) {
  if (s.seen === seen) return;
  s.seen = seen;
  tellSeen(s);
  if (!s.auto) return;
  if (seen && s.paused) autoStart(el);
  else if (!seen && !s.paused) pause(el);
}
const autoStart = el => { play(el).then(undefined, () => {}); };
function autoplay(el, s) {
  if (!s.paused || s.decided || s.networkState === NET_EMPTY || !has(el, 'autoplay')) return;
  if (M.activated() || !isVideoNode(s.node)) { if (isMuted(el) || M.activated()) play(el).then(undefined, report); return; }
  if (!isMuted(el)) return;
  s.auto = true;
  if (s.seen) autoStart(el);
}
// `play()` and `pause()` of script or the user.
function decide(el) {
  const s = stateOf(el);
  s.auto = false;
  s.decided = true;
}
function onPlayerEvents(el, s, events) {
  track(el, s);
  reporting = true;
  const player = s.player;
  let before = '';
  for (const e of events) {
    if (s.player !== player) break;
    // (`seeked` comes when what there is of the new position is known.)
    if (before !== 'seeked') flush(el, s);
    const tag = before = e[0];
    if (tag === 'ready') setReady(el, s, e[1]);
    else if (tag === 'duration') setDuration(el, s, e[1]);
    else if (tag === 'size') {
      s.videoWidth = e[1];
      s.videoHeight = e[2];
      if (s.player) M.attachElement(s.player, s.node);
      if (s.readyState < HAVE_METADATA) s.sized = true;
      else fire(el, 'resize');
    } else if (tag === 'progress') { s.arrived = performance.now(); if (s.stalled) { s.stalled = false; tellStates(s); } fire(el, 'progress'); }
    else if (tag === 'loaded') { s.networkState = NET_IDLE; fire(el, 'suspend'); }
    else if (tag === 'seeked') {
      s.seeking = false;
      s.seekingTo = null;
      s.current = s.player ? M.time(s.player) : s.current;
      s.playing = false;
      s.cuesAt = s.current;
      s.begun = true;
      runCues(el, s);
      fire(el, 'timeupdate');
      fire(el, 'seeked');
      maybePlaying(el, s);
    } else if (tag === 'encrypted') {
      // (Script may not know another origin's media.)
      const own = M.readable(player);
      I.loadChunk('eme');
      fire(el, () => I.eme.encrypted(own ? e[1] : '', own ? e[2] : null));
    } else if (tag === 'locked') {
      fire(el, 'waitingforkey');
    } else if (tag === 'ended') onEnded(el, s);
    else if (tag === 'error') {
      if (e[1] === 4 && s.readyState === HAVE_NOTHING) unplayable(el, s, 'MEDIA_ELEMENT_ERROR: Format error');
      else fail(el, s, e[1], e[2]);
    }
  }
  flush(el, s);
  reporting = false;
  if (!s.paused && s.player) startTick(el, s);
  keep(el, s);
}
// --- play/pause ------------------------------------------------------------
function play(el) {
  const s = stateOf(el);
  if (!s.paused) {
    if (s.playing) return Promise.resolve();
    return new Promise((resolve, reject) => { s.playPromises.push({ resolve, reject }); });
  }
  if (!isMuted(el) && s.volume > 0 && !M.activated()) {
    return Promise.reject(domErr('NotAllowedError', "play() failed because the user didn't interact with the document first. https://goo.gl/xX8pDD"));
  }
  if (s.ended) { s.ended = false; setCurrentTime(el, s, 0); fillCaptures(s); }
  if (!s.player && !s.ms && (s.deferred || s.networkState === NET_EMPTY)) startLoad(el, s.deferred);
  // (What was just set is selected after the script, and `loadstart` comes
  // behind `play`.)
  const selecting = s.select && !s.stream && (N.getAttr(s.node, 'src') !== null || sourcesOf(s).length > 0);
  if (s.select && !selecting) s.select();
  // (Without any source it waits for one.)
  if (!selecting && !s.player && !waitsForSource(s) && s.error) {
    return Promise.reject(domErr('NotSupportedError', 'The element has no supported sources.'));
  }
  s.paused = false;
  s.ended = false;
  if (s.networkState === NET_EMPTY) task(() => { s.waits = s.networkState === NET_EMPTY; });
  const promise = new Promise((resolve, reject) => { s.playPromises.push({ resolve, reject }); });
  run(s);
  keep(el, s);
  fire(el, 'play');
  if (s.readyState < HAVE_FUTURE_DATA) fire(el, 'waiting');
  if (s.player) startTick(el, s);
  maybePlaying(el, s);
  return promise;
}
function pause(el) {
  const s = stateOf(el);
  if (s.paused) return;
  s.paused = true;
  s.playing = false;
  stopTick(s);
  if (s.player) M.pause(s.player);
  keep(el, s);
  rejectPlays(el, s, 'AbortError', 'The play() request was interrupted by a call to pause().');
  s.current = currentTimeOf(s);
  fire(el, 'timeupdate');
  fire(el, 'pause');
}
function setCurrentTime(el, s, value) {
  // (A live stream has no other time to go to.)
  if (s.stream) return;
  if (s.readyState === HAVE_NOTHING) { s.startAt = value; return; }
  let t = Math.max(0, value);
  if (isFinite(s.duration)) t = Math.min(t, s.duration);
  s.seeking = true;
  s.seekingTo = t;
  s.playing = false;
  s.ended = false;
  fire(el, 'seeking');
  if (s.player) M.seek(s.player, t);
  setReady(el, s, HAVE_METADATA);
  keep(el, s);
  if (s.paused) fire(el, 'timeupdate');
}
// --- MediaSource / SourceBuffer -------------------------------------------
const msFinal = new FinalizationRegistry(k => { if (k.player) M.drop(k.player); });
function msOf(source) { return source[KEY]; }
function mediaSourceList() {
  const l = new SourceBufferList();
  return new Proxy(l, {
    get(t, k, r) { const i = toIndex(k); if (i >= 0) return t[KEY][i]; return Reflect.get(t, k, r); },
    has(t, k) { const i = toIndex(k); return i >= 0 ? i < t[KEY].length : k in t; },
  });
}
// A member that changes what is buffered: an ended source goes on.
function reopen(k, name) {
  changeable(k, `Failed to execute '${name}' on 'SourceBuffer': `);
  if (k.ms[KEY].readyState === 'ended') openSourceBuffers(k.ms);
}
// One that says where appended samples go; `inside` a media segment it is late.
function placing(k, name, what) {
  if (k.ms[KEY].readyState === 'ended') openSourceBuffers(k.ms);
  if (k.inside) throw domErr('InvalidStateError', `${setting(name, 'SourceBuffer')}The ${what} may not be set while the SourceBuffer's append state is 'PARSING_MEDIA_SEGMENT'.`);
}
// Types whose samples have no times of their own.
const generated = mime => /^\s*audio\/(mpeg|aac)\s*(;|$)/i.test(mime);
function changeable(k, what) {
  if (k.removed) throw domErr('InvalidStateError', what + 'This SourceBuffer has been removed from the parent media source.');
  if (k.updating) throw domErr('InvalidStateError', what + "This SourceBuffer is still processing an 'appendBuffer' or 'remove' operation.");
}
function changeDuration(ms, d) {
  const k = ms[KEY];
  k.duration = d;
  if (k.el) setDuration(wrap(k.el), states.get(k.el), d);
  M.duration(k.player, d);
}
class MediaSource extends EventTarget {
  constructor() {
    super();
    // `live`: `[start, end]` of `setLiveSeekableRange()`.
    this[KEY] = { player: 0, el: 0, list: null, active: null, buffers: [], live: null, duration: NaN, readyState: 'closed' };
    msFinal.register(this, this[KEY]);
  }
  get readyState() { return this[KEY].readyState; }
  get duration() { return this[KEY].duration; }
  set duration(v) {
    const k = this[KEY], d = Number(v);
    if (isNaN(d)) throw new TypeError(setting('duration', 'MediaSource') + 'The value provided is not a number.');
    if (d < 0) throw new TypeError(`${setting('duration', 'MediaSource')}The duration provided (${d}) is less than the minimum bound (0).`);
    if (k.readyState !== 'open') throw domErr('InvalidStateError', "Failed to set the 'duration' property on 'MediaSource': The MediaSource's readyState is not 'open'.");
    if (k.buffers.some(b => b[KEY].updating)) throw domErr('InvalidStateError', "Failed to set the 'duration' property on 'MediaSource': The 'updating' attribute is true on one or more of this MediaSource's SourceBuffers.");
    changeDuration(this, d);
  }
  get sourceBuffers() { const k = this[KEY]; return k.list || (k.list = mediaSourceList()); }
  // (Those with an initialization segment: every track plays.)
  get activeSourceBuffers() { const k = this[KEY]; return k.active || (k.active = mediaSourceList()); }
  addSourceBuffer(mime) {
    const k = this[KEY], what = "Failed to execute 'addSourceBuffer' on 'MediaSource': ";
    mime = String(mime);
    if (!mime) throw new TypeError(what + 'The type provided is empty');
    if (!M.isTypeSupported(mime)) throw domErr('NotSupportedError', "Failed to execute 'addSourceBuffer' on 'MediaSource': The type provided ('" + mime + "') is unsupported.");
    if (k.readyState !== 'open') throw domErr('InvalidStateError', "Failed to execute 'addSourceBuffer' on 'MediaSource': The MediaSource's readyState is not 'open'.");
    if (/^\s*video\/mp2t\s*(;|$)/i.test(mime) && !/;\s*codecs\s*=/i.test(mime)) throw domErr('NotSupportedError', `${what}The type provided ('${mime}') is not supported for SourceBuffer creation.`);
    const id = M.addSb(k.player, mime);
    if (id == null) throw domErr('QuotaExceededError', "Failed to execute 'addSourceBuffer' on 'MediaSource': This MediaSource has reached the limit of SourceBuffer objects it can handle. No additional SourceBuffer objects may be added.");
    const sb = new SourceBuffer(this, id, mime);
    k.buffers.push(sb);
    this.sourceBuffers[KEY].push(sb);
    task(() => this.sourceBuffers.dispatchEvent(new Event('addsourcebuffer')));
    return sb;
  }
  removeSourceBuffer(sb) {
    const what = "Failed to execute 'removeSourceBuffer' on 'MediaSource': ";
    if (!(sb instanceof SourceBuffer)) throw new TypeError(what + "parameter 1 is not of type 'SourceBuffer'.");
    const k = this[KEY], i = k.buffers.indexOf(sb);
    if (i < 0) throw domErr('NotFoundError', "Failed to execute 'removeSourceBuffer' on 'MediaSource': The SourceBuffer provided is not contained in this MediaSource.");
    stopUpdate(sb);
    k.buffers.splice(i, 1);
    this.sourceBuffers[KEY].splice(i, 1);
    const active = this.activeSourceBuffers, at = active[KEY].indexOf(sb);
    if (at >= 0) {
      active[KEY].splice(at, 1);
      task(() => active.dispatchEvent(new Event('removesourcebuffer')));
    }
    sb[KEY].removed = true;
    M.removeSb(k.player, sb[KEY].id);
    task(() => this.sourceBuffers.dispatchEvent(new Event('removesourcebuffer')));
  }
  endOfStream(error) {
    const k = this[KEY];
    if (error !== undefined && error !== 'network' && error !== 'decode') throw new TypeError("Failed to execute 'endOfStream' on 'MediaSource': The provided value '" + error + "' is not a valid enum value of type EndOfStreamError.");
    if (k.readyState !== 'open') throw domErr('InvalidStateError', "Failed to execute 'endOfStream' on 'MediaSource': The MediaSource's readyState is not 'open'.");
    if (k.buffers.some(b => b[KEY].updating)) throw domErr('InvalidStateError', "Failed to execute 'endOfStream' on 'MediaSource': The 'updating' attribute is true on one or more of this MediaSource's SourceBuffers.");
    k.readyState = 'ended';
    task(() => { if (k.readyState === 'ended') this.dispatchEvent(new Event('sourceended')); });
    if (error) {
      if (k.el) fail(wrap(k.el), states.get(k.el), error === 'network' ? 2 : 3, 'MediaSource ended with a ' + error + ' error.');
      return;
    }
    // The media is as long as what was appended. (Its last samples may only
    // come now.)
    M.eos(k.player);
    if (k.el && !k.buffers.some(b => b[KEY].inited)) {
      fail(wrap(k.el), states.get(k.el), 4, 'PipelineStatus::DEMUXER_ERROR_COULD_NOT_OPEN: MediaSource endOfStream before demuxer initialization completes (before HAVE_METADATA) is treated as an error. This may also occur as consequence of other MediaSource errors before HAVE_METADATA.');
      return;
    }
    // (In whole microseconds.)
    changeDuration(this, Math.floor(k.buffers.reduce((end, b) => Math.max(end, M.sbBuffered(k.player, b[KEY].id).at(-1) || 0), 0) * 1e6 + 1e-3) / 1e6);
  }
  setLiveSeekableRange(start, end) {
    const what = "Failed to execute 'setLiveSeekableRange' on 'MediaSource': ";
    start = double(start, what);
    end = double(end, what);
    if (this[KEY].readyState !== 'open') throw domErr('InvalidStateError', what + "The MediaSource's readyState is not 'open'.");
    if (start < 0 || start > end) throw new TypeError(`${what}The start value provided (${start}) is outside the range [0, ${end}].`);
    this[KEY].live = [start, end];
  }
  clearLiveSeekableRange() {
    if (this[KEY].readyState !== 'open') throw domErr('InvalidStateError', "Failed to execute 'clearLiveSeekableRange' on 'MediaSource': The MediaSource's readyState is not 'open'.");
    this[KEY].live = null;
  }
  static isTypeSupported(mime) { return M.isTypeSupported(String(mime)); }
}
Object.defineProperty(MediaSource.prototype, Symbol.toStringTag, { value: 'MediaSource', configurable: true });
class SourceBufferList extends EventTarget {
  constructor() { super(); this[KEY] = []; }
  get length() { return this[KEY].length; }
  [Symbol.iterator]() { return this[KEY][Symbol.iterator](); }
}
Object.defineProperty(SourceBufferList.prototype, Symbol.toStringTag, { value: 'SourceBufferList', configurable: true });
// The bytes are in, or out, already; script learns it the usual way. `failed`:
// they were no media.
function update(sb, failed) {
  const k = sb[KEY], ms = k.ms;
  const run = k.updating = {};
  k.removing = false;
  task(() => { if (k.updating === run) sb.dispatchEvent(new Event('updatestart')); });
  task(() => {
    if (k.updating !== run) return;
    k.updating = null;
    sb.dispatchEvent(new Event(failed ? 'error' : 'update'));
    sb.dispatchEvent(new Event('updateend'));
    const mk = ms[KEY];
    if (failed && mk.readyState === 'open' && !mk.buffers.some(b => b[KEY].updating)) ms.endOfStream('decode');
  });
}
// Its tracks are known, and play.
function activate(sb) {
  const mk = sb[KEY].ms[KEY], active = sb[KEY].ms.activeSourceBuffers, list = active[KEY];
  if (list.includes(sb)) return;
  list.push(sb);
  list.sort((a, b) => mk.buffers.indexOf(a) - mk.buffers.indexOf(b));
  task(() => active.dispatchEvent(new Event('addsourcebuffer')));
}
function stopUpdate(sb) {
  const k = sb[KEY];
  if (!k.updating) return;
  k.updating = null;
  task(() => { sb.dispatchEvent(new Event('abort')); sb.dispatchEvent(new Event('updateend')); });
}
class SourceBuffer extends EventTarget {
  constructor(ms, id, mime) {
    super();
    this[KEY] = { ms, id, mime, updating: null, removing: false, offset: 0, start: 0, end: Infinity, mode: generated(mime) ? 'sequence' : 'segments', inside: false, removed: false };
  }
  get mode() { return this[KEY].mode; }
  set mode(v) {
    v = String(v);
    if (v !== 'segments' && v !== 'sequence') return;
    const k = this[KEY], what = setting('mode', 'SourceBuffer');
    changeable(k, what);
    if (v === 'segments' && generated(k.mime)) throw new TypeError(what + 'The mode value provided (segments) is invalid for a byte stream format that uses generated timestamps.');
    placing(k, 'mode', 'mode');
    k.mode = v;
    M.sequence(k.ms[KEY].player, k.id, v === 'sequence');
  }
  get updating() { return this[KEY].updating !== null; }
  get buffered() {
    const k = this[KEY];
    const player = k.ms[KEY].player;
    if (k.removed) throw domErr('InvalidStateError', "Failed to read the 'buffered' property from 'SourceBuffer': This SourceBuffer has been removed from the parent media source.");
    return ranges(player ? M.sbBuffered(player, k.id) : []);
  }
  get timestampOffset() { return this[KEY].offset; }
  set timestampOffset(v) {
    const what = setting('timestampOffset', 'SourceBuffer'), d = double(v, what), k = this[KEY];
    changeable(k, what);
    placing(k, 'timestampOffset', 'timestamp offset');
    k.offset = d;
    const player = k.ms[KEY].player;
    if (player && !k.removed) M.tsOffset(player, k.id, d);
  }
  get appendWindowStart() { return this[KEY].start; }
  set appendWindowStart(v) {
    const what = setting('appendWindowStart', 'SourceBuffer'), d = double(v, what), k = this[KEY];
    changeable(k, what);
    if (d < 0 || d >= k.end) throw new TypeError(`${what}The value provided (${d}) is outside the range (0, ${k.end}].`);
    k.start = d;
    const player = k.ms[KEY].player;
    if (player && !k.removed) M.window(player, k.id, k.start, k.end);
  }
  get appendWindowEnd() { return this[KEY].end; }
  set appendWindowEnd(v) {
    const what = setting('appendWindowEnd', 'SourceBuffer'), d = Number(v), k = this[KEY];
    changeable(k, what);
    if (isNaN(d)) throw new TypeError(what + 'The value provided is not a number.');
    if (d <= k.start) throw new TypeError(`${what}The value provided (${d}) is less than ${d < k.start ? '' : 'or equal to '}the minimum bound (${k.start}).`);
    k.end = d;
    const player = k.ms[KEY].player;
    if (player && !k.removed) M.window(player, k.id, k.start, k.end);
  }
  appendBuffer(data) {
    const k = this[KEY];
    let bytes;
    if (data instanceof ArrayBuffer) bytes = new Uint8Array(data);
    else if (ArrayBuffer.isView(data)) bytes = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
    else throw new TypeError("Failed to execute 'appendBuffer' on 'SourceBuffer': Overload resolution failed.");
    reopen(k, 'appendBuffer');
    const res = M.append(k.ms[KEY].player, k.id, bytes);
    if (res.error === 1) throw domErr('QuotaExceededError', "Failed to execute 'appendBuffer' on 'SourceBuffer': The SourceBuffer is full, and cannot free space to append additional buffers.");
    if (!res.error) { k.offset = res.offset; k.inside = res.inside; }
    if (res.init) {
      k.inited = true;
      // (Before any other source says something: for ever.)
      if (isNaN(k.ms.duration)) changeDuration(k.ms, res.duration ?? Infinity);
      activate(this);
    }
    update(this, res.error === 2);
  }
  abort() {
    const k = this[KEY], mk = k.ms[KEY];
    if (k.removed) throw domErr('InvalidStateError', "Failed to execute 'abort' on 'SourceBuffer': This SourceBuffer has been removed from the parent media source.");
    if (mk.readyState !== 'open') throw domErr('InvalidStateError', "Failed to execute 'abort' on 'SourceBuffer': The parent media source's readyState is not 'open'.");
    if (k.updating && k.removing) throw domErr('InvalidStateError', "Failed to execute 'abort' on 'SourceBuffer': The remove() algorithm is still running.");
    stopUpdate(this);
    M.abortSb(mk.player, k.id);
    k.inside = false;
    k.start = 0;
    k.end = Infinity;
    M.window(mk.player, k.id, 0, Infinity);
  }
  remove(start, end) {
    const k = this[KEY], mk = k.ms[KEY];
    start = Number(start);
    end = Number(end);
    if (!k.removed && !k.updating && (isNaN(mk.duration) || !(start >= 0 && start <= mk.duration))) throw new TypeError("Failed to execute 'remove' on 'SourceBuffer': The start provided (" + start + ") is outside the range (0, " + (mk.duration || 0) + ").");
    if (!k.removed && !k.updating && !(end > start)) throw new TypeError("Failed to execute 'remove' on 'SourceBuffer': The end value provided (" + end + ") must be greater than the start value provided (" + start + ").");
    reopen(k, 'remove');
    M.remove(mk.player, k.id, start, end);
    update(this, false);
    k.removing = true;
  }
  changeType(mime) {
    const k = this[KEY];
    mime = String(mime);
    const what = "Failed to execute 'changeType' on 'SourceBuffer': ", player = k.ms[KEY].player;
    if (!mime) throw new TypeError(what + 'The type provided is empty');
    changeable(k, what);
    if (!M.isTypeSupported(mime) || !player || !M.changeType(player, k.id, mime)) throw domErr('NotSupportedError', `${what}Changing to the type provided ('${mime}') is not supported.`);
    reopen(k, 'changeType');
    k.mime = mime;
    k.inside = false;
    if (generated(mime)) k.mode = 'sequence';
  }
}
Object.defineProperty(SourceBuffer.prototype, Symbol.toStringTag, { value: 'SourceBuffer', configurable: true });
for (const [C, types] of [[MediaSource, ['sourceopen', 'sourceended', 'sourceclose']], [SourceBufferList, ['addsourcebuffer', 'removesourcebuffer']], [SourceBuffer, ['updatestart', 'update', 'updateend', 'error', 'abort']]]) {
  for (const type of types) Object.defineProperty(C.prototype, 'on' + type, I.onAttr(type));
}
I.msRegistry = {
  isMediaSource: v => v instanceof MediaSource,
  create(ms) {
    const id = Array.from(new Uint8Array(N.random(16)), b => b.toString(16).padStart(2, '0')).join('');
    const url = 'blob:' + N.origin() + '/' + id;
    msUrls.set(url, ms);
    return url;
  },
  lookup(url) { return msUrls.get(url) || null; },
  revoke(url) { msUrls.delete(url); },
};
// --- VideoPlaybackQuality --------------------------------------------------
class VideoPlaybackQuality { constructor() { illegal(); } }
getters(VideoPlaybackQuality.prototype, {
  creationTime() { return this[KEY][0]; },
  totalVideoFrames() { return this[KEY][1]; },
  droppedVideoFrames() { return this[KEY][2]; },
  corruptedVideoFrames() { return 0; },
});
Object.defineProperty(VideoPlaybackQuality.prototype, Symbol.toStringTag, { value: 'VideoPlaybackQuality', configurable: true });
// --- text tracks -------------------------------------------------------------
// The page draws the cues of showing tracks (`M.cues`).
const TT = Symbol('text-track');
const TRACK_MODES = ['disabled', 'hidden', 'showing'];
const TRACK_KINDS = ['subtitles', 'captions', 'descriptions', 'chapters', 'metadata'];
const isCaption = t => t.kind === 'subtitles' || t.kind === 'captions';
// `readyState` of a `<track>`.
const TRACK_NONE = 0, TRACK_LOADING = 1, TRACK_LOADED = 2, TRACK_ERROR = 3;
class TextTrackCueList {
  constructor() { illegal(); }
  get length() { return this[KEY].length; }
  getCueById(id) { return this[KEY].find(c => c.id === String(id)) || null; }
  [Symbol.iterator]() { return this[KEY][Symbol.iterator](); }
}
// The list `name` of a track, with `cues` in it now.
const cueList = (k, name, cues) => {
  let l = k[name];
  if (!l) { l = k[name] = Object.create(TextTrackCueList.prototype); Object.defineProperty(l, KEY, { value: [] }); }
  const now = l[KEY];
  for (let i = cues.length; i < now.length; i++) delete l[i];
  now.length = 0;
  cues.forEach((c, i) => { now.push(c); Object.defineProperty(l, i, { value: c, enumerable: true, configurable: true }); });
  return l;
};
// The cues of the tracks at the time `el` has reached: `enter`, `exit` and
// `cuechange`, and when to look again.
function runCues(el, s) {
  if (s.cueTimer) { clearTimeout(s.cueTimer); s.cueTimer = 0; }
  if (!s.tracks) return;
  const running = s.begun && s.readyState !== HAVE_NOTHING;
  if (!running && !s.cuesShown) return;
  const now = currentTimeOf(s), last = s.cuesAt, events = [], changed = [];
  let next = Infinity, hold = false;
  s.cuesAt = now;
  for (const t of tracksOf(s.tracks)) {
    const k = t[KEY], before = k.active, seen = events.length;
    k.active = k.mode === 'disabled' || !running ? [] : k.cues.filter(c => c.startTime <= now && now < c.endTime);
    for (const c of before) if (!k.active.includes(c)) {
      events.push([c.endTime, c, 'exit']);
      hold ||= c.pauseOnExit && now >= c.endTime;
    }
    for (const c of k.active) {
      if (!before.includes(c)) events.push([c.startTime, c, 'enter']);
      for (const at of saidAt(c)) if (at > now && at < next) next = at;
    }
    if (k.mode !== 'disabled') for (const c of k.cues) {
      // Over before anyone looked.
      if (last < c.startTime && c.endTime <= now && !before.includes(c)) events.push([c.startTime, c, 'enter'], [c.endTime, c, 'exit']);
      for (const at of [c.startTime, c.endTime]) if (at > now && at < next) next = at;
    }
    if (events.length > seen) changed.push(t);
  }
  showCues(el, s, now);
  if (events.length) task(() => {
    for (const [, c, type] of events.sort((a, b) => a[0] - b[0])) dispatch(c, new Event(type));
    for (const t of changed) for (const on of [t, t[KEY].el]) if (on) dispatch(on, new Event('cuechange'));
  });
  if (hold) pause(el);
  else if (!s.paused && s.rate > 0 && next < Infinity) s.cueTimer = setTimeout(() => runCues(el, s), Math.max(1, (next - now) / s.rate * 1000));
}
// The times inside a cue's text (`<00:01.000>`).
const saidAt = c => (c.text === undefined || !c.text.includes('<') ? [] : [...c.text.matchAll(/<(?:(\d{2,}):)?([0-5]\d):([0-5]\d\.\d{3})>/g)].map(m => (m[1] | 0) * 3600 + m[2] * 60 + Number(m[3])));
// Hand the page the cues to draw over the video, if they changed.
function showCues(el, s, now) {
  if (!isVideoNode(s.node)) return;
  const nums = [], texts = [], styles = [];
  let said = 0, order = 0, showing = false;
  for (const t of s.tracks[KEY].known) {
    const k = t[KEY];
    if (k.mode !== 'showing' || !isCaption(t)) continue;
    showing = true;
    for (const c of k.active) {
      const v = c[KEY];
      if (v.text === undefined) continue;
      nums.push(['', 'rl', 'lr'].indexOf(v.vertical), +v.snapToLines, v.line === 'auto' ? NaN : v.line, v.lineAlign, v.position === 'auto' ? NaN : v.position, v.positionAlign,
        v.size, ['start', 'center', 'end', 'left', 'right'].indexOf(v.align), order);
      texts.push(v.text);
      said += saidAt(c).filter(at => at <= now).length;
    }
    if (k.styles) styles.push(...k.styles);
    order++;
  }
  const key = showing ? JSON.stringify([nums, texts, styles, said]) : '';
  if (key === s.cuesShown) return;
  s.cuesShown = key;
  M.cues(s.node, nums, texts, styles, now, showing);
}
// (After a change of a track or its cues.)
const cuesChanged = track => { const l = track[KEY].list; if (l) { const el = l[KEY].el; runCues(el, stateOf(el)); } };
class TextTrack extends EventTarget {
  constructor(token, kind, label, language, id, mode) {
    if (token !== TT) illegal();
    super();
    // `list`: the `TextTrackList` it is in; `el`: its `<track>`, whose
    // attributes count; `state`: its `readyState`; `load`: the load under
    // way; `picked`: the `default` attribute had its turn; `styles`: the
    // file's `STYLE` blocks.
    this[KEY] = { kind, label, language, id, mode, cues: [], active: [], list: null, el: null, state: TRACK_NONE, load: 0, picked: false, styles: null };
  }
  get kind() {
    const { el, kind } = this[KEY];
    if (!el) return kind;
    const v = N.getAttr(el[ID], 'kind');
    return v === null ? 'subtitles' : TRACK_KINDS.includes(v.toLowerCase()) ? v.toLowerCase() : 'metadata';
  }
  get label() { const { el, label } = this[KEY]; return el ? N.getAttr(el[ID], 'label') || '' : label; }
  get language() { const { el, language } = this[KEY]; return el ? N.getAttr(el[ID], 'srclang') || '' : language; }
  get id() { const { el, id } = this[KEY]; return el ? el.id : id; }
  get mode() { return this[KEY].mode; }
  set mode(v) {
    const k = this[KEY];
    v = String(v);
    if (!TRACK_MODES.includes(v) || v === k.mode) return;
    k.mode = v;
    loadTrack(this);
    if (k.list) task(() => dispatch(k.list, new Event('change')));
    cuesChanged(this);
  }
  get cues() { const k = this[KEY]; return k.mode === 'disabled' ? null : cueList(k, 'cueList', k.cues); }
  get activeCues() { const k = this[KEY]; return k.mode === 'disabled' ? null : cueList(k, 'activeList', k.active); }
  addCue(cue) {
    const k = this[KEY], what = "Failed to execute 'addCue' on 'TextTrack': ";
    if (!(cue instanceof TextTrackCue)) throw new TypeError(what + "parameter 1 is not of type 'TextTrackCue'.");
    if (cue.track && cue.track !== this) cue.track.removeCue(cue);
    if (!k.cues.includes(cue)) { k.cues.push(cue); k.cues.sort(cueOrder); }
    cue[KEY].track = this;
    cuesChanged(this);
  }
  removeCue(cue) {
    if (!(cue instanceof TextTrackCue)) throw new TypeError("Failed to execute 'removeCue' on 'TextTrack': parameter 1 is not of type 'TextTrackCue'.");
    const k = this[KEY], i = k.cues.indexOf(cue);
    if (i < 0) throw domErr('NotFoundError', "Failed to execute 'removeCue' on 'TextTrack': The specified cue is not listed in the TextTrack's list of cues.");
    k.cues.splice(i, 1);
    k.active = k.active.filter(c => c !== cue);
    cue[KEY].track = null;
    cuesChanged(this);
  }
}
class TextTrackCue extends EventTarget {
  constructor() { illegal(); }
  get track() { return this[KEY].track; }
}
for (const k of ['id', 'startTime', 'endTime', 'pauseOnExit']) {
  Object.defineProperty(TextTrackCue.prototype, k, {
    get() { return this[KEY][k]; },
    set(v) {
      this[KEY][k] = k === 'id' ? String(v) : k === 'pauseOnExit' ? !!v : cueTime(v, k, setting(k, 'TextTrackCue'));
      if (this[KEY].track && k.endsWith('Time')) cuesChanged(this[KEY].track);
    },
    enumerable: true, configurable: true,
  });
}
// (A cue may last for ever.)
const cueTime = (v, name, what) => {
  if (name !== 'endTime') return double(v, what);
  v = Number(v);
  if (isNaN(v)) throw new TypeError(`${what}The endTime is not a number.`);
  if (v === -Infinity) throw new TypeError(`${what}The endTime is infinite.`);
  return v;
};
const percent = (v, name) => {
  const what = setting(name, 'VTTCue');
  v = double(v, what);
  if (v < 0 || v > 100) throw domErr('IndexSizeError', `${what}The value provided (${v}) is outside the range [0, 100].`);
  return v;
};
const auto = (v, name, number) => {
  if (v === 'auto') return v;
  if (v === null || typeof v === 'string' && isNaN(Number(v))) throw new TypeError(`${setting(name, 'VTTCue')}The provided value '${v}' is not a valid enum value of type AutoKeyword.`);
  return number(v, name);
};
const oneOf = values => (v, name, old) => (values.includes(String(v)) ? String(v) : old);
const CUE = {
  text: String, vertical: oneOf(['', 'rl', 'lr']), snapToLines: Boolean, line: (v, name) => auto(v, name, v => double(v, setting(name, 'VTTCue'))),
  position: (v, name) => auto(v, name, percent), size: percent, align: oneOf(['start', 'center', 'end', 'left', 'right']),
};
function VTTCue(startTime, endTime, text) {
  if (!new.target) throw new TypeError("Failed to construct 'VTTCue': Please use the 'new' operator, this DOM object constructor cannot be called as a function.");
  if (arguments.length < 3) throw new TypeError(`Failed to construct 'VTTCue': 3 arguments required, but only ${arguments.length} present.`);
  const what = "Failed to construct 'VTTCue': ";
  startTime = cueTime(startTime, 'startTime', what);
  endTime = cueTime(endTime, 'endTime', what);
  const c = Reflect.construct(EventTarget, [], new.target);
  c[KEY] = { id: '', startTime, endTime, pauseOnExit: false, track: null,
    text: String(text), vertical: '', snapToLines: true, line: 'auto', position: 'auto', size: 100, align: 'center',
    // (Only files set these. 1: start, 2: center, 3: end; 0: `auto`.)
    lineAlign: 1, positionAlign: 0 };
  return c;
}
Object.setPrototypeOf(VTTCue.prototype, TextTrackCue.prototype);
Object.setPrototypeOf(VTTCue, TextTrackCue);
getters(VTTCue.prototype, Object.fromEntries(Object.keys(CUE).map(k => [k, [function () { return this[KEY][k]; }, function (v) { this[KEY][k] = CUE[k](v, k, this[KEY][k]); if (this[KEY].track) cuesChanged(this[KEY].track); }]])));
defineProps(VTTCue.prototype, {
  getCueAsHTML() {
    const out = document.createDocumentFragment(), nodes = M.cueNodes(this.text);
    let at = out;
    if (!this.text) out.append('');
    for (const n of nodes) {
      if (typeof n === 'string') at.append(n);
      else if (typeof n === 'number') {
        const p = (v, l = 2) => String(v).padStart(l, '0'), ms = Math.round(n * 1000);
        at.append(document.createProcessingInstruction('timestamp', `${p(Math.floor(ms / 3600000))}:${p(Math.floor(ms / 60000) % 60)}:${p(Math.floor(ms / 1000) % 60)}.${p(ms % 1000, 3)}`));
      } else if (n === null) at = at.parentNode;
      else {
        const [tag, classes, value] = n, e = I.make(['c', 'v', 'lang'].includes(tag) ? 'span' : tag);
        if (value !== null) I.setAttr(e[ID], tag === 'v' ? 'title' : 'lang', value);
        if (classes) I.setAttr(e[ID], 'class', classes);
        at.append(e);
        at = e;
      }
    }
    return out;
  },
});
// The track of a `<track>` element (`default` ones start showing).
I.trackOf = el => memo(el, 'tk', () => {
  const t = new TextTrack(TT, '', '', '', '', 'disabled');
  t[KEY].el = el;
  return t;
});
I.trackState = el => I.trackOf(el)[KEY].state;
// Fetch the file of a `<track>` once its track is wanted.
function loadTrack(t, again) {
  const k = t[KEY];
  if (!k.el || k.mode === 'disabled' || !again && k.state !== TRACK_NONE) return;
  const parent = k.el.parentNode, media = parent && isMedia(parent.localName) ? parent : null;
  if (!media || k.load && !again) return;
  const turn = ++loads;
  k.load = turn;
  task(async () => {
    if (k.load !== turn) return;
    k.state = TRACK_LOADING;
    if (k.cues.length) {
      for (const c of k.cues.splice(0)) c[KEY].track = null;
      cuesChanged(t);
    }
    const url = k.el.src;
    let text = null;
    if (url) {
      I.loadChunk('net');
      // (Any failure on the way is the same `error`.)
      text = await I.fetchTrack(url, media.crossOrigin).then(res => (res.ok ? res.text() : null)).catch(() => null);
    }
    const file = text === null ? null : M.vtt(text);
    if (k.load !== turn) return;
    k.load = 0;
    k.state = file ? TRACK_LOADED : TRACK_ERROR;
    if (file) {
      const [styles, texts, nums] = file;
      k.styles = styles;
      for (let i = 0; i * 2 < texts.length; i++) {
        const n = nums.slice(i * 10, i * 10 + 10), c = new VTTCue(n[0], n[1], texts[i * 2 + 1]);
        Object.assign(c[KEY], { id: texts[i * 2], track: t, vertical: ['', 'rl', 'lr'][n[2]], snapToLines: !!n[3], line: isNaN(n[4]) ? 'auto' : n[4], lineAlign: n[5],
          position: isNaN(n[6]) ? 'auto' : n[6], positionAlign: n[7], size: n[8], align: ['start', 'center', 'end', 'left', 'right'][n[9]] });
        k.cues.push(c);
      }
      // (Script may have added some meanwhile.)
      k.cues.sort(cueOrder);
      cuesChanged(t);
    }
    const e = new Event(file ? 'load' : 'error');
    e[I.EV].trusted = true;
    dispatch(k.el, e);
  });
}
let loads = 0;
const isMedia = name => name === 'video' || name === 'audio';
const cueOrder = (a, b) => a.startTime - b.startTime || b.endTime - a.endTime;
// `default` decides once per track: the first caption track (unless one
// shows already), and all of the other kinds.
function pickTracks(all) {
  let shown = all.some(t => isCaption(t) && t.mode === 'showing');
  for (const t of all) {
    const k = t[KEY];
    if (!k.el || k.picked) continue;
    k.picked = true;
    if (N.getAttr(k.el[ID], 'default') === null || k.mode !== 'disabled') continue;
    if (isCaption(t)) {
      if (shown) continue;
      shown = true;
    }
    t.mode = t.kind === 'metadata' ? 'hidden' : 'showing';
  }
}
const TrackEvent = I.evClass(I.Event, 'TrackEvent', { track: null });
// A media element's tracks: its `<track>` children, then `addTextTrack`
// ones, mirrored onto indexed properties when read.
class TextTrackList extends EventTarget {
  constructor(token, el) {
    if (token !== TT) illegal();
    super();
    // `known`: the tracks when last asked for.
    this[KEY] = { el, added: [], known: null, picking: false };
  }
  get length() { return tracksOf(this).length; }
  getTrackById(id) { return tracksOf(this).find(t => t.id === String(id)) || null; }
  [Symbol.iterator]() { return tracksOf(this)[Symbol.iterator](); }
}
function tracksOf(list) {
  const k = list[KEY];
  const all = [...k.el.children].filter(c => c.localName === 'track').map(I.trackOf).concat(k.added);
  const known = k.known || all;
  for (let i = 0; i < Math.max(all.length, known.length); i++) {
    if (i < all.length) Object.defineProperty(list, i, { value: all[i], enumerable: true, configurable: true });
    else delete list[i];
  }
  const tell = (type, track) => task(() => dispatch(list, new TrackEvent(type, { track })));
  for (const t of known) if (!all.includes(t)) { t[KEY].list = null; tell('removetrack', t); }
  let fresh = false;
  for (const t of all) {
    t[KEY].list = list;
    if (!known.includes(t)) tell('addtrack', t);
    if (t[KEY].el && !t[KEY].picked) fresh = true;
    loadTrack(t);
  }
  k.known = all;
  if (fresh && !k.picking) {
    k.picking = true;
    task(() => { k.picking = false; pickTracks(tracksOf(list)); });
  }
  if (all.length !== known.length) runCues(k.el, stateOf(k.el));
  return all;
}
const textTracksOf = el => {
  const l = memo(el, 'tt', () => {
    const list = stateOf(el).tracks = new TextTrackList(TT, el);
    I.loadChunk('extra');
    I.watchChildren(el, () => tracksOf(list));
    return list;
  });
  tracksOf(l);
  return l;
};
for (const [C, types] of [[TextTrack, ['cuechange']], [TextTrackCue, ['enter', 'exit']], [TextTrackList, ['change', 'addtrack', 'removetrack']]]) {
  getters(C.prototype, Object.fromEntries(types.map(type => ['on' + type, [function () { return I.getHandler(this, type); }, function (f) { I.setHandler(this, type, f); }]])));
}
for (const [C, tag] of [[TextTrack, 'TextTrack'], [TextTrackList, 'TextTrackList'], [TextTrackCue, 'TextTrackCue'], [TextTrackCueList, 'TextTrackCueList'], [VTTCue, 'VTTCue']]) {
  Object.defineProperty(C.prototype, Symbol.toStringTag, { value: tag, configurable: true });
}
// --- element members -------------------------------------------------------
function setVolume(el, volume, muted) {
  const s = stateOf(el);
  if (volume === s.volume && muted === isMuted(el)) return;
  s.volume = volume;
  s.muted = muted;
  if (s.player) M.volume(s.player, volume, muted);
  keep(el, s);
  setTimeout(() => fire(el, 'volumechange'), 0);
}
const playable = rate => rate === 0 || rate >= 0.0625 && rate <= 16;
// What `M.state` counts, of the current player.
const counted = (el, i) => { const s = stateOf(el); return s.player ? M.state(s.player)[i] : 0; };
const mediaProto = p => {
  reflect(p, [['src', 'src', 'url'], ['autoplay', 'autoplay', 'bool'], ['loop', 'loop', 'bool'], ['controls', 'controls', 'bool'], ['crossOrigin', 'crossorigin', 'cors'], ['preload']]);
  getters(p, {
    paused() { return stateOf(this).paused; },
    ended() { return stateOf(this).ended; },
    seeking() { return stateOf(this).seeking; },
    currentTime: [function () { return currentTimeOf(stateOf(this)); }, function (v) { setCurrentTime(this, stateOf(this), double(v, setting('currentTime'))); }],
    duration() { return stateOf(this).duration; },
    readyState() { return stateOf(this).readyState; },
    networkState() { return stateOf(this).networkState; },
    error() { return stateOf(this).error; },
    currentSrc() { return stateOf(this).currentSrc; },
    volume: [function () { return stateOf(this).volume; }, function (v) {
      const n = Number(v);
      if (!isFinite(n)) throw new TypeError("Failed to set the 'volume' property on 'HTMLMediaElement': The provided double value is non-finite.");
      if (n < 0 || n > 1) throw domErr('IndexSizeError', `Failed to set the 'volume' property on 'HTMLMediaElement': The volume provided (${n}) is outside the range [0, 1].`);
      setVolume(this, n, isMuted(this));
    }],
    sinkId() { return stateOf(this).sink || ''; },
    muted: [function () { return isMuted(this); }, function (v) { setVolume(this, stateOf(this).volume, !!v); }],
    defaultMuted: [function () { return has(this, 'muted'); }, function (v) {
      // Only the default: it does not change what is muted now.
      const s = stateOf(this);
      s.muted ??= has(this, 'muted');
      if (v) setAttr(nid(this), 'muted', '');
      else removeAttr(nid(this), 'muted');
    }],
    playbackRate: [function () { return stateOf(this).rate; }, function (v) {
      const s = stateOf(this), r = double(v, setting('playbackRate'));
      if (s.stream) return;
      if (!playable(r)) throw domErr('NotSupportedError', `${setting('playbackRate')}The provided playback rate (${r}) is not in the supported playback range.`);
      setRate(this, s, r);
    }],
    defaultPlaybackRate: [function () { return stateOf(this).defaultRate; }, function (v) {
      const s = stateOf(this), r = double(v, setting('defaultPlaybackRate'));
      if (r === s.defaultRate || !playable(r)) return;
      s.defaultRate = r;
      fire(this, 'ratechange');
    }],
    preservesPitch: [function () { return stateOf(this).preservesPitch; }, function (v) { stateOf(this).preservesPitch = !!v; }],
    buffered() { const s = stateOf(this); return ranges(s.player ? M.buffered(s.player) : []); },
    seekable() {
      const s = stateOf(this);
      if (isNaN(s.duration) || s.stream) return ranges([]);
      if (s.duration !== Infinity) return ranges([0, s.duration]);
      const flat = s.player ? M.buffered(s.player) : [], live = s.ms && s.ms[KEY].live;
      if (live) return ranges([Math.min(live[0], flat[0] ?? live[0]), Math.max(live[1], flat.at(-1) ?? live[1])]);
      return ranges(s.ms && !flat.length ? [] : [0, s.ms ? flat.at(-1) : Infinity]);
    },
    played() {
      const s = stateOf(this);
      const t = currentTimeOf(s);
      return ranges(t > 0 ? [0, t] : []);
    },
    textTracks() { return textTracksOf(this); },
    webkitAudioDecodedByteCount() { return counted(this, 7); },
    webkitVideoDecodedByteCount() { return counted(this, 8); },
    disableRemotePlayback: [function () { return !!ownState(this).drp; }, function (v) { ownState(this).drp = !!v; }],
    srcObject: [function () { return stateOf(this).stream; }, function (v) {
      if (v != null) {
        if (typeof v === 'object') I.loadChunk('mstream');
        if (typeof v !== 'object' || !I.mstream.is(v)) throw new TypeError("Failed to set the 'srcObject' property on 'HTMLMediaElement': The provided value is not of type '(MediaSourceHandle or MediaStream)'.");
      }
      const s = stateOf(this);
      releasePlayer(s);
      s.stream = v ?? null;
      startLoad(this);
    }],
  });
  defineProps(p, {
    play() { decide(this); return play(this); },
    pause() { decide(this); pause(this); },
    // An explicit `load()` ignores `preload="none"` (Chrome's
    // `ignore_preload_none_`): Apple's hero video loads, then plays on
    // `canplay`.
    load() { startLoad(this, true); },
    captureStream() { return captureStream(this); },
    async setSinkId(sinkId) {
      const id = String(sinkId), s = stateOf(this);
      if (id === (s.sink || '')) return;
      I.loadChunk('perm');
      // (The default device is everyone's.)
      if (id && id !== 'default') {
        if (!I.speakers()[1]) throw domErr('SecurityError', 'No permission to use requested device');
        if (!await I.findSpeaker(id)) throw domErr('NotFoundError', 'Requested device not found');
      }
      s.sink = id;
      if (s.player) M.sink(s.player, id);
    },
    canPlayType(type) {
      const t = nstr(type).trim();
      if (t === '') return '';
      return M.canPlayType(t);
    },
    fastSeek(t) { setCurrentTime(this, stateOf(this), double(t, "Failed to execute 'fastSeek' on 'HTMLMediaElement': ")); },
    addTextTrack(kind, label = '', language = '') {
      kind = String(kind);
      if (!['subtitles', 'captions', 'descriptions', 'chapters', 'metadata'].includes(kind)) {
        throw new TypeError(`Failed to execute 'addTextTrack' on 'HTMLMediaElement': The provided value '${kind}' is not a valid enum value of type TextTrackKind.`);
      }
      const list = textTracksOf(this);
      const t = new TextTrack(TT, kind, String(label), String(language), '', 'hidden');
      list[KEY].added.push(t);
      tracksOf(list);
      task(() => dispatch(list, new Event('change')));
      return t;
    },
  });
};
// Encrypted Media Extensions: the `eme` chunk.
if (G.isSecureContext) {
  getters(HTMLMediaElement.prototype, { mediaKeys() { return stateOf(this).keys; } });
  defineProps(HTMLMediaElement.prototype, { async setMediaKeys(mediaKeys) { I.loadChunk('eme'); return I.eme.setMediaKeys(this, stateOf(this), mediaKeys); } });
}
getters(HTMLMediaElement.prototype, Object.fromEntries(['encrypted', 'waitingforkey'].map(type => ['on' + type, [function () { return I.getHandler(this, type); }, function (f) { I.setHandler(this, type, f); }]])));
const mediaInit = p => { Object.setPrototypeOf(p, HTMLMediaElement.prototype); };
const videoInit = p => {
  mediaInit(p);
  reflect(p, [['poster', 'poster', 'url'], ['playsInline', 'playsinline', 'bool']]);
  const reflected = 'disablepictureinpicture';
  getters(p, { disablePictureInPicture: [function () { return has(this, reflected); }, function (v) {
    if (v) { setAttr(nid(this), reflected, ''); if (PICTURE.el === this) { M.picture(null); leavePicture(false); } } else I.removeAttr(this[ID], reflected);
  }] });
  getters(p, {
    videoWidth() { return stateOf(this).videoWidth; },
    videoHeight() { return stateOf(this).videoHeight; },
    webkitDecodedFrameCount() { return counted(this, 4); },
    webkitDroppedFrameCount() { return counted(this, 5); },
  });
  defineProps(p, {
    getVideoPlaybackQuality() {
      const s = stateOf(this);
      const st = s.player ? M.state(s.player) : [0, 0, 0, 0, 0, 0, 0];
      const q = Object.create(VideoPlaybackQuality.prototype);
      q[KEY] = [performance.now(), st[4], st[5]];
      return q;
    },
    requestVideoFrameCallback(cb) {
      if (typeof cb !== 'function') throw new TypeError("Failed to execute 'requestVideoFrameCallback' on 'HTMLVideoElement': parameter 1 is not of type 'Function'.");
      const s = stateOf(this);
      const id = s.vfcSeq++;
      s.vfc.push({ id, cb });
      startVfc(this, s);
      tellSeen(s);
      return id;
    },
    cancelVideoFrameCallback(id) {
      const s = stateOf(this);
      const i = s.vfc.findIndex(f => f.id === id);
      if (i >= 0) s.vfc.splice(i, 1);
    },
  });
};
I.htmlInits.HTMLVideoElement = videoInit;
I.htmlInits.HTMLAudioElement = mediaInit;
htmlClass('HTMLVideoElement', ['video'], videoInit);
// --- picture-in-picture ----------------------------------------------------
// `M.picture` asks the browser for the window, `I.pictureNews` hears of it.
const PICTURE = { el: null, win: null, asked: [] };
const PICTURE_TOKEN = {};
class PictureInPictureWindow extends EventTarget {
  constructor(token, size) {
    if (token !== PICTURE_TOKEN) throw new TypeError("Failed to construct 'PictureInPictureWindow': Illegal constructor");
    super();
    this[KEY] = size;
  }
}
getters(PictureInPictureWindow.prototype, {
  width() { return this[KEY][0]; },
  height() { return this[KEY][1]; },
  onresize: [function () { return I.getHandler(this, 'resize'); }, function (f) { I.setHandler(this, 'resize', f); }],
});
Object.defineProperty(PictureInPictureWindow.prototype, Symbol.toStringTag, { value: 'PictureInPictureWindow', configurable: true });
class PictureInPictureEvent extends I.Event {
  constructor(type, init) {
    const what = "Failed to construct 'PictureInPictureEvent': ", at = what + "Failed to read the 'pictureInPictureWindow' property from 'PictureInPictureEventInit': ";
    if (arguments.length < 2) throw new TypeError(`${what}2 arguments required, but only ${arguments.length} present.`);
    const win = init == null ? undefined : init.pictureInPictureWindow;
    if (win === undefined) throw new TypeError(at + 'Required member is undefined.');
    if (!(win instanceof PictureInPictureWindow)) throw new TypeError(at + "Failed to convert value to 'PictureInPictureWindow'.");
    super(type, init);
    this[KEY] = win;
  }
}
getters(PictureInPictureEvent.prototype, { pictureInPictureWindow() { return this[KEY]; } });
Object.defineProperty(PictureInPictureEvent.prototype, Symbol.toStringTag, { value: 'PictureInPictureEvent', configurable: true });
const pictureEvent = (el, win, type) => {
  const e = new PictureInPictureEvent(type, { bubbles: true, pictureInPictureWindow: win });
  e[I.EV].trusted = true;
  dispatch(el, e);
};
const pictured = (el, on) => { const s = stateOf(el); s.pictured = on; tellStates(s); };
function leavePicture(pauses) {
  const { el, win } = PICTURE;
  if (!el) return;
  PICTURE.el = PICTURE.win = null;
  win[KEY] = [0, 0];
  pictured(el, false);
  if (pauses) pause(el);
  pictureEvent(el, win, 'leavepictureinpicture');
}
I.pictureNews = ([kind, a, b]) => {
  if (kind === 0) {
    const asked = PICTURE.asked.shift();
    if (asked) {
      leavePicture(false);
      PICTURE.el = asked.el;
      PICTURE.win = new PictureInPictureWindow(PICTURE_TOKEN, [a, b]);
      pictured(asked.el, true);
      pictureEvent(asked.el, PICTURE.win, 'enterpictureinpicture');
      asked.resolve(PICTURE.win);
    } else if (PICTURE.win && (PICTURE.win[KEY][0] !== a || PICTURE.win[KEY][1] !== b)) {
      PICTURE.win[KEY] = [a, b];
      dispatch(PICTURE.win, new Event('resize'));
    }
  } else if (kind === 1) {
    PICTURE.asked.shift()?.reject(domErr('NotAllowedError', "Failed to execute 'requestPictureInPicture' on 'HTMLVideoElement': Picture-in-Picture is not available."));
  } else if (kind === 2) leavePicture(!!a);
  else if (PICTURE.el) I.mediaControl(PICTURE.el[I.ID], 0, 0);
};
I.pictureAllowed = () => M.pictureAllowed();
// The element as a document or shadow root sees it.
I.pictureOf = root => {
  let el = PICTURE.el;
  while (el) {
    const at = el.getRootNode();
    if (at === root) return el;
    if (!at.host) return root === document ? el : null;
    el = at.host;
  }
  return null;
};
I.exitPicture = doc => {
  if (doc !== document || !PICTURE.el) throw domErr('InvalidStateError', "Failed to execute 'exitPictureInPicture' on 'Document': There is no Picture-in-Picture element in this document.");
  M.picture(null);
  leavePicture(false);
};
defineProps(HTMLVideoElement.prototype, {
  async requestPictureInPicture() {
    const s = stateOf(this), no = (name, why) => domErr(name, "Failed to execute 'requestPictureInPicture' on 'HTMLVideoElement': " + why);
    if (!M.pictureAllowed()) throw no('SecurityError', 'Access to the feature "picture-in-picture" is disallowed by permissions policy.');
    if (s.readyState === HAVE_NOTHING) throw no('InvalidStateError', 'Metadata for the video element are not loaded yet.');
    if (!s.videoWidth) throw no('InvalidStateError', 'The video element has no video track.');
    if (has(this, 'disablepictureinpicture')) throw no('InvalidStateError', '"disablePictureInPicture" attribute is present.');
    if (PICTURE.el === this) return PICTURE.win;
    if (!PICTURE.el && !N.activation()[1]) throw no('NotAllowedError', "Must be handling a user gesture if there isn't already an element in Picture-in-Picture.");
    if (!M.picture(s.node)) throw no('NotAllowedError', 'Picture-in-Picture is not available.');
    return new Promise((resolve, reject) => { PICTURE.asked.push({ el: this, resolve, reject }); });
  },
});
getters(HTMLVideoElement.prototype, Object.fromEntries(['enterpictureinpicture', 'leavepictureinpicture'].map(type => ['on' + type, [function () { return I.getHandler(this, type); }, function (f) { I.setHandler(this, type, f); }]])));
htmlClass('HTMLAudioElement', ['audio'], mediaInit);
mediaProto(HTMLMediaElement.prototype);
I.moreMembers('HTMLMediaElement', HTMLMediaElement.prototype);
function startVfc(el, s) {
  if (s.vfcTimer) return;
  const step = () => {
    s.vfcTimer = 0;
    if (!s.vfc.length) return;
    if (s.player) {
      const st = M.state(s.player);
      const presented = st[6];
      if (presented !== s.presented) {
        s.presented = presented;
        const now = performance.now();
        const mediaTime = currentTimeOf(s);
        for (const f of s.vfc.splice(0)) {
          try {
            f.cb(now, { presentationTime: now / 1000, expectedDisplayTime: now / 1000, width: s.videoWidth, height: s.videoHeight, mediaTime, presentedFrames: presented, processingDuration: 0 });
          } catch (e) { report(e); }
        }
        if (!s.vfc.length) return;
      }
    }
    s.vfcTimer = setTimeout(step, 40);
  };
  s.vfcTimer = setTimeout(step, 40);
}
// --- entry points (Rust -> chunk) -----------------------------------------
I.mediaPlayer = el => {
  const s = stateOf(el);
  if (s.select) s.select();
  return s.player;
};
// A media element left the document and is not back by the end of the task.
I.mediaRemoved = id => {
  const s = states.get(id);
  if (!s || (s.paused && !s.watched)) return;
  const el = wrap(id);
  setTimeout(() => {
    if (N.connected(id)) return;
    pause(el);
    if (!s.watched) return;
    s.watched = false;
    seenWatch.remove(el);
    onSeen(el, s, false);
  }, 0);
};
// Elements whose wrapper is gone, but not the tree they are in.
const loose = new Set();
I.mediaGone = id => {
  if (states.has(id)) loose.add(id);
  for (const node of loose) {
    if (N.name(node) === 'video' || N.name(node) === 'audio') continue;
    loose.delete(node);
    discard(states.get(node));
  }
};
const otherAttr = I.mediaAttr;
I.mediaAttr = (id, name) => {
  const own = N.name(id);
  let media = id;
  if (own === 'source') {
    media = N.parent(id);
    if (media == null) return null;
    const parent = N.name(media);
    if (parent !== 'video' && parent !== 'audio') return null;
  } else if (own === 'track') {
    if (name !== 'src') return null;
    return () => { const el = wrap(id); if (el) loadTrack(I.trackOf(el), true); };
  } else if (own !== 'video' && own !== 'audio') {
    return otherAttr ? otherAttr(id, name) : null;
  }
  return value => {
    if (own === 'source') {
      const s = states.get(media);
      if (!s) return;
      if (s.networkState === NET_NO_SOURCE || s.networkState === NET_EMPTY) startLoad(wrap(media));
      return;
    }
    // (Without `src` it goes on with what it has.)
    if (name !== 'src' || value === null) return;
    const el = wrap(id);
    if (el) startLoad(el);
  };
};
I.mediaInserted = id => {
  const name = N.name(id);
  if (name !== 'video' && name !== 'audio') return;
  // (Outside the document it starts with its first `<source>`.)
  if (!N.connected(id) && ![...N.childIds(id)].some(c => N.name(c) === 'source')) return;
  const el = wrap(id);
  if (!el) return;
  if ([...N.childIds(id)].some(c => N.name(c) === 'track')) textTracksOf(el);
  const s = states.get(id);
  if (!s || s.networkState === NET_EMPTY) startLoad(el);
  else if (waitsForSource(s) && !s.select) selectResource(el, s, s.force);
  else track(el, s);
};
I.mediaEvents = (id, events) => {
  const node = byPlayer.get(id);
  if (node === undefined) return;
  const s = states.get(node);
  if (!s || s.player !== id) return;
  const el = wrap(node);
  if (el) onPlayerEvents(el, s, events);
};
I.mediaControl = (id, kind, value) => {
  const el = wrap(id);
  if (!el) return;
  const s = stateOf(el);
  if (kind === 0) {
    decide(el);
    if (s.paused) play(el).then(undefined, report);
    else pause(el);
  } else if (kind === 1) {
    el.muted = !el.muted;
  } else if (kind === 7) {
    // The caption button: each of the tracks in turn, then none.
    const all = tracksOf(textTracksOf(el)).filter(isCaption), at = all.findIndex(t => t.mode === 'showing');
    for (const t of all) if (t.mode === 'showing') t.mode = 'disabled';
    if (at + 1 < all.length) all[at + 1].mode = 'showing';
  } else if (kind === 6) {
    (document.fullscreenElement === el ? document.exitFullscreen() : el.requestFullscreen()).then(undefined, () => {});
  } else if (kind === 9) {
    // (Those of Chrome's menu.)
    const all = [0.25, 0.5, 0.75, 1, 1.25, 1.5, 1.75, 2];
    el.playbackRate = all.find(r => r > s.rate) ?? all[0];
  } else if (kind === 8) {
    (PICTURE.el === el ? document.exitPictureInPicture() : el.requestPictureInPicture()).then(undefined, () => {});
  } else {
    // The sliders' `input` events come out of the controls (Chrome).
    const moved = () => { const e = new Event('input', { bubbles: true, composed: true }); e[I.EV].trusted = true; dispatch(el, e); };
    if (kind <= 3) {
      const d = isFinite(s.duration) ? s.duration : 0, now = currentTimeOf(s);
      const t = Math.min(d, Math.max(0, kind === 2 ? value * d : now + value * d));
      if (t === now) return;
      moved();
      setCurrentTime(el, s, t);
    } else {
      const v = Math.min(1, Math.max(0, kind === 4 ? value : s.volume + value));
      if (v === s.volume) return;
      moved();
      setVolume(el, v, isMuted(el));
    }
  }
};
I.mediaReady = true;
({ MediaError, MediaSource, PictureInPictureEvent, PictureInPictureWindow, SourceBuffer, SourceBufferList, TimeRanges, VideoPlaybackQuality, TextTrack, TextTrackList, TextTrackCue, TextTrackCueList, VTTCue, TrackEvent });
}
//# chunk forms
'use strict';
{
const { I, N } = this;
I.loadChunk('dom');
const G = globalThis;
const { ID, KEY, EV, memo, getters, defineProps, illegal, domErr, nstr, toIndex, setAttr, removeAttr, nid, wrap, insertNode, removeNode, staticList, document, dispatch,
  Event, SubmitEvent, reflect, defineHtmlClass: htmlClass, tokenList } = I;
// Form-control natives (`forms.rs`): the page owns control state.
const F = I.F || (I.F = N.forms());
const CHECKED = 1 << 7, INDETERMINATE = 1 << 8, DISABLED = 1 << 9;
// `popoverTargetElement` (the `popovertarget` id's element, or one set
// explicitly) and `popoverTargetAction` on buttons and inputs.
const popoverTargets = new WeakMap();
const popoverInvoker = p => getters(p, {
  popoverTargetElement: [function () {
    const el = popoverTargets.get(this);
    let root = this.getRootNode();
    if (el) {
      // (Only what is in its tree, or in one around that.)
      for (const at = el.getRootNode(); at !== root;) { if (!root.host) return null; root = root.host.getRootNode(); }
      return el;
    }
    const v = N.getAttr(this[ID], 'popovertarget');
    return v && root.getElementById ? root.getElementById(v) : null;
  }, function (el) {
    if (el == null) { popoverTargets.delete(this); I.removeAttr(this[ID], 'popovertarget'); return; }
    if (!I.isA(el, 1)) throw new TypeError(`Failed to set the 'popoverTargetElement' property on '${this.constructor.name}': Failed to convert value to 'Element'.`);
    popoverTargets.set(this, el);
    setAttr(this[ID], 'popovertarget', '');
  }],
  popoverTargetAction: [function () {
    const v = (N.getAttr(this[ID], 'popovertargetaction') || '').toLowerCase();
    return v === 'show' || v === 'hide' ? v : 'toggle';
  }, function (v) { setAttr(this[ID], 'popovertargetaction', String(v)); }],
});
// `command`/`commandfor` of buttons (run by the `misc` chunk).
const COMMANDS = ['toggle-popover', 'show-popover', 'hide-popover', 'close', 'request-close', 'show-modal'];
const commandTargets = new WeakMap();
const commandInvoker = p => getters(p, {
  command: [function () {
    const v = N.getAttr(this[ID], 'command') || '', known = v.toLowerCase();
    return v.startsWith('--') ? v : COMMANDS.includes(known) ? known : '';
  }, function (v) { setAttr(this[ID], 'command', String(v)); }],
  commandForElement: [function () {
    const el = commandTargets.get(this), v = N.getAttr(this[ID], 'commandfor');
    if (el && v === '') return el.getRootNode() === this.getRootNode() ? el : null;
    return v ? wrap(N.byIdIn(this.getRootNode()[ID], v)) : null;
  }, function (el) {
    if (el == null) { commandTargets.delete(this); I.removeAttr(this[ID], 'commandfor'); return; }
    if (!I.isA(el, 1)) throw new TypeError("Failed to set the 'commandForElement' property on 'HTMLButtonElement': Failed to convert value to 'Element'.");
    commandTargets.set(this, el);
    setAttr(this[ID], 'commandfor', '');
  }],
});
I.formDisabled = id => (F.flags(id) & DISABLED) !== 0;
// `el.click()` activation of form controls and labels (the `dom` chunk
// dispatches the click): checkboxes/radios toggle before the dispatch and
// revert when it is canceled (legacy pre-activation).
I.preActivate = id => {
  if (N.name(id) !== 'input') return null;
  const t = inputType(id);
  if (t !== 'checkbox' && t !== 'radio') return null;
  // (Disabled or not: `click()` does not come here then, `dispatchEvent` does.)
  const f = F.flags(id);
  const pre = { id, t, checked: (f & CHECKED) !== 0, ind: (f & INDETERMINATE) !== 0, prev: null };
  if (t === 'checkbox') { F.setChecked(id, !pre.checked); F.setIndeterminate(id, false); }
  else if (!pre.checked) { pre.prev = F.checkedRadio(id); F.setChecked(id, true); }
  return pre;
};
I.revertActivation = p => {
  if (p.t === 'checkbox') { F.setChecked(p.id, p.checked); F.setIndeterminate(p.id, p.ind); }
  else if (!p.checked) { if (p.prev !== null) F.setChecked(p.prev, true); else F.setChecked(p.id, false); }
};
I.formActivate = (t, pre, origin) => {
  const name = N.name(t);
  const w = wrap(t);
  if (name === 'label') { labelActivation(t, origin); return; }
  if (pre) {
    if (pre.t === 'checkbox' || !pre.checked) { fire(w, 'input', true, false); fire(w, 'change', true, false); }
    return;
  }
  if (F.flags(t) & DISABLED) return;
  const type = name === 'button' ? buttonType(t) : inputType(t);
  if (type === 'file') { F.chooseFiles(t); return; }
  if (type !== 'submit' && type !== 'image' && type !== 'reset') return;
  const form = F.owner(t);
  if (form === null) return;
  if (type === 'reset') resetForm(wrap(form)); else submitForm(wrap(form), w);
};
const TEXT_ENTRY = /^(text|search|tel|url|email|password|number|date|month|week|time|datetime-local|color)$/;
// A label forwards the click to its control (text controls and selects are
// focused instead), unless it was on interactive content inside the label.
function labelActivation(lid, origin) {
  for (let n = origin; n != null && n !== lid; n = N.parent(n)) if (/^(select|textarea|iframe|details|embed|video|audio)$/.test(N.name(n))) return;
  const c = labelControl(lid);
  if (c === null || c === origin) return;
  const name = N.name(c);
  const el = wrap(c);
  if (name === 'select' || name === 'textarea' || (name === 'input' && TEXT_ENTRY.test(inputType(c)))) el.focus();
  else el.click();
}
// --- form controls (PLAN.md §9.2) ----------------------------------------------
// Values, checkedness/selectedness, selection and validity are the page's:
// `F` forwards to the `ScriptHost` form methods and reads the form flags.
// Script fires the events of the algorithms it starts (`invalid`, `submit`,
// `reset`, `select`, click activation) around those calls.
const INPUT_TYPES = 'hidden text search tel url email password date month week time datetime-local number range color checkbox radio file submit image reset button'.split(' ');
const inputType = id => { const t = (N.getAttr(id, 'type') || '').trim().toLowerCase(); return INPUT_TYPES.includes(t) ? t : 'text'; };
const buttonType = id => { const t = (N.getAttr(id, 'type') || '').trim().toLowerCase(); return t === 'reset' || t === 'button' ? t : 'submit'; };
const LISTED = /^(button|fieldset|input|object|output|select|textarea)$/;
const LABELABLE = /^(button|input|meter|output|progress|select|textarea)$/;
const labelable = id => N.kind(id) === 1 && N.ns(id) === 0 && (LABELABLE.test(N.name(id)) || (N.name(id).includes('-') && F.associated(id))) && (N.name(id) !== 'input' || inputType(id) !== 'hidden');
const treeRoot = id => { const a = N.ancestors(id); return a.length ? a[a.length - 1] : id; };
function labelControl(lid) {
  const f = N.getAttr(lid, 'for');
  if (f !== null) { const t = f === '' ? null : N.byIdIn(treeRoot(lid), f); return t != null && labelable(t) ? t : null; }
  for (const d of N.byTag(lid, '*')) if (labelable(d)) return d;
  return null;
}
function fire(el, type, bubbles, cancelable) {
  const ev = new Event(type, { bubbles, cancelable, composed: type === 'input' });
  ev[EV].trusted = true;
  return dispatch(el, ev);
}
function setControlValue(el, v) {
  const id = el[ID];
  if (!F.setValue(id, nstr(v)) && N.name(id) === 'input' && inputType(id) === 'file') throw domErr('InvalidStateError', 'This input element accepts a filename, which may only be programmatically set to the empty string.');
}

// Constraint validation.
class ValidityState {
  constructor() { illegal(); }
}
['valueMissing', 'typeMismatch', 'patternMismatch', 'tooLong', 'tooShort', 'rangeUnderflow', 'rangeOverflow', 'stepMismatch', 'badInput', 'customError'].forEach((k, i) => {
  Object.defineProperty(ValidityState.prototype, k, { get() { return (validity(this[KEY])[0] & (1 << i)) !== 0; }, configurable: true, enumerable: true });
});
Object.defineProperty(ValidityState.prototype, Symbol.toStringTag, { value: 'ValidityState', configurable: true });
getters(ValidityState.prototype, { valid() { return validity(this[KEY])[0] === 0; } });
// What the page does not know yet is whether a `pattern` matches a value.
function validity(id) {
  const misses = F.patternMisses(id);
  for (let i = 0; i < misses.length; i += 2) {
    let ok = null;
    try { new I.RE(misses[i], 'v'); ok = Reflect.apply(I.reExec, new I.RE(`^(?:${misses[i]})$`, 'v'), [misses[i + 1]]) !== null; } catch {}
    F.patternResult(id, misses[i], misses[i + 1], ok);
  }
  return F.validity(id);
}
const invalid = id => { const v = validity(id); return v[1] && v[0] !== 0; };
// `checkValidity()` / `reportValidity()` of one control.
function checkControl(el, report) {
  const id = el[ID];
  if (!invalid(id)) return true;
  if (fire(el, 'invalid', false, true) && report) F.showMessage(id);
  return false;
}
// Validation of a form: `invalid` at each invalid control; when reporting,
// the first whose event was not canceled gets the validation bubble.
function validateForm(fid, report) {
  const bad = F.elements(fid, true).filter(invalid);
  let first = null;
  for (const id of bad) if (fire(wrap(id), 'invalid', false, true) && first === null) first = id;
  if (report && first !== null) F.showMessage(first);
  return bad.length === 0;
}
const controlCommon = (p, isLabelable) => {
  getters(p, {
    form() { return wrap(F.owner(this[ID])); },
    validity() { return memo(this, 'vs', () => { const v = Object.create(ValidityState.prototype); v[KEY] = this[ID]; return v; }); },
    validationMessage() { return validity(this[ID])[2]; },
    willValidate() { return validity(this[ID])[1]; },
  });
  defineProps(p, {
    checkValidity() { return checkControl(this, false); },
    reportValidity() { return checkControl(this, true); },
    setCustomValidity(m) { F.setCustom(this[ID], String(m)); },
  });
  if (isLabelable) getters(p, { labels() { return labelable(this[ID]) ? I.labelsOf(this) : null; } });
};
I.labelsOf = el => staticList(N.byTag(treeRoot(el[ID]), 'label').filter(l => labelControl(l) === el[ID]).map(wrap));

// Submission and reset started by script (`requestSubmit()`, `reset()`,
// `el.click()` on buttons); a form's `submit`/`reset` is not fired again
// while it is being dispatched.
const firing = new Set();
const resetting = new Set();
function submitForm(form, submitter) {
  const fid = form[ID];
  if (firing.has(fid) || !N.connected(fid)) return;
  const sid = submitter ? submitter[ID] : null;
  if (F.submitBlocked()) return F.submit(fid, sid);
  const noValidate = N.getAttr(fid, 'novalidate') !== null || (sid !== null && N.getAttr(sid, 'formnovalidate') !== null);
  if (!noValidate && !validateForm(fid, true)) return;
  const ev = new SubmitEvent('submit', { bubbles: true, cancelable: true, submitter: submitter || null });
  ev[EV].trusted = true;
  firing.add(fid);
  let ok;
  try { ok = dispatch(form, ev); } finally { firing.delete(fid); }
  if (!ok) return;
  // (`method=dialog` closes its dialog.)
  I.loadChunk('dom');
  I.dialogSubmit(form, sid);
  if (I.formDataStep(form, sid)) F.submit(fid, sid);
}
// The `formdata` event of a submission about to happen; what its listeners
// change is what the page sends.
const hears = (form, type) => [...N.path(form[ID], false).map(wrap), G].some(t => t && (((t[I.LS] && t[I.LS].get(type)) || []).length || I.getHandler(t, type)));
// `false`: script carries the submission out, or canceled it.
I.formDataStep = (form, sid) => {
  formDataEvent(form, sid);
  return !I.submitHook || I.submitHook(form, sid == null ? null : wrap(sid));
};
const formDataEvent = (form, sid) => {
  if (!hears(form, 'formdata')) return;
  I.loadChunk('net');
  const data = I.formDataOf(form, sid == null ? null : sid);
  I.fireFormData(form, data);
  F.setEntries(form[ID], I.formEntries(data));
};
I.fireFormData = (form, formData) => {
  if (!hears(form, 'formdata')) return;
  const ev = new I.FormDataEvent('formdata', { bubbles: true, formData });
  ev[EV].trusted = true;
  dispatch(form, ev);
};
function resetForm(form) {
  const fid = form[ID];
  if (resetting.has(fid)) return;
  resetting.add(fid);
  let ok;
  try { ok = fire(form, 'reset', true, true); } finally { resetting.delete(fid); }
  if (!ok) return;
  F.reset(fid);
  if (I.formReset) I.formReset(form);
  for (const id of F.elements(fid, false)) if (N.name(id) === 'output') I.outputReset(wrap(id));
}

// Collections: `form.elements` (named items may be RadioNodeLists),
// `select.options`.
class RadioNodeList extends I.NodeList {}
const isRadio = el => N.name(el[ID]) === 'input' && inputType(el[ID]) === 'radio';
getters(RadioNodeList.prototype, {
  value: [function () {
    for (const el of this) if (isRadio(el) && F.flags(el[ID]) & CHECKED) return F.value(el[ID]) ?? '';
    return '';
  }, function (v) {
    v = nstr(v);
    for (const el of this) if (isRadio(el) && (F.value(el[ID]) ?? '') === v) { F.setChecked(el[ID], true); return; }
  }],
});
const radioList = ids => Object.setPrototypeOf(ids.map(wrap), RadioNodeList.prototype);
const namedResult = ids => (!ids.length ? undefined : ids.length === 1 ? wrap(ids[0]) : radioList(ids));
const collection = (name, Base) => {
  const C = { [name]: function () { illegal(); } }[name];
  if (Base) { Object.setPrototypeOf(C.prototype, Base.prototype); Object.setPrototypeOf(C, Base); }
  Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  return C;
};
const HTMLFormControlsCollection = collection('HTMLFormControlsCollection', I.HTMLCollection);
const HTMLOptionsCollection = collection('HTMLOptionsCollection', I.HTMLCollection);
// `document.all`.
const HTMLAllCollection = I.HTMLAllCollection = collection('HTMLAllCollection');
defineProps(HTMLAllCollection.prototype, {
  item(k) { return k === undefined ? null : /^\d+$/.test(k) ? this[+k] ?? null : this.namedItem(k); },
  namedItem: I.HTMLCollection.prototype.namedItem,
});
HTMLAllCollection.prototype[Symbol.iterator] = Array.prototype.values;
Object.defineProperty(HTMLAllCollection.prototype, 'length', Object.getOwnPropertyDescriptor(I.HTMLCollection.prototype, 'length'));
const FORM_CONTROLS = I.formControls = HTMLFormControlsCollection.prototype;
defineProps(FORM_CONTROLS, {
  namedItem(name) {
    name = String(name);
    if (name === '') return null;
    const ids = [...this].map(el => el[ID]).filter(id => N.getAttr(id, 'id') === name || N.getAttr(id, 'name') === name);
    return namedResult(ids) ?? null;
  },
});
const formControls = query => I.liveList(FORM_CONTROLS, query);
// `form[index]` / `form[name]` (the prelude's form wrapper proxy), cached
// per DOM epoch.
const NAMED = Symbol('named');
I.formNamed = (t, k) => {
  const fid = t[ID];
  const i = toIndex(k);
  if (i >= 0) { const ids = F.elements(fid, false); return i < ids.length ? wrap(ids[i]) : undefined; }
  const e = I.epoch();
  let c = t[NAMED];
  if (!c || c.e !== e) Object.defineProperty(t, NAMED, { value: (c = { e, m: new Map() }), configurable: true });
  let ids = c.m.get(k);
  if (ids === undefined) { ids = F.named(fid, k); c.m.set(k, ids); }
  return namedResult(ids);
};

// Text selection (UTF-16 offsets; the host keeps UTF-8 bytes).
const SELECTABLE = /^(text|search|url|tel|password)$/;
const selectable = id => N.name(id) === 'textarea' || SELECTABLE.test(inputType(id));
const selOf = el => (selectable(el[ID]) ? F.sel(el[ID]) : null);
function setSel(el, start, end, dir, what) {
  const id = el[ID];
  if (!selectable(id)) throw domErr('InvalidStateError', `Failed to ${what} 'HTMLInputElement': The input element's type ('${inputType(id)}') does not support selection.`);
  changing(el, () => F.setSel(id, start, end, dir === 'backward'));
}
// `select` (in a task) for what changes the selection.
function changing(el, f) {
  const before = selOf(el);
  f();
  const now = selOf(el);
  if (before && now && now.some((v, i) => v !== before[i])) I.later(() => fire(el, 'select', true, false), 0);
}
function rangeText(el, argc, repl, start, end, mode) {
  const id = el[ID];
  const s = selOf(el);
  if (!s) throw domErr('InvalidStateError', `The input element's type ('${inputType(id)}') does not support selection.`);
  const v = F.value(id) ?? '';
  let a = s[0], b = s[1];
  if (argc >= 3) {
    a = Number(start) >>> 0; b = Number(end) >>> 0;
    if (a > b) throw domErr('IndexSizeError', `The provided start value (${a}) is larger than the provided end value (${b}).`);
  } else mode = 'preserve';
  a = Math.min(a, v.length); b = Math.min(b, v.length);
  changing(el, () => {
  F.setValue(id, v.slice(0, a) + repl + v.slice(b));
  const newEnd = a + repl.length;
  let ns = a, ne = newEnd;
  if (mode === 'start') ne = a;
  else if (mode === 'end') ns = newEnd;
  else if (mode !== 'select') {
    const delta = repl.length - (b - a);
    ns = s[0]; ne = s[1];
    if (ns > b) ns += delta; else if (ns > a) ns = a;
    if (ne > b) ne += delta; else if (ne > a) ne = newEnd;
  }
  F.setSel(id, ns, ne, false);
  });
}
const textSelection = p => {
  getters(p, {
    selectionStart: [function () { const s = selOf(this); return s ? s[0] : null; }, function (v) { const s = selOf(this) || [0, 0, 0]; v = Number(v) >>> 0; setSel(this, v, Math.max(v, s[1]), s[2] ? 'backward' : 'forward', "set the 'selectionStart' property on"); }],
    selectionEnd: [function () { const s = selOf(this); return s ? s[1] : null; }, function (v) { const s = selOf(this) || [0, 0, 0]; setSel(this, s[0], Number(v) >>> 0, s[2] ? 'backward' : 'forward', "set the 'selectionEnd' property on"); }],
    // Windows Chrome reports a direction-less selection as "forward".
    selectionDirection: [function () { const s = selOf(this); return s ? (s[2] ? 'backward' : 'forward') : null; }, function (v) { const s = selOf(this) || [0, 0, 0]; setSel(this, s[0], s[1], String(v), "set the 'selectionDirection' property on"); }],
  });
  defineProps(p, {
    select() {
      const id = this[ID];
      if (F.sel(id) === null) return;
      changing(this, () => F.setSel(id, 0, 0xffffffff, false));
    },
    setSelectionRange(start, end, dir) { setSel(this, Number(start) >>> 0, Number(end) >>> 0, dir === undefined ? 'none' : String(dir), "execute 'setSelectionRange' on"); },
    setRangeText(repl, start, end, mode) { rangeText(this, arguments.length, String(repl), start, end, mode === undefined ? 'preserve' : String(mode)); },
  });
};

// Numbers: `valueAsNumber`, `valueAsDate`, `stepUp`/`stepDown` (number,
// range and the date/time types; values arrive sanitized from the host).
const FLOAT = /^-?(?:\d+(?:\.\d+)?|\.\d+)(?:[eE][-+]?\d+)?$/;
const NUMERIC = /^(number|range|date|month|week|time|datetime-local)$/;
const DATED = /^(date|month|week|time)$/;
const DAY = 864e5;
// [default step, step scale, default step base, integer steps, least and
// greatest value] (HTML).
const TEMPORAL = { date: [1, DAY, 0, true, -621355968e5, 864e13], month: [1, 1, 0, true, -23628, 3285488], week: [1, 7 * DAY, -2592e5, true, -621355968e5, 864e13], time: [60, 1e3, 0, false, 0, DAY - 1], 'datetime-local': [60, 1e3, 0, false, -621355968e5, 864e13] };
// The allowed value step of a date/time input as a number; NaN for `any`.
function temporalStep(id, t) {
  const [dflt, scale, , integer] = TEMPORAL[t], a = N.getAttr(id, 'step');
  if (a !== null && a.toLowerCase() === 'any') return NaN;
  let s = a !== null && FLOAT.test(a) ? +a : NaN;
  if (!(s > 0)) s = dflt;
  return integer ? Math.max(Math.round(s), 1) * scale : Math.max(Math.round(s * scale), 1);
}
const p2 = n => String(n).padStart(2, '0');
const utcDays = (y, m, d) => { const t = new Date(0); t.setUTCFullYear(y, m - 1, d); return t.getTime(); };
const week1 = y => { const j4 = utcDays(y, 1, 4); return j4 - ((new Date(j4).getUTCDay() + 6) % 7) * DAY; };
const ymd = d => `${String(d.getUTCFullYear()).padStart(4, '0')}-${p2(d.getUTCMonth() + 1)}-${p2(d.getUTCDate())}`;
// `HH:MM`, `:SS` when set or part of `step`, likewise ms: three digits
// (time) or the shortest form (datetime-local, no `step`).
function timeStr(ms, shortest, step) {
  ms = ((Math.floor(ms) % DAY) + DAY) % DAY;
  const s = Math.floor(ms / 1e3) % 60, f = ms % 1e3;
  let r = `${p2(Math.floor(ms / 36e5))}:${p2(Math.floor(ms / 6e4) % 60)}`;
  const fs = f || step % 1e3;
  if (s || fs || step % 6e4) r += ':' + p2(s);
  if (fs) { const x = '.' + String(f).padStart(3, '0'); r += shortest ? x.replace(/0+$/, '') : x; }
  return r;
}
function toNumber(t, v) {
  let m;
  if (t === 'number' || t === 'range') return FLOAT.test(v) ? +v : NaN;
  if (t === 'date' && (m = /^(\d{4,})-(\d\d)-(\d\d)$/.exec(v))) return utcDays(+m[1], +m[2], +m[3]);
  if (t === 'month' && (m = /^(\d{4,})-(\d\d)$/.exec(v))) return (m[1] - 1970) * 12 + (m[2] - 1);
  if (t === 'week' && (m = /^(\d{4,})-W(\d\d)$/.exec(v))) return week1(+m[1]) + (m[2] - 1) * 7 * DAY;
  if (t === 'time' && (m = /^(\d\d):(\d\d)(?::(\d\d(?:\.\d{1,3})?))?$/.exec(v))) return Math.round(((+m[1] * 60 + +m[2]) * 60 + +(m[3] || 0)) * 1000);
  if (t === 'datetime-local' && (m = /^(\d{4,})-(\d\d)-(\d\d)[T ](\d\d):(\d\d)(?::(\d\d(?:\.\d{1,3})?))?$/.exec(v))) return utcDays(+m[1], +m[2], +m[3]) + Math.round(((+m[4] * 60 + +m[5]) * 60 + +(m[6] || 0)) * 1000);
  return NaN;
}
// The value string of number `n` (rounded, times down; times wrap and
// follow `step`).
function fromNumber(t, n, step) {
  if (t === 'number' || t === 'range') return String(n);
  n = t === 'time' ? Math.floor(n) : Math.round(n);
  if (t === 'month') return `${String(1970 + Math.floor(n / 12)).padStart(4, '0')}-${p2(((n % 12) + 12) % 12 + 1)}`;
  if (t === 'time') return timeStr(n, false, step);
  const day = Math.floor(n / DAY) * DAY, d = new Date(day);
  if (isNaN(d.getTime())) return '';
  if (t === 'date') return ymd(d);
  if (t === 'week') {
    let y = d.getUTCFullYear();
    if (day >= week1(y + 1)) y++; else if (day < week1(y)) y--;
    return `${String(y).padStart(4, '0')}-W${p2(Math.floor((day - week1(y)) / (7 * DAY)) + 1)}`;
  }
  return `${ymd(d)}T${timeStr(n - day, true)}`;
}
function setAsNumber(el, n) {
  const t = inputType(el[ID]);
  const failed = "Failed to set the 'valueAsNumber' property on 'HTMLInputElement': ";
  if (Math.abs(n) === Infinity) throw new TypeError(failed + 'The value provided is infinite.');
  if (!NUMERIC.test(t)) throw domErr('InvalidStateError', failed + 'This input element does not support Number values.');
  if (isNaN(n)) { setControlValue(el, ''); return; }
  setControlValue(el, fromNumber(t, n, TEMPORAL[t] && temporalStep(el[ID], t)));
}
function getAsDate(el) {
  const t = inputType(el[ID]);
  if (!DATED.test(t)) return null;
  const v = el.value;
  if (t === 'month') { const m = /^(\d{4,})-(\d\d)$/.exec(v); return m ? new Date(utcDays(+m[1], +m[2], 1)) : null; }
  const n = toNumber(t, v);
  return isNaN(n) ? null : new Date(n);
}
function setAsDate(el, v) {
  const t = inputType(el[ID]);
  if (!DATED.test(t)) throw domErr('InvalidStateError', "Failed to set the 'valueAsDate' property on 'HTMLInputElement': This input element does not support Date values.");
  if (v === null) { setControlValue(el, ''); return; }
  if (typeof v !== 'object') throw new TypeError("Failed to set the 'valueAsDate' property on 'HTMLInputElement': Failed to convert value to 'object'.");
  const ms = v instanceof G.Date ? v.getTime() : NaN;
  if (isNaN(ms)) { setControlValue(el, ''); return; }
  const d = new Date(ms);
  setControlValue(el, t === 'month' ? fromNumber(t, (d.getUTCFullYear() - 1970) * 12 + d.getUTCMonth()) : fromNumber(t, ms, temporalStep(el[ID], t)));
}
function stepBy(el, n, method) {
  const id = el[ID];
  const failed = why => domErr('InvalidStateError', `Failed to execute '${method}' on 'HTMLInputElement': This form element ${why}.`);
  const t = inputType(id);
  const temporal = TEMPORAL[t];
  if (t !== 'number' && t !== 'range' && !temporal) throw failed('is not steppable');
  const stepAttr = N.getAttr(id, 'step');
  if (stepAttr !== null && stepAttr.toLowerCase() === 'any') throw failed('does not have an allowed value step');
  if (temporal) { stepTemporal(el, id, t, temporal, n); return; }
  const num = s => (s !== null && FLOAT.test(s.trim()) ? +s.trim() : NaN);
  let step = num(stepAttr);
  if (!(step > 0)) step = 1;
  let min = num(N.getAttr(id, 'min')), max = num(N.getAttr(id, 'max'));
  if (t === 'range') { if (isNaN(min)) min = 0; if (isNaN(max)) max = 100; }
  if (min > max) return;
  const dflt = num(N.getAttr(id, 'value'));
  const base = !isNaN(min) ? min : !isNaN(dflt) ? dflt : 0;
  const cur = toNumber(t, el.value);
  const old = isNaN(cur) ? 0 : cur;
  const off = (old - base) / step;
  const eps = 1e-9;
  let v = Math.abs(off - Math.round(off)) > eps ? base + (n > 0 ? Math.ceil(off) : Math.floor(off)) * step : old + step * n;
  if (!isNaN(min) && v < min) v = base + Math.ceil((min - base) / step - eps) * step;
  if (!isNaN(max) && v > max) v = base + Math.floor((max - base) / step + eps) * step;
  if ((n > 0 && v < old) || (n < 0 && v > old)) return;
  const dec = x => { const s = String(x); const i = s.indexOf('.'); return i < 0 ? 0 : s.length - i - 1; };
  setControlValue(el, String(+v.toFixed(Math.min(20, Math.max(dec(step), dec(base))))));
}
// stepUp/stepDown of a date/time input (Chrome's `ApplyStep`): an empty
// value counts as 0, a value off the step grid first snaps to it (that is
// one step) and `min`/`max` bound the result; steps after the snap never go
// against their direction.
function stepTemporal(el, id, t, [, , dbase, , least, greatest], n) {
  // An attribute's number; NaN unless valid (no 30 February, no 24:00).
  const num = a => {
    const s = N.getAttr(id, a), v = s === null ? NaN : toNumber(t, s);
    if (!(v >= least && v <= greatest)) return NaN;
    return fromNumber(t, v).startsWith(s.replace(' ', 'T').replace(/(:\d\d):.*/, '$1')) ? v : NaN;
  };
  const step = temporalStep(id, t);
  const own = num('min'), dflt = num('value'), max = num('max');
  const min = isNaN(own) ? least : own, top = isNaN(max) ? greatest : max;
  if (min > top || !n) return;
  const base = !isNaN(own) ? own : !isNaN(dflt) ? dflt : dbase;
  const cur = toNumber(t, el.value);
  const old = isNaN(cur) ? 0 : cur;
  const off = (old - base) % step !== 0, dir = Math.sign(n);
  const round = dir > 0 ? Math.ceil : Math.floor;
  let v = off ? base + (round((old - base) / step) + n - dir) * step : old + step * n;
  if (v < min) v = base + Math.ceil((min - base) / step) * step;
  if (v > top) v = base + Math.floor((top - base) / step) * step;
  if (!isNaN(cur) && !(off && n === dir) && (v - old) * dir < 0) return;
  setControlValue(el, fromNumber(t, v, step));
}

htmlClass('HTMLInputElement', ['input'], p => {
  reflect(p, [['name'], ['placeholder'], ['disabled', 'disabled', 'bool'], ['readOnly', 'readonly', 'bool'], ['required', 'required', 'bool'], ['multiple', 'multiple', 'bool'], ['min'], ['max'], ['step'], ['pattern'], ['accept'], ['alt'], ['autocomplete'], ['src', 'src', 'url'], ['maxLength', 'maxlength', 'int', -1], ['minLength', 'minlength', 'int', -1], ['size', 'size', 'int', 20], ['defaultValue', 'value'], ['defaultChecked', 'checked', 'bool'], ['formAction', 'formaction', 'url'], ['formMethod', 'formmethod'], ['formEnctype', 'formenctype'], ['formTarget', 'formtarget'], ['formNoValidate', 'formnovalidate', 'bool'], ['dirName', 'dirname'], ['width', 'width', 'int', 0], ['height', 'height', 'int', 0]]);
  controlCommon(p, true);
  textSelection(p);
  popoverInvoker(p);
  getters(p, {
    value: [function () { return F.value(this[ID]) ?? ''; }, function (v) { setControlValue(this, v); }],
    type: [function () { return inputType(this[ID]); }, function (v) { setAttr(this[ID], 'type', String(v)); }],
    checked: [function () { return (F.flags(this[ID]) & CHECKED) !== 0; }, function (v) { F.setChecked(this[ID], !!v); }],
    indeterminate: [function () { return (F.flags(this[ID]) & INDETERMINATE) !== 0; }, function (v) { F.setIndeterminate(this[ID], !!v); }],
    valueAsNumber: [function () { return toNumber(inputType(this[ID]), this.value); }, function (v) { setAsNumber(this, +v); }],
    valueAsDate: [function () { return getAsDate(this); }, function (v) { setAsDate(this, v); }],
    // The selection as `File`s; one `FileList` per selection.
    files: [function () {
      const id = this[ID];
      if (inputType(id) !== 'file') return null;
      I.loadChunk('net');
      const hs = F.files(id), key = hs.join();
      const m = memo(this, 'files', () => ({ key: null, list: null }));
      if (m.key !== key) { m.key = key; m.list = I.fileList(hs.map(I.hostFile)); }
      return m.list;
    }, function (v) {
      const id = this[ID];
      if (v == null || inputType(id) !== 'file') return;
      I.loadChunk('net');
      if (!(v instanceof I.FileList)) throw new TypeError("Failed to set the 'files' property on 'HTMLInputElement': Failed to convert value to 'FileList'.");
      const hs = I.assignFiles(id, [...v]);
      const m = memo(this, 'files', () => ({ key: null, list: null }));
      m.key = hs.join();
      m.list = v;
    }],
    webkitdirectory: [function () { return N.getAttr(this[ID], 'webkitdirectory') !== null; }, function (v) { if (v) setAttr(this[ID], 'webkitdirectory', ''); else I.removeAttr(this[ID], 'webkitdirectory'); }],
    list() { const l = N.getAttr(this[ID], 'list'); const t = l ? N.byIdIn(treeRoot(this[ID]), l) : null; return t != null && N.name(t) === 'datalist' ? wrap(t) : null; },
  });
  defineProps(p, {
    stepUp(n = 1) { stepBy(this, Number(n) | 0, 'stepUp'); },
    stepDown(n = 1) { stepBy(this, -(Number(n) | 0), 'stepDown'); },
    showPicker() {
      const id = this[ID];
      if (F.flags(id) & DISABLED || (N.getAttr(id, 'readonly') !== null && inputType(id) !== 'file')) throw domErr('InvalidStateError', "Failed to execute 'showPicker' on 'HTMLInputElement': HTMLInputElement::showPicker() cannot be used on immutable controls.");
      if (!N.activation()[1]) throw domErr('NotAllowedError', "Failed to execute 'showPicker' on 'HTMLInputElement': HTMLInputElement::showPicker() requires a user gesture.");
      if (inputType(id) === 'file') F.chooseFiles(id);
      else F.openPicker(id);
    },
  });
});
htmlClass('HTMLTextAreaElement', ['textarea'], p => {
  reflect(p, [['name'], ['placeholder'], ['disabled', 'disabled', 'bool'], ['readOnly', 'readonly', 'bool'], ['required', 'required', 'bool'], ['rows', 'rows', 'int', 2], ['cols', 'cols', 'int', 20], ['maxLength', 'maxlength', 'int', -1], ['minLength', 'minlength', 'int', -1], ['wrap'], ['autocomplete'], ['dirName', 'dirname']]);
  controlCommon(p, true);
  textSelection(p);
  getters(p, {
    value: [function () { return F.value(this[ID]) ?? ''; }, function (v) { setControlValue(this, v); }],
    type() { return 'textarea'; },
    defaultValue: [function () { return this.textContent; }, function (v) { this.textContent = v; }],
    textLength() { return this.value.length; },
  });
});
// The list of options: `<option>` children and those of `<optgroup>` children.
const optionIds = sid => {
  const out = [];
  for (const c of N.elementChildIds(sid)) {
    const n = N.name(c);
    if (n === 'option') out.push(c);
    else if (n === 'optgroup') for (const g of N.elementChildIds(c)) if (N.name(g) === 'option') out.push(g);
  }
  return out;
};
const selectOf = oid => {
  let s = N.parent(oid);
  if (s != null && N.name(s) === 'optgroup') s = N.parent(s);
  return s != null && N.kind(s) === 1 && N.name(s) === 'select' ? s : null;
};
function selectIndex(sel, i) {
  const opts = optionIds(sel[ID]);
  const target = opts[i | 0] ?? null;
  for (const o of F.checkedAmong(opts)) if (o !== target) F.setChecked(o, false);
  if (target !== null) F.setChecked(target, true);
}
const OPTIONS = HTMLOptionsCollection.prototype;
getters(OPTIONS, {
  selectedIndex: [function () { return this[KEY].selectedIndex; }, function (v) { this[KEY].selectedIndex = v; }],
  length: [function () { return optionIds(this[KEY][ID]).length; }, function (v) { this[KEY].length = v; }],
});
// `list[i] = value`, which only options take.
I.setAt = (list, k, o) => {
  if (!(list instanceof HTMLOptionsCollection)) return;
  const i = +k, select = list[KEY], ids = optionIds(select[ID]);
  if (o === null || o === undefined) { select.remove(i); return; }
  if (!I.isA(o, 1) || o.localName !== 'option') throw new TypeError("Failed to set an indexed property on 'HTMLOptionsCollection': parameter 2 is not of type 'HTMLOptionElement'.");
  if (i < ids.length) { const old = wrap(ids[i]); old.parentNode.replaceChild(o, old); return; }
  select.length = i;
  insertNode(select, o, null);
};
defineProps(OPTIONS, { add(o, before) { this[KEY].add(o, before); }, remove(i) { this[KEY].remove(i); } });
htmlClass('HTMLSelectElement', ['select'], p => {
  reflect(p, [['name'], ['disabled', 'disabled', 'bool'], ['multiple', 'multiple', 'bool'], ['required', 'required', 'bool'], ['size', 'size', 'int', 0], ['autocomplete']]);
  controlCommon(p, true);
  p[Symbol.iterator] = function () { return this.options[Symbol.iterator](); };
  getters(p, {
    value: [function () { return F.value(this[ID]) ?? ''; }, function (v) { F.setValue(this[ID], nstr(v)); }],
    type() { return N.getAttr(this[ID], 'multiple') !== null ? 'select-multiple' : 'select-one'; },
    options() { return memo(this, 'op', () => { const s = this, c = I.liveList(OPTIONS, () => optionIds(s[ID])); c[KEY] = s; return c; }); },
    length: [function () { return optionIds(this[ID]).length; }, function (n) {
      n = Number(n) >>> 0;
      if (n > 100000) return;
      const ids = optionIds(this[ID]);
      if (n < ids.length) for (const id of ids.slice(n)) removeNode(wrap(id));
      else for (let k = ids.length; k < n; k++) insertNode(this, I.make('option'), null);
    }],
    selectedOptions() { return Object.setPrototypeOf(staticList(F.checkedAmong(optionIds(this[ID])).map(wrap)), I.HTMLCollection.prototype); },
    selectedIndex: [function () { const opts = optionIds(this[ID]); const sel = F.checkedAmong(opts); return sel.length ? opts.indexOf(sel[0]) : -1; }, function (i) { selectIndex(this, i); }],
  });
  defineProps(p, {
    showPicker() {
      const id = this[ID], fail = (name, why) => domErr(name, `Failed to execute 'showPicker' on 'HTMLSelectElement': ${why}`);
      if (F.flags(id) & DISABLED) throw fail('InvalidStateError', 'showPicker() cannot be used on immutable controls.');
      if (!N.activation()[1]) throw fail('NotAllowedError', 'showPicker() requires user activation.');
      if (!N.rects(id).length) throw fail('NotSupportedError', 'showPicker() requires the select is rendered.');
      F.openPicker(id);
    },
    item(i) { return wrap(optionIds(this[ID])[Number(i) >>> 0]); },
    namedItem(n) { n = String(n); return wrap(optionIds(this[ID]).find(id => n !== '' && (N.getAttr(id, 'id') === n || N.getAttr(id, 'name') === n))); },
    add(o, before) {
      const ref = typeof before === 'number' ? wrap(optionIds(this[ID])[before]) : before == null ? null : before;
      const parent = ref && ref.parentNode ? ref.parentNode : this;
      insertNode(parent, o, ref && ref.parentNode ? ref : null);
    },
    remove(i) {
      if (arguments.length === 0) { removeNode(this); return; }
      const o = optionIds(this[ID])[Number(i) | 0];
      if (o !== undefined) removeNode(wrap(o));
    },
  });
});
htmlClass('HTMLOptionElement', ['option'], p => {
  reflect(p, [['disabled', 'disabled', 'bool'], ['defaultSelected', 'selected', 'bool']]);
  getters(p, {
    value: [function () { const v = N.getAttr(this[ID], 'value'); return v !== null ? v : this.text; }, function (v) { setAttr(this[ID], 'value', String(v)); }],
    text: [function () { return this.textContent.replace(/[ \t\n\f\r]+/g, ' ').trim(); }, function (v) { this.textContent = v; }],
    label: [function () { const l = N.getAttr(this[ID], 'label'); return l !== null ? l : this.text; }, function (v) { setAttr(this[ID], 'label', String(v)); }],
    selected: [function () { return (F.flags(this[ID]) & CHECKED) !== 0; }, function (v) { F.setChecked(this[ID], !!v); }],
    index() { const s = selectOf(this[ID]); return s === null ? 0 : Math.max(0, optionIds(s).indexOf(this[ID])); },
    form() { const s = selectOf(this[ID]); return s === null ? null : wrap(F.owner(s)); },
  });
});
htmlClass('HTMLOptGroupElement', ['optgroup'], p => reflect(p, [['disabled', 'disabled', 'bool'], ['label']]));
htmlClass('HTMLButtonElement', ['button'], p => {
  reflect(p, [['name'], ['disabled', 'disabled', 'bool'], ['formAction', 'formaction', 'url'], ['formMethod', 'formmethod'], ['formEnctype', 'formenctype'], ['formTarget', 'formtarget'], ['formNoValidate', 'formnovalidate', 'bool'], ['value']]);
  popoverInvoker(p);
  commandInvoker(p);
  controlCommon(p, true);
  getters(p, { type: [function () { return buttonType(this[ID]); }, function (v) { setAttr(this[ID], 'type', String(v)); }] });
});
htmlClass('HTMLFormElement', ['form'], p => {
  reflect(p, [['name'], ['target'], ['rel'], ['acceptCharset', 'accept-charset'], ['autocomplete'], ['noValidate', 'novalidate', 'bool'], ['enctype', 'enctype', 'enum', ['application/x-www-form-urlencoded', 'multipart/form-data', 'text/plain'], 'application/x-www-form-urlencoded'], ['encoding', 'enctype', 'enum', ['application/x-www-form-urlencoded', 'multipart/form-data', 'text/plain'], 'application/x-www-form-urlencoded'], ['method', 'method', 'enum', ['get', 'post', 'dialog'], 'get']]);
  p[Symbol.iterator] = function () { return this.elements[Symbol.iterator](); };
  getters(p, {
    action: [function () { const v = N.getAttr(this[ID], 'action'); return v ? N.resolve(v) ?? v : N.docUrl(); }, function (v) { setAttr(this[ID], 'action', String(v)); }],
    elements() { const id = this[ID]; return memo(this, 'el', () => formControls(() => F.elements(id, false))); },
    length() { return F.elements(this[ID], false).length; },
  });
  defineProps(p, {
    submit() { if (I.formDataStep(this, null)) F.submit(this[ID], null); },
    requestSubmit(submitter) {
      if (submitter != null) {
        const sid = I.idOf(submitter);
        if (!F.isSubmitButton(sid)) throw new TypeError("Failed to execute 'requestSubmit' on 'HTMLFormElement': The specified element is not a submit button.");
        if (F.owner(sid) !== this[ID]) throw domErr('NotFoundError', "Failed to execute 'requestSubmit' on 'HTMLFormElement': The specified element is not owned by this form element.");
      }
      submitForm(this, submitter == null ? null : submitter);
    },
    reset() { resetForm(this); },
    checkValidity() { return validateForm(this[ID], false); },
    reportValidity() { return validateForm(this[ID], true); },
  });
});
htmlClass('HTMLLabelElement', ['label'], p => {
  reflect(p, [['htmlFor', 'for']]);
  getters(p, {
    control() { return wrap(labelControl(this[ID])); },
    form() { const c = labelControl(this[ID]); return c === null ? null : wrap(F.owner(c)); },
  });
});
htmlClass('HTMLFieldSetElement', ['fieldset'], p => {
  reflect(p, [['name'], ['disabled', 'disabled', 'bool']]);
  controlCommon(p, false);
  getters(p, {
    type() { return 'fieldset'; },
    elements() { const id = this[ID]; return memo(this, 'el', () => formControls(() => N.byTag(id, '*').filter(c => N.ns(c) === 0 && (LISTED.test(N.name(c)) || (N.name(c).includes('-') && F.associated(c)))))); },
  });
});
htmlClass('HTMLOutputElement', ['output'], p => {
  reflect(p, [['name']]);
  controlCommon(p, true);
  getters(p, {
    type() { return 'output'; },
    value: [function () { return this.textContent; }, function (v) { this.textContent = v; }],
    htmlFor() { return memo(this, 'hf', () => tokenList(this, 'for')); },
  });
});
htmlClass('HTMLObjectElement', ['object'], p => { reflect(p, [['data', 'data', 'url'], ['codeBase', 'codebase', 'url'], ['type'], ['name'], ['width'], ['height']]); controlCommon(p, false); });
({ RadioNodeList, ValidityState, HTMLFormControlsCollection, HTMLOptionsCollection, HTMLAllCollection });
}
//# chunk win
'use strict';
{
const { I, N } = this;
const G = globalThis;
const { ID, KEY, Event, EventTarget, Node, dispatch, domErr, defineProps, getters, illegal, URLI, getHandler, setHandler, navigate, ownState, evClass, MouseEvent } = I;
// Chrome's TypeError for a call with too few arguments (scripts probe
// platform functions with none and expect it; without it Lumen sent
// requests to "undefined").
const needArgs = I.needArgs = (got, n, m, iface) => {
  if (got < n) throw new TypeError(`Failed to ${iface ? `execute '${m}' on '${iface}'` : `construct '${m}'`}: ${n} argument${n > 1 ? 's' : ''} required, but only ${got} present.`);
};
// The function of an event handler content attribute (`onclick="…"`):
// scoped to the element, its form owner and the document.
I.compileHandler = (t, elId, type, src) => {
  const el = I.wrap(elId);
  const form = /^(input|button|select|textarea|fieldset|output|object|label)$/.test(N.name(elId)) ? el.form || null : null;
  const params = t === G && type === 'error' ? 'event, source, lineno, colno, error' : 'event';
  try {
    if (!N.cspHandler(src)) return null;
    N.evalPass();
    const make = (I.trustedFunction || I.NativeFunction)('document', 'form', 'element', `with (document) { with (form || {}) { with (element) { return function on${type}(${params}) {\n${src}\n}; } } }`);
    return make.call(t, I.document, form, el);
  } catch (e) {
    I.report(e);
    return null;
  }
};
// Accessor pair for the `on<type>` property of event-target prototypes
// (served by the prelude's handler proxy), made on first request.
const handlerAccessors = new Map();
// (`own`: functions of their own, the window's.)
I.onDesc = (type, own) => {
  let d = own ? null : handlerAccessors.get(type);
  if (!d) {
    const k = 'on' + type;
    // (Of an object that is no event target there is nothing to tell.)
    const at = t => t == null ? G : t instanceof EventTarget ? t : null;
    d = Object.getOwnPropertyDescriptor({ get [k]() { const t = at(this); return t ? getHandler(t, type) : undefined; }, set [k](v) { const t = at(this); if (t) setHandler(t, type, v); } }, k);
    if (!own) handlerAccessors.set(type, d);
  }
  return { get: d.get, set: d.set, enumerable: true, configurable: true };
};
// Form-control natives (`forms.rs`), built on first use.
const forms = () => I.F || (I.F = N.forms());
I.installEvents();
const WheelEvent = evClass(MouseEvent, 'WheelEvent', { deltaX: 0, deltaY: 0, deltaZ: 0, deltaMode: 0, wheelDelta: 0, wheelDeltaX: 0, wheelDeltaY: 0 });
// Trusted `wheel` init from the page's payload (pixel deltas; the legacy
// `wheelDelta` is -120 per 100px notch like Chrome's).
I.wheelInit = (d, sp) => {
  const legacy = v => Math.round(-v * 1.2) || 0;
  return { clientX: d.x - sp[0], clientY: d.y - sp[1], screenX: d.sx, screenY: d.sy, buttons: d.buttons, ctrlKey: d.ctrl, shiftKey: d.shift, altKey: d.alt, metaKey: d.meta, deltaX: d.dx, deltaY: d.dy, deltaMode: 0, wheelDelta: legacy(d.dy), wheelDeltaX: legacy(d.dx), wheelDeltaY: legacy(d.dy) };
};
const SnapEvent = evClass(Event, 'SnapEvent', { snapTargetBlock: null, snapTargetInline: null });
const PageTransitionEvent = evClass(Event, 'PageTransitionEvent', { persisted: false });
const ProgressEvent = evClass(Event, 'ProgressEvent', { lengthComputable: false, loaded: 0, total: 0 });
const MessageEvent = evClass(Event, 'MessageEvent', { data: null, origin: '', lastEventId: '', source: null, ports: [] });
const SubmitEvent = evClass(Event, 'SubmitEvent', { submitter: null });
const StorageEvent = evClass(Event, 'StorageEvent', { key: null, oldValue: null, newValue: null, url: '', storageArea: null });
const AnimationEvent = evClass(Event, 'AnimationEvent', { animationName: '', elapsedTime: 0, pseudoElement: '' });
const TransitionEvent = evClass(Event, 'TransitionEvent', { propertyName: '', elapsedTime: 0, pseudoElement: '' });
// Rarely constructed events: kept out of the prelude's heap, installed here
// (the chunk loads before any of them is dispatched or constructed).
const UIEvent = I.UIEvent;
const FocusEvent = evClass(UIEvent, 'FocusEvent', { relatedTarget: null });
const InputEvent = evClass(UIEvent, 'InputEvent', { data: null, inputType: '', isComposing: false, dataTransfer: null });
const ErrorEvent = evClass(Event, 'ErrorEvent', { message: '', filename: '', lineno: 0, colno: 0, error: null });
const PromiseRejectionEvent = evClass(Event, 'PromiseRejectionEvent', { promise: null, reason: undefined });
const PopStateEvent = evClass(Event, 'PopStateEvent', { state: null });
const HashChangeEvent = evClass(Event, 'HashChangeEvent', { oldURL: '', newURL: '' });
// Clipboard: `ClipboardEvent.clipboardData` (pasted text from the host
// during a trusted `paste`; `setData` in a canceled `copy`/`cut` writes the
// clipboard) and `navigator.clipboard` (writes during user activation).
class DataTransfer {
  constructor() { this[KEY] = { items: new Map(), paste: false }; }
}
const clipFormat = f => { f = String(f).toLowerCase(); return f === 'text' ? 'text/plain' : f === 'url' ? 'text/uri-list' : f; };
// Drag and drop: one store per operation (`k.items` is its map), read/write
// in `dragstart`, read-only in `drop`, protected (types only) otherwise.
// The page can read all of this, so after `dragstart` the store has the
// formats with empty values and the files' types; the engine keeps the
// contents and hands them out for a `drop` only. The operation follows
// `effectAllowed` and the `dropEffect` of the last accepting `dragover`.
const EFFECTS = ['none', 'copy', 'link', 'move'];
const ALLOWED = ['none', 'copy', 'copyLink', 'copyMove', 'link', 'linkMove', 'move', 'all', 'uninitialized'];
// Blink's default: a move if that is allowed, unless everything is.
const effectFor = a => (a === 'none' ? 'none' : a === 'all' || a === 'uninitialized' ? 'copy' : /move/i.test(a) ? 'move' : a.startsWith('copy') ? 'copy' : 'link');
const effectAllowedBy = (a, e) => e !== 'none' && (a === 'all' || a === 'uninitialized' || a.toLowerCase().includes(e));
let dragStore = null;
// The markup of a dragged link or image, its URLs absolute.
function dragMarkup(el) {
  const copy = el.cloneNode(true);
  const all = [[copy, el]];
  copy.querySelectorAll('[href],[src]').forEach((c, i) => all.push([c, el.querySelectorAll('[href],[src]')[i]]));
  for (const [c, from] of all) for (const a of ['href', 'src']) if (N.getAttr(c[ID], a) !== null && typeof from[a] === 'string') I.setAttr(c[ID], a, from[a]);
  return copy.outerHTML;
}
// What targets see comes through the platform: its formats first, in its
// order (Chrome on Windows).
const PLATFORM = ['text/plain', 'text/uri-list', 'text/html'];
const targetTypes = items => { const own = [...items.keys()]; return [...PLATFORM.filter(t => items.has(t)), ...own.filter(t => !PLATFORM.includes(t))]; };
const dragFlat = flat => { const items = new Map(); for (let i = 1; i < flat.length; i += 2) items.set(flat[i], flat[i + 1]); return items; };
// What is dropped: files, and each folder as an empty one with the files
// below it in `trees`.
function droppedFiles(k, all) {
  const trees = k.trees = new Map();
  k.files = [];
  for (const f of all) {
    const rel = f.webkitRelativePath;
    if (!rel) { k.files.push(f); continue; }
    const name = rel.slice(0, rel.indexOf('/'));
    let folder = k.files.find(d => trees.has(d) && d.name === name);
    if (!folder) { folder = new I.ours.File([], name); trees.set(folder, []); k.files.push(folder); }
    trees.get(folder).push(f);
  }
}
// `fileDrag`: the number of a drag from elsewhere (0 for one of this
// document): files of the OS, or what a document around this frame lets go
// over it.
I.dragData = (type, targetId, fileDrag) => {
  if (fileDrag) {
    if (!dragStore || dragStore.fileDrag !== fileDrag) {
      const flat = forms().dragItems();
      dragStore = { items: dragFlat(flat), effectAllowed: flat[0] ?? 'all', op: 'none', fileDrag, fileTypes: forms().dragFileTypes() };
    }
  } else if (type === 'dragstart' || !dragStore) {
    dragStore = { items: new Map(), effectAllowed: 'uninitialized', op: 'none' };
    // Links and images carry their URL and markup (Chrome).
    const src = type === 'dragstart' && targetId >= 0 ? I.wrap(targetId) : null;
    const link = src && src.localName === 'a';
    const url = link ? src.href : src && src.localName === 'img' ? src.currentSrc || src.src : '';
    if (url) {
      dragStore.items.set('text/uri-list', url);
      if (link) dragStore.items.set('text/plain', url);
      dragStore.items.set('text/html', dragMarkup(src));
    } else if (src && src.nodeType === 3) {
      // The selected text.
      const s = G.getSelection(), box = I.make('div');
      for (let i = 0; i < s.rangeCount; i++) box.appendChild(s.getRangeAt(i).cloneContents());
      dragStore.items.set('text/html', box.innerHTML);
      dragStore.items.set('text/plain', String(s));
    }
  }
  const d = new DataTransfer();
  const k = d[KEY];
  k.items = dragStore.items;
  k.drag = dragStore;
  if (type === 'drop') {
    k.items = dragFlat(forms().dragItems());
    if (fileDrag) { I.loadChunk('net'); droppedFiles(k, forms().dragFiles().map(I.hostFile)); }
  }
  k.target = type !== 'dragstart' && type !== 'drag' && type !== 'dragend';
  k.mode = type === 'dragstart' ? 'rw' : type === 'drop' ? 'ro' : 'protected';
  k.dropEffect = type === 'dragenter' || type === 'dragover' ? effectFor(dragStore.effectAllowed) : type === 'drop' || type === 'dragend' ? dragStore.op : 'none';
  return d;
};
// After a drag event: the answer the page gets (`dragover`: the drop is
// accepted; others: canceled).
I.dragDone = (type, ev, canceled, targetId) => {
  const store = dragStore;
  if (!store) return canceled;
  if (type === 'dragstart') {
    const k = ev.dataTransfer[KEY], items = store.items;
    k.items = store.items = new Map([...items.keys()].map(t => [t, '']));
    k.mode = 'protected';
    if (!canceled) forms().dragStart([store.effectAllowed, ...[...items].flat()]);
  }
  if (type === 'dragover') {
    const e = ev.dataTransfer[KEY].dropEffect;
    if (canceled) store.op = effectAllowedBy(store.effectAllowed, e) ? e : 'none';
    // Fields take text by themselves.
    else store.op = store.effectAllowed !== 'none' && (store.items.has('text/plain') || store.items.has('text/uri-list')) && forms().takesText(targetId) ? 'copy' : 'none';
    forms().dragOperation(store.op);
    return store.op !== 'none';
  }
  // Only the listeners of a `drop` may read it.
  if (type === 'drop') { const k = ev.dataTransfer[KEY]; k.items = new Map(); k.files = []; k.drag = { ...store, items: k.items, fileTypes: [] }; k.mode = 'protected'; }
  if (type === 'dragend') dragStore = null;
  return canceled;
};
I.dragOp = op => { if (dragStore) dragStore.op = op; };
getters(DataTransfer.prototype, {
  types() { const k = this[KEY]; return Object.freeze(k.paste ? (forms().clipboardText() !== null ? ['text/plain'] : []) : [...(k.target ? targetTypes(k.items) : k.items.keys()), ...(k.files || (k.drag && k.drag.fileTypes) || []).length ? ['Files'] : []]); },
  files() { I.loadChunk('net'); const k = this[KEY]; return I.fileList(k.files || []); },
  items() { I.loadChunk('misc'); return I.transferItems(this); },
  dropEffect: [function () { return this[KEY].dropEffect ?? 'none'; }, function (v) { if (EFFECTS.includes(v)) this[KEY].dropEffect = v; }],
  effectAllowed: [function () { const k = this[KEY], a = k.drag ? k.drag.effectAllowed : 'none'; return a === 'uninitialized' && k.target && k.mode !== 'ro' ? 'all' : a; }, function (v) { const k = this[KEY]; if (k.drag && k.mode === 'rw' && ALLOWED.includes(v)) k.drag.effectAllowed = v; }],
});
defineProps(DataTransfer.prototype, {
  getData(f) { const k = this[KEY]; f = clipFormat(f); if (k.paste) return f === 'text/plain' ? forms().clipboardText() ?? '' : ''; return k.mode === 'protected' ? '' : k.items.get(f) ?? ''; },
  setData(f, v) { const k = this[KEY]; if (!k.paste && (!k.drag || k.mode === 'rw')) k.items.set(clipFormat(f), String(v)); },
  clearData(f) { const k = this[KEY]; if (k.paste || (k.drag && k.mode !== 'rw')) return; if (f === undefined) k.items.clear(); else k.items.delete(clipFormat(f)); },
  setDragImage(image, x, y) {
    const k = this[KEY];
    if (!I.isA(image, 1)) throw new TypeError("Failed to execute 'setDragImage' on 'DataTransfer': parameter 1 is not of type 'Element'.");
    if (k.drag && k.mode === 'rw') forms().dragImage(I.idOf(image), Math.trunc(+x) || 0, Math.trunc(+y) || 0);
  },
});
const ClipboardEvent = evClass(Event, 'ClipboardEvent', { clipboardData: null });
const CompositionEvent = evClass(UIEvent, 'CompositionEvent', { data: '' });
const DragEvent = evClass(MouseEvent, 'DragEvent', { dataTransfer: null });
const BeforeUnloadEvent = evClass(Event, 'BeforeUnloadEvent', {}, null, { before(args, init) { if (!init || !(KEY in init)) illegal('BeforeUnloadEvent'); } });
I.BeforeUnloadEvent = BeforeUnloadEvent;
getters(BeforeUnloadEvent.prototype, { returnValue: [function () { return I.evs(this).$returnValue ?? ''; }, function (v) { I.evs(this).$returnValue = String(v); }] });
const FormDataEvent = evClass(Event, 'FormDataEvent', { formData: null });
const MediaQueryListEvent = evClass(Event, 'MediaQueryListEvent', { media: '', matches: false });
//# part violation
const SecurityPolicyViolationEvent = evClass(Event, 'SecurityPolicyViolationEvent', { documentURI: '', referrer: '', blockedURI: '', violatedDirective: '', effectiveDirective: '', originalPolicy: '', sourceFile: '', sample: '', disposition: 'enforce', statusCode: 0, lineNumber: 0, columnNumber: 0 });
// A violation the browser found, at `target`.
I.violationEvent = (target, init) => {
  const ev = new SecurityPolicyViolationEvent('securitypolicyviolation', init);
  I.evs(ev).trusted = true;
  dispatch(target, ev);
  // (`ReportingObserver`: the last ones, until the `reporting` chunk asks.)
  if (I.violated) I.violated(init);
  else if ((I.violations ||= []).push(init) > 100) I.violations.shift();
};
//# end part
// Members that are not plain fields.
const constantsOf = (C, values) => { for (const o of [C, C.prototype]) for (const [k, value] of Object.entries(values)) Object.defineProperty(o, k, { value, enumerable: true }); };
constantsOf(WheelEvent, { DOM_DELTA_PIXEL: 0, DOM_DELTA_LINE: 1, DOM_DELTA_PAGE: 2 });
const init = fields => function (...a) { I.loadChunk('dom'); return I.legacyInit(fields).apply(this, a); };
// (Made by `createEvent` and the browser only.)
const TextEvent = evClass(UIEvent, 'TextEvent', { data: '' }, null, { before(args, init) { if (!init || !(KEY in init)) illegal('TextEvent'); } });
defineProps(TextEvent.prototype, { initTextEvent: init(['view', 'data']) });
I.textInput = (target, data) => {
  const ev = new TextEvent('textInput', { [KEY]: 1, bubbles: true, cancelable: true, composed: true, view: G, data });
  I.evs(ev).trusted = true;
  return dispatch(target, ev);
};
defineProps(CompositionEvent.prototype, { initCompositionEvent: init(['view', 'data']) });
defineProps(StorageEvent.prototype, { initStorageEvent: init(['key', 'oldValue', 'newValue', 'url', 'storageArea']) });
defineProps(MessageEvent.prototype, { initMessageEvent: init(['data', 'origin', 'lastEventId', 'source', 'ports']) });
getters(MessageEvent.prototype, { userActivation() { I.evs(this); return null; } });
getters(PopStateEvent.prototype, { hasUAVisualTransition() { I.evs(this); return false; } });
// (Chrome gives no `dataTransfer` to edits of plain fields.)
getters(InputEvent.prototype, { dataTransfer() { return I.evs(this).$dataTransfer ?? null; } });
defineProps(InputEvent.prototype, { getTargetRanges() { return (I.evs(this).ranges || []).slice(); } });
class InputDeviceCapabilities {
  constructor(o) { this[KEY] = !!(o && o.firesTouchEvents); }
  get firesTouchEvents() { return this[KEY]; }
}
Object.defineProperty(InputDeviceCapabilities.prototype, Symbol.toStringTag, { value: 'InputDeviceCapabilities', configurable: true });
const mouseDevice = new InputDeviceCapabilities();
getters(UIEvent.prototype, { sourceCapabilities() { return I.evs(this).trusted ? mouseDevice : null; } });
const boundary = to => function () { const over = /^(mouse|pointer)(over|enter)$/.test(this.type); return over === to ? this.target : this.relatedTarget; };
getters(I.MouseEvent.prototype, { fromElement: boundary(false), toElement: boundary(true) });
{
  // A pen's or finger's angles are not known; samples between frames are
  // not kept: one event is its only sample.
  const P = I.PointerEvent.prototype;
  getters(P, { altitudeAngle() { I.evs(this); return Math.PI / 2; }, azimuthAngle() { I.evs(this); return 0; }, persistentDeviceId() { I.evs(this); return 0; } });
  defineProps(P, {
    getCoalescedEvents() { return I.evs(this).trusted && /^pointer(move|rawupdate)$/.test(this.type) ? [this] : []; },
    getPredictedEvents() { I.evs(this); return []; },
  });
}
// Permissions, media devices, notifications and geolocation live in the
// `perm` chunk.
const permChunk = () => (I.loadChunk('perm'), I.perm);
// The visual viewport is the layout viewport (no pinch zoom).
class VisualViewport extends EventTarget { constructor() { illegal(); } }
getters(VisualViewport.prototype, {
  width() { return N.viewport()[0]; },
  height() { return N.viewport()[1]; },
  offsetLeft() { return 0; },
  offsetTop() { return 0; },
  pageLeft() { return G.scrollX; },
  pageTop() { return G.scrollY; },
  scale() { return 1; },
});
for (const ev of ['resize', 'scroll', 'scrollend']) {
  Object.defineProperty(VisualViewport.prototype, 'on' + ev, I.onAttr(ev));
}
const visualViewport = Object.create(VisualViewport.prototype);
// `documentPictureInPicture`: a small window on top of the others, whose
// document this one fills. There is one at a time, and it goes with the page.
class DocumentPictureInPicture extends EventTarget { constructor() { throw new TypeError("Failed to construct 'DocumentPictureInPicture': Illegal constructor"); } }
class DocumentPictureInPictureEvent extends Event {
  constructor(type, init) {
    const what = "Failed to construct 'DocumentPictureInPictureEvent': ";
    if (arguments.length < 2) throw new TypeError(`${what}2 arguments required, but only ${arguments.length} present.`);
    const at = what + "Failed to read the 'window' property from 'DocumentPictureInPictureEventInit': ";
    const win = init == null ? undefined : init.window;
    if (win === undefined) throw new TypeError(at + 'Required member is undefined.');
    if (win === null || typeof win !== 'object' || win.window !== win) throw new TypeError(at + "Failed to convert value to 'Window'.");
    super(type, init);
    this[KEY] = win;
  }
}
getters(DocumentPictureInPictureEvent.prototype, { window() { return this[KEY]; } });
let onTop = null;
const documentPictureInPicture = Object.create(DocumentPictureInPicture.prototype);
getters(DocumentPictureInPicture.prototype, {
  window() {
    const w = onTop;
    // (Its last events still find it here.)
    if (w && w.closed) setTimeout(() => { if (onTop === w) onTop = null; }, 0);
    return w;
  },
  onenter: [function () { return getHandler(this, 'enter'); }, function (f) { setHandler(this, 'enter', f); }],
});
defineProps(DocumentPictureInPicture.prototype, {
  async requestWindow(options = undefined) {
    const what = "Failed to execute 'requestWindow' on 'DocumentPictureInPicture': ";
    const side = name => {
      const v = options == null ? undefined : options[name];
      if (v === undefined) return 0;
      const n = Number(v);
      if (!isFinite(n) || n <= -1 || n >= 2 ** 64) throw new TypeError(`${what}Failed to read the '${name}' property from 'DocumentPictureInPictureOptions': Value is outside the 'unsigned long long' value range.`);
      return Math.trunc(n);
    };
    const height = side('height'), width = side('width');
    if (N.frameIsFrame()) throw domErr('NotAllowedError', what + 'Opening a PiP window is only allowed from a top-level browsing context');
    if (!G.isSecureContext) throw domErr('NotAllowedError', what + 'Document PiP needs a secure context');
    if (!N.activation()[1]) throw domErr('NotAllowedError', what + 'Document PiP requires user activation');
    if (width && !height) throw new RangeError(what + 'Height must be specified if width is specified');
    if (height && !width) throw new RangeError(what + 'Width must be specified if height is specified');
    const context = N.openPopup(null, '', [NaN, NaN, width || 400, height || 300, 1]);
    if (!context) throw domErr('NotAllowedError', what + 'The window could not be opened');
    if (onTop) onTop.close();
    else addEventListener('pagehide', () => { if (onTop) onTop.close(); });
    I.loadChunk('wc');
    const win = onTop = I.windowOf(context);
    setTimeout(() => {
      const e = new DocumentPictureInPictureEvent('enter', { bubbles: true, window: win });
      e[I.EV].trusted = true;
      dispatch(documentPictureInPicture, e);
    }, 0);
    return win;
  },
});
for (const C of [DocumentPictureInPicture, DocumentPictureInPictureEvent]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
// `screen.orientation`: a landscape desktop display that never rotates.
class ScreenOrientation extends EventTarget { constructor() { illegal(); } }
getters(ScreenOrientation.prototype, { type() { return 'landscape-primary'; }, angle() { return 0; } });
defineProps(ScreenOrientation.prototype, {
  lock() { return Promise.reject(domErr('NotSupportedError', 'screen.orientation.lock() is not available on this device.')); },
  unlock() {},
});
Object.defineProperty(ScreenOrientation.prototype, 'onchange', I.onAttr('change'));
const screenOrientation = Object.create(ScreenOrientation.prototype);
// Speech synthesis with no voices (Chrome's answer before voices load; the
// utterance ends with a `synthesis-unavailable` error).
class SpeechSynthesis extends EventTarget { constructor() { illegal(); } }
getters(SpeechSynthesis.prototype, { pending() { return false; }, speaking() { return false; }, paused() { return false; } });
defineProps(SpeechSynthesis.prototype, {
  getVoices() { return []; },
  speak(u) {
    if (!(u instanceof SpeechSynthesisUtterance)) throw new TypeError("Failed to execute 'speak' on 'SpeechSynthesis': parameter 1 is not of type 'SpeechSynthesisUtterance'.");
    I.later(() => dispatch(u, new SpeechSynthesisErrorEvent('error', { utterance: u, error: 'synthesis-unavailable' })), 0);
  },
  cancel() {}, pause() {}, resume() {},
});
Object.defineProperty(SpeechSynthesis.prototype, 'onvoiceschanged', I.onAttr('voiceschanged'));
class SpeechSynthesisUtterance extends EventTarget {
  constructor(text) {
    super();
    this[KEY] = { text: text === undefined ? '' : String(text), lang: '', voice: null, volume: 1, rate: 1, pitch: 1 };
  }
}
for (const k of ['text', 'lang', 'voice', 'volume', 'rate', 'pitch']) {
  Object.defineProperty(SpeechSynthesisUtterance.prototype, k, { get() { return this[KEY][k]; }, set(v) { this[KEY][k] = k === 'voice' ? v : typeof this[KEY][k] === 'number' ? +v : String(v); }, enumerable: true, configurable: true });
}
for (const ev of ['start', 'end', 'error', 'pause', 'resume', 'mark', 'boundary']) {
  Object.defineProperty(SpeechSynthesisUtterance.prototype, 'on' + ev, I.onAttr(ev));
}
const speechSynthesis = Object.create(SpeechSynthesis.prototype);
// `window.external` and the bar props (`locationbar.visible` …).
const speechInit = { utterance: null, charIndex: 0, charLength: 0, elapsedTime: 0, name: '' };
const speechEvent = (Base, name, fields, ...needed) => {
  return evClass(Base, name, fields, null, { before(args, init) {
    for (const k of needed) if (!init || init[k] === undefined) throw new TypeError(`Failed to construct '${name}': Failed to read the '${k}' property from '${k === 'error' ? 'SpeechSynthesisErrorEventInit' : 'SpeechSynthesisEventInit'}': Required member is undefined.`);
  } });
};
const SpeechSynthesisEvent = speechEvent(Event, 'SpeechSynthesisEvent', speechInit, 'utterance');
const SpeechSynthesisErrorEvent = speechEvent(SpeechSynthesisEvent, 'SpeechSynthesisErrorEvent', { error: '' }, 'utterance', 'error');
// The deadline of an idle callback started at `start`.
class IdleDeadline {
  constructor() { illegal(); }
  timeRemaining() { return Math.max(0, 50 - (N.now() - this[KEY])); }
}
getters(IdleDeadline.prototype, { didTimeout() { return false; } });
I.idleDeadline = start => { const d = Object.create(IdleDeadline.prototype); d[KEY] = start; return d; };
class DOMStringList {
  constructor() { illegal(); }
  get length() { return this[KEY]; }
  item(i) { return this[i >>> 0] ?? null; }
  contains(s) { return Array.prototype.includes.call(this, String(s)); }
}
DOMStringList.prototype[Symbol.iterator] = Array.prototype.values;
I.stringList = strings => {
  const list = Object.assign(Object.create(DOMStringList.prototype), strings);
  Object.defineProperty(list, KEY, { value: strings.length });
  return list;
};
for (const [C, tag] of [[IdleDeadline, 'IdleDeadline'], [DOMStringList, 'DOMStringList']]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: tag, configurable: true });
class External { constructor() { illegal(); } }
defineProps(External.prototype, { AddSearchProvider() {}, IsSearchProviderInstalled() {} });
const external = Object.create(External.prototype);
class BarProp { constructor() { illegal(); } }
getters(BarProp.prototype, { visible() { return !N.windowPlace()[4]; } });
const barProp = Object.create(BarProp.prototype);
for (const C of [ScreenOrientation, SpeechSynthesis, SpeechSynthesisUtterance, External, BarProp, VisualViewport]) {
  Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
}
// --- Device and session APIs of `navigator` (desktop Chrome's answers) ----
//# part connection
class NetworkInformation extends EventTarget { constructor() { illegal(); } }
getters(NetworkInformation.prototype, {
  effectiveType() { return '4g'; },
  rtt() { return 50; },
  downlink() { return 10; },
  saveData() { return false; },
});
//# end part
class MediaMetadata {
  constructor(init) {
    const o = init || {};
    this[KEY] = { title: String(o.title ?? ''), artist: String(o.artist ?? ''), album: String(o.album ?? ''), artwork: Object.freeze([...(o.artwork || [])]) };
  }
}
for (const k of ['title', 'artist', 'album', 'artwork']) {
  Object.defineProperty(MediaMetadata.prototype, k, { get() { return this[KEY][k]; }, set(v) { this[KEY][k] = k === 'artwork' ? Object.freeze([...v]) : String(v); }, enumerable: true, configurable: true });
}
class MediaSession { constructor() { illegal(); } }
const SESSION_ACTIONS = ['play', 'pause', 'seekbackward', 'seekforward', 'previoustrack', 'nexttrack', 'skipad', 'stop', 'seekto', 'togglemicrophone', 'togglecamera', 'hangup', 'previousslide', 'nextslide', 'enterpictureinpicture'];
defineProps(MediaSession.prototype, {
  // (Lumen shows no media controls outside the page: nothing calls them.)
  setActionHandler(action, handler) {
    const what = "Failed to execute 'setActionHandler' on 'MediaSession': ";
    needArgs(arguments.length, 2, 'setActionHandler', 'MediaSession');
    if (!SESSION_ACTIONS.includes(String(action))) throw new TypeError(`${what}The provided value '${action}' is not a valid enum value of type MediaSessionAction.`);
    if (handler != null && typeof handler !== 'function') throw new TypeError(what + "parameter 2 is not of type 'Function'.");
  },
  setPositionState(state = undefined) {
    const no = why => { throw new TypeError("Failed to execute 'setPositionState' on 'MediaSession': " + why); };
    const o = state ?? {}, has = k => o[k] !== undefined;
    if (!has('duration')) { if (has('position') || has('playbackRate')) no('The duration must be provided.'); return; }
    const duration = +o.duration, position = has('position') ? +o.position : 0;
    if (duration !== duration) no('The provided duration cannot be NaN.');
    if (duration < 0) no('The provided duration cannot be less than zero.');
    if (!isFinite(position)) no("Failed to read the 'position' property from 'MediaPositionState': The provided double value is non-finite.");
    if (position < 0) no('The provided position cannot be less than zero.');
    if (position > duration) no('The provided position cannot be greater than the duration.');
    if (has('playbackRate') && +o.playbackRate === 0) no('The provided playbackRate cannot be equal to zero.');
  },
  setMicrophoneActive() {},
  setCameraActive() {},
});
getters(MediaSession.prototype, {
  metadata: [function () { return this[KEY].metadata; }, function (v) { this[KEY].metadata = v || null; }],
  playbackState: [function () { return this[KEY].state; }, function (v) { if (['none', 'paused', 'playing'].includes(String(v))) this[KEY].state = String(v); }],
});
//# part locks
// Web Locks: one realm, so a lock is granted when no holder of the same
// name conflicts; requests queue per name.
class Lock { constructor() { illegal(); } }
getters(Lock.prototype, { name() { return this[KEY].name; }, mode() { return this[KEY].mode; } });
class LockManager { constructor() { illegal(); } }
const lockState = new Map();
const grantLocks = name => {
  const s = lockState.get(name);
  while (s.queue.length) {
    const r = s.queue[0];
    const ok = r.mode === 'shared' ? !s.held.some(h => h.mode === 'exclusive') : !s.held.length;
    if (!ok) break;
    s.queue.shift();
    const lock = Object.create(Lock.prototype);
    lock[KEY] = { name, mode: r.mode };
    s.held.push(lock);
    Promise.resolve().then(() => r.cb(lock)).then(r.resolve, r.reject).finally(() => {
      s.held.splice(s.held.indexOf(lock), 1);
      grantLocks(name);
    });
  }
};
defineProps(LockManager.prototype, {
  request(name, opts, cb) {
    if (typeof opts === 'function') { cb = opts; opts = {}; }
    if (typeof cb !== 'function') return Promise.reject(new TypeError("Failed to execute 'request' on 'LockManager': The callback provided as parameter 2 is not a function."));
    name = String(name);
    const mode = opts && opts.mode === 'shared' ? 'shared' : 'exclusive';
    if (!lockState.has(name)) lockState.set(name, { held: [], queue: [] });
    const s = lockState.get(name);
    return new Promise((resolve, reject) => {
      const busy = mode === 'shared' ? s.held.some(h => h.mode === 'exclusive') : s.held.length > 0;
      if (opts && opts.ifAvailable && (busy || s.queue.length)) { Promise.resolve().then(() => cb(null)).then(resolve, reject); return; }
      s.queue.push({ mode, cb, resolve, reject });
      grantLocks(name);
    });
  },
  query() {
    const held = [], pending = [];
    for (const [name, s] of lockState) {
      for (const l of s.held) held.push({ name, mode: l.mode, clientId: '' });
      for (const r of s.queue) pending.push({ name, mode: r.mode, clientId: '' });
    }
    return Promise.resolve({ held, pending });
  },
});
//# end part
class UserActivation { constructor() { illegal(); } }
getters(UserActivation.prototype, { hasBeenActive() { return N.activation()[0]; }, isActive() { return N.activation()[1]; } });
class BatteryManager extends EventTarget { constructor() { illegal(); } }
getters(BatteryManager.prototype, { charging() { return true; }, chargingTime() { return 0; }, dischargingTime() { return Infinity; }, level() { return 1; } });
class CredentialsContainer { constructor() { illegal(); } }
defineProps(CredentialsContainer.prototype, {
  get() { return Promise.resolve(null); },
  store() { return Promise.resolve(); },
  create() { return Promise.reject(domErr('NotSupportedError', 'The user agent does not support public key credentials.')); },
  preventSilentAccess() { return Promise.resolve(); },
});
const legacyMedia = (got, name, c, ok, err) => {
  needArgs(got, 3, name, 'Navigator');
  for (const [i, f] of [[2, ok], [3, err]]) if (typeof f !== 'function') throw new TypeError(`Failed to execute '${name}' on 'Navigator': parameter ${i} is not of type 'Function'.`);
  if (!G.isSecureContext) { I.later(() => err(domErr('NotSupportedError', 'Only secure origins are allowed (see: https://goo.gl/Y0ZkNV).')), 0); return; }
  permChunk();
  I.loadChunk('mstream');
  I.mstream.getUserMedia(c, 'Navigator').then(s => ok(s), e => err(e));
};
class MediaCapabilities { constructor() { illegal(); } }
// `MediaDecodingConfiguration`, its members in Web IDL's order: the kinds
// it has, with what matters of each.
const decodingConfig = (args, what) => {
  if (!args.length) throw new TypeError(what + '1 argument required, but only 0 present.');
  const cfg = args[0] ?? {}, isDictionary = v => typeof v === 'object' || typeof v === 'function';
  if (!isDictionary(cfg)) throw new TypeError(what + "The provided value is not of type 'MediaDecodingConfiguration'.");
  const parts = [];
  for (const [kind, name] of [['audio', 'AudioConfiguration'], ['video', 'VideoConfiguration']]) {
    const c = cfg[kind], at = `${what}Failed to read the '${kind}' property from 'MediaConfiguration': `;
    if (c === undefined) continue;
    if (c !== null && !isDictionary(c)) throw new TypeError(`${at}The provided value is not of type '${name}'.`);
    const part = { kind };
    for (const [k, number] of kind === 'audio' ? [['contentType']] : [['bitrate', 1], ['contentType'], ['framerate', 1], ['hdrMetadataType'], ['height', 1], ['transferFunction'], ['width', 1]]) {
      const v = c?.[k], from = `${at}Failed to read the '${k}' property from '${name}': `;
      if (v === undefined) {
        if (k === 'hdrMetadataType' || k === 'transferFunction') continue;
        throw new TypeError(from + 'Required member is undefined.');
      }
      part[k] = number ? Number(v) : String(v);
      if (k === 'framerate' && !isFinite(part[k])) throw new TypeError(from + 'The provided double value is non-finite.');
    }
    parts.push(part);
  }
  const from = "Failed to read the 'type' property from 'MediaDecodingConfiguration': ";
  if (cfg.type === undefined) throw new TypeError(`${what}${from}Required member is undefined.`);
  const type = String(cfg.type);
  if (!['file', 'media-source', 'webrtc'].includes(type)) throw new TypeError(`${what}${from}The provided value '${type}' is not a valid enum value of type MediaDecodingType.`);
  const keySystem = cfg.keySystemConfiguration;
  if (!parts.length) throw new TypeError(what + 'The configuration dictionary has neither |video| nor |audio| specified and needs at least one of them.');
  for (const p of parts) {
    const [major, minor] = p.contentType.split(';')[0].trim().toLowerCase().split('/');
    if (!minor || major !== p.kind && major !== 'application' || p.kind === 'video' && !(p.framerate > 0)) throw new TypeError(`${what}The ${p.kind} configuration dictionary is not valid.`);
  }
  let access;
  if (keySystem !== undefined) { I.loadChunk('eme'); access = I.eme.capability(keySystem, [type, parts], what); }
  return [type, parts, access];
};
const capabilityInfo = ([source, parts, access]) => {
  I.loadChunk('media');
  // Each type names one codec of its kind, with its profile.
  const names = (kind, type) => {
    const codecs = /;\s*codecs\s*=\s*"?([^";]*)/i.exec(type);
    if (!codecs) return kind === 'audio' && /^\s*audio\/(flac|wav|x-wav)\s*(;|$)/i.test(type);
    return (kind === 'video' ? /^\s*(vp0?8(\.[\d.]+)?|(vp09|av01|hvc1|hev1|avc[13])\.[^,]+)\s*$/ : /^\s*(opus|vorbis|flac|1|mp4a\.[^,]+)\s*$/i).test(codecs[1]);
  };
  const received = (kind, type) => {
    if (typeof I.ours.RTCRtpReceiver !== 'function') return false;
    const mime = type.split(';')[0].trim().toLowerCase();
    return I.ours.RTCRtpReceiver.getCapabilities(kind).codecs.some(c => c.mimeType.toLowerCase() === mime);
  };
  const plays = p => {
    // (High dynamic range is not converted to the screen's.)
    if (p.hdrMetadataType !== undefined || ['pq', 'hlg'].includes(p.transferFunction)) return false;
    // (Files play in any size, scaled down.)
    if (source === 'file') return I.M.canPlayType(p.contentType) !== '';
    // (Transport streams play, but nobody says so here.)
    if (/^\s*video\/mp2t/i.test(p.contentType)) return false;
    return I.M.isTypeSupported(p.kind === 'video' ? `${p.contentType}; width=${p.width}; height=${p.height}; framerate=${p.framerate}` : p.contentType);
  };
  const supported = access !== null && parts.every(p => (source === 'webrtc' ? received(p.kind, p.contentType) : names(p.kind, p.contentType) && plays(p)));
  const powerEfficient = supported && source !== 'webrtc' && !access && parts.every(p => I.M.powerEfficient(p.contentType));
  return { powerEfficient, smooth: supported, supported, keySystemAccess: supported && access || null };
};
defineProps(MediaCapabilities.prototype, {
  async decodingInfo(cfg) { return capabilityInfo(decodingConfig(arguments, "Failed to execute 'decodingInfo' on 'MediaCapabilities': ")); },
  async encodingInfo(cfg) {
    const what = "Failed to execute 'encodingInfo' on 'MediaCapabilities': ";
    if (!cfg || cfg.type === undefined) throw new TypeError(what + "Failed to read the 'type' property from 'MediaEncodingConfiguration': Required member is undefined.");
    if (cfg.type !== 'webrtc') throw new TypeError(what + `${cfg.type === 'record' ? '' : "Failed to read the 'type' property from 'MediaEncodingConfiguration': "}The provided value '${cfg.type}' is not a valid enum value of type MediaEncodingType.`);
    const types = [cfg.video, cfg.audio].filter(Boolean).map(c => String(c.contentType));
    if (!types.length) throw new TypeError(what + 'The configuration dictionary has neither |video| nor |audio| specified and needs at least one of them.');
    // What a peer connection can send.
    const supported = typeof I.ours.RTCPeerConnection === 'function' && types.every(t => /^(video\/vp8|audio\/(opus|pcmu|pcma))\s*(;|$)/i.test(t));
    return { powerEfficient: false, smooth: supported, supported };
  },
});
class WakeLock { constructor() { illegal(); } }
defineProps(WakeLock.prototype, { request() { return Promise.reject(domErr('NotAllowedError', 'Wake Lock permission request denied')); } });
class Scheduling { constructor() { illegal(); } }
defineProps(Scheduling.prototype, { isInputPending() { return false; } });
for (const C of [NetworkInformation, MediaMetadata, MediaSession, Lock, LockManager, UserActivation, BatteryManager, CredentialsContainer, MediaCapabilities, WakeLock, Scheduling]) {
  Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
}
for (const ev of ['change']) Object.defineProperty(NetworkInformation.prototype, 'on' + ev, I.onAttr(ev));
for (const ev of ['chargingchange', 'chargingtimechange', 'dischargingtimechange', 'levelchange']) Object.defineProperty(BatteryManager.prototype, 'on' + ev, I.onAttr(ev));
let deviceApiObjs = null;
const deviceApis = () => deviceApiObjs || (deviceApiObjs = (() => {
  const make = (C, k) => { const o = Object.create(C.prototype); if (k) o[KEY] = k; return o; };
  return {
    connection: make(NetworkInformation),
    mediaSession: make(MediaSession, { metadata: null, state: 'none' }),
    locks: make(LockManager),
    userActivation: make(UserActivation),
    battery: make(BatteryManager),
    credentials: make(CredentialsContainer),
    mediaCapabilities: make(MediaCapabilities),
    wakeLock: make(WakeLock),
    scheduling: make(Scheduling),
  };
})());
// --- Cookie Store API (over `document.cookie`: HttpOnly cookies stay
// invisible to it, as in Chrome) ---------------------------------------------
class CookieChangeEvent extends Event {
  constructor(type, init) {
    needArgs(arguments.length, 1, 'CookieChangeEvent');
    super(type, init);
    this[KEY] = { changed: Object.freeze([...((init && init.changed) || [])]), deleted: Object.freeze([...((init && init.deleted) || [])]) };
  }
  get changed() { return this[KEY].changed; }
  get deleted() { return this[KEY].deleted; }
}
class CookieStore extends EventTarget { constructor() { illegal(); } }
const cookieItem = (name, value) => ({ name, value, domain: null, path: '/', expires: null, secure: true, sameSite: 'strict', partitioned: false });
const cookieList = () => {
  const out = [];
  for (const part of String(G.document.cookie).split(';')) {
    const s = part.trim();
    if (!s) continue;
    const eq = s.indexOf('=');
    out.push(eq < 0 ? cookieItem('', s) : cookieItem(s.slice(0, eq), s.slice(eq + 1)));
  }
  return out;
};
const cookieQuery = arg => {
  if (arg === undefined) return {};
  if (typeof arg === 'object' && arg !== null) return arg;
  return { name: String(arg) };
};
const cookieMatch = q => c => (q.name === undefined || c.name === String(q.name));
const cookieWrite = (name, value, o) => {
  let s = `${name}=${value}; path=${o.path || '/'}`;
  if (o.domain) s += `; domain=${o.domain}`;
  if (o.expires != null) s += `; expires=${new Date(o.expires).toUTCString()}`;
  s += `; samesite=${o.sameSite || 'strict'}`;
  if (G.location.protocol === 'https:') s += '; secure';
  G.document.cookie = s;
};
const cookieChanged = (changed, deleted) => {
  I.later(() => cookieStore.dispatchEvent(new CookieChangeEvent('change', { changed, deleted })), 0);
};
defineProps(CookieStore.prototype, {
  get(arg) {
    const q = cookieQuery(arg);
    return Promise.resolve(cookieList().find(cookieMatch(q)) || null);
  },
  getAll(arg) { return Promise.resolve(cookieList().filter(cookieMatch(cookieQuery(arg)))); },
  set(arg, value) {
    const o = typeof arg === 'object' && arg !== null ? arg : { name: String(arg), value: String(value) };
    const name = String(o.name ?? ''), val = String(o.value ?? '');
    if (/[;\x00-\x1f]/.test(name + val) || (!name && val.includes('='))) {
      return Promise.reject(new TypeError("Failed to execute 'set' on 'CookieStore': Cookie was malformed and could not be stored."));
    }
    cookieWrite(name, val, o);
    cookieChanged([cookieItem(name, val)], []);
    return Promise.resolve();
  },
  delete(arg) {
    const o = cookieQuery(arg);
    const name = String(o.name ?? '');
    cookieWrite(name, '', Object.assign({}, o, { expires: 0 }));
    cookieChanged([], [cookieItem(name, undefined)]);
    return Promise.resolve();
  },
});
Object.defineProperty(CookieStore.prototype, 'onchange', I.onAttr('change'));
for (const C of [CookieStore, CookieChangeEvent]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
const cookieStore = Object.create(CookieStore.prototype);
I.clipboardData = type => { const d = new DataTransfer(); d[KEY].paste = type === 'paste'; return d; };
I.clipboardCommit = ev => { const d = ev.clipboardData; const t = d && d[KEY] && d[KEY].items.get('text/plain'); if (t !== undefined) forms().writeClipboard(t); };
class Clipboard extends EventTarget { constructor() { illegal(); } }
Object.defineProperty(Clipboard.prototype, Symbol.toStringTag, { value: 'Clipboard', configurable: true });
const clipboard = Object.create(Clipboard.prototype);
defineProps(Clipboard.prototype, {
  writeText(text) { return forms().writeClipboard(String(text)) ? Promise.resolve() : Promise.reject(domErr('NotAllowedError', 'Write permission denied: no user activation.')); },
  write() { return Promise.reject(domErr('NotAllowedError', 'Write permission denied.')); },
  readText() { return permChunk().clipboardRead(false); },
  read() { return permChunk().clipboardRead(true); },
});
I.clipboard = clipboard;
const viewportProp = i => () => N.viewport()[i];
// Storage
class Storage {
  constructor() { illegal(); }
}
// (The native quota error becomes a `QuotaExceededError` object.)
const store = (area, k, v, how) => {
  try { N.storage(area, 1, k, v); } catch (e) { throw e && e.name === 'QuotaExceededError' ? domErr(e.name, how + e.message) : e; }
};
const storageProto = {
  getItem(k) { needArgs(arguments.length, 1, 'getItem', 'Storage'); return N.storage(this[KEY], 0, String(k), ''); },
  setItem(k, v) { needArgs(arguments.length, 2, 'setItem', 'Storage'); store(this[KEY], String(k), String(v), ''); },
  removeItem(k) { needArgs(arguments.length, 1, 'removeItem', 'Storage'); N.storage(this[KEY], 2, String(k), ''); },
  clear() { N.storage(this[KEY], 3, '', ''); },
  key(i) { return N.storage(this[KEY], 4, String(i >>> 0), ''); },
};
defineProps(Storage.prototype, storageProto);
Object.defineProperty(Storage.prototype, 'length', { get() { return N.storage(this[KEY], 5, '', ''); }, configurable: true });
I.loadChunk('util');
I.nameAccessors(Storage.prototype);
function makeStorage(area) {
  const t = Object.create(Storage.prototype);
  t[KEY] = area;
  const own = k => typeof k === 'symbol' || k in Storage.prototype || k === KEY;
  return new Proxy(t, {
    get(o, k, r) { if (own(k)) return Reflect.get(o, k, o); const v = N.storage(area, 0, String(k), ''); return v === null ? undefined : v; },
    set(o, k, v) { if (own(k)) return Reflect.set(o, k, v); store(area, String(k), String(v), `Failed to set a named property '${String(k)}' on 'Storage': `); return true; },
    has(o, k) { return own(k) || N.storage(area, 0, String(k), '') !== null; },
    deleteProperty(o, k) { if (!own(k)) N.storage(area, 2, String(k), ''); return true; },
    ownKeys() { return N.storage(area, 6, '', ''); },
    getOwnPropertyDescriptor(o, k) { if (own(k)) return Reflect.getOwnPropertyDescriptor(o, k); const v = N.storage(area, 0, String(k), ''); return v === null ? undefined : { value: v, writable: true, enumerable: true, configurable: true }; },
  });
}
let localStorageObj = null, sessionStorageObj = null;
const storageArea = session => (session ? sessionStorageObj || (sessionStorageObj = makeStorage(1)) : localStorageObj || (localStorageObj = makeStorage(0)));
// Another same-origin document changed `localStorage`, or one of this tab
// `sessionStorage` (Rust's hub).
I.storageEvent = (session, key, oldValue, newValue, url) => {
  const ev = new StorageEvent('storage', { key, oldValue, newValue, url, storageArea: storageArea(session) });
  I.evs(ev).trusted = true;
  dispatch(G, ev);
};
// matchMedia
class MediaQueryList extends EventTarget {
  constructor() { super(); illegal(); }
}
// Lists with listeners are kept (strongly) and re-evaluated after `resize`.
const mediaLists = new Set();
getters(MediaQueryList.prototype, {
  media() { return this[KEY].q; },
  matches() { return N.matchMedia(this[KEY].q); },
  onchange: [function () { return getHandler(this, 'change'); }, function (v) { mediaLists.add(this); setHandler(this, 'change', v); }],
});
defineProps(MediaQueryList.prototype, {
  addEventListener(type, cb, ...opts) { mediaLists.add(this); EventTarget.prototype.addEventListener.call(this, type, cb, ...opts); },
  addListener(cb) { this.addEventListener('change', cb); },
  removeListener(cb) { this.removeEventListener('change', cb); },
});
function checkMediaLists() {
  I.checkScreen();
  for (const mql of mediaLists) {
    const k = mql[KEY];
    const now = N.matchMedia(k.q);
    if (now !== k.last) {
      k.last = now;
      const ev = new Event('change');
      Object.defineProperties(ev, { matches: { value: now }, media: { value: k.q } });
      dispatch(mql, ev);
    }
  }
}
// window.print() and the browser's print (Ctrl+P): Chrome's modal flow.
// N.print steps: 0 settings (false: no print now), 1 print media, 2 pages
// (returns once the print dialog closed, back on screen media).
let printing = false;
function printEvent(type) {
  const ev = new Event(type);
  I.evs(ev).trusted = true;
  dispatch(G, ev);
}
function printNow() {
  if (printing || !N.print(0)) return;
  printing = true;
  try {
    printEvent('beforeprint');
    N.print(1);
    checkMediaLists();
  } finally {
    N.print(2);
    printing = false;
  }
  printEvent('afterprint');
  checkMediaLists();
}
const screen = {};
// The monitor (not the window: Chrome reports the display; a screen the size
// of the viewport is a headless-browser tell).
getters(screen, {
  width() { return N.screen()[0]; },
  height() { return N.screen()[1]; },
  availWidth() { return N.screen()[4]; },
  availHeight() { return N.screen()[5]; },
  availLeft() { return N.screen()[2]; },
  availTop() { return N.screen()[3]; },
  colorDepth() { return 24; },
  pixelDepth() { return 24; },
  orientation() { return screenOrientation; },
  isExtended() { return N.screens() > 1; },
});
//# part crypto
const crypto = {
  getRandomValues(a) {
    if (!ArrayBuffer.isView(a)) throw new TypeError("Failed to execute 'getRandomValues' on 'Crypto': parameter 1 is not of type 'ArrayBufferView'.");
    if (a instanceof DataView || a instanceof Float32Array || a instanceof Float64Array) throw domErr('TypeMismatchError', "Failed to execute 'getRandomValues' on 'Crypto': The provided ArrayBufferView is of type '" + Object.prototype.toString.call(a).slice(8, -1) + "', which is not an integer array type.");
    if (a.byteLength > 65536) throw domErr('QuotaExceededError');
    new Uint8Array(a.buffer, a.byteOffset, a.byteLength).set(new Uint8Array(N.random(a.byteLength)));
    return a;
  },
  randomUUID() {
    const b = new Uint8Array(N.random(16));
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    const h = [...b].map(x => x.toString(16).padStart(2, '0')).join('');
    return `${h.slice(0, 8)}-${h.slice(8, 12)}-${h.slice(12, 16)}-${h.slice(16, 20)}-${h.slice(20)}`;
  },
  get subtle() { return subtleObj || (subtleObj = newSubtle()); },
};
// --- Web Crypto (`crypto.subtle`) ------------------------------------------
// The primitives live in the Rust `webcrypto` module (Windows CNG); this
// chunk owns the WebIDL surface: CryptoKey, algorithm normalization, JWK,
// usage checks and promise semantics. Work is synchronous, resolved async.
let subtleObj = null;
const HASH_LEN = { 'SHA-1': 20, 'SHA-256': 32, 'SHA-384': 48, 'SHA-512': 64 };
const latinOf = u8 => { let s = ''; for (let i = 0; i < u8.length; i += 8192) s += String.fromCharCode.apply(null, u8.subarray(i, i + 8192)); return s; };
const bytesOfLatin = s => { const u = new Uint8Array(s.length); for (let i = 0; i < s.length; i++) u[i] = s.charCodeAt(i) & 0xff; return u; };
// BufferSource = ArrayBuffer | ArrayBufferView (WebIDL). `instanceof` is
// realm-bound, so a buffer created in a child frame (same engine, other
// realm) must still qualify; the tagged toString and the typed-array
// constructor's own brand check both work across realms.
const isArrayBufferValue = v => {
  if (v === null || typeof v !== 'object') return false;
  try {
    const tag = Object.prototype.toString.call(v);
    return tag === '[object ArrayBuffer]' || tag === '[object SharedArrayBuffer]';
  } catch (_) {
    return false;
  }
};
const toBytes = v => {
  if (ArrayBuffer.isView(v)) return new Uint8Array(v.buffer, v.byteOffset, v.byteLength).slice();
  if (isArrayBufferValue(v)) {
    try { return new Uint8Array(v).slice(); } catch (_) { throw new TypeError('The provided ArrayBuffer is detached.'); }
  }
  throw new TypeError("The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.");
};
const toBuf = u8 => u8.slice().buffer;
// (Names ignore case.)
const ALGORITHMS = Object.fromEntries('SHA-1 SHA-256 SHA-384 SHA-512 HMAC AES-CBC AES-GCM AES-CTR AES-KW RSASSA-PKCS1-v1_5 RSA-PSS RSA-OAEP ECDSA ECDH Ed25519 X25519 PBKDF2 HKDF'.split(' ').map(n => [n.toUpperCase(), n]));
const algName = a => { const n = String(a && typeof a === 'object' ? a.name : a); return ALGORITHMS[n.toUpperCase()] ?? n; };
const hashName = a => {
  const n = algName(a);
  if (!HASH_LEN[n]) throw domErr('NotSupportedError', `Unrecognized algorithm name '${n}'.`);
  return n;
};
// `this[KEY]` has `key`: a native object with everything about the key, whose
// material only natives open, for what the key is for (`N.keyOpen`). The
// material goes from native to native as a string and never through the
// page's builtins, unless the page may have it. (`algorithm`: the object the
// page was shown.)
class CryptoKey { constructor() { illegal(); } }
getters(CryptoKey.prototype, {
  type() { return N.keyType(this[KEY].key); },
  extractable() { return N.keyExtractable(this[KEY].key); },
  algorithm() { const k = this[KEY]; return k.algorithm || (k.algorithm = algorithmOf(k.key)); },
  usages() { return N.keyUsages(this[KEY].key); },
});
class SubtleCrypto { constructor() { illegal(); } }
Object.defineProperty(SubtleCrypto.prototype, Symbol.toStringTag, { value: 'SubtleCrypto', configurable: true });
const newSubtle = () => Object.create(SubtleCrypto.prototype);
// A key with `material` (a Latin-1 string: raw bytes, SPKI or PKCS#8), or
// with what natives sealed already.
const keyWith = key => {
  const k = Object.create(CryptoKey.prototype);
  k[KEY] = { key, algorithm: null };
  return k;
};
// An algorithm as the native object keeps it, and back.
const keyParts = a => [a.name, a.hash ? a.hash.name : '', String(a.modulusLength || a.length || ''), a.namedCurve || '', a.publicExponent ? latinOf(a.publicExponent) : ''];
const algorithmOf = key => {
  const [name, hash, bits, namedCurve, exponent] = N.keyAlgorithm(key);
  if (namedCurve) return { name, namedCurve };
  if (exponent) return { name, modulusLength: +bits, publicExponent: bytesOfLatin(exponent), hash: { name: hash } };
  if (hash) return { name, hash: { name: hash }, length: +bits };
  return bits ? { name, length: +bits } : { name };
};
const makeKey = (type, extractable, algorithm, usages, material) => keyWith(N.keySeal(type, !!extractable, material, keyParts(algorithm), usages));
const pairWith = (pair, algorithm, publicUsages, privateUsages) => {
  N.keyDescribe(pair[0], keyParts(algorithm), publicUsages);
  N.keyDescribe(pair[1], keyParts(algorithm), privateUsages);
  return { publicKey: keyWith(pair[0]), privateKey: keyWith(pair[1]) };
};
const sealed = key => {
  if (!key || !(key instanceof CryptoKey)) throw new TypeError("The provided key is not a CryptoKey.");
  return key[KEY].key;
};
const checkUsages = (alg, usages) => {
  const allowed = alg === 'HMAC' ? ['sign', 'verify']
    : alg === 'PBKDF2' || alg === 'HKDF' ? ['deriveBits', 'deriveKey']
    : alg === 'ECDSA' || alg === 'RSASSA-PKCS1-v1_5' || alg === 'RSA-PSS' ? ['sign', 'verify']
    : alg === 'ECDH' ? ['deriveBits', 'deriveKey']
    : alg === 'RSA-OAEP' ? ['encrypt', 'decrypt', 'wrapKey', 'unwrapKey']
    : alg === 'AES-KW' ? ['wrapKey', 'unwrapKey']
    : ['encrypt', 'decrypt', 'wrapKey', 'unwrapKey'];
  for (const u of usages) if (!allowed.includes(String(u))) throw domErr('SyntaxError', `Invalid key usage '${u}' for ${alg}.`);
  return [...usages].map(String);
};

const isRsaName = n => n === 'RSASSA-PKCS1-v1_5' || n === 'RSA-PSS' || n === 'RSA-OAEP';
const isEcName = n => n === 'ECDSA' || n === 'ECDH';
const CURVE_BITS = { 'P-256': 256, 'P-384': 384, 'P-521': 521 };
const b64bytes = v => bytesOfLatin(N.atob(String(v).replace(/-/g, '+').replace(/_/g, '/').padEnd(Math.ceil(String(v).length / 4) * 4, '=')));
const syncHash = (h, data) => bytesOfLatin(N.subtleDigest(hashName(h), latinOf(toBytes(data))));
const rsaAlg = (name, modulusLength, publicExponent, hash) => ({ name, modulusLength, publicExponent: publicExponent || Uint8Array.of(1, 0, 1), hash: { name: hashName(hash) } });
const ecAlg = (name, curve) => ({ name, namedCurve: curve });
const asymGenerate = (alg, extractable, usages) => {
  const name = algName(alg);
  if (isRsaName(name)) {
    const bits = Number(alg.modulusLength);
    if (!(bits >= 512 && bits <= 16384)) throw domErr('OperationError', 'The modulus length is not supported.');
    const pair = N.subtleRsaGenerate(bits, !!extractable);
    const algorithm = rsaAlg(name, bits, undefined, alg.hash);
    const pub = name === 'RSA-OAEP' ? usages.filter(u => u === 'encrypt' || u === 'wrapKey') : usages.filter(u => u === 'verify');
    const priv = name === 'RSA-OAEP' ? usages.filter(u => u === 'decrypt' || u === 'unwrapKey') : usages.filter(u => u === 'sign');
    return pairWith(pair, algorithm, pub, priv);
  }
  if (isEcName(name)) {
    const curve = String(alg.namedCurve);
    if (!CURVE_BITS[curve]) throw domErr('NotSupportedError', `Unsupported named curve '${curve}'.`);
    const pair = N.subtleEcGenerate(curve, !!extractable);
    const algorithm = ecAlg(name, curve);
    const pub = name === 'ECDSA' ? usages.filter(u => u === 'verify') : [];
    const priv = usages.filter(u => name === 'ECDSA' ? u === 'sign' : u === 'deriveKey' || u === 'deriveBits');
    return pairWith(pair, algorithm, pub, priv);
  }
  return null;
};
const subtle = SubtleCrypto.prototype;
const bufOf = latin => bytesOfLatin(latin).buffer;
const async = fn => { try { return Promise.resolve(fn()); } catch (e) { return Promise.reject(e); } };
const b64url = bytes => N.btoa(latinOf(bytes)).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
const exportable = key => N.keyOpen(sealed(key), '', 'export');
const aesIv = alg => {
  if (!alg.iv) throw domErr('OperationError', 'A required parameter (iv) was missing.');
  return toBytes(alg.iv);
};
// (Data and result: Latin-1 strings.)
const aesRun = (alg, op, key, data) => {
  const name = algName(alg);
  const material = N.keyOpen(sealed(key), name, op);
  const encrypt = op === 'encrypt' || op === 'wrapKey';
  if (name === 'AES-KW') return N.subtleAesKw(encrypt, material, data);
  const iv = name === 'AES-CTR'
    ? (alg.counter ? toBytes(alg.counter) : (() => { throw domErr('OperationError', 'A required parameter (counter) was missing.'); })())
    : aesIv(alg);
  const aad = alg.additionalData ? toBytes(alg.additionalData) : new Uint8Array(0);
  if (name === 'AES-GCM' && alg.tagLength !== undefined && alg.tagLength !== 128) throw domErr('NotSupportedError', 'Only 128-bit AES-GCM tags are supported.');
  return N.subtleAes(name, encrypt, material, latinOf(iv), data, latinOf(aad));
};
// Key data as a Latin-1 string: a BufferSource, or what was unwrapped.
const given = v => typeof v === 'string' ? v : latinOf(toBytes(v));
const importKey = (format, keyData, alg, extractable, usages) => {
  const name = algName(alg);
  if (isRsaName(name)) {
    const hash = { name: hashName(alg.hash) };
    if (format === 'spki' || format === 'pkcs8') {
      const privateKey = format === 'pkcs8';
      const der = given(keyData);
      const parts = N.subtleRsaPublic(der, privateKey);
      const n = bytesOfLatin(parts[0]);
      return makeKey(privateKey ? 'private' : 'public', extractable, { name, modulusLength: n.length * 8, publicExponent: bytesOfLatin(parts[1]), hash }, checkUsages(name, usages), der);
    }
    if (format === 'jwk') {
      if (!keyData || keyData.kty !== 'RSA') throw domErr('DataError', 'The JWK is not an RSA key.');
      const privateKey = keyData.d !== undefined;
      const part = (k) => keyData[k] === undefined ? new Uint8Array(0) : b64bytes(keyData[k]);
      const parts = [part('n'), part('e'), part('d'), part('p'), part('q'), part('dp'), part('dq'), part('qi')];
      const der = N.subtleRsaFromParts(parts.map(latinOf), privateKey);
      return makeKey(privateKey ? 'private' : 'public', extractable, { name, modulusLength: parts[0].length * 8, publicExponent: parts[1], hash }, checkUsages(name, usages), der);
    }
    throw domErr('NotSupportedError', `Unsupported key format '${format}' for ${name}.`);
  }
  if (isEcName(name)) {
    const curve = String(alg.namedCurve);
    if (!CURVE_BITS[curve]) throw domErr('NotSupportedError', `Unsupported named curve '${curve}'.`);
    const algorithm = { name, namedCurve: curve };
    if (format === 'spki' || format === 'pkcs8') {
      const privateKey = format === 'pkcs8';
      const der = given(keyData);
      let point;
      try { point = N.subtleEcParts(der, privateKey); } catch (_) {}
      if (!point || point[0] !== curve) throw domErr('DataError', '');
      return makeKey(privateKey ? 'private' : 'public', extractable, algorithm, checkUsages(name, usages), der);
    }
    if (format === 'raw') {
      const p = bytesOfLatin(given(keyData));
      const cb = Math.ceil(CURVE_BITS[curve] / 8);
      if (p.length !== 1 + 2 * cb || p[0] !== 4) throw domErr('DataError', 'The raw EC key is not an uncompressed point.');
      const der = N.subtleEcFromParts(curve, latinOf(p.slice(1, 1 + cb)), latinOf(p.slice(1 + cb)), '');
      return makeKey('public', extractable, algorithm, checkUsages(name, usages), der);
    }
    if (format === 'jwk') {
      if (!keyData || keyData.kty !== 'EC' || keyData.crv !== curve) throw domErr('DataError', 'The JWK is not an EC key for this curve.');
      const d = keyData.d === undefined ? '' : latinOf(b64bytes(keyData.d));
      const der = N.subtleEcFromParts(curve, latinOf(b64bytes(keyData.x)), latinOf(b64bytes(keyData.y)), d);
      return makeKey(d ? 'private' : 'public', extractable, algorithm, checkUsages(name, usages), der);
    }
    throw domErr('NotSupportedError', `Unsupported key format '${format}' for ${name}.`);
  }
  if (format === 'raw') {
    const bytes = given(keyData);
    if (name === 'HMAC') return makeKey('secret', extractable, { name: 'HMAC', hash: { name: hashName(alg.hash) }, length: bytes.length * 8 }, checkUsages(name, usages), bytes);
    if (name === 'AES-KW' || name === 'AES-GCM' || name === 'AES-CBC' || name === 'AES-CTR') {
      if (![16, 24, 32].includes(bytes.length)) throw domErr('DataError', 'AES key data must be 128, 192 or 256 bits.');
      return makeKey('secret', extractable, { name, length: bytes.length * 8 }, checkUsages(name, usages), bytes);
    }
    if (name === 'PBKDF2' || name === 'HKDF') return makeKey('secret', extractable, { name }, checkUsages(name, usages), bytes);
    throw domErr('NotSupportedError', `Unrecognized algorithm name '${name}'.`);
  }
  if (format === 'jwk') {
    if (!keyData || typeof keyData !== 'object' || keyData.kty !== 'oct' || typeof keyData.k !== 'string') throw domErr('DataError', 'The JWK is not an octet sequence key.');
    const bytes = latinOf(b64bytes(keyData.k));
    if (name === 'HMAC') return makeKey('secret', extractable, { name: 'HMAC', hash: { name: hashName(alg.hash) }, length: bytes.length * 8 }, checkUsages(name, usages), bytes);
    if (name === 'AES-KW' || name === 'AES-GCM' || name === 'AES-CBC' || name === 'AES-CTR') {
      if (![16, 24, 32].includes(bytes.length)) throw domErr('DataError', 'AES key data must be 128, 192 or 256 bits.');
      return makeKey('secret', extractable, { name, length: bytes.length * 8 }, checkUsages(name, usages), bytes);
    }
    throw domErr('NotSupportedError', `Unrecognized algorithm name '${name}'.`);
  }
  // spki/pkcs8 need ASN.1 key types (RSA/EC); not exposed yet.
  throw domErr('NotSupportedError', `Unsupported key format '${format}'.`);
};
// What `sign` and `verify` work with. (ECDSA names its hash per call.)
const signing = (alg, key, usage) => {
  const name = algName(alg);
  if (name !== 'HMAC' && name !== 'ECDSA' && name !== 'RSASSA-PKCS1-v1_5' && name !== 'RSA-PSS') throw domErr('NotSupportedError', `Unrecognized algorithm name '${name}'.`);
  const material = N.keyOpen(sealed(key), name, usage);
  return { name, hash: name === 'ECDSA' ? hashName(alg.hash) : N.keyAlgorithm(key[KEY].key)[1], material };
};
const saltOf = (alg, hash) => alg.saltLength !== undefined ? Number(alg.saltLength) : HASH_LEN[hash];
const labelOf = alg => latinOf(alg.label ? toBytes(alg.label) : new Uint8Array(0));
defineProps(subtle, {
  digest(alg, data) {
    return async(() => bufOf(N.subtleDigest(hashName(alg), latinOf(toBytes(data)))));
  },
  generateKey(alg, extractable, usages) {
    return async(() => {
      const name = algName(alg);
      const a = asymGenerate(alg, extractable, [...usages].map(String));
      if (a) return a;
      usages = checkUsages(name, usages);
      if (name === 'HMAC') {
        const h = hashName(alg.hash);
        return makeKey('secret', extractable, { name: 'HMAC', hash: { name: h }, length: HASH_LEN[h] * 8 }, usages, N.randomLatin(HASH_LEN[h]));
      }
      if (name === 'AES-KW' || name === 'AES-GCM' || name === 'AES-CBC' || name === 'AES-CTR') {
        const bits = Number(alg.length);
        if (![128, 192, 256].includes(bits)) throw domErr('OperationError', 'AES key length must be 128, 192 or 256 bits.');
        return makeKey('secret', extractable, { name, length: bits }, usages, N.randomLatin(bits / 8));
      }
      throw domErr('NotSupportedError', `Unrecognized algorithm name '${name}'.`);
    });
  },
  importKey(format, keyData, alg, extractable, usages) { return async(() => importKey(format, typeof keyData === 'string' ? toBytes(keyData) : keyData, alg, extractable, usages)); },
  exportKey(format, key) {
    return async(() => {
      const material = exportable(key), k = { type: key.type, extractable: true, algorithm: algorithmOf(key[KEY].key), usages: key.usages };
      if (k.type !== 'secret' && (isRsaName(k.algorithm.name) || isEcName(k.algorithm.name))) {
        const rsa = isRsaName(k.algorithm.name);
        if (format === 'spki' || format === 'pkcs8' || (format === 'raw' && !rsa && k.type === 'public')) {
          if (format === 'spki' && k.type !== 'public') throw domErr('InvalidAccessError', 'SPKI export needs a public key.');
          if (format === 'pkcs8' && k.type !== 'private') throw domErr('InvalidAccessError', 'PKCS#8 export needs a private key.');
          if (format === 'raw') {
            const parts = N.subtleEcParts(material, false);
            const x = bytesOfLatin(parts[1]); const y = bytesOfLatin(parts[2]);
            const out = new Uint8Array(1 + x.length + y.length); out[0] = 4; out.set(x, 1); out.set(y, 1 + x.length);
            return out.buffer;
          }
          return bufOf(material);
        }
        if (format === 'jwk') {
          if (rsa) {
            const p = N.subtleRsaParts(material, k.type === 'private').map(v => bytesOfLatin(v));
            const jwk = { kty: 'RSA', n: b64url(new Uint8Array(p[0])), e: b64url(new Uint8Array(p[1])), ext: k.extractable, key_ops: k.usages.slice() };
            if (k.type === 'private') {
              jwk.d = b64url(new Uint8Array(p[2])); jwk.p = b64url(new Uint8Array(p[3])); jwk.q = b64url(new Uint8Array(p[4]));
              jwk.dp = b64url(new Uint8Array(p[5])); jwk.dq = b64url(new Uint8Array(p[6])); jwk.qi = b64url(new Uint8Array(p[7]));
            }
            return jwk;
          }
          const p = N.subtleEcParts(material, k.type === 'private').map(v => typeof v === 'string' ? v : '');
          const jwk = { kty: 'EC', crv: p[0], x: b64url(bytesOfLatin(p[1])), y: b64url(bytesOfLatin(p[2])), ext: k.extractable, key_ops: k.usages.slice() };
          if (k.type === 'private') jwk.d = b64url(bytesOfLatin(p[3]));
          return jwk;
        }
        throw domErr('NotSupportedError', `Unsupported key format '${format}'.`);
      }
      if (format === 'raw') return bufOf(material);
      if (format === 'jwk') {
        if (k.algorithm.name !== 'HMAC' && !k.algorithm.name.startsWith('AES')) throw domErr('NotSupportedError', 'Only secret keys can be exported as JWK.');
        return { kty: 'oct', k: b64url(bytesOfLatin(material)), alg: k.algorithm.name === 'HMAC' ? `HS${HASH_LEN[k.algorithm.hash.name] * 8}` : undefined, ext: k.extractable, key_ops: k.usages.slice() };
      }
      throw domErr('NotSupportedError', `Unsupported key format '${format}'.`);
    });
  },
  sign(alg, key, data) {
    return async(() => {
      const { name, hash, material } = signing(alg, key, 'sign');
      if (name === 'HMAC') return bufOf(N.subtleHmac(hash, material, latinOf(toBytes(data))));
      const h = latinOf(syncHash(hash, data));
      if (name === 'ECDSA') return bufOf(N.subtleEcSign(material, h));
      return bufOf(N.subtleRsaSign(material, hash, h, name === 'RSA-PSS', saltOf(alg, hash)));
    });
  },
  verify(alg, key, signature, data) {
    return async(() => {
      const { name, hash, material } = signing(alg, key, 'verify');
      const b = toBytes(signature);
      if (name === 'HMAC') {
        const a = bytesOfLatin(N.subtleHmac(hash, material, latinOf(toBytes(data))));
        if (a.length !== b.length) return false;
        let d = 0;
        for (let i = 0; i < a.length; i++) d |= a[i] ^ b[i];
        return d === 0;
      }
      const h = latinOf(syncHash(hash, data));
      if (name === 'ECDSA') return N.subtleEcVerify(material, h, latinOf(b));
      return N.subtleRsaVerify(material, hash, h, latinOf(b), name === 'RSA-PSS', saltOf(alg, hash));
    });
  },
  encrypt(alg, key, data) {
    return async(() => {
      if (algName(alg) !== 'RSA-OAEP') return bufOf(aesRun(alg, 'encrypt', key, latinOf(toBytes(data))));
      const material = N.keyOpen(sealed(key), 'RSA-OAEP', 'encrypt');
      return bufOf(N.subtleRsaEncrypt(material, N.keyAlgorithm(key[KEY].key)[1], labelOf(alg), latinOf(toBytes(data))));
    });
  },
  decrypt(alg, key, data) {
    return async(() => {
      if (algName(alg) !== 'RSA-OAEP') return bufOf(aesRun(alg, 'decrypt', key, latinOf(toBytes(data))));
      const material = N.keyOpen(sealed(key), 'RSA-OAEP', 'decrypt');
      return bufOf(N.subtleRsaDecrypt(material, N.keyAlgorithm(key[KEY].key)[1], labelOf(alg), latinOf(toBytes(data))));
    });
  },
  deriveBits(alg, baseKey, length) {
    return async(() => {
      let bits = Number(length);
      if (algName(alg) === 'ECDH') {
        const most = CURVE_BITS[N.keyAlgorithm(sealed(baseKey))[3]];
        if (length == null) bits = most;
        if (!(bits > 0) || bits % 8 !== 0 || bits > most) throw domErr('OperationError', 'Invalid ECDH derived length.');
      } else if (!(bits > 0) || bits % 8 !== 0) throw domErr('OperationError', 'The length must be a positive multiple of 8 bits.');
      return bufOf(derive(alg, baseKey, bits, 'deriveBits'));
    });
  },
  deriveKey(alg, baseKey, derivedKeyType, extractable, usages) {
    return async(() => {
      const name = algName(derivedKeyType);
      usages = checkUsages(name, usages);
      let bits;
      let algorithm;
      if (name === 'HMAC') {
        const h = hashName(derivedKeyType.hash);
        bits = HASH_LEN[h] * 8;
        algorithm = { name: 'HMAC', hash: { name: h }, length: bits };
      } else if (name === 'AES-KW' || name === 'AES-GCM' || name === 'AES-CBC' || name === 'AES-CTR') {
        bits = Number(derivedKeyType.length);
        if (![128, 192, 256].includes(bits)) throw domErr('OperationError', 'AES key length must be 128, 192 or 256 bits.');
        algorithm = { name, length: bits };
      } else {
        throw domErr('NotSupportedError', `Unrecognized algorithm name '${name}'.`);
      }
      // Compute the bits with the base algorithm, then wrap as a key.
      const bytes = derive(alg, baseKey, bits, 'deriveKey');
      return makeKey('secret', extractable, algorithm, usages, bytes);
    });
  },
  wrapKey(format, key, wrappingKey, alg) {
    return async(() => {
      return bufOf(aesRun(alg, 'wrapKey', wrappingKey, exportable(key)));
    });
  },
  unwrapKey(format, wrappedKey, unwrappingKey, unwrapAlg, unwrappedKeyAlg, extractable, usages) {
    return async(() => {
      const raw = aesRun(unwrapAlg, 'unwrapKey', unwrappingKey, latinOf(toBytes(wrappedKey)));
      return importKey(format, raw, unwrappedKeyAlg, extractable, usages);
    });
  },
});
// `deriveKey` needs synchronously computed bits from the base algorithm.
const derive = (alg, baseKey, bits, usage) => {
  const name = algName(alg);
  if (name !== 'ECDH' && name !== 'PBKDF2' && name !== 'HKDF') throw domErr('NotSupportedError', `Unrecognized algorithm name '${name}'.`);
  const ikm = N.keyOpen(sealed(baseKey), name, usage);
  if (name === 'ECDH') return N.subtleEcdh(ikm, N.keyOpen(sealed(alg.public), name, 'public'), bits / 8);
  const h = hashName(alg.hash);
  if (name === 'PBKDF2') {
    const iter = Number(alg.iterations);
    if (!(iter > 0)) throw domErr('OperationError', 'PBKDF2 requires at least one iteration.');
    return N.subtlePbkdf2(h, ikm, latinOf(toBytes(alg.salt || new ArrayBuffer(0))), iter, bits / 8);
  }
  return N.subtleHkdf(h, ikm, latinOf(alg.salt ? toBytes(alg.salt) : new Uint8Array(0)), latinOf(alg.info ? toBytes(alg.info) : new Uint8Array(0)), bits / 8);
};
I.CryptoKey = CryptoKey;
//# end part
const CSS = {
  get highlights() { I.loadChunk('highlight'); return I.highlights; },
  // Evaluated like the style sheets' `@supports` (what Lumen renders).
  supports(a, b) {
    needArgs(arguments.length, 1, 'supports', 'CSS');
    const two = arguments.length > 1;
    const r = N.cssSupports(two ? `(${String(a)}: ${String(b)})` : String(a));
    if (r !== undefined) return r;
    return two ? String(a).length > 0 : /:/.test(String(a));
  },
  registerProperty(def) { needArgs(arguments.length, 1, 'registerProperty', 'CSS'); I.loadChunk('wc'); I.registerProperty(def); },
  escape(s) {
    s = String(s);
    let out = '';
    for (let i = 0; i < s.length; i++) {
      const c = s.charCodeAt(i);
      const ch = s[i];
      if (c === 0) out += '\uFFFD';
      else if ((c >= 1 && c <= 31) || c === 127 || (i === 0 && c >= 48 && c <= 57) || (i === 1 && c >= 48 && c <= 57 && s.charCodeAt(0) === 45)) out += '\\' + c.toString(16) + ' ';
      else if (i === 0 && ch === '-' && s.length === 1) out += '\\-';
      else if (c >= 128 || ch === '-' || ch === '_' || /[0-9A-Za-z]/.test(ch)) out += ch;
      else out += '\\' + ch;
    }
    return out;
  },
};
// Factories of the Typed OM (`CSS.px(1)`), made with the first of them.
for (const k of 'number percent em ex ch ic rem lh rlh cap rex rch ric rcap vw vh vi vb vmin vmax svw svh svi svb svmin svmax lvw lvh lvi lvb lvmin lvmax dvw dvh dvi dvb dvmin dvmax cqw cqh cqi cqb cqmin cqmax cm mm in pt pc px Q deg grad rad turn s ms Hz kHz dpi dpcm dppx x fr'.split(' ')) {
  Object.defineProperty(CSS, k, { value: { [k](value) { I.loadChunk('typed'); return I.cssUnit(k, arguments); } }[k], writable: true, enumerable: true, configurable: true });
}
// Deep copy for postMessage/structuredClone (plain data, Map/Set/Date/RegExp,
// ArrayBuffer and views; cycles kept).
function structuredCloneLite(v, seen = new Map()) {
  if (v === null || typeof v !== 'object') {
    if (typeof v === 'function' || typeof v === 'symbol') throw domErr('DataCloneError', `${String(v)} could not be cloned.`);
    return v;
  }
  if (seen.has(v)) return seen.get(v);
  let out;
  if (v instanceof Date) out = new Date(v.getTime());
  else if (v instanceof RegExp) out = new RegExp(v.source, v.flags);
  else if (v instanceof ArrayBuffer) out = v.slice(0);
  else if (ArrayBuffer.isView(v)) {
    // Views share one copy of their buffer (DataView has no copy constructor).
    const buf = structuredCloneLite(v.buffer, seen);
    out = new v.constructor(buf, v.byteOffset, v instanceof DataView ? v.byteLength : v.length);
  }
  else if (v instanceof Map) { out = new Map(); seen.set(v, out); for (const [k, x] of v) out.set(structuredCloneLite(k, seen), structuredCloneLite(x, seen)); return out; }
  else if (v instanceof Set) { out = new Set(); seen.set(v, out); for (const x of v) out.add(structuredCloneLite(x, seen)); return out; }
  else if (v instanceof Error) out = new (G[v.name] || Error)(v.message);
  // Blob/File (the `net` chunk brands their internal record): IndexedDB and
  // `structuredClone()` copy the bytes into a fresh platform Blob/File.
  else if (v[KEY] && v[KEY].blob === true) {
    const k = v[KEY];
    I.loadChunk('net');
    out = typeof k.name === 'string' && typeof k.lastModified === 'number'
      ? new I.File([k.bytes.slice()], k.name, { type: k.type, lastModified: k.lastModified })
      : new I.Blob([k.bytes.slice()], { type: k.type });
  }
  else if (ID in v || typeof v.then === 'function' || (I.ocState && I.ocState(v)) || (I.ImageBitmap && v instanceof I.ImageBitmap)) throw domErr('DataCloneError', 'The object could not be cloned.');
  else {
    out = Array.isArray(v) ? [] : {};
    seen.set(v, out);
    for (const k of Object.keys(v)) out[k] = structuredCloneLite(v[k], seen);
    return out;
  }
  seen.set(v, out);
  return out;
}
getters(G, {
  localStorage() { return localStorageObj || (N.storage(0, 5, '', ''), storageArea(false)); },
  sessionStorage() { return sessionStorageObj || (N.storage(1, 5, '', ''), storageArea(true)); },
});
// A `message` event delivered from another realm (frame `postMessage`).
// `window.open`: the browsing context `target` names, or a new tab with a
// WindowProxy unless `noopener`/`noreferrer`.
// `location = …`, a followed link (`anchor`).
I.navigateTo = (url, replace, anchor) => {
  url = String(url);
  if (/^\s*javascript:/i.test(url)) {
    let code = url.replace(/^\s*javascript:/i, '');
    try { code = decodeURIComponent(code); } catch (_) {}
    if (!N.cspUrl(code) || (I.trustedCode && (code = I.trustedCode(code)) === null)) return;
    I.addTimer(() => { N.evalPass(); I.evaluate(code); }, 0, [], false);
    return;
  }
  if (I.navigateHook && !I.navigateHook(url, !!replace)) return;
  if (N.navigate(url, !!replace, !!anchor)) { I.loadChunk('dom'); I.fragmentNavigated(replace); }
};
// `features` as Chromium reads them: whether the window is on its own, without
// a referrer, and for a small window what is said of its place (else `null`).
function windowFeatures(features) {
  const f = { __proto__: null };
  let ui = false;
  for (const [, k, v] of String(features ?? '').toLowerCase().matchAll(/([^\s=,]+)(?:\s*=[\s=]*([^\s=,]*))?/g)) {
    f[k] = !v || v === 'yes' || v === 'true' ? 1 : parseInt(v, 10) || 0;
    if (k !== 'noopener' && k !== 'noreferrer') ui = true;
  }
  const small = f.popup === undefined ? ui && !((f.location || f.toolbar) && f.menubar && f.scrollbars && f.status && f.resizable !== 0) : f.popup;
  return [f.noopener || f.noreferrer, f.noreferrer, small ? [f.left ?? f.screenx, f.top ?? f.screeny, (f.width ?? f.innerwidth) || NaN, (f.height ?? f.innerheight) || NaN].map(Number) : null];
}
// `N.windowPlace`, or a guess.
I.windowPlace = () => {
  const p = N.windowPlace();
  if (p[2]) return p;
  const v = N.viewport(), o = N.frameParent();
  return o ? [0, 0, o.outerWidth, o.outerHeight] : [0, 0, v[0], v[1] + 76];
};
// `moveTo`, `moveBy`, `resizeTo`, `resizeBy`.
I.moveWindow = (how, a, b) => {
  const p = N.windowPlace(), by = how & 1 ? 1 : 0, i = how & 2;
  if (!p[4] || N.frameIsFrame()) return;
  p[i] = p[i] * by + (a | 0); p[i + 1] = p[i + 1] * by + (b | 0);
  N.placeWindow(p[0], p[1], p[2], p[3]);
};
I.winOpen = (url, target, features) => {
  const given = url !== undefined && url !== '';
  const u = given ? N.callerUrl(String(url)) : 'about:blank';
  if (u == null) throw domErr('SyntaxError', `Failed to execute 'open' on 'Window': Unable to open a window with invalid URL '${url}'.`);
  const t = target === undefined ? '_blank' : String(target);
  const [alone, quiet, shape] = windowFeatures(features);
  const name = t === '' || /^_blank$/i.test(t) ? '' : t;
  if (name) {
    const found = N.openTarget(given ? u : null, t);
    if (found === 0) { if (given) navigate(u, false); return alone ? null : G; }
    if (found === -1 || (alone && found !== -2)) return null;
    if (found !== -2) { I.loadChunk('wc'); return found > 0 ? I.windowOf(found) : I.namedWindow(t); }
  }
  if (alone) {
    if (quiet) N.referWith('no-referrer');
    N.openWindow(u, name, shape);
    if (quiet) N.referWith('');
    return null;
  }
  const context = N.openPopup(given && !/^about:blank$/i.test(u) ? u : null, name, shape);
  if (!context) return null;
  I.loadChunk('wc');
  return I.windowOf(context);
};
// Event interface and init of a trusted page event (prelude
// `dispatchTrusted`) other than mouse/key.
I.trustedInit = (kind, type, d, targetId, sp) => {
  if (kind === 'wheel') return [I.WheelEvent, I.wheelInit(d, sp)];
  if (kind === 'snap') return [SnapEvent, { snapTargetBlock: d.block == null ? null : I.wrap(d.block), snapTargetInline: d.inline == null ? null : I.wrap(d.inline) }];
  if (kind === 'drag' && (type === 'dragend' || type === 'drop')) I.dragOp(d.operation);
  if (kind === 'drag') return [I.DragEvent, { clientX: d.x - sp[0], clientY: d.y - sp[1], screenX: d.sx, screenY: d.sy, button: 0, buttons: d.buttons, ctrlKey: d.ctrl, shiftKey: d.shift, altKey: d.alt, metaKey: d.meta, detail: 0, which: 1, relatedTarget: I.wrap(d.related), dataTransfer: I.dragData(type, targetId, d.fileDrag) }];
  if (kind === 'focus') return [I.FocusEvent, { relatedTarget: I.wrap(d.related) }];
  if (kind === 'input') return [I.InputEvent, { data: d.data ?? null, inputType: d.inputType, isComposing: d.composing }];
  if (kind === 'composition') return [CompositionEvent, { data: d.data }];
  if (kind === 'clipboard') return [I.ClipboardEvent, { clipboardData: I.clipboardData(type) }];
  if (kind === 'submit' || type === 'submit') return [I.SubmitEvent, { submitter: I.wrap(d.submitter) }];
  // `<details>` toggled (the page queues it on `open` changes).
  if (type === 'toggle' && targetId >= 0) { I.loadChunk('dom'); return [I.ToggleEvent, I.toggleInit(targetId)]; }
  if (type === 'popstate') return [I.PopStateEvent, { state: d.traversal ? I.historyState() : null }];
  if (type === 'hashchange') return [I.HashChangeEvent, { oldURL: d.oldURL, newURL: d.newURL }];
  if (type === 'pageshow' || type === 'pagehide') return [I.PageTransitionEvent, {}];
  if (type === 'beforeunload') return [I.BeforeUnloadEvent, { [KEY]: 1 }];
  return [I.Event, {}];
};
// `window.opener`: `null` disowns it, anything else hides it.
I.openerGet = () => { const id = N.contextLink(N.context(), 2); return id < 0 ? null : (I.loadChunk('wc'), I.windowOf(id)); };
I.openerSet = v => { if (v === null) N.disownOpener(); else Object.defineProperty(G, 'opener', { value: v, writable: true, enumerable: true, configurable: true }); };
I.winDeliverMessage = (wire, origin, from) => {
  let data = null, ports = [];
  if (wire !== '') {
    I.loadChunk('worker');
    try { ({ data, ports } = I.unpackMessage(wire)); } catch (_) {}
  }
  I.loadChunk('wc');
  const source = I.windowOf(from);
  const ev = new MessageEvent('message', { [I.KEY]: 1, data, ports, origin: origin || '', source });
  // Delivered by the browser: trusted, as in Chrome (Turnstile drops
  // untrusted messages from its widget frame).
  I.evs(ev).trusted = true;
  setTimeout(() => dispatch(G, ev), 0);
};
defineProps(G, {
  // (`length` 1 as in Chrome; Turnstile calls it without arguments and
  // expects the TypeError.)
  postMessage(data, ...[targetOrigin, transfer]) {
    if (!arguments.length) throw new TypeError("Failed to execute 'postMessage' on 'Window': 1 argument required, but only 0 present.");
    let origin = targetOrigin;
    let transferList = transfer;
    if (targetOrigin && typeof targetOrigin === 'object') {
      origin = targetOrigin.targetOrigin === undefined ? '*' : String(targetOrigin.targetOrigin);
      transferList = targetOrigin.transfer === undefined ? transfer : targetOrigin.transfer;
    }
    if (transferList && typeof transferList === 'object' && typeof transferList[Symbol.iterator] !== 'function' && !Array.isArray(transferList) && 'transfer' in transferList) {
      transferList = transferList.transfer;
    }
    const own = N.origin();
    // `targetOrigin` filters (HTML §9.4.3): '*' or '/' always match, a URL
    // must have this window's origin; the event's origin is the sender's.
    let wanted = true;
    if (origin !== undefined && origin !== null) {
      const t = String(origin);
      if (t !== '*' && t !== '/') {
        let to;
        try { to = new URL(t).origin; } catch (_) { throw domErr('SyntaxError', `Failed to execute 'postMessage' on 'Window': Invalid target origin '${t}' in a call to 'postMessage'.`); }
        wanted = to === own;
      }
    }
    let payload = data;
    let ports = [];
    if ((transferList !== undefined && transferList !== null) || (data !== null && /^[ofs]/.test(typeof data) && typeof data !== 'string')) {
      I.loadChunk('worker');
      const got = I.cloneMessage(data, transferList, "'postMessage' on 'Window'", wanted);
      if (got) ({ data: payload, ports } = got);
    }
    if (!wanted) return;
    // Called from another realm of this runtime (`iframe.contentWindow.
    // postMessage` from the parent): the source is that realm's window.
    const source = N.entryWindow() || G;
    const ev = new MessageEvent('message', { [I.KEY]: 1, data: payload, ports, origin: own, source });
    I.evs(ev).trusted = true;
    setTimeout(() => dispatch(G, ev), 0);
  },
  matchMedia(q) {
    needArgs(arguments.length, 1, 'matchMedia', 'Window');
    const mql = Object.create(MediaQueryList.prototype);
    mql[KEY] = { q: String(q), last: N.matchMedia(String(q)) };
    return mql;
  },
  // The `range` chunk owns the Selection.
  getSelection() { I.loadChunk('range'); return I.selection; },
  structuredClone(v, options = undefined) { needArgs(arguments.length, 1, 'structuredClone', 'Window'); I.loadChunk('worker'); return I.structuredClone(v, options, "'structuredClone' on 'Window'"); },
});
// Console formatting never runs page code (Chrome with devtools closed
// does not look at console arguments at all): accessors are not called,
// `toString`/`valueOf` and proxy traps are not involved, nodes and errors
// are read through the platform's internals. Anti-debugging checks log
// objects with getters (`id`, `stack`, `toString`) and treat a call as
// "devtools open" (Cloudflare Turnstile then fails).
const gopd = Object.getOwnPropertyDescriptor, gpo = Object.getPrototypeOf;
const errorStack = gopd(new Error(), 'stack').get;
const isProxyFree = v => { try { return !N.isProxy(v); } catch (_) { return false; } };
// The value of property `k` found on `o` or its prototypes if it is a data
// property (the platform's own `stack` getter is called too); else undefined.
function peek(o, k) {
  for (let p = o, n = 0; p !== null && typeof p === 'object' || typeof p === 'function'; n++) {
    if (n > 64 || !isProxyFree(p)) return undefined;
    const d = gopd(p, k);
    if (d) return 'value' in d ? d.value : (d.get === errorStack ? Reflect.apply(errorStack, o, []) : undefined);
    p = gpo(p);
  }
  return undefined;
}
function inspect(v, depth, top) {
  const seen = new Set();
  const go = (v, d, top) => {
    if (v === null) return 'null';
    switch (typeof v) {
      case 'undefined': return 'undefined';
      case 'string': return top ? v : JSON.stringify(v);
      case 'number': return Object.is(v, -0) ? '-0' : String(v);
      case 'bigint': return v + 'n';
      case 'boolean': return String(v);
      case 'symbol': return Symbol.prototype.toString.call(v);
    }
    if (!isProxyFree(v)) return typeof v === 'function' ? 'ƒ anonymous()' : 'Proxy {}';
    if (typeof v === 'function') { const n = peek(v, 'name'); return `ƒ ${typeof n === 'string' && n ? n : 'anonymous'}()`; }
    const id = peek(v, ID);
    if (typeof id === 'number' && N.wrap(id)) {
      const [kind, , name] = N.wrap(id);
      if (kind === 1) {
        const lower = String(name).toLowerCase();
        let s = '<' + lower;
        const idAttr = N.getAttr(id, 'id'), c = N.getAttr(id, 'class');
        if (idAttr) s += ` id="${idAttr}"`;
        if (c) s += ` class="${c}"`;
        return s + '>';
      }
      if (kind === 3) return '#text ' + JSON.stringify(N.data(id));
      return String(name);
    }
    if (v === G) return 'Window';
    if (Error.prototype.isPrototypeOf(v)) {
      const st = peek(v, 'stack');
      if (typeof st === 'string' && st) return st.trimEnd();
      const n = peek(v, 'name'), m = peek(v, 'message');
      return `${typeof n === 'string' ? n : 'Error'}: ${typeof m === 'string' ? m : ''}`;
    }
    if (seen.has(v)) return '[Circular]';
    if (d > depth) return Array.isArray(v) ? '[Array]' : '[Object]';
    seen.add(v);
    try {
      if (v instanceof Date) { const t = Date.prototype.getTime.call(v); return isNaN(t) ? 'Invalid Date' : Date.prototype.toISOString.call(v); }
      if (v instanceof RegExp) return `/${peek(v, 'source')}/${typeof peek(v, 'flags') === 'string' ? peek(v, 'flags') : ''}`;
      if (v instanceof Promise) return 'Promise {…}';
      const prop = k => {
        const dsc = gopd(v, k);
        if (!dsc) return 'undefined';
        if ('value' in dsc) return go(dsc.value, d + 1);
        return dsc.set ? (dsc.get ? '[Getter/Setter]' : '[Setter]') : '[Getter]';
      };
      if (Array.isArray(v)) {
        const len = peek(v, 'length') >>> 0;
        const items = [];
        for (let i = 0; i < Math.min(len, 100); i++) items.push(prop(String(i)));
        if (len > 100) items.push(`… ${len - 100} more items`);
        return '[' + items.join(', ') + ']';
      }
      if (v instanceof Map) {
        const size = Reflect.apply(gopd(Map.prototype, 'size').get, v, []);
        const items = [];
        for (const [k, x] of Reflect.apply(Map.prototype.entries, v, [])) { if (items.length >= 100) break; items.push(`${go(k, d + 1)} => ${go(x, d + 1)}`); }
        return `Map(${size}) {` + items.join(', ') + '}';
      }
      if (v instanceof Set) {
        const size = Reflect.apply(gopd(Set.prototype, 'size').get, v, []);
        const items = [];
        for (const x of Reflect.apply(Set.prototype.values, v, [])) { if (items.length >= 100) break; items.push(go(x, d + 1)); }
        return `Set(${size}) {` + items.join(', ') + '}';
      }
      const keys = Reflect.ownKeys(v).filter(k => typeof k === 'string' && (gopd(v, k) || {}).enumerable);
      const ctor = peek(v, 'constructor');
      const cname = typeof ctor === 'function' ? peek(ctor, 'name') : '';
      const name = typeof ctor === 'function' && ctor !== Object && typeof cname === 'string' && cname ? cname + ' ' : '';
      const items = keys.slice(0, 100).map(k => `${/^[A-Za-z_$][\w$]*$/.test(k) ? k : JSON.stringify(k)}: ${prop(k)}`);
      if (keys.length > 100) items.push('…');
      return name + '{' + items.join(', ') + '}';
    } catch (e) {
      return '[object]';
    } finally {
      seen.delete(v);
    }
  };
  return go(v, 0, top);
}
// Numbers for `%d`/`%f` without converting objects (no `valueOf` calls).
const fmtNumber = (a, int) => typeof a === 'number' || typeof a === 'string' || typeof a === 'bigint'
  ? String(int ? parseInt(a, 10) : parseFloat(a)) : 'NaN';
function formatArgs(args) {
  let out = '';
  let i = 0;
  if (typeof args[0] === 'string' && args[0].includes('%')) {
    const f = args[0];
    i = 1;
    out = f.replace(/%[sdifoOjc%]/g, m => {
      if (m === '%%') return '%';
      if (i >= args.length) return m;
      const a = args[i++];
      switch (m) {
        case '%s': return typeof a === 'string' ? a : inspect(a, 1, true);
        case '%d': case '%i': return fmtNumber(a, true);
        case '%f': return fmtNumber(a, false);
        case '%c': return '';
        default: return inspect(a, 2, false);
      }
    });
  } else if (args.length) {
    out = inspect(args[0], 2, true);
    i = 1;
  }
  for (; i < args.length; i++) out += ' ' + inspect(args[i], 2, true);
  return out;
}
class Location {
  constructor() { illegal(); }
}
const location = N.markLink(Object.create(Location.prototype));
let ancestorOrigins = null;
Object.defineProperty(location, 'valueOf', { value: Object.prototype.valueOf });
Object.defineProperty(location, 'ancestorOrigins', { get() { return ancestorOrigins ??= I.stringList(N.ancestorOrigins()); }, enumerable: true });
for (const part of ['href', 'origin', 'protocol', 'host', 'hostname', 'port', 'pathname', 'search', 'hash']) {
  Object.defineProperty(location, part, {
    get() { const u = N.urlParse(N.docUrl(), null); return u ? u[URLI[part]] : ''; },
    set: part === 'origin' ? undefined : function (v) {
      if (part === 'href') { navigate(N.resolve(String(v)) ?? String(v), false); return; }
      let h = N.urlSet(N.docUrl(), part, String(v));
      // (No fragment would be a reload; an empty one stays in the document.)
      if (part === 'hash' && h && !h.includes('#')) { if (!N.urlParse(N.docUrl(), null)[10]) return; h += '#'; }
      // (Setting the current hash does nothing, not even scroll.)
      if (h && (part !== 'hash' || h !== N.docUrl())) navigate(h, false);
    },
    enumerable: true,
  });
}
defineProps(location, {
  assign(url) { navigate(N.resolve(String(url)) ?? String(url), false); },
  reload() { if (!I.reloadHook || I.reloadHook()) N.historyGo(0); },
  replace(url) { navigate(N.resolve(String(url)) ?? String(url), true); },
  toString() { return N.docUrl(); },
});
Object.defineProperty(location, Symbol.toPrimitive, { value: undefined });
let stateCache = { json: undefined, value: null };
function historyState() {
  const json = N.historyState();
  if (json !== stateCache.json) stateCache = { json, value: json == null ? null : JSON.parse(json) };
  return stateCache.value;
}
class History {
  constructor() { illegal(); }
}
const history = Object.create(History.prototype);
getters(history, {
  length() { return N.historyLength(); },
  state() { return historyState(); },
  scrollRestoration: [function () { return N.historyManual(null) ? 'manual' : 'auto'; }, function (v) { if (v === 'auto' || v === 'manual') N.historyManual(v === 'manual'); }],
});
const serializeState = (state, on) => {
  if (state === undefined || state === null) return null;
  let json;
  const check = (_, v) => { if (typeof v === 'function' || typeof v === 'symbol') throw domErr('DataCloneError', `${on}${String(v)} could not be cloned.`); return v; };
  try { json = JSON.stringify(state, check); } catch (e) { throw e instanceof DOMException ? e : domErr('DataCloneError', `${on}The state object could not be cloned: ${e.message}`); }
  return json === undefined ? null : json;
};
I.serializeState = serializeState;
const writeState = (state, url, replace) => {
  const json = serializeState(state, `Failed to execute '${replace ? 'replace' : 'push'}State' on 'History': `);
  url = url == null ? null : String(url);
  if (I.navigateHook) { const to = url === null ? N.docUrl() : N.resolve(url); if (to !== null && !I.navigateHook(to, replace, json)) return; }
  N.pushState(json, url, replace);
  stateCache = { json: undefined, value: null };
  if (I.navigated) I.navigated(replace ? 'replace' : 'push');
};
const traverse = delta => { if (!I.traverseHook || !I.traverseHook(delta)) N.historyGo(delta); };
defineProps(history, {
  pushState(state, title, url) { needArgs(arguments.length, 2, 'pushState', 'History'); writeState(state, url, false); },
  replaceState(state, title, url) { needArgs(arguments.length, 2, 'replaceState', 'History'); writeState(state, url, true); },
  back() { traverse(-1); },
  forward() { traverse(1); },
  go(delta) { traverse(delta | 0); },
});
getters(G, {
  location: [function () { return location; }, function (v) { location.href = v; }],
  history() { return history; },
});
Object.defineProperty(G, 'location', { configurable: false });
for (const [C, tag] of [[Storage, 'Storage'], [MediaQueryList, 'MediaQueryList'], [Location, 'Location'], [History, 'History'], [DataTransfer, 'DataTransfer']]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: tag, configurable: true });
// console, navigator and performance (the prelude exposes lazy proxies;
// building them here keeps an empty context free of their code).
const consoleState = { counts: new Map(), timers: new Map(), group: 0 };
function consoleArgs(args) {
  const pad = '  '.repeat(consoleState.group);
  const plain = !(typeof args[0] === 'string' && args[0].includes('%')) && args.every(a => a === null || (typeof a !== 'object' && typeof a !== 'function' && typeof a !== 'symbol'));
  if (plain) return pad + args.map(a => (Object.is(a, -0) ? '-0' : typeof a === 'bigint' ? a + 'n' : String(a))).join(' ');
  return pad + I.formatArgs(args);
}
const SAY_LEVEL = { debug: 0, log: 1, info: 2, warn: 3, error: 4 };
const say = (level, args) => N.console(level, consoleArgs(args));
const consoleObj = {
  log(...a) { say(1, a); },
  info(...a) { say(2, a); },
  warn(...a) { say(3, a); },
  error(...a) { say(4, a); },
  debug(...a) { say(0, a); },
  trace(...a) { say(1, a.concat(['\n' + String(new Error().stack || '').split('\n').slice(1).join('\n')])); },
  dir(v) { say(1, [v]); },
  dirxml(...a) { say(1, a); },
  table(v) { say(1, [v]); },
  assert(cond, ...a) { if (!cond) say(4, ['Assertion failed:', ...a]); },
  count(label = 'default') { const n = (consoleState.counts.get(label) || 0) + 1; consoleState.counts.set(label, n); say(1, [`${label}: ${n}`]); },
  countReset(label = 'default') { consoleState.counts.delete(label); },
  time(label = 'default') { consoleState.timers.set(label, N.now()); },
  timeLog(label = 'default', ...a) { const t = consoleState.timers.get(label); if (t !== undefined) say(1, [`${label}: ${(N.now() - t).toFixed(3)} ms`, ...a]); },
  timeEnd(label = 'default') { const t = consoleState.timers.get(label); if (t !== undefined) { consoleState.timers.delete(label); say(1, [`${label}: ${(N.now() - t).toFixed(3)} ms`]); } },
  group(...a) { if (a.length) say(1, a); consoleState.group++; },
  groupCollapsed(...a) { if (a.length) say(1, a); consoleState.group++; },
  groupEnd() { if (consoleState.group) consoleState.group--; },
  clear() {},
  profile() {},
  profileEnd() {},
  timeStamp() {},
};
const UA = N.userAgent();
// The traps of `Object.getPrototypeOf(Window.prototype)`.
{
  const { get, has } = Reflect;
  const named = k => typeof k === 'string' && k !== '' ? I.windowNamed(k) : undefined;
  const no = () => false;
  I.windowProperties = {
    __proto__: null,
    get(t, k, r) { return (has(t, k) ? undefined : named(k)) ?? get(t, k, r); },
    has(t, k) { return has(t, k) || named(k) !== undefined; },
    getOwnPropertyDescriptor(t, k) {
      const value = has(t, k) ? undefined : named(k);
      return value === undefined ? gopd(t, k) : { value, writable: true, enumerable: false, configurable: true };
    },
    defineProperty: no, deleteProperty: no, preventExtensions: no,
    setPrototypeOf(t, v) { return v === EventTarget.prototype; },
  };
}
const PRIVACY = N.privacy();
const LANG = N.language ? N.language() : 'en-US';
// Pages served the Chrome-shaped UA (net.rs site interventions) get the rest
// of Chrome's shape too: `vendor`, `userAgentData`, `window.chrome`.
const CHROME_MAJOR = (/ Chrome\/(\d+)/.exec(UA) || [])[1];
// `navigator.plugins`/`mimeTypes`: the lists HTML fixes for browsers that
// show PDFs themselves, empty when the user has them downloaded.
const PDF_VIEWER = (PRIVACY & 4) !== 0;
class PluginArray { constructor() { illegal(); } }
class MimeTypeArray { constructor() { illegal(); } }
class Plugin { constructor() { illegal(); } }
class MimeType { constructor() { illegal(); } }
for (const C of [PluginArray, MimeTypeArray, Plugin]) {
  defineProps(C.prototype, {
    item(index) { needArgs(arguments.length, 1, 'item', C.name); return this[KEY].list[index >>> 0] ?? null; },
    namedItem(name) { needArgs(arguments.length, 1, 'namedItem', C.name); name = String(name); return this[KEY].list.find(e => (e[KEY].type ?? e[KEY].name) === name) ?? null; },
  });
  if (C === PluginArray) defineProps(C.prototype, { refresh() {} });
  Object.defineProperty(C.prototype, 'length', { get() { return this[KEY].list.length; }, enumerable: true, configurable: true });
  Object.defineProperty(C.prototype, Symbol.iterator, { value: Array.prototype[Symbol.iterator], writable: true, configurable: true });
}
getters(Plugin.prototype, { name() { return this[KEY].name; }, filename() { return 'internal-pdf-viewer'; }, description() { return 'Portable Document Format'; } });
getters(MimeType.prototype, { type() { return this[KEY].type; }, suffixes() { return 'pdf'; }, description() { return 'Portable Document Format'; }, enabledPlugin() { return pluginArray[0]; } });
for (const [C, tag] of [[PluginArray, 'PluginArray'], [MimeTypeArray, 'MimeTypeArray'], [Plugin, 'Plugin'], [MimeType, 'MimeType']]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: tag, configurable: true });
// (Indexed members are enumerable, named ones are not.)
const pluginList = (C, list, state) => {
  const o = Object.create(C.prototype);
  o[KEY] = { ...state, list };
  list.forEach((e, i) => Object.defineProperty(o, i, { value: e, enumerable: true, configurable: true }));
  for (const e of list) Object.defineProperty(o, e[KEY].type ?? e[KEY].name, { value: e, configurable: true });
  return o;
};
const pdfTypes = !PDF_VIEWER ? [] : ['application/pdf', 'text/pdf'].map(type => { const m = Object.create(MimeType.prototype); m[KEY] = { type }; return m; });
const mimeTypeArray = pluginList(MimeTypeArray, pdfTypes);
const pluginArray = pluginList(PluginArray, !PDF_VIEWER ? [] : ['PDF Viewer', 'Chrome PDF Viewer', 'Chromium PDF Viewer', 'Microsoft Edge PDF Viewer', 'WebKit built-in PDF'].map(name => pluginList(Plugin, pdfTypes, { name })));
//# part uadata
class NavigatorUAData { constructor() { illegal(); } }
let uaData = null;
if (CHROME_MAJOR) {
  // Chrome's brand list (`GenerateBrandVersionList`, seeded by the major
  // version), the same one `Sec-CH-UA` sends (`CHROME_UA_BRANDS`).
  const seed = +CHROME_MAJOR, order = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]][seed % 6], chars = ' (:-./);=?_';
  const greaseBrand = 'Not' + chars[seed % 11] + 'A' + chars[(seed + 1) % 11] + 'Brand', list = [];
  list[order[0]] = [greaseBrand, ['8', '99', '24'][seed % 3]];
  list[order[1]] = ['Chromium', CHROME_MAJOR];
  list[order[2]] = ['Google Chrome', CHROME_MAJOR];
  const brands = Object.freeze(list.map(([brand, version]) => Object.freeze({ brand, version })));
  getters(NavigatorUAData.prototype, { brands() { return brands; }, mobile() { return false; }, platform() { return 'Windows'; } });
  defineProps(NavigatorUAData.prototype, {
    getHighEntropyValues(hints) {
      const full = CHROME_MAJOR + '.0.0.0';
      const all = { architecture: 'x86', bitness: '64', formFactors: ['Desktop'], fullVersionList: brands.map(b => ({ brand: b.brand, version: b.brand === greaseBrand ? b.version + '.0.0.0' : full })), model: '', platformVersion: '15.0.0', uaFullVersion: full, wow64: false };
      const out = { brands: [...brands], mobile: false, platform: 'Windows' };
      for (const h of Array.from(hints || [], String)) if (h in all) out[h] = all[h];
      return Promise.resolve(out);
    },
    toJSON() { return { brands: [...brands], mobile: false, platform: 'Windows' }; },
  });
  Object.defineProperty(NavigatorUAData.prototype, Symbol.toStringTag, { value: 'NavigatorUAData', configurable: true });
  uaData = Object.create(NavigatorUAData.prototype);
  //# end part
  // `window.chrome` of a page (no extension APIs): Chrome's three members.
  const t0 = Date.now() / 1000;
  I.chromeObj = {
    loadTimes() { return { requestTime: t0, startLoadTime: t0, commitLoadTime: t0, finishDocumentLoadTime: t0, finishLoadTime: t0, firstPaintTime: t0, firstPaintAfterLoadTime: 0, navigationType: 'Other', wasFetchedViaSpdy: true, wasNpnNegotiated: true, npnNegotiatedProtocol: 'h2', wasAlternateProtocolAvailable: false, connectionInfo: 'h2' }; },
    csi() { return { startE: Math.round(t0 * 1000), onloadT: Math.round(t0 * 1000), pageT: N.now(), tran: 15 }; },
    app: {
      isInstalled: false,
      InstallState: { DISABLED: 'disabled', INSTALLED: 'installed', NOT_INSTALLED: 'not_installed' },
      RunningState: { CANNOT_RUN: 'cannot_run', READY_TO_RUN: 'ready_to_run', RUNNING: 'running' },
      getDetails() { return null; },
      getIsInstalled() { return false; },
      installState(cb) { if (typeof cb === 'function') setTimeout(() => cb('not_installed'), 0); },
      runningState() { return 'cannot_run'; },
    },
  };
}
const navigatorMembers = {
  userAgent: UA,
  appVersion: UA.slice(8),
  appName: 'Netscape',
  appCodeName: 'Mozilla',
  product: 'Gecko',
  productSub: '20030107',
  vendor: CHROME_MAJOR ? 'Google Inc.' : '',
  vendorSub: '',
  platform: 'Win32',
  language: LANG,
  languages: Object.freeze([LANG, LANG.split('-')[0]]),
  onLine: true,
  cookieEnabled: true,
  doNotTrack: PRIVACY & 1 ? '1' : null,
  globalPrivacyControl: (PRIVACY & 2) !== 0,
  hardwareConcurrency: N.cpus(),
  maxTouchPoints: 0,
  pdfViewerEnabled: PDF_VIEWER,
  plugins: pluginArray,
  mimeTypes: mimeTypeArray,
  webdriver: false,
  javaEnabled() { return false; },
  getGamepads() { return []; },
  sendBeacon(url, data) { needArgs(arguments.length, 1, 'sendBeacon', 'Navigator'); I.loadChunk('net'); return I.beacon(url, data); },
  vibrate() { return false; },
  registerProtocolHandler() {},
  get clipboard() { return I.clipboard; },
  get serviceWorker() { N.storage(0, 8, '', ''); I.loadChunk('sw'); return I.serviceWorker; },
  get permissions() { return permChunk().permissions; },
  get deviceMemory() { return N.deviceMemory(); },
  get connection() { return deviceApis().connection; },
  get mediaSession() { return deviceApis().mediaSession; },
  get locks() { return deviceApis().locks; },
  get userActivation() { return deviceApis().userActivation; },
  get geolocation() { return permChunk().geolocation; },
  get credentials() { return deviceApis().credentials; },
  get mediaCapabilities() { return deviceApis().mediaCapabilities; },
  get wakeLock() { return deviceApis().wakeLock; },
  get scheduling() { return deviceApis().scheduling; },
  getUserMedia(c, ok, err) { return legacyMedia(arguments.length, 'getUserMedia', c, ok, err); },
  webkitGetUserMedia(c, ok, err) { return legacyMedia(arguments.length, 'webkitGetUserMedia', c, ok, err); },
  getBattery() { return Promise.resolve(deviceApis().battery); },
  canShare() { return false; },
  share() { return Promise.reject(domErr('NotAllowedError', 'Must be handling a user gesture to perform a share request.')); },
  get mediaDevices() { return permChunk().mediaDevices(); },
  get storage() { return storageManager; },
  get webkitTemporaryStorage() { return temporaryQuota; },
  get webkitPersistentStorage() { return persistentQuota; },
};
if (uaData) navigatorMembers.userAgentData = uaData;
if (G.isSecureContext) navigatorMembers.requestMediaKeySystemAccess = async function requestMediaKeySystemAccess(keySystem, supportedConfigurations) { I.loadChunk('eme'); return I.eme.request(arguments); };
//# part storage
class StorageManager { constructor() { illegal(); } }
defineProps(StorageManager.prototype, {
  estimate() {
    const u = N.storageUsage(), usageDetails = {};
    if (u[0]) usageDetails.indexedDB = u[0];
    if (u[1]) usageDetails.caches = u[1];
    return Promise.resolve({ quota: 2147483648, usage: u[0] + u[1], usageDetails });
  },
  persist() { return Promise.resolve(permChunk().persist()); },
  persisted() { return Promise.resolve(permChunk().persisted()); },
  getDirectory() { return Promise.reject(domErr('SecurityError', 'Storage directory access is denied.')); },
});
Object.defineProperty(StorageManager.prototype, Symbol.toStringTag, { value: 'StorageManager', configurable: true });
const storageManager = Object.create(StorageManager.prototype);
//# end part
// Chrome's deprecated `DeprecatedStorageQuota` objects (scripts probe
// `queryUsageAndQuota`; a normal profile reports the `estimate()` quota).
const storageQuota = quota => {
  const o = {
    queryUsageAndQuota(ok, err) { I.later(() => { if (typeof ok === 'function') ok(0, quota); }, 0); },
    requestQuota(size, ok, err) { I.later(() => { if (typeof ok === 'function') ok(Math.min(Number(size) || 0, quota)); }, 0); },
  };
  Object.defineProperty(o, Symbol.toStringTag, { value: 'DeprecatedStorageQuota', configurable: true });
  return o;
};
const temporaryQuota = storageQuota(2147483648);
const persistentQuota = storageQuota(0);
// --- Interface objects of the window singletons --------------------------
class Navigator { constructor() { illegal(); } }
class Screen extends EventTarget { constructor() { illegal(); } }
getters(Screen.prototype, { onchange: [function () { return getHandler(this, 'change'); }, function (f) { setHandler(this, 'change', f); }] });
// `change` when the display is another one (looked for when the window is
// resized, which follows).
const display = () => [...N.screen(), N.screens()].join();
let shownOn = display();
I.checkScreen = () => {
  const now = display();
  if (now === shownOn) return;
  shownOn = now;
  const ev = new Event('change');
  I.evs(ev).trusted = true;
  dispatch(screen, ev);
};
class Crypto { constructor() { illegal(); } }
class Performance extends EventTarget { constructor() { illegal(); } }
for (const [C, tag] of [[Navigator, 'Navigator'], [Screen, 'Screen'], [Crypto, 'Crypto'], [Performance, 'Performance']]) {
  Object.defineProperty(C.prototype, Symbol.toStringTag, { value: tag, configurable: true });
}
// WebIDL layout: the members are accessors/methods of Navigator.prototype
// and the instance owns nothing (`Object.getOwnPropertyNames(navigator)` is
// empty in Chrome; own properties are a well-known automation tell); the
// getters throw "Illegal invocation" off a navigator.
const navigatorObj = Object.create(Navigator.prototype);
const navigatorProxy = I.navigatorProxy;
for (const k of Reflect.ownKeys(navigatorMembers)) {
  const d = Object.getOwnPropertyDescriptor(navigatorMembers, k);
  let desc;
  if (d.get) desc = { get: d.get, enumerable: true, configurable: true };
  else if (typeof d.value === 'function') desc = { value: d.value, writable: true, enumerable: true, configurable: true };
  else {
    const v = d.value;
    const get = Object.getOwnPropertyDescriptor({ get [k]() { if (this !== navigatorObj && this !== navigatorProxy) throw new TypeError('Illegal invocation'); return v; } }, k).get;
    desc = { get, enumerable: true, configurable: true };
  }
  Object.defineProperty(Navigator.prototype, k, desc);
}
I.fixLengths(Navigator.prototype, 'sendBeacon:1 vibrate:1 registerProtocolHandler:2');
// --- User timing (`performance.mark/measure`) ------------------------------
//# part performance
const PE = Symbol('perf-entry');
// (One document, one navigation: soft navigations are not told apart.)
const navigationId = 1 + Math.floor(Math.random() * 9999);
const baseJson = e => ({ name: e.name, entryType: e.entryType, startTime: e.startTime, duration: e.duration, navigationId: e.navigationId });
class PerformanceEntry {
  constructor(token, name, type, start, duration, detail) {
    if (token !== PE) illegal();
    this[KEY] = { name: String(name), type, start, duration, detail };
  }
  get name() { return this[KEY].name; }
  get entryType() { return this[KEY].type; }
  get startTime() { return this[KEY].start; }
  get duration() { return this[KEY].duration; }
  get navigationId() { return this[KEY] && navigationId; }
  toJSON() { return baseJson(this); }
}
I.perfBase = { PE, PerformanceEntry };
const cloneDetail = d => d === undefined || d === null ? null : G.structuredClone(d);
class PerformanceMark extends PerformanceEntry {
  constructor(name, opts) {
    if (arguments.length < 1) throw new TypeError("Failed to construct 'PerformanceMark': 1 argument required, but only 0 present.");
    const o = opts == null ? {} : opts;
    const start = o.startTime === undefined ? N.now() : Number(o.startTime);
    if (!(start >= 0)) throw new TypeError("Failed to construct 'PerformanceMark': 'startTime' cannot be negative.");
    super(PE, name, 'mark', start, 0, cloneDetail(o.detail));
  }
  get detail() { return this[KEY].detail; }
}
class PerformanceMeasure extends PerformanceEntry {
  constructor() { illegal(); }
  get detail() { return this[KEY].detail; }
}
const TIMING_ATTRIBUTES = ['connectStart', 'connectEnd', 'domainLookupStart', 'domainLookupEnd', 'fetchStart',
  'redirectStart', 'redirectEnd', 'requestStart', 'responseStart', 'responseEnd', 'secureConnectionStart',
  'transferSize', 'encodedBodySize', 'decodedBodySize', 'workerStart'];
const RESPONSE_ATTRIBUTES = ['responseStatus', 'contentType', 'deliveryType', 'renderBlockingStatus', 'finalResponseHeadersStart', 'firstInterimResponseStart', 'contentEncoding'];
const NAVIGATION_ATTRIBUTES = ['unloadEventStart', 'unloadEventEnd', 'domInteractive', 'domContentLoadedEventStart', 'domContentLoadedEventEnd',
  'domComplete', 'loadEventStart', 'loadEventEnd', 'activationStart', 'criticalCHRestart', 'notRestoredReasons'];
// Navigation/resource timing attributes: IDL accessors over the entry's row.
const timingGetters = (C, extra, fields) => {
  for (const k of fields) Object.defineProperty(C.prototype, k, { get() { return this[KEY][k]; }, enumerable: true, configurable: true });
  for (const k of extra) Object.defineProperty(C.prototype, k, { get() { return this[KEY][k]; }, enumerable: true, configurable: true });
};
// The steps of one request (`vitals::fetch_row`). Name lookup and
// connecting are not told apart from waiting.
const fetchFields = (fetch, sent, response) => ({
  nextHopProtocol: fetch ? fetch[0] : '', workerStart: 0, redirectStart: 0, redirectEnd: 0,
  domainLookupStart: sent, domainLookupEnd: sent, connectStart: sent, connectEnd: sent, secureConnectionStart: 0,
  requestStart: sent, responseStart: response, finalResponseHeadersStart: response, firstInterimResponseStart: 0,
  responseStatus: fetch ? fetch[3] : 0, contentType: fetch ? fetch[4] : '', serverTiming: serverTiming(fetch && fetch[5]),
  deliveryType: '', renderBlockingStatus: 'non-blocking', contentEncoding: '',
});
class PerformanceResourceTiming extends PerformanceEntry {
  constructor(token, row) {
    if (token !== PE) illegal();
    const [id, url, initiator, start, duration, transfer, encoded, decoded, fetch, allowed, status, type] = row;
    super(PE, url, 'resource', start, duration, null);
    // (Another origin's resource shows only when it started and ended.)
    const sent = allowed ? fetch ? fetch[1] : start : 0;
    Object.assign(this[KEY], fetchFields(fetch, sent, allowed ? fetch ? fetch[2] : start + duration : 0), {
      id, initiatorType: initiator, fetchStart: start, responseEnd: start + duration,
      transferSize: transfer, encodedBodySize: encoded, decodedBodySize: decoded, responseStatus: status, contentType: type,
    });
    // (The redirects took until the last request.)
    if (fetch && fetch[6]) Object.assign(this[KEY], { redirectStart: start, redirectEnd: sent, fetchStart: sent });
  }
  toJSON() {
    const o = baseJson(this);
    for (const k of [...TIMING_ATTRIBUTES, ...RESPONSE_ATTRIBUTES]) o[k] = this[k];
    Object.assign(o, { initiatorType: this.initiatorType, nextHopProtocol: this.nextHopProtocol, serverTiming: this.serverTiming });
    return o;
  }
}
class PerformanceNavigationTiming extends PerformanceResourceTiming {
  constructor() { illegal(); }
  toJSON() {
    const o = baseJson(this);
    for (const k of [...TIMING_ATTRIBUTES, ...RESPONSE_ATTRIBUTES, ...NAVIGATION_ATTRIBUTES]) o[k] = this[k];
    Object.assign(o, { initiatorType: this.initiatorType, nextHopProtocol: this.nextHopProtocol, serverTiming: this.serverTiming, redirectCount: this.redirectCount, type: this.type });
    return o;
  }
}
class PerformancePaintTiming extends PerformanceEntry {
  constructor(token, name, start) {
    if (token !== PE) illegal();
    super(PE, name, 'paint', start, 0, null);
  }
  get paintTime() { return this[KEY].start; }
  get presentationTime() { return this[KEY].start; }
  toJSON() { return Object.assign(baseJson(this), { paintTime: this.paintTime, presentationTime: this.presentationTime }); }
}
class PerformanceServerTiming {
  constructor() { illegal(); }
  toJSON() { return { name: this.name, duration: this.duration, description: this.description }; }
}
getters(PerformanceServerTiming.prototype, { name() { return this[KEY][0]; }, duration() { return this[KEY][1]; }, description() { return this[KEY][2]; } });
Object.defineProperty(PerformanceServerTiming.prototype, Symbol.toStringTag, { value: 'PerformanceServerTiming', configurable: true });
// `Server-Timing: a;dur=5;desc="x y", b`.
const serverTiming = header => Object.freeze((header ? header.match(/(?:[^,"]|"(?:[^"\\]|\\.)*")+/g) || [] : []).map(part => {
  const [name, ...params] = part.match(/(?:[^;"]|"(?:[^"\\]|\\.)*")+/g) || [''];
  const t = [name.trim(), 0, ''], seen = new Set();
  for (const p of params) {
    const i = p.indexOf('='), k = (i < 0 ? p : p.slice(0, i)).trim().toLowerCase();
    let v = i < 0 ? '' : p.slice(i + 1).trim();
    if (seen.has(k)) continue;
    seen.add(k);
    if (v[0] === '"') v = v.slice(1).replace(/"[^"]*$/, '').replace(/\\(.)/g, '$1');
    if (k === 'dur') t[1] = parseFloat(v) || 0;
    else if (k === 'desc') t[2] = v;
  }
  const o = Object.create(PerformanceServerTiming.prototype);
  o[KEY] = t;
  return o;
}).filter((o, i, all) => all.slice(0, i + 1).every(x => x.name)));
// An entry type this engine never records (`elementtiming` is not
// supported): pages test `instanceof` or feature-detect it.
class PerformanceElementTiming extends PerformanceEntry { constructor() { illegal(); } }
I.PerformanceElementTiming = PerformanceElementTiming;
for (const [C, tag] of [[PerformanceEntry, 'PerformanceEntry'], [PerformanceMark, 'PerformanceMark'], [PerformanceMeasure, 'PerformanceMeasure'],
  [PerformanceNavigationTiming, 'PerformanceNavigationTiming'], [PerformanceResourceTiming, 'PerformanceResourceTiming'], [PerformancePaintTiming, 'PerformancePaintTiming'],
  [PerformanceElementTiming, 'PerformanceElementTiming']]) {
  Object.defineProperty(C.prototype, Symbol.toStringTag, { value: tag, configurable: true });
}
timingGetters(PerformanceResourceTiming, ['initiatorType', 'nextHopProtocol', 'serverTiming', ...RESPONSE_ATTRIBUTES], TIMING_ATTRIBUTES);
timingGetters(PerformanceNavigationTiming, ['redirectCount'], NAVIGATION_ATTRIBUTES);
Object.defineProperty(PerformanceNavigationTiming.prototype, 'type', {
  get() { return this[KEY].navigationType; }, enumerable: true, configurable: true,
});
// User-timing entries of this document (bounded: long-running pages that
// mark every frame must not grow without limit).
const perfEntries = [];
const PERF_LIMIT = 10000;
const notifyPerf = e => { if (I.perfNotify) I.perfNotify(e); };
const addEntry = e => { if (perfEntries.length >= PERF_LIMIT) perfEntries.shift(); perfEntries.push(e); notifyPerf(e); };
const markTime = (v, what) => {
  if (typeof v === 'number') { if (!(v >= 0)) throw new TypeError(what + ' cannot be negative.'); return v; }
  const name = String(v);
  for (let i = perfEntries.length - 1; i >= 0; i--) { const k = perfEntries[i][KEY]; if (k.type === 'mark' && k.name === name) return k.start; }
  if (name === 'navigationStart' || name === 'fetchStart') return 0;
  throw domErr('SyntaxError', `Failed to execute 'measure' on 'Performance': The mark '${name}' does not exist.`);
};
const byStart = list => list.sort((a, b) => a[KEY].start - b[KEY].start);
// Navigation/resource/paint entries. The resource rows live in the engine
// (bounded there, so subresources loaded before `performance` is touched are
// kept); this map mirrors them for observer delivery.
const paintEntries = [];
const resourceEntries = new Map();
const navigationEntry = () => {
  const t = N.navTiming();
  const [type, end, status, transfer, encoded, decoded, fetch] = N.navInfo() || ['navigate', 0, 0, 0, 0, 0, null];
  const sent = fetch ? fetch[1] : 0;
  const e = Object.create(PerformanceNavigationTiming.prototype);
  e[KEY] = Object.assign(fetchFields(fetch, sent, fetch ? fetch[2] : end), {
    name: N.docUrl(), type: 'navigation', start: 0, duration: t[3], detail: null,
    initiatorType: 'navigation', redirectCount: fetch ? fetch[6] : 0, navigationType: type,
    fetchStart: 0, responseEnd: end, responseStatus: status, transferSize: transfer, encodedBodySize: encoded, decodedBodySize: decoded,
    unloadEventStart: 0, unloadEventEnd: 0, activationStart: 0, criticalCHRestart: 0, notRestoredReasons: null,
    domInteractive: t[4], domComplete: t[5],
    domContentLoadedEventStart: t[0], domContentLoadedEventEnd: t[1],
    loadEventStart: t[2], loadEventEnd: t[3],
  });
  return e;
};
const makePaintEntry = (name, start) => new PerformancePaintTiming(PE, name, start);
function syncPaint() {
  const t = N.perfPaintTimes();
  if (!Array.isArray(t)) return;
  if (t[0] >= 0 && !paintEntries.some(e => e[KEY].name === 'first-paint')) paintEntries.push(makePaintEntry('first-paint', t[0]));
  if (t[1] >= 0 && !paintEntries.some(e => e[KEY].name === 'first-contentful-paint')) paintEntries.push(makePaintEntry('first-contentful-paint', t[1]));
}
const resourceEntry = row => new PerformanceResourceTiming(PE, row);
function syncResources() {
  const rows = N.perfResources();
  if (!Array.isArray(rows)) return;
  const seen = new Set();
  for (const row of rows) {
    seen.add(row[0]);
    if (!resourceEntries.has(row[0])) resourceEntries.set(row[0], resourceEntry(row));
  }
  for (const id of [...resourceEntries.keys()]) if (!seen.has(id)) resourceEntries.delete(id);
}
// `full`: the buffer has no room; the entry waits (in the engine) for the
// page to make some when `resourcetimingbufferfull` tells it.
let bufferFull = false;
I.perfResourceAdded = (row, full) => {
  if (resourceEntries.has(row[0])) return;
  const e = resourceEntry(row);
  if (!full) resourceEntries.set(row[0], e);
  notifyPerf(e);
  if (!full || bufferFull) return;
  bufferFull = true;
  I.addTask(() => {
    for (let waiting; (waiting = N.perfOverflow(false)) > 0;) {
      const ev = new Event('resourcetimingbufferfull');
      I.evs(ev).trusted = true;
      dispatch(performanceObj, ev);
      if (N.perfOverflow(false) >= waiting) { N.perfOverflow(true); break; }
    }
    bufferFull = false;
  });
};
function allEntries() {
  syncResources();
  syncPaint();
  const out = perfEntries.slice();
  if (N.navTiming) out.push(navigationEntry());
  for (const e of resourceEntries.values()) out.push(e);
  for (const e of paintEntries) out.push(e);
  if (N.navTiming) { I.loadChunk('vitals'); out.push(...I.visibilityEntries()); }
  return byStart(out);
}
// Paint entries are read from the engine, which records them during render.
syncPaint();
if (N.perfReady) N.perfReady();
// Chrome keeps every member on `Performance.prototype` (`performance` owns
// nothing; scripts read `Performance.prototype.getEntries`).
const performanceMembers = {
  now() { return N.now(); },
  get timeOrigin() { return N.timeOrigin(); },
  mark(name, opts) {
    needArgs(arguments.length, 1, 'mark', 'Performance');
    const m = new PerformanceMark(name, opts);
    addEntry(m);
    return m;
  },
  measure(name, startOrOpts, end) {
    let start = 0, stop, detail = null;
    // An options object counts only with a member set; an empty one is like
    // no start mark.
    const o = startOrOpts && typeof startOrOpts === 'object' ? startOrOpts : null;
    const empty = o && o.start === undefined && o.end === undefined && o.duration === undefined && o.detail === undefined;
    if (empty) startOrOpts = undefined;
    if (o && !empty) {
      if (end !== undefined) throw new TypeError("Failed to execute 'measure' on 'Performance': If a non-empty PerformanceMeasureOptions object was passed, |end_mark| must not be passed.");
      detail = cloneDetail(o.detail);
      const s = o.start === undefined ? undefined : markTime(o.start, 'start');
      const e = o.end === undefined ? undefined : markTime(o.end, 'end');
      const d = o.duration === undefined ? undefined : Number(o.duration);
      if (s !== undefined && e !== undefined && d !== undefined) throw new TypeError("Failed to execute 'measure' on 'Performance': If a non-empty PerformanceMeasureOptions object was passed, it must not have all of start, duration, and end.");
      stop = e !== undefined ? e : s !== undefined && d !== undefined ? s + d : N.now();
      start = s !== undefined ? s : d !== undefined ? stop - d : 0;
    } else {
      if (startOrOpts !== undefined) start = markTime(startOrOpts, 'start');
      stop = end === undefined ? N.now() : markTime(end, 'end');
    }
    const m = Object.create(PerformanceMeasure.prototype);
    m[KEY] = { name: String(name), type: 'measure', start, duration: stop - start, detail };
    addEntry(m);
    return m;
  },
  clearMarks(name) { clearEntries('mark', name); },
  clearMeasures(name) { clearEntries('measure', name); },
  clearResourceTimings() { resourceEntries.clear(); N.perfClearResources(); },
  setResourceTimingBufferSize(n) { N.perfSetLimit(Math.max(0, Number(n) || 0)); },
  getEntries() { return allEntries(); },
  getEntriesByName(name, type) { const n = String(name); return allEntries().filter(e => e[KEY].name === n && (type === undefined || e[KEY].type === type)); },
  getEntriesByType(type) { const t = String(type); return allEntries().filter(e => e[KEY].type === t); },
  get timing() { return perfTiming; },
  get navigation() { return perfNavigation; },
  get eventCounts() { return I.eventTiming.counts; },
  get interactionCount() { return I.eventTiming.interactions; },
  // Chrome's non-standard `MemoryInfo`: the heap now.
  get memory() { return Object.create(memoryInfo.prototype, { [KEY]: { value: N.heap() } }); },
  toJSON() { return { timeOrigin: this.timeOrigin }; },
};
getters(Performance.prototype, { onresourcetimingbufferfull: [function () { return getHandler(this, 'resourcetimingbufferfull'); }, function (f) { setHandler(this, 'resourcetimingbufferfull', f); }] });
class PerformanceNavigation { constructor() { illegal(); } }
getters(PerformanceNavigation.prototype, { type() { return 0; }, redirectCount() { return 0; } });
defineProps(PerformanceNavigation.prototype, { toJSON() { return { type: 0, redirectCount: 0 }; } });
for (const [k, v] of [['TYPE_NAVIGATE', 0], ['TYPE_RELOAD', 1], ['TYPE_BACK_FORWARD', 2], ['TYPE_RESERVED', 255]]) {
  Object.defineProperty(PerformanceNavigation, k, { value: v, enumerable: true });
  Object.defineProperty(PerformanceNavigation.prototype, k, { value: v, enumerable: true });
}
Object.defineProperty(PerformanceNavigation.prototype, Symbol.toStringTag, { value: 'PerformanceNavigation', configurable: true });
const perfNavigation = Object.create(PerformanceNavigation.prototype);
// (Rounded, as Chrome does, so that the size of one object cannot be told;
// the engine takes from the system what it uses.)
const heapUsed = v => Math.min(Math.ceil(v[KEY][1] / 100000) * 100000, v[KEY][0]);
const memoryInfo = { MemoryInfo: class { constructor() { illegal(); } } }.MemoryInfo;
getters(memoryInfo.prototype, {
  totalJSHeapSize() { return heapUsed(this); },
  usedJSHeapSize() { return heapUsed(this); },
  jsHeapSizeLimit() { return this[KEY][0]; },
});
Object.defineProperty(memoryInfo.prototype, Symbol.toStringTag, { value: 'MemoryInfo', configurable: true });
for (const [k, d] of Object.entries(Object.getOwnPropertyDescriptors(performanceMembers))) {
  Object.defineProperty(Performance.prototype, k, Object.assign(d, { enumerable: true }));
}
const performanceObj = Object.create(Performance.prototype);
// Legacy `performance.timing` (epoch ms; 0 until the milestone): fetching and
// parsing are not tracked separately, so they read as `navigationStart`.
class PerformanceTiming {
  constructor() { illegal(); }
  toJSON() { const o = {}; for (const k of TIMING_FIELDS) o[k] = this[k]; return o; }
}
const TIMING_FIELDS = ['navigationStart', 'unloadEventStart', 'unloadEventEnd', 'redirectStart', 'redirectEnd', 'fetchStart', 'domainLookupStart', 'domainLookupEnd', 'connectStart', 'connectEnd', 'secureConnectionStart', 'requestStart', 'responseStart', 'responseEnd', 'domLoading', 'domInteractive', 'domContentLoadedEventStart', 'domContentLoadedEventEnd', 'domComplete', 'loadEventStart', 'loadEventEnd'];
{
  const origin = () => Math.floor(N.timeOrigin());
  const mark = i => () => { const t = N.navTiming()[i]; return t ? Math.floor(N.timeOrigin() + t) : 0; };
  const zero = () => 0;
  const g = {};
  for (const k of TIMING_FIELDS) g[k] = origin;
  for (const k of ['unloadEventStart', 'unloadEventEnd', 'redirectStart', 'redirectEnd', 'secureConnectionStart']) g[k] = zero;
  Object.assign(g, { domInteractive: mark(4), domContentLoadedEventStart: mark(0), domContentLoadedEventEnd: mark(1), domComplete: mark(5), loadEventStart: mark(2), loadEventEnd: mark(3) });
  getters(PerformanceTiming.prototype, g);
}
Object.defineProperty(PerformanceTiming.prototype, Symbol.toStringTag, { value: 'PerformanceTiming', configurable: true });
const perfTiming = Object.create(PerformanceTiming.prototype);
function clearEntries(type, name) {
  for (let i = perfEntries.length - 1; i >= 0; i--) {
    const k = perfEntries[i][KEY];
    if (k.type === type && (name === undefined || k.name === String(name))) perfEntries.splice(i, 1);
  }
}
//# end part
// Event timing: how long trusted events took until the next frame. Entries
// are made (`vitals` chunk) only for slow events, the first input and
// observers; counting them costs one map update.
class EventCounts { constructor() { illegal('EventCounts'); } }
const COUNTED = 'auxclick click contextmenu dblclick mousedown mouseenter mouseleave mouseout mouseover mouseup pointerover pointerenter pointerdown pointerup pointercancel pointerout pointerleave gotpointercapture lostpointercapture touchstart touchend touchcancel keydown keypress keyup beforeinput input compositionstart compositionupdate compositionend dragstart dragend dragenter dragleave dragover drop'.split(' ');
{
  const counts = new Map(COUNTED.map(t => [t, 0]));
  const eventCounts = Object.create(EventCounts.prototype);
  getters(EventCounts.prototype, { size() { return counts.size; } });
  defineProps(EventCounts.prototype, {
    entries() { return counts.entries(); }, keys() { return counts.keys(); }, values() { return counts.values(); },
    get(k) { needArgs(arguments.length, 1, 'get', 'EventCounts'); return counts.get(String(k)); }, has(k) { needArgs(arguments.length, 1, 'has', 'EventCounts'); return counts.has(String(k)); },
    forEach(f, self) { counts.forEach((v, k) => f.call(self, v, k, this)); },
  });
  Object.defineProperty(EventCounts.prototype, Symbol.iterator, { value: EventCounts.prototype.entries, writable: true, configurable: true });
  Object.defineProperty(EventCounts.prototype, Symbol.toStringTag, { value: 'EventCounts', configurable: true });
  const T = I.eventTiming = { counts: eventCounts, first: null, slow: [], interactions: 0, notify: null, lastInput: 0, entry: null };
  const FIRST = /^(pointerdown|mousedown|click|keydown)$/;
  const POINTERS = { mousedown: 'pointerdown', mouseup: 'pointerup', mouseover: 'pointerover', mouseout: 'pointerout', mouseenter: 'pointerenter', mouseleave: 'pointerleave' };
  // Ids of one press share a number; it grows by 7, as in Chrome.
  let id = 100 + Math.floor(Math.random() * 9900), waiting = [];
  const interaction = name => {
    if (name === 'pointerdown' || name === 'keydown') { T.interactions++; return id += 7; }
    return name === 'pointerup' || name === 'click' || name === 'keyup' ? T.interactions ? id : 0 : 0;
  };
  // Durations end with the frame that shows the result, or with the
  // handlers when nothing changed; in steps of 8 ms.
  const finish = shown => {
    const list = waiting;
    waiting = [];
    for (const r of list) {
      r.duration = Math.round(Math.max(0, (shown || r.end) - r.start) / 8) * 8;
      const slow = r.duration >= 104 && T.slow.length < 150;
      if (slow) T.slow.push(r);
      if ((slow || T.notify && r.duration >= 16) && T.notify) T.notify(T.entry(r));
      if (!T.first && FIRST.test(r.name)) {
        T.first = { ...r, type: 'first-input', entry: null };
        if (T.notify) T.notify(T.entry(T.first));
      }
    }
  };
  I.frameSent = () => finish(N.now());
  const dispatchTrusted = I.dispatchTrusted;
  I.dispatchTrusted = (targetId, type, bubbles, cancelable, kind, d) => {
    if (!counts.has(type)) return dispatchTrusted(targetId, type, bubbles, cancelable, kind, d);
    const start = N.now(), target = targetId < 0 ? null : I.wrap(targetId);
    const result = dispatchTrusted(targetId, type, bubbles, cancelable, kind, d);
    const end = N.now();
    if (type === 'mousedown' || type === 'keydown') T.lastInput = start;
    if (!waiting.length) { N.frameWant(); I.addTimer(() => finish(0), 50, [], false); }
    for (const name of POINTERS[type] ? [POINTERS[type], type] : [type]) {
      counts.set(name, counts.get(name) + 1);
      if (waiting.length < 200) waiting.push({ name, type: 'event', start, begin: start, end, duration: 0, cancelable, target, interactionId: interaction(name), entry: null });
    }
    return result;
  };
}
// Chrome keeps the singletons' members on their interface prototypes
// (`Object.getOwnPropertyNames(screen)` is empty; scripts read
// `Screen.prototype.width`).
const toProto = (o, proto) => {
  for (const [k, d] of Object.entries(Object.getOwnPropertyDescriptors(o))) {
    Object.defineProperty(proto, k, Object.assign(d, { enumerable: true }));
    delete o[k];
  }
  Object.setPrototypeOf(o, proto);
};
toProto(screen, Screen.prototype);
toProto(crypto, Crypto.prototype);
toProto(history, History.prototype);
I.assign(I, { console: consoleObj, navigator: navigatorObj, performance: performanceObj });

I.assign(I, { SnapEvent, AnimationEvent, TransitionEvent, checkMediaLists, printNow, structuredCloneLite, inspect, formatArgs, historyState, WheelEvent, PageTransitionEvent, ProgressEvent, MessageEvent, SubmitEvent, StorageEvent, ClipboardEvent, DragEvent,
  FocusEvent, InputEvent, ErrorEvent, PromiseRejectionEvent, PopStateEvent, HashChangeEvent, FormDataEvent });
Object.setPrototypeOf(MediaQueryList.prototype, I.handlerProxy);
const webkitFrames = { webkitRequestAnimationFrame(callback) { return I.requestFrame(callback); }, webkitCancelAnimationFrame(id) { G.cancelAnimationFrame(id); } };
({ DocumentPictureInPicture, DocumentPictureInPictureEvent, documentPictureInPicture, CompositionEvent, DragEvent, IdleDeadline, DOMStringList, SpeechSynthesisEvent, SpeechSynthesisErrorEvent, PerformanceTiming, ...webkitFrames, BeforeUnloadEvent, FormDataEvent, MediaQueryListEvent, SecurityPolicyViolationEvent, VisualViewport, visualViewport, Navigator, PluginArray, MimeTypeArray, Plugin, MimeType, NavigatorUAData, Screen, Crypto, Performance, PerformanceEntry, PerformanceMark, PerformanceMeasure, PerformanceNavigationTiming, PerformanceResourceTiming, PerformancePaintTiming,
  SnapEvent, EventCounts, PerformanceServerTiming, PerformanceElementTiming, InputDeviceCapabilities, TextEvent, Storage, MediaQueryList, screen, crypto, CryptoKey, SubtleCrypto, CSS, Location, History, WheelEvent, PageTransitionEvent, ProgressEvent, MessageEvent, SubmitEvent, StorageEvent, ClipboardEvent, DataTransfer,
  AnimationEvent, TransitionEvent, FocusEvent, InputEvent, ErrorEvent, PromiseRejectionEvent, PopStateEvent, HashChangeEvent, CookieStore, CookieChangeEvent, cookieStore,
  ScreenOrientation, SpeechSynthesis, SpeechSynthesisUtterance, speechSynthesis, External, external, BarProp, locationbar: barProp, menubar: barProp, personalbar: barProp, scrollbars: barProp, statusbar: barProp, toolbar: barProp, Clipboard, StorageManager, PerformanceNavigation,
  NetworkInformation, MediaMetadata, MediaSession, Lock, LockManager, UserActivation, BatteryManager, CredentialsContainer, MediaCapabilities, WakeLock, Scheduling });
}
//# chunk perm
'use strict';
{
const { I, N } = this;
I.loadChunk('win');
const G = globalThis;
const { KEY, Event, EventTarget, dispatch, domErr, defineProps, getters, illegal, getHandler, setHandler, needArgs } = I;
// Site permissions over the profile's store (`permissions.rs`): states are
// read synchronously; an undecided request shows the shell's prompt and
// settles when the store tells this realm (`I.permChanged`); platform
// answers (positions, devices, clipboard text) arrive as
// `I.platformAnswer(request, value)`.
const P = N.perm();
const onProps = (C, events) => { for (const ev of events) Object.defineProperty(C.prototype, 'on' + ev, I.onAttr(ev)); };
const tag = (...cs) => { for (const C of cs) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true }); };
// Prompt id → { names, resolve(granted|denied|dismissed) }; PermissionStatus objects to update.
const pending = new Map();
const statuses = new Set();
let incognitoSeq = 0;
const stateOf = names => { let r = 'granted'; for (const n of names) { const s = P.state(n); if (s === 'denied') return 'denied'; if (s === 'prompt') r = 'prompt'; } return r; };
const ask = names => new Promise(resolve => {
  const id = P.request(names.join(','));
  // Answers without a prompt still arrive as a task (Chrome: a browser
  // round trip). No one to ask (a host without prompts): dismissed.
  if (id === 0 || id === -2) { const s = id ? 'dismissed' : stateOf(names); return I.later(() => resolve(s), 0); }
  if (id === -1) {
    // Incognito: Chrome denies notification requests after a random delay.
    pending.set(--incognitoSeq, { names, resolve });
    I.later(() => P.incognitoDeny(), 1000 + Math.random() * 2000);
    return;
  }
  pending.set(id, { names, resolve });
});
// Platform requests (position, devices, clipboard) → their callbacks.
const requests = new Map();
let reqSeq = 0;
const platform = (start, done) => { const id = ++reqSeq; requests.set(id, done); if (!start(id)) { requests.delete(id); return false; } return true; };
I.platformAnswer = (id, v) => { const f = requests.get(id); if (f) { requests.delete(id); f(v); } };
const PUSH = 'push';
const statusState = name => name === 'clipboard-write' ? 'granted' : name === PUSH ? P.state('notifications') : P.state(name) || 'prompt';
I.permChanged = dismissed => {
  for (const [id, p] of [...pending]) {
    const s = stateOf(p.names);
    // The dismissed prompt settles as dismissed even when that dismissal
    // started an embargo (Chrome resolves it `default`).
    if (id === dismissed || s !== 'prompt') { pending.delete(id); p.resolve(id === dismissed ? 'dismissed' : s); }
  }
  for (const st of statuses) {
    const k = st[KEY], s = statusState(k.name);
    if (s !== k.state) { k.state = s; dispatch(st, new Event('change')); }
  }
};
class PermissionStatus extends EventTarget {
  constructor() { illegal(); }
  get name() { return this[KEY].name; }
  get state() { return this[KEY].state; }
}
onProps(PermissionStatus, ['change']);
const PERMISSIONS = new Set(['geolocation', 'notifications', 'push', 'midi', 'camera', 'microphone', 'background-fetch', 'background-sync', 'persistent-storage', 'ambient-light-sensor', 'accelerometer', 'gyroscope', 'magnetometer', 'clipboard-read', 'clipboard-write', 'screen-wake-lock', 'payment-handler', 'idle-detection', 'periodic-background-sync', 'storage-access', 'window-management', 'local-fonts', 'display-capture', 'speaker-selection', 'top-level-storage-access', 'captured-surface-control', 'nfc', 'keyboard-lock', 'pointer-lock', 'fullscreen']);
const STORED = new Set(['geolocation', 'notifications', 'push', 'camera', 'microphone', 'clipboard-read', 'persistent-storage']);
class Permissions { constructor() { illegal(); } }
defineProps(Permissions.prototype, {
  query(desc) {
    needArgs(arguments.length, 1, 'query', 'Permissions');
    const fail = m => Promise.reject(new TypeError(`Failed to execute 'query' on 'Permissions': ${m}`));
    if (desc === null || typeof desc !== 'object') return fail("The provided value is not of type 'PermissionDescriptor'.");
    const name = desc.name;
    if (name === undefined) return fail("Failed to read the 'name' property from 'PermissionDescriptor': Required member is undefined.");
    if (!PERMISSIONS.has(name)) return fail(`The provided value '${name}' is not a valid enum value of type PermissionName.`);
    if (name === 'speaker-selection') return fail('The Speaker Selection API is not enabled.');
    if (name === PUSH && !desc.userVisibleOnly) return Promise.reject(domErr('NotSupportedError', "Push Permission without userVisibleOnly:true isn't supported yet."));
    const st = Object.create(PermissionStatus.prototype);
    st[KEY] = { name, state: statusState(name) };
    if (STORED.has(name)) { P.watch(); statuses.add(st); }
    return Promise.resolve(st);
  },
});
const permissions = Object.create(Permissions.prototype);
// --- Notifications ----------------------------------------------------------
// (Those of a service worker registration are its own: see the `swmore` chunk.)
I.loadChunk('swmore');
const notes = new Map();
class Notification extends EventTarget {
  constructor(title, options) {
    needArgs(arguments.length, 1, 'Notification');
    super();
    const k = this[KEY] = I.noteFields(title, options, "Failed to construct 'Notification': ", false);
    k.id = P.notify(k.title, k.body, k.icon, k.tag, (k.silent ? 1 : 0) | (k.requireInteraction ? 2 : 0));
    if (k.id) notes.set(k.id, this);
    // Without permission the notification fails to show (Chrome: `error`).
    I.later(() => dispatch(this, new Event(k.id ? 'show' : 'error')), 0);
  }
  static get permission() { const s = P.state('notifications'); return s === 'prompt' ? 'default' : s; }
  static get maxActions() { return 2; }
  static requestPermission(cb) {
    return ask(['notifications']).then(s => {
      const r = s === 'granted' || s === 'denied' ? s : 'default';
      if (typeof cb === 'function') cb(r);
      return r;
    });
  }
}
I.Notification = Notification;
I.noteMembers(Notification, n => {
  const id = n[KEY].id;
  if (!notes.delete(id)) return;
  P.closeNotification(id);
  I.later(() => dispatch(n, new Event('close')), 0);
});
I.notificationEvent = (id, click) => {
  const n = notes.get(id);
  if (!n) return;
  if (!click) notes.delete(id);
  dispatch(n, new Event(click ? 'click' : 'close', { cancelable: click }));
};
// --- Geolocation ------------------------------------------------------------
class GeolocationCoordinates { constructor() { illegal(); } }
const COORDS = ['accuracy', 'latitude', 'longitude', 'altitude', 'altitudeAccuracy', 'heading', 'speed'];
getters(GeolocationCoordinates.prototype, Object.fromEntries(COORDS.map(c => [c, function () { return this[KEY][c]; }])));
defineProps(GeolocationCoordinates.prototype, { toJSON() { return Object.fromEntries(COORDS.map(c => [c, this[c]])); } });
class GeolocationPosition { constructor() { illegal(); } }
getters(GeolocationPosition.prototype, { coords() { return this[KEY].coords; }, timestamp() { return this[KEY].timestamp; } });
defineProps(GeolocationPosition.prototype, { toJSON() { return { timestamp: this.timestamp, coords: this.coords.toJSON() }; } });
class GeolocationPositionError { constructor() { illegal(); } }
getters(GeolocationPositionError.prototype, { code() { return this[KEY].code; }, message() { return this[KEY].message; } });
for (const o of [GeolocationPositionError, GeolocationPositionError.prototype]) {
  for (const [k, v] of [['PERMISSION_DENIED', 1], ['POSITION_UNAVAILABLE', 2], ['TIMEOUT', 3]]) Object.defineProperty(o, k, { value: v, enumerable: true });
}
class Geolocation { constructor() { illegal(); } }
const DENIED = 'User denied Geolocation';
const position = v => {
  const c = Object.create(GeolocationCoordinates.prototype);
  c[KEY] = Object.fromEntries(COORDS.map(k => [k, v[k] ?? null]));
  const p = Object.create(GeolocationPosition.prototype);
  p[KEY] = { coords: c, timestamp: Math.floor(v.timestamp) };
  return p;
};
const geoError = (code, message) => { const e = Object.create(GeolocationPositionError.prototype); e[KEY] = { code, message }; return e; };
const options = o => {
  o = o == null ? {} : o;
  const num = (v, d) => { const n = Number(v ?? d); return n >= 0xFFFFFFFF || Number.isNaN(n) ? d : Math.max(0, Math.floor(n)); };
  return { high: !!o.enableHighAccuracy, timeout: num(o.timeout, Infinity), maxAge: num(o.maximumAge, 0) };
};
let lastFix = null;
const watches = new Map();
let watchSeq = 0;
// One position for `w` ({ ok, err, opts, live(), last }), after asking
// for the permission when nobody decided yet.
const acquire = w => {
  const fail = (code, m) => { if (w.live() && typeof w.err === 'function') w.err(geoError(code, m)); w.again(); };
  if (!G.isSecureContext) return I.later(() => fail(1, 'Only secure origins are allowed (see: https://goo.gl/Y0ZkNV).'), 0);
  ask(['geolocation']).then(s => {
    if (!w.live()) return;
    if (s !== 'granted') return fail(1, DENIED);
    const { high, timeout, maxAge } = w.opts;
    if (lastFix && maxAge > 0 && Date.now() - lastFix.timestamp <= maxAge) return w.ok(position(lastFix)), w.again();
    if (timeout === 0) return fail(3, 'Timeout expired');
    let done = false, timer = 0;
    if (Number.isFinite(timeout)) timer = I.later(() => { if (!done) { done = true; fail(3, 'Timeout expired'); } }, timeout);
    const started = platform(id => P.locate(id, high, Number.isFinite(timeout) ? timeout : null), v => {
      if (done || !w.live()) return;
      done = true;
      G.clearTimeout(timer);
      if (v.code) return fail(v.code, v.message);
      lastFix = v;
      // A watch reports only changes.
      const key = `${v.latitude},${v.longitude},${v.accuracy}`;
      if (key !== w.last) { w.last = key; w.ok(position(v)); }
      w.again();
    });
    if (!started) { done = true; G.clearTimeout(timer); fail(1, DENIED); }
  });
};
const callbackArgs = (ok, err, m) => {
  if (typeof ok !== 'function') throw new TypeError(`Failed to execute '${m}' on 'Geolocation': parameter 1 is not of type 'Function'.`);
  if (err != null && typeof err !== 'function') throw new TypeError(`Failed to execute '${m}' on 'Geolocation': parameter 2 is not of type 'Function'.`);
};
// Watches poll the platform every 10 s and report changes.
const WATCH_POLL = 10000;
defineProps(Geolocation.prototype, {
  getCurrentPosition(ok, err, opts) {
    needArgs(arguments.length, 1, 'getCurrentPosition', 'Geolocation');
    callbackArgs(ok, err, 'getCurrentPosition');
    acquire({ ok, err, opts: options(opts), live: () => true, again() {}, last: null });
  },
  watchPosition(ok, err, opts) {
    needArgs(arguments.length, 1, 'watchPosition', 'Geolocation');
    callbackArgs(ok, err, 'watchPosition');
    const id = ++watchSeq;
    const w = { ok, err, opts: options(opts), live: () => watches.has(id), last: null, timer: 0 };
    w.again = () => { if (w.live()) w.timer = I.later(() => acquire(w), WATCH_POLL); };
    watches.set(id, w);
    acquire(w);
    return id;
  },
  clearWatch(id) { const w = watches.get(id); if (w) { watches.delete(id); G.clearTimeout(w.timer); } },
});
const geolocation = Object.create(Geolocation.prototype);
// --- Media devices (capture itself: the `mstream` chunk) -------------------
class MediaDevices extends EventTarget { constructor() { illegal(); } }
class MediaDeviceInfo { constructor() { illegal(); } }
getters(MediaDeviceInfo.prototype, { deviceId() { return this[KEY][1]; }, kind() { return this[KEY][0]; }, label() { return this[KEY][2]; }, groupId() { return this[KEY][3]; } });
defineProps(MediaDeviceInfo.prototype, { toJSON() { return { deviceId: this.deviceId, kind: this.kind, label: this.label, groupId: this.groupId }; } });
class InputDeviceInfo extends MediaDeviceInfo { constructor() { illegal(); super(); } }
defineProps(InputDeviceInfo.prototype, { getCapabilities() { return structuredCaps(this[KEY][4]); } });
const structuredCaps = c => Object.fromEntries(Object.entries(c || {}).map(([k, v]) => [k, Array.isArray(v) ? [...v] : typeof v === 'object' ? { ...v } : v]));
const deviceInfo = row => { const d = Object.create((row[0] === 'audiooutput' ? MediaDeviceInfo : InputDeviceInfo).prototype); d[KEY] = row; return d; };
const deviceRows = () => new Promise(r => platform(id => (P.devices(id), true), r));
// May the page choose a loudspeaker: `[by its policy, as one who knows them]`;
// and is `id` one now.
I.speakers = () => P.speakers();
I.findSpeaker = async id => (await deviceRows()).some(r => r[0] === 'audiooutput' && r[1] === id);
const CONSTRAINTS = ['aspectRatio', 'autoGainControl', 'brightness', 'channelCount', 'colorTemperature', 'contrast', 'deviceId', 'displaySurface', 'echoCancellation', 'exposureCompensation', 'exposureMode', 'exposureTime', 'facingMode', 'focusDistance', 'focusMode', 'frameRate', 'groupId', 'height', 'iso', 'latency', 'noiseSuppression', 'pan', 'pointsOfInterest', 'resizeMode', 'restrictOwnAudio', 'sampleRate', 'sampleSize', 'saturation', 'sharpness', 'suppressLocalAudioPlayback', 'tilt', 'torch', 'voiceIsolation', 'whiteBalanceMode', 'width', 'zoom'];
defineProps(MediaDevices.prototype, {
  async enumerateDevices() {
    const rows = await deviceRows();
    // (Devices without a label are not the page's to know.)
    if (rows.some(r => r[2] && r[0] !== 'audiooutput')) {
      I.loadChunk('mstream');
      const caps = await I.mstream.capabilities();
      for (const r of rows) if (r[2]) r[4] = caps.get(r[0] + r[1]);
    }
    return rows.map(deviceInfo);
  },
  getSupportedConstraints() { return Object.fromEntries(CONSTRAINTS.map(c => [c, true])); },
  getUserMedia(c = undefined) { I.loadChunk('mstream'); return I.mstream.getUserMedia(c, 'MediaDevices'); },
  getDisplayMedia(options = undefined) { I.loadChunk('mstream'); return I.mstream.getDisplayMedia(options); },
});
let mediaDevicesObj = null;
// `devicechange`: only what `enumerateDevices()` shows this page counts.
let shown = null;
const watchDevices = t => {
  if (t !== mediaDevicesObj || shown !== null) return;
  shown = '';
  deviceRows().then(rows => { shown = JSON.stringify(rows); });
  I.loadChunk('mstream');
  I.mstream.watchDevices();
};
I.devicesChanged = () => deviceRows().then(rows => {
  const now = JSON.stringify(rows);
  if (now === shown) return;
  shown = now;
  dispatch(mediaDevicesObj, new Event('devicechange'));
});
Object.defineProperty(MediaDevices.prototype, 'ondevicechange', { get() { return getHandler(this, 'devicechange'); }, set(f) { setHandler(this, 'devicechange', f); if (typeof f === 'function') watchDevices(this); }, enumerable: true, configurable: true });
// --- Clipboard reads ----------------------------------------------------------
class ClipboardItem {
  constructor(items, options) {
    needArgs(arguments.length, 1, 'ClipboardItem');
    if (items === null || typeof items !== 'object') throw new TypeError("Failed to construct 'ClipboardItem': The provided value is not of type 'record<DOMString, (Blob or DOMString or Promise<Blob or DOMString>)>'.");
    this[KEY] = { items: Object.assign({}, items), style: (options && options.presentationStyle) || 'unspecified' };
  }
  get types() { return Object.freeze(Object.keys(this[KEY].items)); }
  get presentationStyle() { return this[KEY].style; }
  getType(type) {
    const v = this[KEY].items[type];
    if (v === undefined) return Promise.reject(domErr('NotFoundError', 'The type was not found'));
    I.loadChunk('net');
    return Promise.resolve(v).then(b => b instanceof I.ours.Blob ? b : new I.ours.Blob([String(b)], { type }));
  }
  static supports(type) { return ['text/plain', 'text/html', 'image/png', 'image/svg+xml'].includes(type); }
}
const clipboardRead = items => {
  if (!G.document.hasFocus()) return Promise.reject(domErr('NotAllowedError', 'Document is not focused.'));
  return ask(['clipboard-read']).then(s => {
    if (s !== 'granted') throw domErr('NotAllowedError', 'Read permission denied.');
    return new Promise(r => { if (!platform(id => P.readClipboard(id), r)) r(null); });
  }).then(text => {
    if (!items) return text ?? '';
    if (text == null) return [];
    I.loadChunk('net');
    return [new ClipboardItem({ 'text/plain': new I.ours.Blob([text], { type: 'text/plain' }) })];
  });
};
tag(PermissionStatus, Permissions, Notification, GeolocationCoordinates, GeolocationPosition, GeolocationPositionError, Geolocation, MediaDevices, MediaDeviceInfo, InputDeviceInfo, ClipboardItem);
I.perm = {
  permissions, geolocation, clipboardRead, ask, platform, watchDevices,
  mediaDevices: () => G.isSecureContext ? mediaDevicesObj || (mediaDevicesObj = Object.create(MediaDevices.prototype)) : undefined,
  persist: () => P.persist(),
  persisted: () => P.state('persistent-storage') === 'granted',
};
({ PermissionStatus, Permissions, MediaDevices, MediaDeviceInfo, InputDeviceInfo, Notification, Geolocation, GeolocationPosition, GeolocationCoordinates, GeolocationPositionError, ClipboardItem });
}
//# chunk wc
'use strict';
{
const { I, N } = this;
I.loadChunk('dom');
const G = globalThis;
// `innerHTML` set without the page's accessor (see the `extra` chunk).
const rawInnerHTML = (el, v) => { const id = N.content(I.nid(el)); I.replaceChildrenWith(id, () => N.setInnerHTML(id, v)); };
const { ID, KEY, getters, defineProps, illegal, domErr, nstr, setAttr, wrap, document, dispatch, Event, EventTarget, HTMLElement, DocumentFragment, replaceChildrenWith, report, nid, memo } = I;
// Web-components / CSSOM natives (`wc.rs`).
const W = N.wc();
const callback = (el, fn, args) => { try { fn.apply(el, args); } catch (e) { report(e); } };

// --- Shadow DOM -----------------------------------------------------------------
let shadows = false;
class ShadowRoot extends DocumentFragment {
  constructor() { super(); illegal(); }
}
const isClosed = id => W.info(id)[0];
getters(ShadowRoot.prototype, {
  mode() { return isClosed(nid(this)) ? 'closed' : 'open'; },
  delegatesFocus() { return W.info(nid(this))[1]; },
  slotAssignment() { return W.info(nid(this))[4] ? 'manual' : 'named'; },
  clonable() { return W.info(nid(this))[2]; },
  serializable() { return W.info(nid(this))[3]; },
  host() { return wrap(W.host(nid(this))); },
  innerHTML: [function () { return N.innerHTML(nid(this)); }, function (v) { if (I.sink) v = I.sink.setHtml(v, 'ShadowRoot', 'innerHTML'); const id = nid(this); replaceChildrenWith(id, () => N.setInnerHTML(id, nstr(v))); }],
  activeElement() {
    const f = N.focused();
    if (f == null) return null;
    const id = nid(this);
    const r = W.retarget(f, id);
    return W.rootNode(r, false) === id ? wrap(r) : null;
  },
  styleSheets() { return styleSheets(this); },
  adoptedStyleSheets: [function () { return adopted(this); }, function (v) { setAdopted(this, v); }],
  // (Settable without effect, for old libraries.)
  fullscreenElement: [function () {
    const e = I.fullscreen, id = nid(this);
    if (!e || !e.isConnected) return null;
    const r = W.retarget(e[ID], id);
    return W.rootNode(r, false) === id ? wrap(r) : null;
  }, function () {}],
  pointerLockElement() { return I.lockedIn(this); },
  pictureInPictureElement() { return I.pictureOf ? I.pictureOf(this) : null; },
  onslotchange: [function () { return I.getHandler(this, 'slotchange'); }, function (f) { I.setHandler(this, 'slotchange', f); }],
});
let shadowSelection = null;
defineProps(ShadowRoot.prototype, {
  getSelection() {
    const id = nid(this);
    I.loadChunk('range');
    return (shadowSelection ||= new WeakMap()).get(this) || (shadowSelection.set(this, I.selectionOf(this)), shadowSelection.get(this));
  },
  elementFromPoint(x, y) { return I.hitElement(x, y, nid(this)); },
  elementsFromPoint(x, y) { return I.hitElements(x, y, nid(this)); },
  getHTML(options = {}) { return I.getHTML(this, options, 'ShadowRoot'); },
  setHTMLUnsafe(v) { if (I.sink) v = I.sink.html(v, 'ShadowRoot', 'setHTMLUnsafe'); I.setHTMLUnsafe(this, String(v)); },
});
function attachShadow(el, init) {
  const fail = why => new TypeError(`Failed to execute 'attachShadow' on 'Element': ${why}`), read = "Failed to read the '", from = "' property from 'ShadowRootInit': ";
  if (init === null || (typeof init !== 'object' && typeof init !== 'function')) throw fail("The provided value is not of type 'ShadowRootInit'.");
  // (Web IDL reads them by name.)
  const { clonable, delegatesFocus, mode } = init;
  if (mode === undefined) throw fail(`${read}mode${from}Required member is undefined.`);
  if (`${mode}` !== 'open' && `${mode}` !== 'closed') throw fail(`${read}mode${from}The provided value '${mode}' is not a valid enum value of type ShadowRootMode.`);
  const { serializable, slotAssignment = 'named' } = init;
  if (`${slotAssignment}` !== 'named' && `${slotAssignment}` !== 'manual') throw fail(`${read}slotAssignment${from}The provided value '${slotAssignment}' is not a valid enum value of type SlotAssignmentMode.`);
  const r = W.attach(nid(el), `${mode}` === 'closed', (delegatesFocus ? 1 : 0) | (clonable ? 2 : 0) | (serializable ? 4 : 0) | (`${slotAssignment}` === 'manual' ? 8 : 0));
  shadows = true;
  return wrap(r);
}
function shadowRootOf(el) {
  const r = W.shadowOf(nid(el));
  if (r == null) return null;
  shadows = true;
  return isClosed(r) ? null : wrap(r);
}
function assignedSlotOf(n) {
  if (!shadows) return null;
  const s = W.assignedSlot(nid(n));
  if (s == null) return null;
  const root = W.rootNode(s, false);
  return isClosed(root) ? null : wrap(s);
}
function assignedNodes(slot, o, elementsOnly) {
  const out = W.assigned(nid(slot), !!(o && o.flatten)).map(wrap);
  return elementsOnly ? out.filter(n => n.nodeType === 1) : out;
}
// `slot.assign()`: a tree with manual assignment shows the nodes there.
function assignTo(slot, nodes) {
  const before = W.assigned(nid(slot), false).join();
  for (const s of W.assignNodes(nid(slot), nodes.map(nid))) if (s !== slot[ID] || W.assigned(s, false).join() !== before) slotChanged(s);
}
// Event targets as seen from each node of the propagation path.
function retargeter(target) {
  if (!shadows || !(ID in target)) return null;
  const tid = target[ID];
  return t => (t === G || !(ID in t) ? wrap(W.retarget(tid, 0)) : wrap(W.retarget(tid, t[ID])));
}
// DOM dispatch: drop path entries (the target itself included) where the
// retargeted relatedTarget is the retargeted target.
function trimRelated(target, path, related) {
  if (!shadows || !(ID in target) || !related || !(ID in related)) return path;
  const tid = target[ID], rid = related[ID];
  const same = t => {
    const at = t === G || !(ID in t) ? 0 : t[ID];
    return W.retarget(tid, at) === W.retarget(rid, at);
  };
  // Index 0 stays the target's slot (null: the target is skipped too).
  return path.map((t, i) => (i === 0 ? (same(t) ? null : t) : t)).filter((t, i) => i === 0 || !same(t));
}
// `slotchange`: once per slot per microtask checkpoint.
const slotQueue = new Set();
function slotChanged(s) {
  if (s == null) return;
  if (!slotQueue.size) queueMicrotask(() => {
    const list = [...slotQueue];
    slotQueue.clear();
    for (const id of list) { const slot = wrap(id); if (slot) dispatch(slot, new Event('slotchange', { bubbles: true })); }
  });
  slotQueue.add(s);
}

// --- Custom elements ----------------------------------------------------------
const defs = new Map(); // name → definition
const byCtor = new Map(); // constructor → definition
const waiting = new Map(); // name → [promise, resolve]
const upgraded = new Map(); // node id → definition
const ceConnected = new Set(); // ids whose last reaction was connectedCallback
let constructing = null; // element under upgrade
function defFor(id) {
  if (N.kind(id) !== 1) return null;
  const name = N.name(id);
  const is = N.getAttr(id, 'is');
  const d = is !== null ? defs.get(is) : defs.get(name);
  if (!d) return null;
  return d.localName === name && (is !== null) === (d.extends !== null) ? d : null;
}
function connectedReaction(el, d) {
  const id = el[ID];
  if (ceConnected.has(id)) return;
  ceConnected.add(id);
  if (d.connected) callback(el, d.connected, []);
}
function upgrade(el, d) {
  const id = el[ID];
  if (upgraded.has(id)) return;
  upgraded.set(id, d);
  constructing = el;
  try {
    const r = new d.C();
    if (r !== el) throw domErr('InvalidStateError', 'Custom element constructors must call super() first and must not return a different object.');
  } catch (e) {
    constructing = null;
    upgraded.delete(id);
    report(e);
    return;
  }
  constructing = null;
  W.defined(id);
  I.pin(id);
  if (d.attributeChanged) {
    for (const a of d.observed) {
      const v = N.getAttr(id, a);
      if (v !== null) callback(el, d.attributeChanged, [a, null, v, null]);
    }
  }
  if (N.connected(id)) connectedReaction(el, d);
  if (d.form) face(el, d);
}
const face = (el, d) => { I.loadChunk('internals'); I.formAssociate(el, d); };
I.ceConstruct = C => {
  const d = byCtor.get(C);
  if (!d) illegal();
  let el = constructing;
  if (el) constructing = null;
  else {
    el = wrap(N.createElement(d.localName, 0));
    if (d.extends !== null) N.setAttr(el[ID], 'is', d.name);
    upgraded.set(el[ID], d);
    W.defined(el[ID]);
    if (d.form) face(el, d);
  }
  Object.setPrototypeOf(el, C.prototype);
  return el;
};
function upgradeIn(rootId, onlyConnected) {
  for (const c of W.candidates(rootId)) {
    const d = defFor(c);
    if (!d || (onlyConnected && !N.connected(c))) continue;
    const el = wrap(c);
    const u = upgraded.get(c);
    if (u) { if (onlyConnected) connectedReaction(el, u); } else upgrade(el, d);
  }
}
// Custom elements created detached (cloneNode/importNode, fragment parsing
// with definitions already registered) are upgraded immediately: the DOM
// cloning/parsing steps run the constructor, and only connectedCallback
// waits for insertion.
// (Not in template contents or script-created documents; `from`: the clone's
// original.)
// (Those the parser got to.)
I.ceParsed = () => { if (defs.size) upgradeIn(0, true); };
I.ceUpgrade = (id, from = id) => { if (defs.size && !N.inert(from)) upgradeIn(id, false); };
// Connected custom elements in `nid`'s subtree, captured before a move:
// inserting them elsewhere fires disconnected → connected (DOM "move").
I.ceMoveList = nid => {
  if (!ceConnected.size) return null;
  let out = null;
  for (const c of W.candidates(nid)) if (ceConnected.has(c)) (out || (out = [])).push(c);
  return out;
};
// The document of a node about to move, if a move to another one matters
// (`adoptedCallback`).
let adopts = false;
const documentOf = id => (N.kind(id) !== 9 && (I.owners || N.inTemplate(id)) ? (I.loadChunk('dom'), I.ownerOf(wrap(id), id)) : I.document);
I.ceDocument = id => (adopts ? documentOf(id) : null);
I.ceIns = (pid, added, moved, from) => {
  if (shadows) {
    const hostRoot = W.shadowOf(pid);
    for (const a of added) {
      if (hostRoot != null) slotChanged(W.slotFor(pid, a));
      for (const s of W.filledSlots(a)) slotChanged(s);
    }
  }
  if (moved) for (const c of moved) {
    if (!ceConnected.delete(c)) continue;
    const d = upgraded.get(c);
    if (d && d.disconnected) callback(wrap(c), d.disconnected, []);
  }
  if (from) {
    const to = documentOf(pid);
    if (to !== from) for (const a of added) for (const c of W.candidates(a)) {
      const d = upgraded.get(c);
      if (d && d.adopted) callback(wrap(c), d.adopted, [from, to]);
    }
  }
  if (!defs.size || !N.connected(pid)) return;
  for (const a of added) upgradeIn(a, true);
};
// `moveBefore`: `connectedMoveCallback`, else removal and insertion.
I.ceMoved = (from, to, id, moved) => {
  if (shadows) for (const p of [from, to]) if (W.shadowOf(p) != null) slotChanged(W.slotFor(p, id));
  for (const c of moved || []) {
    const d = upgraded.get(c);
    if (!d) continue;
    if (d.moved) { callback(wrap(c), d.moved, []); continue; }
    if (d.disconnected) callback(wrap(c), d.disconnected, []);
    if (d.connected && N.connected(c)) callback(wrap(c), d.connected, []);
  }
};
I.ceRem = (pid, removed) => {
  const slots = shadows && W.shadowOf(pid) != null ? removed.map(n => W.slotFor(pid, n)) : null;
  let gone = null;
  if (ceConnected.size && N.connected(pid)) {
    for (const r of removed) for (const c of W.candidates(r)) if (ceConnected.has(c)) (gone || (gone = [])).push(c);
  }
  if (!slots && !gone) return null;
  return () => {
    if (slots) for (const s of slots) slotChanged(s);
    if (gone) for (const c of gone) {
      if (N.connected(c) || !ceConnected.delete(c)) continue;
      const d = upgraded.get(c);
      if (d && d.disconnected) callback(wrap(c), d.disconnected, []);
    }
  };
};
I.ceAttr = (id, name) => {
  const d = upgraded.get(id);
  const slotAttr = shadows && name === 'slot';
  if (!slotAttr && (!d || !d.attributeChanged || !d.observed.includes(name))) return null;
  const old = N.getAttr(id, name);
  const p = slotAttr ? N.parent(id) : null;
  const before = slotAttr && p != null ? W.slotFor(p, id) : null;
  return (v, ns) => {
    if (slotAttr && p != null) { slotChanged(before); slotChanged(W.slotFor(p, id)); }
    if (d && d.attributeChanged && d.observed.includes(name)) callback(wrap(id), d.attributeChanged, [name, old, v, ns || null]);
  };
};
I.ceGone = id => { upgraded.delete(id); ceConnected.delete(id); };
class CustomElementRegistry {
  constructor() { illegal(); }
  define(name, C, opts) {
    name = String(name);
    if (typeof C !== 'function') throw new TypeError("Failed to execute 'define' on 'CustomElementRegistry': The provided callback is not a function.");
    if (!W.validName(name)) throw domErr('SyntaxError', `Failed to execute 'define' on 'CustomElementRegistry': "${name}" is not a valid custom element name`);
    if (defs.has(name)) throw domErr('NotSupportedError', `Failed to execute 'define' on 'CustomElementRegistry': the name "${name}" has already been used with this registry`);
    if (byCtor.has(C)) throw domErr('NotSupportedError', "Failed to execute 'define' on 'CustomElementRegistry': this constructor has already been used with this registry");
    const ext = opts && opts.extends != null ? String(opts.extends) : null;
    const p = C.prototype;
    const fn = k => { const f = p[k]; return typeof f === 'function' ? f : null; };
    const oa = C.observedAttributes;
    const d = {
      name, C, extends: ext, localName: ext || name,
      connected: fn('connectedCallback'), disconnected: fn('disconnectedCallback'), moved: fn('connectedMoveCallback'), adopted: fn('adoptedCallback'),
      attributeChanged: fn('attributeChangedCallback'),
      observed: oa == null ? [] : Array.from(oa, String),
      disabled: C.disabledFeatures == null ? [] : Array.from(C.disabledFeatures, String),
      form: C.formAssociated ? { associated: fn('formAssociatedCallback'), disabled: fn('formDisabledCallback'), reset: fn('formResetCallback') } : null,
    };
    defs.set(name, d);
    byCtor.set(C, d);
    if (d.adopted) adopts = true;
    upgradeIn(0, true);
    const w = waiting.get(name);
    if (w) { waiting.delete(name); w[1](C); }
  }
  get(name) { const d = defs.get(String(name)); return d ? d.C : undefined; }
  getName(C) { const d = byCtor.get(C); return d ? d.name : null; }
  upgrade(root) { I.ceUpgrade(I.idOf(root)); }
  whenDefined(name) {
    name = String(name);
    if (!W.validName(name)) return Promise.reject(domErr('SyntaxError', `"${name}" is not a valid custom element name`));
    const d = defs.get(name);
    if (d) return Promise.resolve(d.C);
    let w = waiting.get(name);
    if (!w) { let res; const p = new Promise(r => { res = r; }); w = [p, res]; waiting.set(name, w); }
    return w[0];
  }
}
const customElements = Object.create(CustomElementRegistry.prototype);
// `createElement` runs the constructor of defined names synchronously, but
// only a document in a window has definitions (Polymer builds elements in the
// document of template contents).
const createElement = I.ours.Document.prototype.createElement;
defineProps(I.ours.Document.prototype, {
  createElement(name, opts = undefined) {
    if (defs.size && this === I.document) {
      const local = String(name).toLowerCase();
      const is = opts && typeof opts === 'object' && opts.is != null ? String(opts.is) : null;
      const d = defs.get(is ?? local);
      if (d && d.localName === local && (is !== null) === (d.extends !== null)) {
        if (is === null) return new d.C();
        const el = createElement.call(this, name);
        N.setAttr(el[ID], 'is', is);
        upgrade(el, d);
        return el;
      }
    }
    return createElement.call(this, name);
  },
});
// (`ElementInternals` and form-associated elements: the `internals` chunk.)
I.ceDefinition = id => upgraded.get(id);
defineProps(HTMLElement.prototype, { attachInternals() { I.loadChunk('internals'); return I.attachInternals(this); } });

// --- CSSOM ----------------------------------------------------------------------
// Rule lists are parsed here on first `cssRules` access; modified sheets go
// back to the host as text (`W.override` for `<style>`, `W.constructed` for
// constructed sheets), once per microtask checkpoint.
function stripComments(t) {
  let out = '', i = 0;
  while (i < t.length) {
    const c = t[i];
    if (c === '/' && t[i + 1] === '*') { const e = t.indexOf('*/', i + 2); i = e < 0 ? t.length : e + 2; continue; }
    // (An escaped quote starts no string: Tailwind has them in class names.)
    if (c === '\\') { out += t.slice(i, i + 2); i += 2; continue; }
    if (c === '"' || c === "'") {
      let j = i + 1;
      while (j < t.length && t[j] !== c) j += t[j] === '\\' ? 2 : 1;
      out += t.slice(i, j + 1);
      i = j + 1;
      continue;
    }
    out += c;
    i++;
  }
  return out;
}
// Top-level rule texts of comment-free `t`.
function splitRules(t) {
  const out = [];
  let depth = 0, start = 0;
  for (let i = 0; i < t.length; i++) {
    const c = t[i];
    if (c === '\\') { i++; continue; }
    if (c === '"' || c === "'") { let j = i + 1; while (j < t.length && t[j] !== c) j += t[j] === '\\' ? 2 : 1; i = j; continue; }
    if (c === '{') depth++;
    else if (c === '}') {
      if (depth > 0 && --depth === 0) { const r = t.slice(start, i + 1).trim(); if (r) out.push(r); start = i + 1; }
    } else if (c === ';' && depth === 0) { const r = t.slice(start, i + 1).trim(); if (r.length > 1) out.push(r); start = i + 1; }
  }
  return out;
}
const camelToProp = k => (k === 'cssFloat' ? 'float' : k.replace(/[A-Z]/g, m => '-' + m.toLowerCase()).replace(/^(webkit|moz|ms)-/, '-$1-'));
// A rule's declaration block (`rule.style`): the CSSOM block model shared
// with inline styles (`declOps`), parsed on first use. `desc`: an at-rule's
// descriptors (`@font-face`).
const ruleStyle = (text, onChange, desc) => I.styleBlock({ text, decls: null, onChange, desc });
const mediaTraps = I.listTraps(t => t[KEY].queries);
const mediaQueries = text => String(text ?? '').split(',').map(s => s.trim()).filter(Boolean);
// (`changed(text)`: script edited the list.)
const mediaList = (text, changed) => {
  const l = Object.create(MediaList.prototype);
  l[KEY] = { queries: mediaQueries(text), changed };
  return new Proxy(l, mediaTraps);
};
const editMedia = (l, queries) => { const s = l[KEY]; s.queries = queries; if (s.changed) s.changed(queries.join(', ')); };
class MediaList {
  constructor() { illegal(); }
  get mediaText() { return this[KEY].queries.join(', '); }
  set mediaText(v) { editMedia(this, mediaQueries(v)); }
  get length() { return this[KEY].queries.length; }
  item(i) { return this[KEY].queries[i >>> 0] ?? null; }
  appendMedium(m) { m = String(m).trim(); const q = this[KEY].queries; if (m && !q.includes(m)) editMedia(this, [...q, m]); }
  deleteMedium(m) {
    const q = this[KEY].queries, i = q.indexOf(String(m).trim());
    if (i < 0) throw domErr('NotFoundError', `Failed to execute 'deleteMedium' on 'MediaList': Failed to delete '${m}'.`);
    editMedia(this, q.filter((_, j) => j !== i));
  }
  toString() { return this.mediaText; }
}
Object.defineProperty(MediaList.prototype, Symbol.iterator, { value: Array.prototype.values, writable: true, configurable: true });
const AnimationPlaybackEvent = I.evClass(I.Event, 'AnimationPlaybackEvent', { currentTime: null, timelineTime: null });
class CSSRuleList {
  constructor() { illegal(); }
  get length() { return this[KEY].length; }
  item(i) { return this[KEY][i] ?? null; }
}
Object.defineProperty(CSSRuleList.prototype, Symbol.iterator, { value: Array.prototype.values, writable: true, configurable: true });
const ruleListProxy = I.listTraps(t => t[KEY]);
const ruleList = arr => { const l = Object.create(CSSRuleList.prototype); l[KEY] = arr; return new Proxy(l, ruleListProxy); };
class CSSRule {
  constructor() { illegal(); }
  get cssText() { return this[KEY].text; }
  set cssText(_) {}
  get parentStyleSheet() { return this[KEY].sheet; }
  get parentRule() { return this[KEY].parent; }
  get type() { return this[KEY].type; }
}
for (const [k, value] of Object.entries({ STYLE_RULE: 1, CHARSET_RULE: 2, IMPORT_RULE: 3, MEDIA_RULE: 4, FONT_FACE_RULE: 5, PAGE_RULE: 6, KEYFRAMES_RULE: 7, KEYFRAME_RULE: 8, MARGIN_RULE: 9, NAMESPACE_RULE: 10, COUNTER_STYLE_RULE: 11, SUPPORTS_RULE: 12, FONT_FEATURE_VALUES_RULE: 14 })) {
  for (const o of [CSSRule, CSSRule.prototype]) Object.defineProperty(o, k, { value, enumerable: true });
}
// Rules in a style rule or an at-rule block.
const nestedRules = {
  cssRules() { const s = this[KEY]; return s.list || (s.list = ruleList(s.rules)); },
  insertRule(text, index = 0) { const s = this[KEY]; return insertInto(s.rules, text, index, s.sheet, this, s.changed, s.nested || s.type === 1); },
  deleteRule(index) { deleteFrom(this[KEY].rules, index, this[KEY].changed, this); },
};
const block = (head, rules, decls = '') => `${head} {\n${decls ? `  ${decls}\n` : ''}${rules.map(r => '  ' + r.cssText).join('\n')}\n}`;
class CSSStyleRule extends CSSRule {
  get styleMap() { return memo(this, 'sm', () => { I.loadChunk('typed'); return I.ruleStyleMap(this); }); }
  get selectorText() { return this[KEY].selector; }
  set selectorText(v) { const s = this[KEY]; s.selector = s.nested ? nestedSelector(String(v).trim()) : String(v).trim(); s.changed(); }
  get style() { return this[KEY].style; }
  set style(v) { this.style.cssText = v; }
  get cssText() {
    const s = this[KEY], t = this.style.cssText;
    return s.rules.length ? block(this.selectorText, s.rules, t) : `${this.selectorText} {${t ? ' ' + t + ' ' : ' '}}`;
  }
  get cssRules() { return nestedRules.cssRules.call(this); }
}
const STYLE_RULE = Object.getOwnPropertyDescriptors(CSSStyleRule.prototype);
I.defineProps(CSSStyleRule.prototype, { insertRule: nestedRules.insertRule, deleteRule: nestedRules.deleteRule });
// Declarations after a nested rule.
class CSSNestedDeclarations extends CSSRule {
  get style() { return this[KEY].style; }
  set style(v) { this.style.cssText = v; }
  get cssText() { return this.style.cssText; }
}
// (`throw` texts as Chrome's for the constructors pages probe.)
class CSSPropertyRule extends CSSRule {
  constructor() { illegal(); }
  get name() { return this[KEY].cond; }
  get syntax() { return unquote(this[KEY].fields.syntax || ''); }
  get inherits() { return this[KEY].fields.inherits === 'true'; }
  get initialValue() { return this[KEY].fields['initial-value'] ?? null; }
  get cssText() {
    const f = this[KEY].fields, initial = f['initial-value'];
    return `@property ${this.name} { syntax: "${this.syntax}"; inherits: ${this.inherits};${initial === undefined ? '' : ` initial-value: ${initial};`} }`;
  }
}
const unquote = s => (/^(['"])[^]*\1$/.test(s) ? s.slice(1, -1) : s);
// Descriptors of a rule whose values are no properties.
const descriptors = body => {
  const out = {};
  for (const m of body.matchAll(/([-\w]+)\s*:\s*((?:"[^"]*"|'[^']*'|[^;"'])*)/g)) out[m[1].toLowerCase()] = m[2].trim();
  return out;
};
class CSSGroupingRule extends CSSRule {
  get cssRules() { return nestedRules.cssRules.call(this); }
  get cssText() { const s = this[KEY]; return block(s.head, s.rules); }
}
I.defineProps(CSSGroupingRule.prototype, { insertRule: nestedRules.insertRule, deleteRule: nestedRules.deleteRule });
class CSSStartingStyleRule extends CSSGroupingRule {}
class CSSConditionRule extends CSSGroupingRule { get conditionText() { return this[KEY].cond; } }
class CSSMediaRule extends CSSConditionRule {
  get media() { const s = this[KEY]; return s.media || (s.media = mediaList(s.cond, text => { s.cond = text; s.head = `@media ${text}`; s.changed(); })); }
  set media(v) { this.media.mediaText = v; }
}
class CSSSupportsRule extends CSSConditionRule {}
class CSSScopeRule extends CSSGroupingRule {
  get start() { return scopePart(this[KEY].cond, 0); }
  get end() { return scopePart(this[KEY].cond, 1); }
}
const scopePart = (cond, i) => { const [start, end] = cond.split(/\bto\s*(?=\()/); const s = (i ? end : start) || ''; return s.trim() ? s.trim().slice(1, -1).trim() : null; };
class CSSContainerRule extends CSSConditionRule {
  get containerName() { return /^(?!not\b|style\(|scroll-state\()[-\w]+/i.exec(this[KEY].cond)?.[0] ?? ''; }
  get containerQuery() { return this[KEY].cond.slice(this.containerName.length).trim(); }
}
// At-rules made of descriptors, in the order written.
class DescriptorRule extends CSSRule {
  get name() { return this[KEY].cond; }
  get cssText() { const s = this[KEY]; return `${s.head} { ${Object.entries(s.fields).map(([k, v]) => `${k}: ${v}; `).join('')}}`; }
}
const descriptorRule = (C, names) => {
  Object.setPrototypeOf(C.prototype, CSSRule.prototype);
  Object.setPrototypeOf(C, CSSRule);
  Object.defineProperty(C.prototype, 'cssText', Object.getOwnPropertyDescriptor(DescriptorRule.prototype, 'cssText'));
  for (const n of names) {
    const k = I.cssKey(n);
    I.getters(C.prototype, { [k]: C === CSSCounterStyleRule ? [function () { return this[KEY].fields[n] ?? ''; }, function (v) { const s = this[KEY]; s.fields[n] = String(v); s.changed(); }] : function () { return this[KEY].fields[n] ?? ''; } });
  }
};
class CSSCounterStyleRule { constructor() { illegal('CSSCounterStyleRule'); } get name() { return this[KEY].cond; } set name(v) { const s = this[KEY]; s.cond = String(v); s.head = `@counter-style ${s.cond}`; s.changed(); } }
class CSSFontPaletteValuesRule { constructor() { illegal('CSSFontPaletteValuesRule'); } get name() { return this[KEY].cond; } }
class CSSViewTransitionRule { constructor() { illegal('CSSViewTransitionRule'); } get types() { const s = this[KEY]; return s.types || (s.types = Object.freeze((s.fields.types || '').split(/\s+/).filter(t => t && t !== 'none'))); } }
I.cssKey = k => k.replace(/-(\w)/g, (_, c) => c.toUpperCase());
descriptorRule(CSSCounterStyleRule, ['system', 'symbols', 'additive-symbols', 'negative', 'prefix', 'suffix', 'range', 'pad', 'speak-as', 'fallback']);
descriptorRule(CSSFontPaletteValuesRule, ['font-family', 'base-palette', 'override-colors']);
descriptorRule(CSSViewTransitionRule, ['navigation']);
class CSSPositionTryRule extends CSSRule {
  get name() { return this[KEY].cond; }
  get style() { return this[KEY].style; }
  set style(v) { this.style.cssText = v; }
  get cssText() { return `@position-try ${this.name} { ${this.style.cssText} }`; }
}
// `@function`: its declarations are nested rules of their own.
class CSSFunctionDeclarations extends CSSRule {
  get style() { return this[KEY].style; }
  set style(v) { this.style.cssText = v; }
  get cssText() { return functionText(this); }
}
const functionText = r => r[KEY].decls.map(([k, v]) => `${k}: ${v};`).join(' ');
class CSSFunctionRule extends CSSGroupingRule {
  get name() { return functionParts(this).name; }
  get returnType() { return functionParts(this).returns; }
  getParameters() { return functionParts(this).params.map(p => Object.assign({}, p)); }
  get cssText() { const s = this[KEY]; return `@function ${s.cond} { ${s.rules.map(r => r.cssText).join(' ')} }`; }
}
const typeText = t => { t = t.trim(); const m = /^type\(([^]*)\)$/i.exec(t); return m ? m[1].trim() : t || '*'; };
const functionParts = rule => {
  const s = rule[KEY];
  if (s.parts) return s.parts;
  const m = /^(--[^\s(]+)\(([^]*)\)\s*(?:returns\s+([^]+))?$/i.exec(s.cond) || ['', '', '', ''];
  let depth = 0, part = '';
  const parts = [];
  for (const c of m[2]) {
    if ('([{'.includes(c)) depth++; else if (')]}'.includes(c)) depth--;
    if (c === ',' && !depth) { parts.push(part); part = ''; } else part += c;
  }
  if (part.trim()) parts.push(part);
  const params = parts.map(p => { const [head, ...rest] = p.split(':'), n = /^\s*(\S+)([^]*)$/.exec(head) || ['', '', '']; return { name: n[1], type: typeText(n[2]), defaultValue: rest.length ? rest.join(':').trim() : null }; });
  return s.parts = { name: m[1], returns: typeText(m[3] || ''), params };
};
class CSSLayerBlockRule extends CSSGroupingRule { get name() { return this[KEY].cond; } }
class CSSLayerStatementRule extends CSSRule { get nameList() { return Object.freeze(this[KEY].cond.split(',').map(s => s.trim())); } get cssText() { return `@layer ${this.nameList.join(', ')};`; } }
const importParts = rule => {
  const s = rule[KEY];
  if (s.parts) return s.parts;
  const p = s.parts = { href: '', layer: null, supports: null, media: '' };
  const m = /^@import\s+(?:url\(\s*(?:"([^"]*)"|'([^']*)'|([^)\s]*))\s*\)|"([^"]*)"|'([^']*)')\s*([^]*?);?\s*$/i.exec(s.text);
  if (!m) return p;
  p.href = m[1] ?? m[2] ?? m[3] ?? m[4] ?? m[5];
  let rest = m[6];
  const layer = /^layer(?:\(([^)]*)\))?(?![-\w])\s*/i.exec(rest);
  if (layer) { p.layer = (layer[1] || '').trim(); rest = rest.slice(layer[0].length); }
  if (/^supports\(/i.test(rest)) {
    let i = 9, depth = 1;
    for (; i < rest.length && depth; i++) depth += rest[i] === '(' ? 1 : rest[i] === ')' ? -1 : 0;
    p.supports = rest.slice(9, i - 1).trim();
    rest = rest.slice(i).trim();
  }
  p.media = rest;
  p.at = rest ? s.text.lastIndexOf(rest) : s.text.replace(/\s*;?\s*$/, '').length;
  return p;
};
class CSSImportRule extends CSSRule {
  get href() { return importParts(this).href; }
  get layerName() { return importParts(this).layer; }
  get supportsText() { return importParts(this).supports; }
  get media() {
    const s = importParts(this), k = this[KEY];
    return s.list || (s.list = mediaList(s.media, text => { k.text = `${k.text.slice(0, s.at).trim()}${text ? ' ' + text : ''};`; k.changed(); }));
  }
  set media(v) { this.media.mediaText = v; }
  get styleSheet() { return null; }
}
class CSSFontFaceRule extends CSSRule {
  get style() { return this[KEY].style; }
  get cssText() { return `@font-face { ${this.style.cssText} }`; }
}
class CSSPageRule extends CSSGroupingRule {
  get selectorText() { return STYLE_RULE.selectorText.get.call(this); }
  set selectorText(v) { STYLE_RULE.selectorText.set.call(this, v); }
  get style() { return STYLE_RULE.style.get.call(this); }
  set style(v) { this.style.cssText = v; }
  get cssText() { const t = this.style.cssText, name = this.selectorText; return `@page ${name ? name + ' ' : ''}{ ${t ? t + ' ' : ''}}`; }
}
class CSSNamespaceRule extends CSSRule {
  get prefix() { return this[KEY].prefix; }
  get namespaceURI() { return this[KEY].uri; }
  get cssText() { const s = this[KEY]; return `@namespace ${s.prefix ? s.prefix + ' ' : ''}url("${s.uri}");`; }
}
class CSSKeyframeRule extends CSSRule {
  get keyText() { return this[KEY].selector; }
  set keyText(v) { this[KEY].selector = String(v); this[KEY].changed(); }
  get style() { return this[KEY].style; }
  set style(v) { this.style.cssText = v; }
  get cssText() { return `${this.keyText} { ${this.style.cssText} }`; }
}
class CSSKeyframesRule extends CSSRule {
  get name() { return this[KEY].cond; }
  set name(v) { this[KEY].cond = String(v); this[KEY].changed(); }
  get cssRules() { const s = this[KEY]; return s.list || (s.list = ruleList(s.rules)); }
  get length() { return this[KEY].rules.length; }
  [Symbol.iterator]() { return this[KEY].rules[Symbol.iterator](); }
  appendRule(text) { const s = this[KEY]; s.rules.push(makeRule(String(text), s.sheet, this, s.changed, true)); s.changed(); }
  deleteRule(key) { const s = this[KEY]; const i = s.rules.findIndex(r => r.keyText === String(key)); if (i >= 0) { s.rules.splice(i, 1); s.changed(); } }
  findRule(key) { return this[KEY].rules.find(r => r.keyText === String(key)) || null; }
  get cssText() { const s = this[KEY]; return `${s.at} ${s.cond} {\n${s.rules.map(r => '  ' + r.cssText).join('\n')}\n}`; }
}
const GROUPING = { media: [CSSMediaRule, 4], supports: [CSSSupportsRule, 12], container: [CSSContainerRule, 0], layer: [CSSLayerBlockRule, 0], document: [CSSGroupingRule, 0], 'scope': [CSSScopeRule, 0], 'starting-style': [CSSStartingStyleRule, 0] };
// The body of a style rule (or of an at-rule in one): declarations and rules
// in order. `--name: { … }` is a declaration.
function splitBody(t) {
  const out = [];
  let depth = 0, start = 0, quote = '', rule = false, text = '';
  const flush = () => { if (text.trim()) out.push({ text: text.trim(), decls: true }); text = ''; };
  for (let i = 0; i <= t.length; i++) {
    const c = t[i];
    if (c === '\\') { i++; continue; }
    if (quote) { if (c === quote) quote = ''; continue; }
    if (c === '"' || c === "'") quote = c;
    else if (c === '(' || c === '[') depth++;
    else if (c === ')' || c === ']') depth--;
    else if (c === '{') { if (!depth) rule = !/^\s*--[-\w]*\s*:/.test(t.slice(start, i)); depth++; }
    else if (c === '}') {
      if (--depth === 0 && rule) { flush(); out.push({ text: t.slice(start, i + 1).trim() }); start = i + 1; rule = false; }
    } else if (depth === 0 && (c === ';' || c === undefined)) { text += t.slice(start, i + 1); start = i + 1; }
  }
  flush();
  return out;
}
// The rules of such a body; `first` takes the declarations before them.
const bodyRules = (body, sheet, parent, changed, first) => splitBody(body).flatMap((p, i) => {
  if (!p.decls) return [makeRule(p.text, sheet, parent, changed, false, true)];
  if (i === 0 && first) { first(p.text); return []; }
  return [Object.setPrototypeOf({ [KEY]: { text: p.text, sheet, parent, changed, type: 0, style: ruleStyle(p.text, changed) } }, CSSNestedDeclarations.prototype)];
});
// A nested selector as Chrome shows it: relative to `&` when it has none.
const nestedSelector = text => {
  const out = [];
  let depth = 0, start = 0;
  for (let i = 0; i <= text.length; i++) {
    const c = text[i];
    if (c === '(' || c === '[') depth++;
    else if (c === ')' || c === ']') depth--;
    else if (c === undefined || (c === ',' && depth === 0)) { out.push(text.slice(start, i).trim()); start = i + 1; }
  }
  return out.map(x => (x.includes('&') ? x : `& ${x}`)).join(', ');
};
function makeRule(text, sheet, parent, changed, keyframe, nested) {
  const open = text.indexOf('{');
  const head = (open < 0 ? text.replace(/;$/, '') : text.slice(0, open)).trim();
  const body = open < 0 ? null : text.slice(open + 1, text.lastIndexOf('}'));
  const s = { text, sheet, parent, changed, type: 0, nested, edited: false };
  const report = changed;
  changed = s.changed = () => { s.edited = true; if (report) report(); };
  let C;
  if (keyframe) { C = CSSKeyframeRule; s.type = 8; s.selector = head; s.style = ruleStyle(body || '', changed); }
  else if (head[0] === '@') {
    const at = /^@([-\w]+)/.exec(head);
    const name = at ? at[1].toLowerCase() : '';
    const cond = head.slice(at ? at[0].length : 1).trim();
    const g = GROUPING[name];
    if (g && body !== null) {
      C = g[0]; s.type = g[1]; s.head = head; s.cond = cond;
      s.rules = [];
      const r = { [KEY]: s };
      s.rules = nested ? bodyRules(body, sheet, r, changed) : splitRules(body).map(t => makeRule(t, sheet, r, changed, false));
      const rule = Object.setPrototypeOf(r, C.prototype);
      for (const x of s.rules) x[KEY].parent = rule;
      return rule;
    }
    if (/keyframes$/.test(name) && body !== null) {
      C = CSSKeyframesRule; s.type = 7; s.at = '@' + name; s.cond = cond;
      const r = Object.setPrototypeOf({ [KEY]: s }, C.prototype);
      s.rules = splitRules(body).map(t => makeRule(t, sheet, r, changed, true));
      return r;
    }
    if (name === 'import') { C = CSSImportRule; s.type = 3; }
    else if (name === 'font-face') { C = CSSFontFaceRule; s.type = 5; s.style = ruleStyle(body || '', changed, true); }
    else if (name === 'page') { C = CSSPageRule; s.type = 6; s.rules = []; s.selector = cond; s.style = ruleStyle(body || '', changed); }
    else if (name === 'namespace') {
      C = CSSNamespaceRule; s.type = 10;
      const m = /^([-\w]*)\s*(?:url\(\s*)?["']?([^"')]*)/.exec(cond.startsWith('url(') ? ' ' + cond : cond);
      s.prefix = m[1]; s.uri = m[2].trim();
    }
    else if (name === 'counter-style' && body !== null) { C = CSSCounterStyleRule; s.type = 11; s.cond = cond; s.head = head; s.fields = descriptors(body); }
    else if (name === 'font-palette-values' && body !== null) { C = CSSFontPaletteValuesRule; s.cond = cond; s.head = head; s.fields = descriptors(body); }
    else if (name === 'view-transition' && body !== null) { C = CSSViewTransitionRule; s.head = head; s.fields = descriptors(body); }
    else if (name === 'function' && body !== null) {
      C = CSSFunctionRule; s.cond = cond; s.head = head; s.rules = [];
      const rule = Object.setPrototypeOf({ [KEY]: s }, C.prototype);
      const own = text => {
        const decls = [...text.matchAll(/([-\w]+)\s*:\s*((?:"[^"]*"|'[^']*'|\{[^}]*\}|\([^)]*\)|[^;"'])*)/g)].map(d => [d[1].startsWith('--') ? d[1] : d[1].toLowerCase(), d[2].trim()]);
        if (decls.length) s.rules.push(Object.setPrototypeOf({ [KEY]: { decls, style: ruleStyle(text, changed), parent: rule, sheet, text, changed, type: 0 } }, CSSFunctionDeclarations.prototype));
      };
      if (/@/.test(body)) s.rules = bodyRules(body, sheet, rule, changed, own).concat(s.rules); else own(body);
      return rule;
    }
    else if (name === 'position-try' && body !== null) { C = CSSPositionTryRule; s.cond = cond; s.style = ruleStyle(body, changed); }
    else if (name === 'property' && body !== null) { C = CSSPropertyRule; s.cond = cond; s.fields = descriptors(body); }
    else if (name === 'layer') { C = CSSLayerStatementRule; s.cond = cond; }
    else C = CSSRule;
  } else {
    s.type = 1; s.selector = nested ? nestedSelector(head) : head; s.rules = [];
    const rule = Object.setPrototypeOf({ [KEY]: s }, CSSStyleRule.prototype);
    let decls = body || '';
    if (decls.includes('{')) { const all = decls; decls = ''; s.rules = bodyRules(all, sheet, rule, changed, t => { decls = t; }); }
    s.style = ruleStyle(decls, changed);
    return rule;
  }
  return Object.setPrototypeOf({ [KEY]: s }, C.prototype);
}
// What the engine reads of a rule: its source until script edits it. (Its
// `cssText` can say less: the longhands of `font: var(--f); line-height: 1`
// serialize as empty.)
function engineText(rule) {
  const { edited, text } = rule[KEY];
  return edited || (text.includes('{') && !text.endsWith('}')) ? rule.cssText : text;
}
function insertInto(rules, text, index, sheet, parent, changed, nested) {
  index = index === undefined ? 0 : index >>> 0;
  if (index > rules.length && parent) throw domErr('IndexSizeError', `Failed to execute 'insertRule' on '${parent.constructor.name}': the index ${index} must be less than or equal to the length of the rule list.`);
  if (index > rules.length) throw domErr('IndexSizeError', `Failed to execute 'insertRule': The index provided (${index}) is larger than the maximum index (${rules.length}).`);
  const parts = splitRules(stripComments(String(text)));
  if (parts.length !== 1 || (!parts[0].includes('{') && !/^@(import|namespace|charset|layer)\b/i.test(parts[0]))) throw domErr('SyntaxError', `Failed to execute 'insertRule': Failed to parse the rule '${text}'.`);
  rules.splice(index, 0, makeRule(parts[0], sheet, parent, changed, false, nested));
  changed();
  return index;
}
function deleteFrom(rules, index, changed, parent) {
  index >>>= 0;
  if (index >= rules.length && parent) throw domErr('IndexSizeError', `Failed to execute 'deleteRule' on '${parent.constructor.name}': the index ${index} is greater than the length of the rule list.`);
  if (index >= rules.length) throw domErr('IndexSizeError', `Failed to execute 'deleteRule': The index provided (${index}) is larger than the maximum index (${rules.length - 1}).`);
  rules.splice(index, 1);
  changed();
}
let sheetSeq = 0;
const dropped = new FinalizationRegistry(id => W.dropConstructed(id));
// Changed rules reach the page before anything reads styles or layout, at
// the latest after the script: a sheet built rule by rule is put together
// once. Until then the reading natives are the ones of `flushFirst`.
const dirtySheets = new Set(), dirtyAdopted = new Map();
const STYLE_READS = ['hit', 'rects', 'textRects', 'caretAt', 'hitTest', 'docSize', 'cs', 'csAll', 'selectionText', 'modifySelection', 'scrollInfo', 'svgTransform', 'focusTarget', 'offsets', 'overflowSize', 'setScroll', 'scrollInto'];
let direct = null;
function rulesPending() {
  if (direct) return;
  direct = {};
  for (const k of STYLE_READS) {
    direct[k] = N[k];
    N[k] = function flushFirst(...a) { flushSheets(); return N[k](...a); };
  }
  queueMicrotask(flushSheets);
}
I.flushSheets = () => flushSheets();
function flushSheets() {
  if (!direct) return;
  Object.assign(N, direct);
  direct = null;
  const adopting = [...dirtyAdopted];
  dirtyAdopted.clear();
  for (const [id, arr] of adopting) pushAdopted(id, arr);
  const list = [...dirtySheets];
  dirtySheets.clear();
  for (const s of list) {
    let text = s.constructed && s.disabled ? '' : s.rules.map(engineText).join('\n');
    // (The media of an element's sheet are its attribute's until script
    // changes the list.)
    const media = text === '' ? '' : s.constructed ? s.sheet.media.mediaText : s.ownMedia || '';
    if (media !== '') text = `@media ${media} {\n${text}\n}`;
    if (s.constructed) W.constructed(s.id, text);
    else if (s.owner != null) { s.modified = true; if (N.connected(s.owner)) W.override(s.owner, text); }
  }
}
function sheetState(sheet) { return sheet[KEY]; }
function ensureRules(s) {
  if (s.owner != null && s.kind === 'style') {
    const t = N.text(s.owner);
    if (t !== s.src) { s.src = t; s.rules = null; s.list = null; s.modified = false; }
  }
  if (s.rules) return s.rules;
  let text = s.src;
  if (s.kind === 'link') {
    const unread = () => domErr('SecurityError', "Failed to read the 'cssRules' property from 'CSSStyleSheet': Cannot access rules");
    // (What the document may not use, or not yet, script does not read.)
    if (s.owner != null && !W.linkSheet(s.owner)) throw unread();
    if (s.linkText === undefined) s.linkText = W.linkText(s.href, s.owner == null ? null : N.getAttr(s.owner, 'crossorigin'));
    if (s.linkText === null) throw unread();
    text = s.linkText;
  }
  s.rules = [];
  s.rules = splitRules(stripComments(text || '')).map(t => makeRule(t, s.sheet, null, s.changed, false));
  return s.rules;
}
class StyleSheet {
  constructor() { illegal(); }
  get type() { return 'text/css'; }
  get href() { return this[KEY].href ?? null; }
  get ownerNode() { const o = this[KEY].owner; return o == null ? null : wrap(o); }
  get parentStyleSheet() { return null; }
  get title() { return this[KEY].owner == null ? null : N.getAttr(this[KEY].owner, 'title'); }
  get media() { const s = this[KEY]; return s.media || (s.media = mediaList(s.owner == null ? s.mediaText : N.getAttr(s.owner, 'media'), text => { s.ownMedia = text; ensureRules(s); s.changed(); })); }
  set media(v) { this.media.mediaText = v; }
  get disabled() { return !!this[KEY].disabled; }
  set disabled(v) {
    const s = this[KEY];
    v = !!v;
    if (v === !!s.disabled) return;
    s.disabled = v;
    if (s.constructed) s.changed();
    else if (s.owner != null) W.sheetDisabled(s.owner, v);
  }
}
function newSheet(init) {
  const sheet = Object.create(CSSStyleSheet.prototype);
  const s = Object.assign({ sheet, rules: null, list: null, owner: null, kind: null, src: '', href: null, constructed: false, modified: false }, init);
  s.changed = () => { dirtySheets.add(s); rulesPending(); };
  sheet[KEY] = s;
  return sheet;
}
class CSSStyleSheet extends StyleSheet {
  constructor(opts) {
    const sheet = newSheet({ constructed: true, id: ++sheetSeq, rules: [], mediaText: opts && opts.media != null ? String(opts.media) : '', disabled: !!(opts && opts.disabled) });
    dropped.register(sheet, sheet[KEY].id);
    W.constructed(sheet[KEY].id, '');
    return sheet;
  }
  get cssRules() { const s = this[KEY]; ensureRules(s); return s.list || (s.list = ruleList(s.rules)); }
  get rules() { return this.cssRules; }
  get ownerRule() { return null; }
  insertRule(text, index) { const s = this[KEY]; return insertInto(ensureRules(s), text, index, this, null, s.changed); }
  deleteRule(index) { const s = this[KEY]; deleteFrom(ensureRules(s), index, s.changed); }
  addRule(sel, style, index) { const r = ensureRules(this[KEY]); this.insertRule(`${sel} { ${style ?? ''} }`, index === undefined ? r.length : index); return -1; }
  removeRule(index) { this.deleteRule(index ?? 0); }
  replaceSync(text) {
    const s = this[KEY];
    if (!s.constructed) throw domErr('NotAllowedError', "Failed to execute 'replaceSync' on 'CSSStyleSheet': Can't call replaceSync on non-constructed CSSStyleSheets.");
    s.rules.length = 0;
    for (const t of splitRules(stripComments(nstr(text)))) if (!/^@import\b/i.test(t)) s.rules.push(makeRule(t, this, null, s.changed, false));
    s.changed();
  }
  replace(text) {
    try { this.replaceSync(text); } catch (e) { return Promise.reject(e); }
    return Promise.resolve(this);
  }
}
function sheetOf(el) {
  const id = nid(el);
  // In the document, or in one made by `createHTMLDocument()` (Google's
  // CSS sanitizer parses rules through such a document's `<style>`).
  if (!N.connected(id) && el.getRootNode().nodeType !== 9) return null;
  const name = N.name(id);
  if (name === 'link' && !/(^|\s)stylesheet(\s|$)/i.test(N.getAttr(id, 'rel') || '')) return null;
  if (name === 'style' ? !W.styleAllowed(id) : W.linkSheet(id) === false) return null;
  return memo(el, 'sheet', () => newSheet(name === 'link'
    ? { owner: id, kind: 'link', href: N.resolve(N.getAttr(id, 'href') || '') ?? '' }
    : { owner: id, kind: 'style', src: N.text(id) }));
}
class StyleSheetList {
  constructor() { illegal(); }
  get length() { return this[KEY].length; }
  item(i) { return this[KEY][i] ?? null; }
}
Object.defineProperty(StyleSheetList.prototype, Symbol.iterator, { value: Array.prototype.values, writable: true, configurable: true });
function styleSheets(scope) {
  const list = W.sheetOwners(nid(scope)).map(id => sheetOf(wrap(id))).filter(Boolean);
  const l = Object.create(StyleSheetList.prototype);
  l[KEY] = list;
  list.forEach((s, i) => { l[i] = s; });
  return l;
}
// `adoptedStyleSheets`: an observable array per scope.
const adoptedOf = new Map();
function pushAdopted(id, arr) { W.adopt(id, arr.map(s => s[KEY].id)); }
function checkAdoptable(v) {
  if (!(v instanceof CSSStyleSheet) || !v[KEY].constructed) throw domErr('NotAllowedError', "Failed to set the 'adoptedStyleSheets' property: Can't adopt non-constructed stylesheets.");
}
function adopted(scope) {
  const id = nid(scope);
  let p = adoptedOf.get(id);
  if (!p) {
    const arr = [];
    const sync = () => { dirtyAdopted.set(id, arr); rulesPending(); };
    p = new Proxy(arr, {
      set(t, k, v) { if (typeof k === 'string' && /^\d+$/.test(k)) checkAdoptable(v); t[k] = v; sync(); return true; },
      deleteProperty(t, k) { delete t[k]; sync(); return true; },
    });
    adoptedOf.set(id, p);
  }
  return p;
}
// `CSS.registerProperty`: registrations live as `@property` rules in the
// reserved constructed sheet 0, which the page applies document-wide.
const registered = new Map();
const SYNTAX_TYPE = /^<(length|number|percentage|length-percentage|color|image|url|integer|angle|time|resolution|transform-function|custom-ident|transform-list|string)>[+#]?$/;
const RELATIVE_UNIT = /\d(em|rem|ex|rex|ch|rch|cap|rcap|ic|ric|lh|rlh|vw|vh|vi|vb|vmin|vmax|[sld]v[whib]|[sld]vmin|[sld]vmax|cq[whib]|cqmin|cqmax)\b|var\(/i;
function registerProperty(def) {
  const fail = m => { throw domErr('SyntaxError', `Failed to execute 'registerProperty' on 'CSS': ${m}`); };
  if (def == null || typeof def !== 'object') throw new TypeError("Failed to execute 'registerProperty' on 'CSS': parameter 1 is not of type 'PropertyDefinition'.");
  if (def.name === undefined) throw new TypeError("Failed to execute 'registerProperty' on 'CSS': Failed to read the 'name' property from 'PropertyDefinition': Required member is undefined.");
  if (def.inherits === undefined) throw new TypeError("Failed to execute 'registerProperty' on 'CSS': Failed to read the 'inherits' property from 'PropertyDefinition': Required member is undefined.");
  const name = String(def.name);
  const syntax = def.syntax === undefined ? '*' : String(def.syntax).trim();
  if (!/^--[^\s;{}()]+$/.test(name)) fail('The name provided is not a valid custom property name.');
  if (syntax !== '*' && !syntax.split('|').every(c => { c = c.trim(); return SYNTAX_TYPE.test(c) || /^-?[A-Za-z_][\w-]*$/.test(c); })) fail('The given syntax is not a valid syntax.');
  const initial = def.initialValue === undefined ? null : String(def.initialValue).trim();
  if (syntax !== '*') {
    if (initial === null) fail('An initial value must be provided if the syntax is not \'*\'');
    if (initial === '' || /^<(length|length-percentage|number|integer|angle|time|resolution)>/.test(syntax) && RELATIVE_UNIT.test(initial)) fail('The initial value provided is not computationally independent.');
  }
  if (registered.has(name)) throw domErr('InvalidModificationError', "Failed to execute 'registerProperty' on 'CSS': The name provided has already been registered.");
  registered.set(name, `@property ${name} { syntax: "${syntax.replace(/["\\]/g, '\\$&')}"; inherits: ${!!def.inherits};${initial === null ? '' : ` initial-value: ${initial};`} }`);
  W.constructed(0, [...registered.values()].join('\n'));
}
function setAdopted(scope, v) {
  const list = Array.from(v);
  for (const s of list) checkAdoptable(s);
  const p = adopted(scope);
  p.length = 0;
  p.push(...list);
}

// --- Web Animations ------------------------------------------------------------
// The style engine animates (`N.animate`): it gets each animation's keyframes
// and clock whenever script changes them. Here are the state machine, the
// events and the objects of CSS animations and transitions.
// The animations of an element with an effect or not over are kept by it: they
// go with it. `animated`: such elements, weakly (`document.getAnimations()`).
const ANIMS = Symbol('animations');
const animated = new Set();
const animatedGone = new FinalizationRegistry(ref => animated.delete(ref));
function animationSet(el) {
  let set = el[ANIMS];
  if (!set) {
    Object.defineProperty(el, ANIMS, { value: (set = new Set()) });
    set.ref = new WeakRef(el);
    animatedGone.register(el, set.ref);
  }
  return set;
}
const getComputedStyle = I.styleOf;
let animSeq = 0;
const lateTimer = (f, ms) => I.addTimer(f, ms, [], false);
class AnimationTimeline {
  constructor() { illegal(); }
  get currentTime() { if (!scrolls(this)) return N.now() - this[KEY]; const at = placeOf(this); return at && percent((at[0] - at[1]) / (at[2] - at[1]) * 100); }
  get duration() { return scrolls(this) ? percent(100) : null; }
}
class DocumentTimeline extends AnimationTimeline {
  constructor(options = {}) { return Object.assign(Object.create(new.target.prototype), { [KEY]: Number((options && options.originTime) || 0) }); }
}
const timeline = Object.create(DocumentTimeline.prototype);
timeline[KEY] = 0;
// Scroll timelines. The times of an animation on one are thousandths of a
// percent of it (`PART` to the percent): the time runs with the scrolling.
const PART = 1000;
const typed = () => { I.loadChunk('typed'); return I; };
const percent = v => new (typed().CSSUnitValue)(v, 'percent');
const pixels = v => new (typed().CSSUnitValue)(v, 'px');
const scrolls = t => !!t && typeof t[KEY] === 'object';
const AXES = ['block', 'inline', 'x', 'y'];
function scrollOptions(o, name) {
  const read = (k, m) => new TypeError(`Failed to construct '${name}': Failed to read the '${k}' property from '${name}Options': ${m}`);
  const element = (k, d) => { const v = o[k]; if (v === undefined) return d; if (v !== null && !I.isA(v, 1)) throw read(k, "Failed to convert value to 'Element'."); return v; };
  if (o === null || o === undefined) o = {};
  else if (typeof o !== 'object' && typeof o !== 'function') throw new TypeError(`Failed to construct '${name}': The provided value is not of type '${name}Options'.`);
  const axis = o.axis === undefined ? 'block' : String(o.axis);
  if (!AXES.includes(axis)) throw read('axis', `The provided value '${axis}' is not a valid enum value of type ScrollAxis.`);
  return { element, axis, inset: o.inset };
}
function insetText(v) {
  const bad = () => new TypeError("Failed to construct 'ViewTimeline': Invalid inset");
  if (v === undefined) return 'auto';
  const one = x => { if (typeof x === 'object' && x !== null) { if (!(x instanceof typed().CSSNumericValue)) throw bad(); } return String(x); };
  const text = v !== null && typeof v === 'object' && typeof v[Symbol.iterator] === 'function' ? [...v].map(one) : [one(v)];
  if (!text.length || text.length > 2 || !N.cssSupports(`(view-timeline-inset: ${text.join(' ')})`)) throw bad();
  return text.join(' ');
}
class ScrollTimeline extends AnimationTimeline {
  constructor(options = {}) {
    const o = scrollOptions(options, 'ScrollTimeline');
    return Object.assign(Object.create(new.target.prototype), { [KEY]: { source: o.element('source', document.scrollingElement), axis: o.axis, subject: undefined, inset: '' } });
  }
  get source() { const s = this[KEY]; if (s.subject === undefined) return s.source; const id = s.subject && s.subject.isConnected ? N.scrollerOf(nid(s.subject)) : null; return id === null ? null : id < 0 ? document.scrollingElement : wrap(id); }
  get axis() { return this[KEY].axis; }
}
class ViewTimeline extends ScrollTimeline {
  constructor(options) {
    if (!arguments.length) throw new TypeError("Failed to construct 'ViewTimeline': 1 argument required, but only 0 present.");
    const o = scrollOptions(options, 'ViewTimeline');
    return Object.assign(Object.create(new.target.prototype), { [KEY]: { source: null, axis: o.axis, subject: o.element('subject', null), inset: insetText(o.inset) } });
  }
  get subject() { return this[KEY].subject; }
  get startOffset() { const at = placeOf(this); return at && pixels(at[1]); }
  get endOffset() { const at = placeOf(this); return at && pixels(at[2]); }
}
// `[offset, start, end, from, to]` of a scroll timeline (px), or null.
function placeOf(t, from = '', to = '') {
  const s = t[KEY], view = s.subject !== undefined, el = view ? s.subject : s.source;
  if (!el || !el.isConnected) return null;
  const source = view ? N.scrollerOf(nid(el)) : el === document.scrollingElement ? -1 : nid(el);
  const at = N.timelineAt(source, s.axis, view ? nid(el) : -1, s.inset, from, to);
  return at.length && at[2] !== at[1] ? at : null;
}
// The same for an animation: now, and where its range begins and ends.
function spanOf(s) {
  const at = placeOf(s.timeline, rangeText(s.from), rangeText(s.to));
  if (!at) return null;
  const part = v => (v - at[1]) / (at[2] - at[1]) * 100 * PART;
  const span = { now: part(at[0]), from: part(at[3]), to: part(at[4]) };
  s.length = Math.max(0, span.to - span.from);
  return span;
}
const RANGES = ['none', 'cover', 'contain', 'entry', 'exit', 'entry-crossing', 'exit-crossing', 'scroll'];
const rangeText = r => (typeof r === 'string' ? r : `${r.name === 'none' ? '' : r.name + ' '}${r.offset}`);
const showRange = r => (typeof r === 'string' ? r : { rangeName: r.name, offset: r.offset });
// One end of `animation-range`, as script gives it.
function readRange(v, end, on) {
  const whole = () => percent(end ? 100 : 0);
  if (v === undefined) return 'normal';
  if (v !== null && typeof v === 'object') {
    if (v instanceof typed().CSSNumericValue) return { name: 'none', offset: v };
    const name = v.rangeName === undefined ? 'none' : String(v.rangeName);
    if (!RANGES.includes(name)) throw new TypeError(`${on}Failed to read the 'rangeName' property from 'TimelineRangeOffset': The provided value '${name}' is not a valid enum value of type TimelineRange.`);
    const offset = v.offset;
    if (offset !== undefined && !(offset instanceof I.CSSNumericValue)) throw new TypeError(`${on}Failed to read the 'offset' property from 'TimelineRangeOffset': Failed to convert value to 'CSSNumericValue'.`);
    return { name, offset: offset ?? whole() };
  }
  const text = String(v).trim().toLowerCase();
  if (text === 'normal') return text;
  if (!N.cssSupports(`(animation-range-start: ${text})`)) throw new TypeError(`${on}Animation range must be a name <length-percent> pair`);
  const [, name, rest] = /^([a-z][a-z-]*(?![\w(-]))?\s*(.*)$/s.exec(text);
  return { name: name || 'none', offset: rest ? typed().parseNumeric(rest) : whole() };
}
// The time of an animation's timeline (null: it has none now), its own time,
// and either as script sees it.
const clock = s => { if (!s.timeline) return null; if (!scrolls(s.timeline)) return N.now(); const at = spanOf(s); return at && at.now; };
const timeOf = a => { const s = a[KEY]; if (s.hold !== null) return s.hold; const now = s.start === null ? null : clock(s); return now === null ? null : (now - s.start) * s.rate; };
const shown = (s, v) => (v === null || !scrolls(s.timeline) ? v : percent(v / PART));
function readTime(s, v, name) {
  const fail = m => new TypeError(`Failed to set the '${name}' property on 'Animation': Invalid ${name}. ${m}`);
  const value = typeof v === 'object' && v instanceof typed().CSSNumericValue ? v[KEY] : null;
  if (scrolls(s.timeline)) {
    if (!value) throw fail(`Setting ${name} using absolute time values is not supported for progress based animations.`);
    if (value.unit !== 'percent') throw fail('CSSNumericValue must be a percentage for progress based animations.');
    return value.value * PART;
  }
  if (value) {
    if (!['number', 'ms', 's'].includes(value.unit)) throw fail('CSSNumericValue must be either a number or a time value for time based animations.');
    return value.unit === 's' ? value.value * 1000 : value.value;
  }
  v = Number(v);
  if (!Number.isFinite(v)) throw new TypeError(`Failed to set the '${name}' property on 'Animation': The provided double value is non-finite.`);
  return v;
}
// The timing of an animation in the units of its timeline: along a scroll
// timeline it takes the whole range, whatever its duration.
function timingOf(s) {
  const t = s.effect[KEY].timing;
  if (!scrolls(s.timeline)) return t;
  const all = s.length ?? 100 * PART;
  if (t.duration === 'auto') return Object.assign({}, t, { delay: 0, endDelay: 0, duration: t.iterations ? all / t.iterations : 0 });
  const end = endOf(t), k = end ? all / end : 0;
  return Object.assign({}, t, { delay: t.delay * k, endDelay: t.endDelay * k, duration: t.duration * k });
}
// The animations on scroll timelines follow them (`I.timelinesMoved`, after
// layouts and scrolling).
const following = new Set();
function follow(a) {
  const s = a[KEY];
  if (s.follows) return;
  s.follows = new WeakRef(a);
  following.add(s.follows);
  N.watchTimelines(true);
}
I.timelinesMoved = () => {
  for (const ref of [...following]) {
    const a = ref.deref(), s = a && a[KEY];
    if (s && scrolls(s.timeline) && (s.pending || a.playState !== 'idle')) { moved(a); continue; }
    following.delete(ref);
    if (s) s.follows = null;
  }
  if (!following.size) N.watchTimelines(false);
};
function moved(a) {
  const s = a[KEY], at = spanOf(s);
  if (!at) { changed(a, false); return; }
  if (s.auto && s.start !== null) s.start = s.rate < 0 ? at.to : at.from;
  if (s.pending) arrive(a); else settle(a, false);
  if (!s.run) changed(a, false);
}
const badAnim = (m, where = 'animate', on = 'Element') => new TypeError(`Failed to execute '${where}' on '${on}': ${m}`);
const TIMING = { delay: 0, direction: 'normal', duration: 'auto', easing: 'linear', endDelay: 0, fill: 'auto', iterationStart: 0, iterations: 1 };
function easingOf(v, fail) {
  const s = String(v).trim().toLowerCase();
  if (/^(var|env)\(/.test(s) || !N.cssSupports(`(animation-timing-function: ${s})`) || (N.easing(s, 0) ?? null) === null) throw fail(`'${v}' is not a valid value for easing`);
  return s;
}
function readTiming(o, into, fail) {
  const out = Object.assign({}, into);
  if (o == null) return out;
  if (typeof o !== 'object' && typeof o !== 'function') { o = { duration: o }; }
  const finite = (v, name) => { v = Number(v); if (!Number.isFinite(v)) throw fail(`Failed to read the '${name}' property from 'OptionalEffectTiming': The provided double value is non-finite.`); return v; };
  for (const k of ['delay', 'endDelay', 'iterationStart']) if (o[k] !== undefined) out[k] = finite(o[k], k);
  if (out.iterationStart < 0) throw fail('iterationStart must be non-negative.');
  if (o.iterations !== undefined) { out.iterations = Number(o.iterations); if (!(out.iterations >= 0)) throw fail('iterationCount must be non-negative.'); }
  if (o.duration !== undefined) {
    out.duration = typeof o.duration === 'string' && !/^[\d.+-]/.test(o.duration.trim()) ? o.duration : Number(o.duration);
    if (out.duration !== 'auto' && !(out.duration >= 0)) throw fail('duration must be non-negative or auto');
  }
  for (const [k, words] of [['direction', ['normal', 'reverse', 'alternate', 'alternate-reverse']], ['fill', ['none', 'forwards', 'backwards', 'both', 'auto']]]) {
    if (o[k] === undefined) continue;
    out[k] = String(o[k]);
    if (!words.includes(out[k])) throw fail(`Failed to read the '${k}' property from 'OptionalEffectTiming': The provided value '${out[k]}' is not a valid enum value of type ${k === 'fill' ? 'FillMode' : 'PlaybackDirection'}.`);
  }
  if (o.easing !== undefined) out.easing = easingOf(o.easing, fail);
  return out;
}
const COMPOSITE = ['replace', 'add', 'accumulate', 'auto'];
const compositeOf = (v, fail) => { v = String(v); if (!COMPOSITE.includes(v)) throw fail(`The provided value '${v}' is not a valid enum value of type CompositeOperationOrAuto.`); return v; };
const animProp = k => (k === 'cssOffset' ? 'offset' : k.startsWith('--') ? k : camelToProp(k));
const NOT_PROPS = new Set(['offset', 'easing', 'composite', 'computedOffset']);
// Script's keyframes: `[{ offset, easing, composite, css: [[key, value]…] }]`.
function readKeyframes(k, fail) {
  if (k == null) return [];
  if (typeof k !== 'object' && typeof k !== 'function') throw fail("parameter 1 is not of type 'object'.");
  const frames = [];
  const offset = v => { if (v == null) return null; v = Number(v); if (!Number.isFinite(v)) throw fail('The provided double value is non-finite.'); return v; };
  if (typeof k[Symbol.iterator] === 'function') {
    for (const f of k) {
      if (f != null && typeof f !== 'object') throw fail('Keyframes must be objects.');
      const o = f || {};
      frames.push({ offset: offset(o.offset), easing: o.easing === undefined ? 'linear' : easingOf(o.easing, fail), composite: o.composite === undefined ? 'auto' : compositeOf(o.composite, fail),
        css: Object.keys(o).filter(p => !NOT_PROPS.has(p)).map(p => [p, String(o[p])]) });
    }
  } else {
    // Every property has its own list, spread evenly.
    const at = new Map();
    for (const p of Object.keys(k)) {
      if (NOT_PROPS.has(p)) continue;
      const v = k[p], list = v != null && typeof v === 'object' && typeof v[Symbol.iterator] === 'function' ? [...v] : [v];
      list.forEach((x, i) => {
        const o = list.length === 1 ? 1 : i / (list.length - 1);
        if (!at.has(o)) at.set(o, []);
        at.get(o).push([p, String(x)]);
      });
    }
    const list = v => (v != null && typeof v === 'object' ? [...v] : [v]);
    const offsets = k.offset === undefined ? [] : list(k.offset).map(offset);
    const easings = k.easing === undefined ? ['linear'] : list(k.easing).map(e => easingOf(e, fail));
    const composites = k.composite === undefined ? ['auto'] : list(k.composite).map(c => compositeOf(c, fail));
    [...at.keys()].sort((a, b) => a - b).forEach((o, i) => frames.push({ offset: i < offsets.length ? offsets[i] : null, even: o, easing: easings[i % easings.length] ?? 'linear', composite: composites[i % composites.length] ?? 'auto', css: at.get(o) }));
  }
  let last = 0;
  for (const f of frames) {
    if (f.offset === null) continue;
    if (f.offset < 0 || f.offset > 1) throw fail('Offsets must be null or in the range [0,1].');
    if (f.offset < last) throw fail('Offsets must be monotonically non-decreasing.');
    last = f.offset;
  }
  // Frames without an offset spread between their neighbours.
  const n = frames.length, computed = frames.map(f => f.offset);
  if (n) {
    if (computed[n - 1] === null) computed[n - 1] = 1;
    if (computed[0] === null) computed[0] = 0;
    for (let i = 1; i < n; i++) {
      if (computed[i] !== null) continue;
      let j = i;
      while (computed[j] === null) j++;
      for (let q = i; q < j; q++) computed[q] = computed[i - 1] + (computed[j] - computed[i - 1]) * (q - i + 1) / (j - i + 1);
      i = j;
    }
  }
  frames.forEach((f, i) => { f.computed = computed[i]; });
  return frames;
}
const lengthOf = t => (t.duration === 'auto' ? 0 : t.duration);
const activeOf = t => (lengthOf(t) && t.iterations ? lengthOf(t) * t.iterations : 0);
const endOf = t => Math.max(0, t.delay + activeOf(t) + t.endDelay);
class AnimationEffect {
  constructor() { illegal(); }
  getTiming() { return Object.assign({}, this[KEY].timing); }
  getComputedTiming() {
    const { timing, anim } = this[KEY], s = anim && anim[KEY], local = anim ? timeOf(anim) : null;
    if (s && scrolls(s.timeline)) spanOf(s);
    const t = s ? timingOf(s) : timing, active = activeOf(t);
    const show = v => (s ? shown(s, v) : v);
    const out = Object.assign({}, timing, { duration: show(lengthOf(t)), fill: t.fill === 'auto' ? 'none' : t.fill, activeDuration: show(active), currentIteration: null, endTime: show(endOf(t)), localTime: show(local), progress: null });
    if (local === null) return out;
    const back = anim.playbackRate < 0, at = local - t.delay;
    const before = at < 0 || (back && at === 0), after = !before && (at > active || (!back && at === active));
    if ((before && !/^(backwards|both)$/.test(out.fill)) || (after && !/^(forwards|both)$/.test(out.fill))) return out;
    const time = before ? 0 : Math.min(at, active);
    const all = t.iterationStart + (lengthOf(t) ? time / lengthOf(t) : before ? 0 : t.iterations);
    const whole = after && all % 1 === 0 && time === active && t.iterations;
    let i = after && t.iterations === Infinity ? Infinity : Math.floor(all), p = all === Infinity ? t.iterationStart % 1 : all % 1;
    if (whole) { i -= 1; p = 1; }
    const odd = i !== Infinity && i % 2 === 1;
    if (t.direction === 'reverse' || (t.direction === 'alternate' && odd) || (t.direction === 'alternate-reverse' && !odd)) p = 1 - p;
    out.currentIteration = i;
    out.progress = N.easing(t.easing, p) ?? p;
    return out;
  }
  updateTiming(o) {
    const s = this[KEY];
    s.timing = readTiming(o, s.timing, m => badAnim(m, 'updateTiming', 'AnimationEffect'));
    if (s.anim) changed(s.anim, false);
  }
}
class KeyframeEffect extends AnimationEffect {
  constructor(target, keyframes, options) {
    if (target instanceof KeyframeEffect) { const o = target[KEY]; return makeEffect(o.target, o.frames, Object.assign({}, o.timing), o.pseudo, o.composite); }
    if (target != null && !I.isA(target, 1)) throw new TypeError("Failed to construct 'KeyframeEffect': parameter 1 is not of type 'Element'.");
    return readEffect(target, keyframes, options, m => new TypeError(`Failed to construct 'KeyframeEffect': ${m}`));
  }
  get target() { return this[KEY].target; }
  set target(v) { const s = this[KEY], a = s.anim; if (a) detach(a); s.target = v; if (a) changed(a, true); }
  get pseudoElement() { return this[KEY].pseudo; }
  set pseudoElement(v) { this[KEY].pseudo = v == null ? null : String(v); }
  get composite() { return this[KEY].composite; }
  set composite(v) { this[KEY].composite = compositeOf(v, m => new TypeError(m)); if (this[KEY].anim) changed(this[KEY].anim, true); }
  getKeyframes() {
    const s = this[KEY];
    if (s.run) return cssFrames(s.run);
    return s.frames.map(f => Object.assign({ offset: f.offset, easing: f.easing, composite: f.composite }, Object.fromEntries(f.css), { computedOffset: f.computed }));
  }
  setKeyframes(k) { const s = this[KEY]; s.frames = readKeyframes(k, m => badAnim(m, 'setKeyframes', 'KeyframeEffect')); if (s.anim) changed(s.anim, true); }
}
function makeEffect(target, frames, timing, pseudo = null, composite = 'replace') {
  const e = Object.create(KeyframeEffect.prototype);
  e[KEY] = { target: target ?? null, frames, timing, pseudo, composite, anim: null, run: null };
  return e;
}
function readEffect(target, keyframes, options, fail) {
  const frames = readKeyframes(keyframes, fail), o = typeof options === 'object' && options ? options : {};
  return makeEffect(target, frames, readTiming(options, TIMING, fail), o.pseudoElement == null ? null : String(o.pseudoElement), o.composite === undefined ? 'replace' : compositeOf(o.composite, fail));
}
// Of a CSS animation or transition: only what the rule says.
function cssFrames(run) {
  if (run.transition) return [];
  const own = run.pseudo && uaFrames(run);
  if (own) return own;
  const find = rules => { for (const r of [...rules].reverse()) { if (r instanceof CSSKeyframesRule && r.name === run.name) return r; const inner = r.cssRules && !(r instanceof CSSKeyframesRule) && find(r.cssRules); if (inner) return inner; } return null; };
  for (const sheet of [...styleSheets(document)].reverse()) {
    let rule = null;
    try { rule = find(sheet.cssRules); } catch (_) { continue; }
    if (rule) return [...rule.cssRules].flatMap(r => r.keyText.split(',').map(t => { const at = parseFloat(t) / 100; return Object.assign({ offset: at, easing: 'ease', composite: 'auto' }, Object.fromEntries([...r.style].map(p => [cssName(p), r.style.getPropertyValue(p)])), { computedOffset: at }); })).sort((a, b) => a.offset - b.offset);
  }
  return [];
}
// The browser's own keyframes of a view transition.
function uaFrames(run) {
  const frame = (offset, composite, values) => Object.assign({ offset, easing: 'ease', composite }, values, { computedOffset: offset });
  switch (run.name) {
    case '-ua-view-transition-fade-in': return [frame(0, 'auto', { opacity: '0' }), frame(1, 'replace', { opacity: '1' })];
    case '-ua-view-transition-fade-out': return [frame(0, 'replace', { opacity: '1' }), frame(1, 'auto', { opacity: '0' })];
    case '-ua-mix-blend-mode-plus-lighter': return [0, 1].map(at => frame(at, 'auto', { mixBlendMode: 'plus-lighter' }));
  }
  if (!run.name.startsWith('-ua-view-transition-group-anim-')) return null;
  const v = (I.wcN || (I.wcN = N.wc())).transitionPlaces(run.node);
  return v.length < 6 ? null : [0, 1].map(at => frame(at, at ? 'replace' : 'auto', { width: v[3 * at], transform: v[3 * at + 2], height: v[3 * at + 1], backdropFilter: 'none' }));
}
const cssName = p => (p.startsWith('--') ? p : p === 'float' ? 'cssFloat' : p === 'offset' ? 'cssOffset' : p.replace(/-([a-z])/g, (m, c) => c.toUpperCase()));

function newPromise(s, name) {
  let resolve, reject;
  s[name] = new Promise((a, b) => { resolve = a; reject = b; });
  s[name].catch(() => {});
  s[name + 'Is'] = { resolve, reject, settled: false };
}
class Animation extends EventTarget {
  constructor(effect = null, tl) {
    super();
    if (effect !== null && !(effect instanceof AnimationEffect)) throw new TypeError("Failed to construct 'Animation': parameter 1 is not of type 'AnimationEffect'.");
    const s = this[KEY] = { effect: null, timeline: tl === undefined ? timeline : tl, start: null, hold: null, rate: 1, nextRate: null, pending: null, timer: 0, seq: ++animSeq, id: '', replaced: 'active', shown: false, live: false, from: 'normal', to: 'normal', length: null, auto: false, follows: null, last: '' };
    newPromise(s, 'finished');
    newPromise(s, 'ready');
    s.readyIs.resolve(this);
    if (effect) { const old = effect[KEY].anim; if (old) old.effect = null; s.effect = effect; effect[KEY].anim = this; }
  }
  get id() { return this[KEY].id; }
  set id(v) { this[KEY].id = String(v); }
  get effect() { return this[KEY].effect; }
  set effect(v) {
    const s = this[KEY];
    if (v === s.effect) return;
    detach(this);
    if (s.effect) s.effect[KEY].anim = null;
    if (v) { const old = v[KEY].anim; if (old) old.effect = null; v[KEY].anim = this; }
    s.effect = v ?? null;
    changed(this, true);
  }
  get timeline() { return this[KEY].timeline; }
  set timeline(v) {
    const s = this[KEY], old = s.timeline;
    if (v !== null && v !== undefined && !(v instanceof AnimationTimeline)) throw new TypeError("Failed to set the 'timeline' property on 'Animation': Failed to convert value to 'AnimationTimeline'.");
    if (v === old) return;
    if (!scrolls(v) && !scrolls(old)) { s.timeline = v ?? null; changed(this, false); return; }
    const at = timeOf(this), end = endOfAnim(s), state = this.playState;
    s.timeline = v ?? null;
    if (state === 'idle') return;
    if (scrolls(v)) spanOf(s);
    s.start = null;
    s.hold = at === null || (scrolls(v) && state !== 'paused') ? null : (end && end !== Infinity ? at / end : 0) * endOfAnim(s);
    s.auto = true;
    if (state !== 'paused') wait(this, 'play');
    changed(this, false);
  }
  get rangeStart() { return showRange(this[KEY].from); }
  set rangeStart(v) { this[KEY].from = readRange(v, false, "Failed to set the 'rangeStart' property on 'Animation': "); if (scrolls(this[KEY].timeline)) moved(this); }
  get rangeEnd() { return showRange(this[KEY].to); }
  set rangeEnd(v) { this[KEY].to = readRange(v, true, "Failed to set the 'rangeEnd' property on 'Animation': "); if (scrolls(this[KEY].timeline)) moved(this); }
  get startTime() { const s = this[KEY]; return shown(s, s.start); }
  set startTime(v) {
    const s = this[KEY], at = timeOf(this);
    v = v == null ? null : readTime(s, v, 'startTime');
    s.auto = false;
    applyRate(s);
    s.start = v;
    if (v === null) s.hold = at;
    else if (s.rate !== 0) s.hold = null;
    ready(this);
    settle(this, true);
    changed(this, false);
  }
  get currentTime() {
    return shown(this[KEY], timeOf(this));
  }
  set currentTime(v) {
    const s = this[KEY];
    if (v == null) { if (this.currentTime !== null) throw new TypeError("Failed to set the 'currentTime' property on 'Animation': currentTime may not be changed from resolved to unresolved"); return; }
    seek(this, readTime(s, v, 'currentTime'));
  }
  get playbackRate() { return this[KEY].rate; }
  set playbackRate(v) {
    const s = this[KEY], at = timeOf(this);
    v = Number(v);
    if (!Number.isFinite(v)) throw new TypeError("Failed to set the 'playbackRate' property on 'Animation': The provided double value is non-finite.");
    s.nextRate = null;
    s.rate = v;
    if (at !== null) seek(this, at);
  }
  get pending() { return this[KEY].pending !== null; }
  get playState() {
    const s = this[KEY], at = timeOf(this), rate = s.nextRate ?? s.rate;
    if (at === null && !s.pending) return 'idle';
    if (s.pending === 'pause' || (s.start === null && s.pending !== 'play')) return 'paused';
    return at !== null && ((rate > 0 && at >= endOfAnim(s)) || (rate < 0 && at <= 0)) ? 'finished' : 'running';
  }
  get replaceState() { return this[KEY].replaced; }
  // How much of the whole active time is over.
  get overallProgress() {
    const s = this[KEY], at = timeOf(this);
    if (!s.effect || at === null) return null;
    const t = timingOf(s), { delay } = t, activeDuration = activeOf(t), endTime = endOf(t);
    if (activeDuration === Infinity) return 0;
    if (endTime === 0) return at < 0 ? 0 : 1;
    return activeDuration === 0 ? (at < delay ? 0 : 1) : Math.min(Math.max((at - 0) / endTime, 0), 1);
  }
  get ready() { return this[KEY].ready; }
  get finished() { return this[KEY].finished; }
  play() { play(this, true); }
  pause() {
    const s = this[KEY];
    if (s.pending === 'pause' || this.playState === 'paused') return;
    let at = timeOf(this);
    if (scrolls(s.timeline) && at !== null && s.hold === null) {
      // It stops where the next frame finds it.
      applyRate(s);
      wait(this, 'pause');
      changed(this, false);
      return;
    }
    if (at === null) at = s.rate < 0 ? endOfAnim(s) : 0;
    if (at === Infinity) throw domErr('InvalidStateError', "Failed to execute 'pause' on 'Animation': Cannot play reversed Animation with infinite target effect end.");
    s.hold = at;
    applyRate(s);
    s.start = null;
    wait(this, 'pause');
    settle(this, false);
    changed(this, false);
  }
  finish() {
    const s = this[KEY];
    applyRate(s);
    const end = endOfAnim(s);
    if (s.rate === 0) throw domErr('InvalidStateError', "Failed to execute 'finish' on 'Animation': Cannot finish Animation with a playbackRate of 0.");
    if (s.rate > 0 && end === Infinity) throw domErr('InvalidStateError', "Failed to execute 'finish' on 'Animation': Cannot finish Animation with an infinite target effect end.");
    const to = s.rate > 0 ? end : 0;
    s.hold = to;
    const now = clock(s);
    s.start = now === null ? null : now - to / s.rate;
    s.auto = false;
    ready(this);
    settle(this, true, true);
    changed(this, false);
  }
  cancel() {
    const s = this[KEY];
    if (this.playState !== 'idle') {
      if (s.pending) { s.pending = null; I.clearTimer(s.readyTimer); if (!s.readyIs.settled) s.readyIs.reject(abort()); newPromise(s, 'ready'); s.readyIs.settled = true; s.readyIs.resolve(this); }
      if (s.finishedIs.settled !== true) s.finishedIs.reject(abort());
      newPromise(s, 'finished');
      const e = new AnimationPlaybackEvent('cancel', { timelineTime: shown(s, clock(s)) });
      lateTimer(() => dispatch(this, e), 0);
    }
    s.hold = s.start = null;
    I.clearTimer(s.timer);
    detach(this);
  }
  reverse() {
    const s = this[KEY], old = s.nextRate;
    s.nextRate = -(s.nextRate ?? s.rate);
    try { play(this, true); } catch (e) { s.nextRate = old; throw e; }
  }
  updatePlaybackRate(v) {
    const s = this[KEY], at = timeOf(this), was = this.playState;
    v = Number(v);
    if (!Number.isFinite(v)) throw new TypeError("Failed to execute 'updatePlaybackRate' on 'Animation': The provided double value is non-finite.");
    s.nextRate = v;
    if (s.pending) return;
    if (was === 'idle' || was === 'paused') applyRate(s);
    else if (was === 'finished') { s.start = v === 0 ? null : clock(s) - at / v; applyRate(s); settle(this, false); changed(this, false); }
    else play(this, false);
  }
  persist() { this[KEY].replaced = 'persisted'; changed(this, false); }
  commitStyles() {
    const s = this[KEY], e = s.effect && s.effect[KEY], el = e && e.target;
    if (!el) return;
    if (e.pseudo || !el.style) throw domErr('NoModificationAllowedError', "Failed to execute 'commitStyles' on 'Animation': Animation not associated with a styled element");
    if (!el.isConnected || !N.rects(nid(el)).length && getComputedStyle(el).display === 'none') throw domErr('InvalidStateError', "Failed to execute 'commitStyles' on 'Animation': Target element is not rendered.");
    const names = s.run ? (s.run.transition ? [s.run.name] : cssFrames(s.run).flatMap(f => Object.keys(f).filter(k => !NOT_PROPS.has(k)).map(animProp))) : e.frames.flatMap(f => f.css.map(([k]) => animProp(k)));
    const now = getComputedStyle(el), values = [...new Set(names)].map(p => [p, now.getPropertyValue(p)]);
    for (const [p, v] of values) if (v) el.style.setProperty(p, v);
  }
}
function seek(a, v) {
  const s = a[KEY], now = clock(s);
  s.auto = false;
  if (s.hold !== null || s.start === null || s.rate === 0 || now === null) s.hold = v;
  else s.start = now - v / s.rate;
  if (s.pending === 'pause') { s.start = null; s.hold = v; ready(a); }
  settle(a, true);
  changed(a, false);
}
const abort = () => domErr('AbortError', 'The user aborted a request.');
getters(Animation.prototype, Object.fromEntries(['finish', 'cancel', 'remove'].map(type => ['on' + type, [function () { return I.getHandler(this, type); }, function (f) { I.setHandler(this, type, f); }]])));
const endOfAnim = s => (scrolls(s.timeline) ? s.length ?? (spanOf(s), s.length ?? 0) : s.run ? (s.run.delay + s.run.duration * s.run.iterations) * 1000 : s.effect ? endOf(s.effect[KEY].timing) : 0);
function applyRate(s) { if (s.nextRate !== null) { s.rate = s.nextRate; s.nextRate = null; } }
function play(a, rewind) {
  const s = a[KEY], wasPausing = s.pending === 'pause';
  const rate = s.nextRate ?? s.rate, end = endOfAnim(s), at = timeOf(a);
  if (scrolls(s.timeline)) {
    // It goes where the timeline is, once that is known.
    if (s.start !== null && s.hold === null && s.nextRate === null && !wasPausing) return;
    s.start = s.hold = null;
    s.auto = true;
    s.replaced = s.replaced === 'removed' ? 'active' : s.replaced;
    wait(a, 'play');
    changed(a, true);
    return;
  }
  let hold = s.hold;
  const stopped = s.start === null;
  if (rewind && (at === null || (rate >= 0 && (at < 0 || at >= end)) || (rate < 0 && (at <= 0 || at > end)))) {
    if (rate < 0 && end === Infinity) throw domErr('InvalidStateError', `Failed to execute '${s.nextRate === null ? 'play' : 'reverse'}' on 'Animation': Cannot play reversed Animation with infinite target effect end.`);
    hold = rate >= 0 ? 0 : end;
  } else if (at === null) hold = 0;
  else if (s.nextRate !== null) hold = at;
  if (hold === null && !wasPausing && !stopped && s.nextRate === null) return;
  if (hold !== null) s.start = null;
  s.hold = hold;
  s.replaced = s.replaced === 'removed' ? 'active' : s.replaced;
  wait(a, 'play');
  settle(a, false);
  changed(a, true);
}
// What `play()` and `pause()` asked for happens with the next frame.
function wait(a, what) {
  const s = a[KEY];
  if (s.pending) I.clearTimer(s.readyTimer);
  else newPromise(s, 'ready');
  s.pending = what;
  s.asked = N.now();
  s.readyTimer = lateTimer(() => arrive(a), 0);
}
function arrive(a) {
  const s = a[KEY], at = scrolls(s.timeline) ? spanOf(s) : null;
  // (An inactive timeline keeps it waiting.)
  if (scrolls(s.timeline)) { follow(a); if (!at) { if (s.pending === 'play') s.start = 0; return; } }
  applyRate(s);
  if (s.pending === 'play') {
    if (at && s.auto) { s.start = s.rate < 0 ? at.to : at.from; s.hold = null; }
    else if (s.hold !== null) { const asked = at ? at.now : s.asked; s.start = s.rate === 0 ? asked : asked - s.hold / s.rate; if (s.rate !== 0) s.hold = null; }
  }
  if (at && s.pending === 'pause' && s.start !== null) { s.hold = (at.now - s.start) * s.rate; s.start = null; }
  ready(a);
  settle(a, false);
  if (at) changed(a, false); else schedule(a);
}
function ready(a) {
  const s = a[KEY];
  if (!s.pending) return;
  s.pending = null;
  I.clearTimer(s.readyTimer);
  s.readyIs.settled = true;
  s.readyIs.resolve(a);
}
// "Update an animation's finished state".
function settle(a, seeked, sync) {
  const s = a[KEY], end = endOfAnim(s);
  const now = s.start === null || !s.timeline ? null : clock(s);
  if (now !== null && !s.pending && s.rate !== 0) {
    const at = seeked && s.hold !== null ? s.hold : (now - s.start) * s.rate;
    if (s.rate > 0 && at >= end) s.hold = seeked ? at : end;
    else if (s.rate < 0 && at <= 0) s.hold = seeked ? at : 0;
    else { if (seeked && s.hold !== null) s.start = now - s.hold / s.rate; s.hold = null; }
  }
  const done = a.playState === 'finished';
  if (done && !s.finishedIs.settled) {
    s.finishedIs.settled = 'soon';
    const go = () => {
      if (s.finishedIs.settled !== 'soon') return;
      if (a.playState !== 'finished') { s.finishedIs.settled = false; return; }
      s.finishedIs.settled = true;
      s.finishedIs.resolve(a);
      const e = new AnimationPlaybackEvent('finish', { currentTime: a.currentTime, timelineTime: shown(s, clock(s)) });
      lateTimer(() => dispatch(a, e), 0);
      if (!s.run) { if (!fills(s)) detach(a, scrolls(s.timeline)); else replaceOthers(a); }
    };
    if (sync) go(); else queueMicrotask(go);
  } else if (!done && s.finishedIs.settled) {
    if (s.finishedIs.settled === true) newPromise(s, 'finished');
    s.finishedIs.settled = false;
  }
}
const fills = s => { const t = s.effect && s.effect[KEY].timing; return !!t && (t.fill === 'both' || t.fill === (s.rate < 0 ? 'backwards' : 'forwards')); };
// Wake up when it finishes.
function schedule(a) {
  const s = a[KEY];
  I.clearTimer(s.timer);
  if (scrolls(s.timeline)) return follow(a);
  if (s.start === null || s.pending || s.rate === 0 || s.hold !== null) return;
  const at = timeOf(a), left = s.rate > 0 ? (endOfAnim(s) - at) / s.rate : at / -s.rate;
  if (Number.isFinite(left)) s.timer = lateTimer(() => { settle(a, false); schedule(a); }, Math.max(0, Math.ceil(left)));
}
const PSEUDO_BOXES = /^::?(?:before|after|marker|first-letter|first-line|placeholder|backdrop)$/;
// Tell the style engine about the animation as it is now.
function changed(a, frames) {
  const s = a[KEY];
  if (s.run) return steer(a);
  schedule(a);
  const e = s.effect && s.effect[KEY], state = a.playState, scrolled = scrolls(s.timeline), time = timeOf(a);
  if (!e || !e.target || state === 'idle' || (scrolled && time === null) || s.replaced === 'removed' || (state === 'finished' && !fills(s))) {
    if (state === 'finished' && e && e.target && !s.finishedIs.settled) return;
    return detach(a, state !== 'idle' && (scrolled || state !== 'finished'));
  }
  const boxed = PSEUDO_BOXES.test(e.pseudo ?? ''), pseudo = boxed ? '::' + e.pseudo.replace(/^:+/, '') : '';
  const id = e.pseudo && !boxed ? (I.wcN || (I.wcN = N.wc())).pseudoNode(nid(e.target), e.pseudo) : nid(e.target), t = timingOf(s);
  if (s.live && s.live !== e.target) detach(a);
  s.live = e.target;
  s.node = id;
  s.box = pseudo;
  const set = animationSet(e.target);
  set.add(a);
  animated.add(set.ref);
  if (id < 0 || !e.frames.length) return;
  const css = f => f.css.map(([k, v]) => `${animProp(k)}:${v}`).join(';');
  const list = frames || !s.shown ? e.frames.map(f => [f.computed, css(f), f.easing, (f.composite === 'auto' ? e.composite : f.composite) !== 'replace']) : undefined;
  const forever = v => (v === Infinity ? 3.2e7 : v / 1000);
  const stands = scrolled || s.start === null && s.pending !== 'play' || s.hold !== null && s.pending !== 'play';
  if (scrolled) {
    const key = `${time} ${s.length}`;
    if (!list && key === s.last) return;
    s.last = key;
  }
  N.animate(id, s.seq, list, [forever(lengthOf(t)), t.delay / 1000, t.iterations, t.iterationStart, time / 1000, s.nextRate ?? s.rate], [t.direction, t.fill === 'auto' ? 'none' : t.fill, t.easing, stands ? 'paused' : 'running', pseudo]);
  s.shown = true;
}
// It has no effect any more; `known`: `getAnimations()` still has it.
function detach(a, known) {
  const s = a[KEY], el = s.live;
  if (!el || s.run) return;
  if (s.shown) { s.shown = false; N.animateStop(s.node, s.seq, s.box); }
  if (known) return;
  s.live = false;
  const set = el[ANIMS];
  if (set.delete(a) && !set.size) animated.delete(set.ref);
}
// A filled animation below another one that sets the same properties has
// nothing left to show: browsers remove it.
function replaceOthers(top) {
  const s = top[KEY], set = s.effect[KEY].target[ANIMS];
  if (!set) return;
  const props = a => new Set(a[KEY].effect[KEY].frames.flatMap(f => f.css.map(([k]) => animProp(k))));
  const over = new Set();
  for (const a of [...set].sort((x, y) => y[KEY].seq - x[KEY].seq)) {
    const o = a[KEY], own = props(a);
    if (o.finishedIs.settled !== true) continue;
    if (o.replaced === 'active' && own.size && [...own].every(p => over.has(p))) {
      o.replaced = 'removed';
      detach(a);
      const e = new AnimationPlaybackEvent('remove', { currentTime: a.currentTime, timelineTime: shown(o, clock(o)) });
      lateTimer(() => dispatch(a, e), 0);
    } else if (o.effect[KEY].composite === 'replace') for (const p of own) over.add(p);
  }
}
function animate(el, keyframes, options) {
  if (!arguments.length || arguments.length < 2) throw badAnim('1 argument required, but only 0 present.');
  const effect = readEffect(el, keyframes, options, badAnim), o = typeof options === 'object' && options ? options : {};
  const a = new Animation(effect, o.timeline === undefined ? timeline : o.timeline), s = a[KEY];
  const on = "Failed to execute 'animate' on 'Element': ";
  s.from = readRange(o.rangeStart, false, on);
  s.to = readRange(o.rangeEnd, true, on);
  if (o.id != null) a.id = o.id;
  if (s.timeline) play(a, true);
  return a;
}

// CSS animations and transitions: their run (`I.cssRuns`) keeps the time.
class CSSAnimation extends Animation { constructor() { illegal(); } get animationName() { return this[KEY].run.name; } }
class CSSTransition extends Animation { constructor() { illegal(); } get transitionProperty() { return this[KEY].run.name; } }
function cssAnimation(run) {
  if (run.js) return run.js.animation;
  const a = new Animation(null), s = a[KEY];
  const style = getComputedStyle(run.el, run.pseudo), easing = style[run.transition ? 'transitionTimingFunction' : 'animationTimingFunction'];
  const frames = [], timing = Object.assign({}, TIMING, { duration: run.duration * 1000, delay: run.delay * 1000, iterations: run.iterations, fill: run.transition ? 'backwards' : style.animationFillMode.split(',')[0], easing: run.transition ? easing.split(/,(?![^(]*\))/)[0] : 'linear' });
  s.effect = makeEffect(run.el, frames, timing, run.pseudo);
  s.effect[KEY].anim = a;
  s.effect[KEY].run = s.run = run;
  if (run.driven) runsAlong(s, run);
  const along = scrolls(s.timeline);
  if (along && !run.duration) timing.duration = 'auto';
  const sync = () => { if (along) { const at = spanOf(s); s.auto = true; s.start = at && run.paused === null ? at.from : null; s.hold = at && run.paused !== null ? s.hold ?? at.now - at.from : null; return; } const at = run.time(); if (run.paused === null) { s.start = run.start; s.hold = null; } else { s.start = null; s.hold = at; } };
  sync();
  run.js = {
    animation: Object.setPrototypeOf(a, (run.transition ? CSSTransition : CSSAnimation).prototype),
    ended() { s.hold = endOfAnim(s); settle(a, false); },
    canceled() { if (s.finishedIs.settled !== true) { s.finishedIs.reject(abort()); newPromise(s, 'finished'); } s.start = s.hold = null; },
    retimed() { Object.assign(timing, { duration: along && !run.duration ? 'auto' : run.duration * 1000, delay: run.delay * 1000, iterations: run.iterations }); sync(); },
  };
  if (along) { follow(a); settle(a, false); }
  return a;
}
// The timeline and range the style gives a CSS animation.
function runsAlong(s, run) {
  const style = getComputedStyle(run.el, run.pseudo), k = style.animationName.split(',').findIndex(n => n.trim() === run.name);
  const item = p => { const list = String(style[p] || 'normal').split(/,(?![^(]*\))/); return list[Math.max(k, 0) % list.length].trim(); };
  const named = item('animationTimeline');
  if (named === 'none') s.timeline = null;
  const [source, axis, subject, inset] = N.cssTimeline(run.node, run.name);
  if (source === undefined) return;
  const view = subject !== '-1';
  s.timeline = Object.assign(Object.create((view ? ViewTimeline : ScrollTimeline).prototype), { [KEY]: {
    source: source === '-1' ? document.scrollingElement : wrap(Number(source)), axis: /\b(?:block|inline|x|y)\b/.exec(named)?.[0] ?? axis, subject: view ? wrap(Number(subject)) : undefined, inset } });
  s.from = readRange(item('animationRangeStart'), false, '');
  s.to = readRange(item('animationRangeEnd'), true, '');
}
// Script changed the object of a run: take over its state.
function steer(a) {
  const s = a[KEY], run = s.run, id = run.node;
  if (run.over) return;
  const tell = (what, to = 0) => N.motionControl(id, run.name, run.transition, what, to, run.pseudo);
  const state = a.playState, at = timeOf(a), along = scrolls(s.timeline);
  if (state === 'idle') return tell('cancel');
  if (!along) tell('seek', at / 1000);
  const paused = state === 'paused';
  if (paused !== (run.paused !== null)) tell(paused ? 'pause' : 'run');
  run.paused = paused ? at : null;
  if (along) return;
  run.start = N.now() - at;
  const due = [];
  run.step(run, at, due);
  if (due.length) lateTimer(() => { for (const f of due) f(); }, 0);
}
const cancelScripted = Animation.prototype.cancel;
defineProps(Animation.prototype, { cancel() {
  const s = this[KEY];
  if (s.run && !s.run.over) N.motionControl(s.run.node, s.run.name, s.run.transition, 'cancel', 0, s.run.pseudo);
  cancelScripted.call(this);
} });

const running = a => a.playState !== 'idle' && a[KEY].replaced !== 'removed' && (a.playState !== 'finished' || fills(a[KEY]));
const bySeq = (a, b) => a[KEY].seq - b[KEY].seq;
const cssOf = node => I.cssRuns(node).sort((a, b) => b.transition - a.transition || a.seq - b.seq).map(cssAnimation);
function animationsOf(el, options) {
  const id = nid(el), out = [...cssOf(id), ...[...(el[ANIMS] || [])].filter(running).sort(bySeq)];
  if (options && options.subtree) {
    out.push(...I.cssRuns(undefined).filter(r => r.pseudo && r.el === el).map(cssAnimation));
    for (const n of N.byTag(id, '*')) out.push(...animationsOf(wrap(n)));
    return out;
  }
  return out.filter(a => !a.effect || !a.effect.pseudoElement);
}
// Whether an animation of a pseudo-element that `own` accepts has not ended.
I.pseudoPlays = own => [...animated].some(ref => { const el = ref.deref(); return el && [...el[ANIMS]].some(a => own(a[KEY].effect?.[KEY].pseudo) && (a.pending || ['running', 'paused'].includes(a.playState))); });
// `DocumentOrShadowRoot.getAnimations()`.
function subtreeAnimations(root) {
  const inside = a => { const el = a.effect && a.effect.target; return !!el && el.getRootNode() === root; };
  return [...cssOf(undefined), ...[...animated].flatMap(ref => { const el = ref.deref(); return el ? [...el[ANIMS]] : []; }).filter(running).sort(bySeq)].filter(inside);
}
defineProps(I.ours.Document.prototype, { getAnimations() { return subtreeAnimations(this); } });
defineProps(ShadowRoot.prototype, { getAnimations() { return subtreeAnimations(this); } });

// --- iframe windows -----------------------------------------------------------
// Same-origin frames are real child realms in this runtime (separate
// QuickJS context, same heap), so `contentWindow` is the child's global and
// `contentDocument` its document. Frames of another origin run on their own
// thread: only the cross-origin members of a window exist here. Either way
// it is the same object for as long as the frame is there
// (`N.becomeWindow`), whatever document it shows.
// Cross-realm `postMessage` payload: the structured-clone wire (ports in
// `transfer` move through the hub, buffers are detached).
function msgWire(v, target, transfer) {
  let list = transfer;
  if (target && typeof target === 'object') list = target.transfer === undefined ? transfer : target.transfer;
  I.loadChunk('worker');
  return I.packMessage(v, list, "'postMessage' on 'Window'", null);
}
// `targetOrigin`: '*', '/' (same origin) or a URL whose origin must match.
function msgTarget(t) {
  t = t == null ? '*' : typeof t === 'object' ? (t.targetOrigin === undefined ? '/' : String(t.targetOrigin)) : String(t);
  if (t === '*' || t === '/') return t;
  try { return new URL(t).origin; }
  catch (_) { throw domErr('SyntaxError', `Failed to execute 'postMessage' on 'Window': Invalid target origin '${t}' in a call to 'postMessage'.`); }
}
function frameWindowById(id) {
  const el = wrap(id);
  return el ? frameWindow(el) : null;
}
// --- windows of other origins -------------------------------------------------
// What Chrome shows of a window to script of another origin. The members act
// for the document whose script uses them (`N.context…`), whichever realm made
// the window; so do the errors.
const WINDOW_KEYS = ['window', 'self', 'location', 'closed', 'frames', 'length', 'top', 'opener', 'parent', 'blur', 'close', 'focus', 'postMessage', 'then'];
const LOCATION_KEYS = ['href', 'replace', 'then'];
const SHOWN_SYMBOLS = [Symbol.toStringTag, Symbol.hasInstance, Symbol.isConcatSpreadable];
const isIndex = k => typeof k === 'string' && /^(0|[1-9]\d{0,9})$/.test(k);
const refusal = () => `Blocked a frame with origin "${N.callerOrigin()}" from accessing a cross-origin frame.`;
const denied = message => N.callerError('SecurityError', message);
// Access to member `k` of the window of `id` or its Location.
function noAccess(id, iface, k, set) {
  const what = typeof k === 'symbol' ? 'a named property' : isIndex(k) ? `an indexed property [${k}]` : `a named property '${k}'`;
  const why = N.contextClosed(id) ? 'An attempt was made to break through the security policy of the user agent.' : refusal();
  return denied(`Failed to ${set ? `set ${what} on` : `read ${what} from`} '${iface}': ${why}`);
}
// The proxy with these `members` (an object literal) and no more; `more(k)`: a
// descriptor of others it has.
function shownTo(id, iface, keys, members, more, set) {
  const target = Object.create(null);
  const shapes = Object.getOwnPropertyDescriptors(members);
  for (const k of keys) {
    const d = k === 'then' ? { value: undefined } : shapes[k];
    d.enumerable = false; d.configurable = true;
    if ('value' in d) d.writable = false;
    Object.defineProperty(target, k, d);
  }
  for (const k of SHOWN_SYMBOLS) Object.defineProperty(target, k, { value: undefined, configurable: true });
  const all = [...keys, ...SHOWN_SYMBOLS], own = k => all.includes(k), deny = () => { throw denied(refusal()); };
  return new Proxy(target, {
    get(t, k) {
      if (own(k)) { const d = Reflect.getOwnPropertyDescriptor(t, k); if (d.get || !d.set) return d.get ? d.get() : d.value; }
      const d = more(k);
      if (d) return d.value;
      throw noAccess(id, iface, k);
    },
    set(t, k, v) {
      if (!set(k, v)) throw noAccess(id, iface, k, true);
      return true;
    },
    has(t, k) { return own(k) || !!more(k) || deny(); },
    getOwnPropertyDescriptor(t, k) {
      const d = Reflect.getOwnPropertyDescriptor(t, k) || more(k);
      if (d) return d;
      throw noAccess(id, iface, k);
    },
    ownKeys() { return [...more.indices(), ...all]; },
    getPrototypeOf() { return null; },
    setPrototypeOf(t, proto) { return proto === null || deny(); },
    defineProperty: deny, deleteProperty: deny, preventExtensions: deny,
  });
}
const noMore = () => undefined;
noMore.indices = () => [];
function foreignWindow(id, win) {
  let p, location;
  const link = which => { const to = N.contextLink(id, which); return to < 0 ? null : windowOf(to); };
  const go = (v, replace) => {
    v = String(v);
    const failed = replace ? "Failed to execute 'replace' on 'Location': " : "Failed to set a named property 'href' on 'Location': ";
    const done = N.contextGo(id, v, replace);
    if (done === 1) throw denied(`${failed}The current window does not have permission to navigate the target frame to '${N.resolve(v) ?? v}'.`);
    if (done === 2) throw N.callerError('SyntaxError', `${failed}'${v}' is not a valid URL.`);
  };
  const members = {
    get window() { return p; }, get self() { return p; }, get frames() { return p; },
    get location() { return location ??= shownTo(id, 'Location', LOCATION_KEYS, { set href(url) { go(url, false); }, replace(url) { go(url, true); } }, noMore, (k, v) => k === 'href' && (go(v, false), true)); },
    set location(url) { go(url, false); },
    get closed() { return N.contextClosed(id); },
    get length() { return N.contextFrames(id).length; },
    get top() { return link(1); }, get opener() { return link(2); }, get parent() { return link(0) ?? (N.contextClosed(id) ? null : p); },
    blur() {}, close() { N.contextClose(id); }, focus() {
      N.contextFocus(id);
      for (const el of document.querySelectorAll('iframe, frame')) if (N.frameContext(el[ID]) === id) I.frameFocused(el[ID]);
    },
    postMessage(message, ...[targetOrigin, transfer]) {
      if (!arguments.length) throw new TypeError("Failed to execute 'postMessage' on 'Window': 1 argument required, but only 0 present.");
      N.contextPost(id, msgWire(message, targetOrigin, transfer), msgTarget(targetOrigin));
    },
  };
  // Its frames, by index and name.
  const more = k => {
    if (typeof k !== 'string') return undefined;
    const to = isIndex(k) ? N.contextFrames(id)[k] ?? -1 : N.contextFrame(id, k);
    return to < 0 ? undefined : { value: windowOf(to), writable: false, enumerable: isIndex(k), configurable: true };
  };
  more.indices = () => N.contextFrames(id).map((_, i) => String(i));
  p = shownTo(id, 'Window', WINDOW_KEYS, members, more, (k, v) => k === 'location' && (go(v, false), true));
  if (win) { N.becomeWindow(win, p); p = win; }
  return p;
}
// The window of the browsing context `id`, one object wherever script gets it.
function windowOf(id, win) {
  if (id === N.context()) return G;
  let w = N.windowOf(id);
  if (w === undefined) { w = foreignWindow(id, win); N.keepWindow(id, w); }
  return w;
}
I.windowOf = id => windowOf(id);
// It shows a document of another origin now, in what script has as `win`.
I.windowLeft = (id, win) => { foreignWindow(id, win); };
// `document.open()`/`write()`/`close()` of this document after its
// own parse: a script-created parser (`docwrite.rs`). Written inline
// scripts run inside `write`, an external one holds the parser until it
// ran (its `load`/`error`); `close()` with everything parsed fires
// DOMContentLoaded, `load` and the `<iframe>`'s `load`, as in browsers.
I.docOpen = () => {
  if (!N.docOpenable()) return;
  sheetsPending.clear();
  heldScript = -1;
  replaceChildrenWith(0, () => N.docOpen());
  // Listeners and handlers of the document and window go too.
  for (const t of [document, G]) for (const k of [I.LS, Symbol.for('lumen.handlers')]) if (t[k]) t[k].clear();
};
I.docWrite = (s, open) => {
  if (open) I.docOpen();
  docPump(N.docFeed(s));
};
I.docClose = () => { N.docClose(); docPump(-1); };
// Parse what is complete (`limit` bytes for a nested write, -1: all).
function docPump(limit) {
  while (limit !== 0) {
    const r = N.docStep(limit);
    if (!r) break;
    if (limit > 0) limit -= r[0];
    I.mark(); I.dirty();
    if (I.ceUpgrade) I.ceUpgrade(0);
    for (const id of r[4]) docSheet(wrap(id));
    if (r[1] < 0) continue;
    if (r[2]) { docBlock(wrap(r[1])); break; }
    if (r[3]) {
      // A style sheet still loading holds inline scripts (Chrome's
      // script-blocking style sheets).
      if (sheetsPending.size) { N.docHold(r[1]); heldScript = r[1]; break; }
      N.docRun(r[1], report);
    }
  }
  if (N.docDone()) docFinish();
}
const sheetsPending = new Set();
let heldScript = -1;
function docSheet(l) {
  sheetsPending.add(l);
  const done = () => {
    I.unlisten.call(l, 'load', done); I.unlisten.call(l, 'error', done);
    sheetsPending.delete(l);
    if (sheetsPending.size || heldScript < 0) return;
    const id = heldScript;
    heldScript = -1;
    queueMicrotask(() => { N.docUnblock(id); N.docRun(id, report); docPump(-1); });
  };
  I.listen.call(l, 'load', done);
  I.listen.call(l, 'error', done);
}
function docBlock(s) {
  // (Resumed after the event's other listeners: the page's `onerror`
  // attribute handler registers later than this.)
  const go = () => { I.unlisten.call(s, 'load', go); I.unlisten.call(s, 'error', go); queueMicrotask(() => { if (N.docUnblock(nid(s))) docPump(-1); }); };
  I.listen.call(s, 'load', go);
  I.listen.call(s, 'error', go);
}
function docFinish() {
  N.docFinish(1);
  I.dispatchTrusted(0, 'readystatechange', false, false, 'plain');
  I.dispatchTrusted(0, 'DOMContentLoaded', true, false, 'plain');
  N.docFinish(2);
  I.dispatchTrusted(0, 'readystatechange', false, false, 'plain');
  I.dispatchTrusted(-1, 'load', false, false, 'plain');
  I.dispatchTrusted(-1, 'pageshow', true, true, 'plain');
  N.frameLoaded();
}
// A frame the page has not started yet whose document is not same-origin.
// Script may keep it and use it later: it becomes the real one then.
function legacyWindow(frame) {
  const none = { postMessage() {}, parent: G, top: G, opener: null, closed: false, length: 0, location: { replace() {}, assign() {}, set href(_) {} }, focus() {}, blur() {}, close() {}, document: undefined };
  const w = {}, slot = windowSlot(frame);
  const now = k => { if (slot.win) frameWindow(frame); return slot.win ? none[k] : w[k]; };
  for (const k in none) Object.defineProperty(w, k, { get() { return now(k); }, set(v) { now(k); if (!slot.win) w[k] = v; }, enumerable: true });
  w.frames = w; w.window = w; w.self = w;
  return Object.freeze(w);
}
function frameWindow(frame) {
  if (!frame.isConnected) return null;
  const id = nid(frame);
  // One that shows nothing yet starts with an empty document now, if it is of
  // this origin.
  let context = N.frameContext(id);
  if (context < 0 && N.startFrame(id)) context = N.frameContext(id);
  const slot = windowSlot(frame);
  if (context < 0) return slot.win ??= legacyWindow(frame);
  const win = slot.win;
  slot.win = null;
  return windowOf(context, win ?? undefined);
}
// What script got for the window of a frame that had not started.
const windowSlot = frame => memo(frame, 'frameWin', () => ({ win: null }));
// The frame's realm in this runtime starts: its window is this one.
I.frameTaken = id => {
  const slot = windowSlot(wrap(id)), win = slot.win;
  slot.win = null;
  return win;
};
// This is the first document of its frame after the empty one, whose global
// object was `last`: in browsers they have one window, so what script put
// there is still there (a loader prepares `contentWindow` and sets `src`).
I.keepWindow = last => {
  for (const k of [I.LS, Symbol.for('lumen.handlers')]) {
    if (last[k] && !G[k]) Object.defineProperty(G, k, { value: last[k], configurable: true });
  }
  for (const k of Reflect.ownKeys(last)) {
    if (k in G || (typeof k === 'string' && (N.lazyOf(k) || (Number(k) >= 0 && k !== '')))) continue;
    Object.defineProperty(G, k, Reflect.getOwnPropertyDescriptor(last, k));
  }
};
function linkedWindow(which) {
  const id = N.contextLink(N.context(), which);
  return id < 0 ? undefined : windowOf(id);
}
// `window.parent` and `window.top` in a frame. (A parent realm of this
// runtime is known without asking the page.)
function parentWindow() { return N.frameParent() ?? linkedWindow(0) ?? G; }
I.topWindow = () => linkedWindow(1) ?? N.frameParent()?.top ?? G;
// The window of a frame `openTarget` found by `name` that has no browsing
// context yet.
I.namedWindow = name => {
  for (const tag of ['iframe', 'frame']) for (const f of N.byTag(0, tag)) if (N.getAttr(f, 'name') === name) return frameWindowById(f);
  return null;
};
function framesObject() {
  return new Proxy({}, {
    get(t, k) {
      if (k === 'length') return I.docFrames().length;
      if (typeof k !== 'string') return undefined;
      const list = I.docFrames();
      const n = Number(k);
      if (String(n) === k && n >= 0 && n < list.length) return frameWindowById(list[n].element);
      const byName = list.find(e => e.name && e.name === k);
      return byName ? frameWindowById(byName.element) : undefined;
    },
    has(t, k) {
      if (k === 'length') return true;
      if (typeof k !== 'string') return false;
      const list = I.docFrames();
      return list.some((e, i) => String(i) === k || e.name === k);
    },
    ownKeys() {
      const list = I.docFrames();
      const keys = list.map((_, i) => String(i));
      for (const e of list) if (e.name) keys.push(e.name);
      keys.push('length');
      return keys;
    },
    getOwnPropertyDescriptor(t, k) { return { configurable: true, enumerable: true }; },
  });
}

I.WC = {
  W, attachShadow, assignTo, shadowRootOf, assignedSlotOf, assignedNodes, retargeter, trimRelated, sheetOf, styleSheets, adopted, setAdopted, timeline, animate, animationsOf, frameWindow,
};
I.assign(I, { ShadowRoot, frameWindowById, parentWindow, framesObject, registerProperty });
for (const [C, tag] of [[ShadowRoot, 'ShadowRoot'], [CustomElementRegistry, 'CustomElementRegistry'], [CSSStyleSheet, 'CSSStyleSheet'], [Animation, 'Animation'], [CSSAnimation, 'CSSAnimation'], [CSSTransition, 'CSSTransition'], [AnimationTimeline, 'AnimationTimeline'], [AnimationEffect, 'AnimationEffect'], [KeyframeEffect, 'KeyframeEffect'], [DocumentTimeline, 'DocumentTimeline'], [ScrollTimeline, 'ScrollTimeline'], [ViewTimeline, 'ViewTimeline'], [CSSRuleList, 'CSSRuleList'], [MediaList, 'MediaList'], [CSSRule, 'CSSRule'], [CSSStyleRule, 'CSSStyleRule'], [CSSGroupingRule, 'CSSGroupingRule'], [CSSConditionRule, 'CSSConditionRule'], [CSSMediaRule, 'CSSMediaRule'], [CSSSupportsRule, 'CSSSupportsRule'], [CSSContainerRule, 'CSSContainerRule'], [CSSScopeRule, 'CSSScopeRule'], [CSSPropertyRule, 'CSSPropertyRule'], [CSSLayerBlockRule, 'CSSLayerBlockRule'], [CSSLayerStatementRule, 'CSSLayerStatementRule'], [CSSImportRule, 'CSSImportRule'], [CSSFontFaceRule, 'CSSFontFaceRule'], [CSSKeyframesRule, 'CSSKeyframesRule'], [CSSKeyframeRule, 'CSSKeyframeRule'], [CSSPageRule, 'CSSPageRule'], [CSSNamespaceRule, 'CSSNamespaceRule'],
  ...[CSSNestedDeclarations, CSSStartingStyleRule, CSSCounterStyleRule, CSSFontPaletteValuesRule, CSSViewTransitionRule, CSSPositionTryRule, CSSFunctionRule, CSSFunctionDeclarations].map(C => [C, C.name])]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: tag, configurable: true });
({ customElements, CustomElementRegistry, ShadowRoot, StyleSheet, CSSStyleSheet, StyleSheetList, CSSRuleList, CSSRule, CSSStyleRule, CSSGroupingRule, CSSConditionRule, CSSPropertyRule, CSSScopeRule, AnimationPlaybackEvent, CSSMediaRule,
  CSSSupportsRule, CSSImportRule, CSSFontFaceRule, CSSKeyframesRule, CSSKeyframeRule, CSSPageRule, CSSNamespaceRule, CSSNestedDeclarations, CSSStartingStyleRule, CSSCounterStyleRule, CSSFontPaletteValuesRule, CSSViewTransitionRule, CSSPositionTryRule, CSSFunctionRule, CSSFunctionDeclarations, CSSLayerBlockRule, CSSLayerStatementRule, CSSContainerRule, MediaList,
  Animation, CSSAnimation, CSSTransition, AnimationEffect, KeyframeEffect, AnimationTimeline, DocumentTimeline, ScrollTimeline, ViewTimeline });
}
//# chunk intl
'use strict';
{
const { I, N } = this;
// The Windows system ICU (CLDR data, IANA time zones) lives behind the
// `N.intl()` natives; the en-US-only implementation below stays as the
// fallback for builds without it.
const B = N.intl ? N.intl() : null;
const ICU = !!B && B.backend() === 'icu';
let Intl;
if (ICU) {
const KEY = Symbol('intl');
const pairStr = pairs => pairs.filter(p => p[1] !== undefined && p[1] !== null).map(p => p[0] + '=' + p[1]).join('\u0001');
const pairsObj = flat => { const o = {}; for (let i = 0; i < flat.length; i += 2) o[flat[i]] = flat[i + 1]; return o; };
const localeList = l => l === undefined ? [] : typeof l === 'string' ? [l] : Array.from(l, x => String(x));
const allLocales = l => localeList(l).map(t => B.locale(String(t), 'canonical')[0]);
const pickLocale = l => {
  if (l === undefined) return B.defaultLocale();
  const list = allLocales(l);
  return list.length && !/^und\b/.test(list[0]) ? list[0] : B.defaultLocale();
};
const supportedLocales = l => {
  const out = [];
  for (const t of localeList(l)) { try { out.push(B.locale(String(t), 'canonical')[0]); } catch (_) {} }
  return out;
};
const opt = (o, k, d) => o[k] === undefined ? d : o[k];
const rangeErr = (name, value) => new RangeError(`Invalid ${name} : ${value}`);
const callable = C => {
  const F = new Proxy(C, { apply(t, self, args) { return new C(...args); } });
  Object.defineProperty(C.prototype, 'constructor', { value: F, configurable: true, writable: true });
  return F;
};
const STYLE = { full: 1, long: 1, medium: 1, short: 1 };
const HCYCLES = ['h11', 'h12', 'h23', 'h24'];
const NOTATIONS = ['standard', 'scientific', 'engineering', 'compact'];
const SIGNS = ['auto', 'never', 'always', 'exceptZero', 'negative'];
const DISPLAYS = ['symbol', 'narrowSymbol', 'code', 'name'];
const CUR_SIGNS = ['standard', 'accounting'];
const ROUNDING = ['ceil', 'floor', 'expand', 'trunc', 'halfCeil', 'halfFloor', 'halfExpand', 'halfTrunc', 'halfEven'];

// --- What is newer in Chrome's locale data than in that of Windows -----------------
// Numbers with four digits before the comma are not grouped (`1234,50 €`).
const SPARSE = /^(?:es(?:-ES)?|pt-PT|pl(?:-PL)?|it(?:-IT)?|hu(?:-HU)?|bg(?:-BG)?|sl(?:-SI)?|lv(?:-LV)?|et(?:-EE)?)$/;
// What stands between a long date and a time, and between a short one and it.
const DATE_TIME = {
  long: { es: ' a las ', pt: ' às ', it: ' alle ore ', sv: ' kl. ', cs: ' v ', sk: ' o ', ro: ' la ', bg: ' в ', el: ' στις ', ru: ' в ', sl: ' ob ', et: ', kell ', th: ' เวลา ', id: ' pukul ', ms: ' pada ', ur: ' کو ', sw: ', ', af: ' om ', zh: ' ' },
  short: { es: ', ', pt: ', ', nl: ', ', da: ', ', sl: ', ', et: ', ', id: ', ', sw: ', ', ur: '، ', zh: ' ' },
  numeric: { fr: ' ', ca: ' ', sk: ' ' },
};
const langOf = l => l.split('-', 1)[0];
// Dates: what else is written another way (`parts`, the components asked for).
const each = (parts, type, f) => { for (const p of parts) if (p.type === type) p.value = f(p.value); };
const undotted = v => v.replace(/\.$/, '');
const afterWeekday = parts => { const i = parts.findIndex(p => p.type === 'weekday'); if (parts[i + 1]?.value === ', ') parts[i + 1].value = ' '; };
const NEWER = {
  'en-GB': (parts, c) => { if (c.weekday) afterWeekday(parts); },
  'en-CA': parts => { each(parts, 'month', undotted); each(parts, 'weekday', undotted); },
  'en-IN': parts => each(parts, 'literal', v => v === '-' ? ' ' : v),
  'es-MX': (parts, c) => {
    const day = c.day && c.year && c.month === 'short';
    each(parts, 'month', undotted); each(parts, 'dayPeriod', v => v.replace(/\s/, ''));
    if (day) each(parts, 'literal', v => v === ' de ' ? ' ' : v);
  },
  nl: parts => each(parts, 'month', undotted),
  bg: parts => each(parts, 'literal', v => v.replace(/ ч\.$/, '')),
  el: afterWeekday,
};
// The locale Windows is asked for.
const asked = l => (/^ar(?:-AE)?$/.test(l) ? `${l}-u-nu-latn` : l === 'ar-SA' ? 'ar-SA-u-ca-gregory' : l);

// --- NumberFormat ---------------------------------------------------------------
// English unit names for `style: 'unit'` (the ICU C API has no measure-unit
// formatter); each entry is [long singular, long plural, short/narrow symbol].
const UNITS = {
  acre: ['acre', 'acres', 'ac'], hectare: ['hectare', 'hectares', 'ha'],
  'square-meter': ['square meter', 'square meters', 'm²'], 'square-kilometer': ['square kilometer', 'square kilometers', 'km²'],
  'square-centimeter': ['square centimeter', 'square centimeters', 'cm²'], 'square-foot': ['square foot', 'square feet', 'ft²'],
  'square-yard': ['square yard', 'square yards', 'yd²'], 'square-mile': ['square mile', 'square miles', 'mi²'],
  'square-inch': ['square inch', 'square inches', 'in²'],
  kilometer: ['kilometer', 'kilometers', 'km'], meter: ['meter', 'meters', 'm'],
  centimeter: ['centimeter', 'centimeters', 'cm'], millimeter: ['millimeter', 'millimeters', 'mm'],
  mile: ['mile', 'miles', 'mi'], yard: ['yard', 'yards', 'yd'], foot: ['foot', 'feet', 'ft'],
  inch: ['inch', 'inches', 'in'], 'nautical-mile': ['nautical mile', 'nautical miles', 'nmi'],
  kilogram: ['kilogram', 'kilograms', 'kg'], gram: ['gram', 'grams', 'g'],
  milligram: ['milligram', 'milligrams', 'mg'], microgram: ['microgram', 'micrograms', 'µg'],
  ounce: ['ounce', 'ounces', 'oz'], pound: ['pound', 'pounds', 'lb'], stone: ['stone', 'stone', 'st'],
  ton: ['ton', 'tons', 'tn'],
  liter: ['liter', 'liters', 'L'], milliliter: ['milliliter', 'milliliters', 'mL'],
  'cubic-meter': ['cubic meter', 'cubic meters', 'm³'], 'cubic-centimeter': ['cubic centimeter', 'cubic centimeters', 'cm³'],
  second: ['second', 'seconds', 's'], minute: ['minute', 'minutes', 'min'],
  hour: ['hour', 'hours', 'hr'], day: ['day', 'days', 'day'], week: ['week', 'weeks', 'wk'],
  month: ['month', 'months', 'mo'], quarter: ['quarter', 'quarters', 'qtr'], year: ['year', 'years', 'yr'],
  percent: ['percent', 'percent', '%'],
  celsius: ['degree Celsius', 'degrees Celsius', '°C'], fahrenheit: ['degree Fahrenheit', 'degrees Fahrenheit', '°F'],
  kelvin: ['kelvin', 'kelvin', 'K'],
  byte: ['byte', 'bytes', 'byte'], bit: ['bit', 'bits', 'bit'],
  kilobyte: ['kilobyte', 'kilobytes', 'kB'], megabyte: ['megabyte', 'megabytes', 'MB'],
  gigabyte: ['gigabyte', 'gigabytes', 'GB'], terabyte: ['terabyte', 'terabytes', 'TB'],
  'kilometer-per-hour': ['kilometer per hour', 'kilometers per hour', 'km/h'],
  'mile-per-hour': ['mile per hour', 'miles per hour', 'mph'],
  'meter-per-second': ['meter per second', 'meters per second', 'm/s'],
  'liter-per-kilometer': ['liter per kilometer', 'liters per kilometer', 'L/km'],
  'mile-per-gallon': ['mile per gallon', 'miles per gallon', 'mpg'],
};
const GB_COMPACT = { K: 'k', M: 'm', B: 'bn', T: 'tn' };
class NumberFormat {
  constructor(locales, options) {
    options = options === undefined ? {} : Object(options);
    const locale = pickLocale(locales);
    const style = opt(options, 'style', 'decimal');
    if (!['decimal', 'currency', 'percent', 'unit'].includes(style)) throw rangeErr('style', style);
    let currency = '';
    if (style === 'currency') {
      if (options.currency === undefined) throw new TypeError('Currency code is required with currency style.');
      currency = String(options.currency).toUpperCase();
      if (!/^[A-Z]{3}$/.test(currency)) throw rangeErr('currency code', options.currency);
    }
    let unit;
    if (style === 'unit') {
      if (options.unit === undefined) throw new TypeError('Unit is required with unit style.');
      unit = String(options.unit);
      if (!UNITS[unit]) throw new RangeError(`Invalid unit argument for Intl.NumberFormat() '${unit}'`);
    }
    const notation = opt(options, 'notation', 'standard');
    if (!NOTATIONS.includes(notation)) throw rangeErr('notation', notation);
    const sign = opt(options, 'signDisplay', 'auto');
    if (!SIGNS.includes(sign)) throw rangeErr('signDisplay', sign);
    const currencyDisplay = opt(options, 'currencyDisplay', 'symbol');
    if (!DISPLAYS.includes(currencyDisplay)) throw rangeErr('currencyDisplay', currencyDisplay);
    const currencySign = opt(options, 'currencySign', 'standard');
    if (!CUR_SIGNS.includes(currencySign)) throw rangeErr('currencySign', currencySign);
    const compactDisplay = opt(options, 'compactDisplay', 'short');
    const unitDisplay = opt(options, 'unitDisplay', 'short');
    let rounding = opt(options, 'roundingMode', 'halfExpand');
    if (!ROUNDING.includes(rounding)) throw rangeErr('roundingMode', rounding);
    if (rounding === 'halfCeil') rounding = 'ceil';
    let useGrouping = options.useGrouping;
    const group = useGrouping === undefined ? 'auto' : useGrouping === false || useGrouping === 'false' ? '0' : '1';
    let minInt = opt(options, 'minimumIntegerDigits', undefined);
    minInt = minInt === undefined ? undefined : +minInt;
    if (minInt !== undefined && !(minInt >= 1 && minInt <= 21)) throw rangeErr('minimumIntegerDigits', minInt);
    let minF = opt(options, 'minimumFractionDigits', undefined);
    let maxF = opt(options, 'maximumFractionDigits', undefined);
    minF = minF === undefined ? undefined : +minF;
    maxF = maxF === undefined ? undefined : +maxF;
    if ((minF !== undefined && !(minF >= 0 && minF <= 100)) || (maxF !== undefined && !(maxF >= 0 && maxF <= 100)) || (minF !== undefined && maxF !== undefined && minF > maxF)) throw rangeErr('fraction digits', `${minF}/${maxF}`);
    if (minF !== undefined || maxF !== undefined) { minF = minF === undefined ? 0 : minF; maxF = maxF === undefined ? Math.max(minF, 3) : maxF; }
    let minSig = opt(options, 'minimumSignificantDigits', undefined);
    let maxSig = opt(options, 'maximumSignificantDigits', undefined);
    minSig = minSig === undefined ? undefined : +minSig;
    maxSig = maxSig === undefined ? undefined : +maxSig;
    if (minSig !== undefined || maxSig !== undefined) {
      minSig = minSig === undefined ? 1 : minSig;
      maxSig = maxSig === undefined ? 21 : maxSig;
      if (!(minSig >= 1 && minSig <= 21 && maxSig >= 1 && maxSig <= 21 && minSig <= maxSig)) throw rangeErr('significant digits', `${minSig}/${maxSig}`);
      minF = undefined; maxF = undefined;
    }
    const pairs = [
      ['style', style === 'unit' ? 'decimal' : style], ['notation', notation], ['compact', compactDisplay],
      ['currency', currency], ['currencyDisplay', currencyDisplay], ['currencySign', currencySign],
      ['sign', sign], ['rounding', rounding], ['grouping', group],
      ['minInt', minInt], ['minFrac', minF], ['maxFrac', maxF], ['minSig', minSig], ['maxSig', maxSig],
    ];
    this[KEY] = { locale, asked: asked(locale), style, currency, currencyDisplay, currencySign, unit, unitDisplay, notation, compactDisplay, sign, signDisplay: sign, rounding, useGrouping, unitDisplay, minF, maxF, minSig, maxSig, opts: pairStr(pairs) };
  }
  // ECMA-402: `format` is a getter returning a function bound to the
  // formatter (pages pass `fmt.format` around unbound).
  get format() {
    const f = x => this._parts(x).map(p => p.value).join('');
    Object.defineProperty(this, 'format', { value: f, configurable: true });
    return f;
  }
  _parts(n) {
    const s = this[KEY];
    if (typeof n === 'bigint') return [{ type: 'integer', value: B.numDecimal(s.asked, s.opts, n.toString()) }];
    if (s.style === 'unit') return this._unitParts(Number(n));
    n = Number(n);
    const sparse = s.useGrouping === undefined && s.notation === 'standard' && SPARSE.test(s.locale);
    const group = !sparse ? 'auto' : Math.abs(n) * (s.style === 'percent' ? 100 : 1) < 9999.5 ? '0' : '1';
    const flat = B.numParts(s.asked, group === 'auto' ? s.opts : s.opts.replace('grouping=auto', `grouping=${group}`), n);
    const out = [];
    for (let i = 0; i < flat.length; i += 2) out.push({ type: flat[i], value: flat[i + 1] });
    if (/^(?:de|it|en|rm)-CH$/.test(s.locale)) for (const p of out) if (p.type === 'group') p.value = "'";
    if (s.style === 'currency') {
      if (/^(?:nb|no)\b/.test(s.locale) && out[0].type === 'currency' && out[1].type === 'literal') out.push(out[1], out[0]), out.splice(0, 2);
      if (langOf(s.locale) === 'hr' && s.currencyDisplay === 'symbol') for (const p of out) if (p.value === 'EUR') p.value = '€';
    }
    // Windows' ICU predates CLDR 42's British compact symbols (Chrome:
    // 200m, 11k, 1.8bn); server-rendered pages hydrate against Chrome's.
    if (s.notation === 'compact' && s.compactDisplay === 'short' && /^en-GB(?:-|$)/i.test(s.locale)) {
      for (const p of out) if (p.type === 'compact' && GB_COMPACT[p.value]) p.value = GB_COMPACT[p.value];
    }
    return out;
  }
  _unitParts(n) {
    const s = this[KEY];
    const num = [];
    const flat = Number.isNaN(n) ? B.numParts(s.locale, s.opts, n) : B.numParts(s.locale, s.opts, n);
    for (let i = 0; i < flat.length; i += 2) num.push({ type: flat[i], value: flat[i + 1] });
    const u = UNITS[s.unit] || [s.unit, s.unit, s.unit];
    const abs = Math.abs(n), finite = Number.isFinite(abs);
    const cat = finite ? B.plural(s.locale, '', abs) : 'other';
    // [before the digits, after them], by plural form.
    const around = finite && ((s.around ??= {})[cat] ??= B.unitAround(s.locale, s.unit, s.unitDisplay === 'long' ? 'full-name' : s.unitDisplay, abs));
    if (around.length) {
      const [, gap, name] = /^(\s*)([^]*)$/.exec(around[1]), before = /^([^]*?)(\s*)$/.exec(around[0]);
      if (gap) num.push({ type: 'literal', value: gap });
      if (name) num.push({ type: 'unit', value: name });
      if (before[2]) num.unshift({ type: 'literal', value: before[2] });
      if (before[1]) num.unshift({ type: 'unit', value: before[1] });
      return num;
    }
    const name = s.unitDisplay === 'long' ? (cat === 'one' ? u[0] : u[1]) : u[2];
    if (s.unitDisplay !== 'narrow') num.push({ type: 'literal', value: ' ' });
    num.push({ type: 'unit', value: name });
    return num;
  }
  formatToParts(n) { return this._parts(n); }
  formatRange(a, b) {
    a = Number(a); b = Number(b);
    if (this[KEY].style === 'unit') return `${this.format(a)} – ${this.format(b)}`;
    return B.numRange(this[KEY].asked, this[KEY].opts, a, b);
  }
  resolvedOptions() {
    const s = this[KEY];
    const info = pairsObj(B.numResolved(s.asked, s.opts));
    const r = {
      locale: s.asked === s.locale ? info.locale : s.locale, numberingSystem: info.numberingSystem, style: s.style,
      minimumIntegerDigits: +info.minimumIntegerDigits, minimumFractionDigits: +info.minimumFractionDigits,
      maximumFractionDigits: +info.maximumFractionDigits,
      useGrouping: s.useGrouping === undefined ? 'auto' : s.useGrouping === false || s.useGrouping === 'false' ? false : (s.useGrouping === true ? 'always' : String(s.useGrouping)),
      notation: info.notation, signDisplay: info.signDisplay, roundingMode: info.roundingMode,
    };
    if (s.style === 'currency') Object.assign(r, { currency: s.currency, currencyDisplay: s.currencyDisplay, currencySign: s.currencySign });
    if (s.style === 'unit') Object.assign(r, { unit: s.unit, unitDisplay: s.unitDisplay });
    if (s.notation === 'compact') r.compactDisplay = s.compactDisplay;
    if (s.minSig !== undefined) Object.assign(r, { minimumSignificantDigits: s.minSig, maximumSignificantDigits: s.maxSig });
    return r;
  }
  static supportedLocalesOf(l) { return supportedLocales(l); }
}
Object.defineProperty(NumberFormat.prototype, Symbol.toStringTag, { value: 'Intl.NumberFormat' });

// --- DateTimeFormat -----------------------------------------------------------
class DateTimeFormat {
  constructor(locales, options, defaults = 'date') {
    options = options === undefined ? {} : Object(options);
    const locale = pickLocale(locales);
    const ds = opt(options, 'dateStyle', undefined);
    const ts = opt(options, 'timeStyle', undefined);
    if (ds !== undefined && !STYLE[ds]) throw rangeErr('dateStyle', ds);
    if (ts !== undefined && !STYLE[ts]) throw rangeErr('timeStyle', ts);
    const comps = {};
    const values = {
      weekday: ['long', 'short', 'narrow'], era: ['long', 'short', 'narrow'],
      year: ['numeric', '2-digit'], month: ['numeric', '2-digit', 'long', 'short', 'narrow'],
      day: ['numeric', '2-digit'], hour: ['numeric', '2-digit'], minute: ['numeric', '2-digit'],
      second: ['numeric', '2-digit'], fractionalSecondDigits: [1, 2, 3],
      timeZoneName: ['long', 'short', 'shortOffset', 'longOffset', 'shortGeneric', 'longGeneric'],
    };
    for (const k of Object.keys(values)) {
      if (options[k] === undefined) continue;
      const v = k === 'fractionalSecondDigits' ? +options[k] : options[k];
      if (!values[k].includes(v)) throw rangeErr(k, options[k]);
      comps[k] = v;
    }
    if ((ds !== undefined || ts !== undefined) && Object.keys(comps).length) throw new TypeError('Invalid option : can not use both styles and components');
    let hc = opt(options, 'hourCycle', undefined);
    if (hc !== undefined && !HCYCLES.includes(hc)) throw rangeErr('hourCycle', hc);
    const hour12 = options.hour12 === undefined ? undefined : !!options.hour12;
    if (hour12 !== undefined) hc = hour12 ? 'h12' : 'h23';
    if (hc === undefined) hc = /^zh(?:-CN|-Hans|-Hans-CN)?$/.test(locale) ? 'h23' : locale === 'es-MX' ? 'h12' : undefined;
    const tz = options.timeZone === undefined ? undefined : String(options.timeZone);
    // [the name of it, the name Windows knows it by]
    const zone = tz === undefined ? undefined : B.timeZone(tz);
    if (zone === null) throw new RangeError(`Invalid time zone specified: ${tz}`);
    // (Hours of nobody's choice have the digits of the locale.)
    const preset = ds === undefined && ts === undefined && !Object.keys(comps).length;
    if (preset) {
      if (defaults !== 'time') Object.assign(comps, { year: 'numeric', month: 'numeric', day: 'numeric' });
      if (defaults !== 'date') Object.assign(comps, { hour: 'numeric', minute: '2-digit', second: '2-digit' });
    }
    const shown = /^it(?:-IT)?$/.test(locale) && comps.day && comps.year && comps.month === 'numeric' ? { ...comps, day: '2-digit', month: '2-digit' } : comps;
    const map = { year: 'y', month: 'mo', day: 'd', weekday: 'wd', era: 'era', hour: 'h', minute: 'mi', second: 's', fractionalSecondDigits: 'fs', timeZoneName: 'tzn' };
    const pairs = [['ds', ds], ['ts', ts], ['tz', zone?.[1]], ['hc', hc], ['cal', opt(options, 'calendar', undefined)], ['nu', opt(options, 'numberingSystem', undefined)]];
    for (const k of Object.keys(shown)) pairs.push([map[k], shown[k]]);
    if (preset) pairs.push(['hd', '1']);
    // Between the date and the time.
    const lang = langOf(locale), spelled = ds === 'long' || ds === 'full' || (!ds && comps.month === 'long');
    let join;
    if (spelled) join = lang === 'es' && ds === 'full' ? undefined : DATE_TIME.long[lang];
    else join = DATE_TIME.short[lang] ?? (ds === 'short' || /^(?:numeric|2-digit)$/.test(comps.month) ? DATE_TIME.numeric[lang] : undefined);
    if (locale === 'pt-PT' || /^zh-(?:TW|HK|Hant)/.test(locale)) join = undefined;
    this[KEY] = { locale, asked: asked(locale), join, newer: NEWER[locale] ?? NEWER[lang], ds, ts, comps, tz: zone?.[0], opts: pairStr(pairs) };
  }
  get format() {
    const s = this[KEY], f = s.join === undefined && !s.newer ? d => B.date(s.asked, s.opts, this._ms(d)) : d => this.formatToParts(d).map(p => p.value).join('');
    Object.defineProperty(this, 'format', { value: f, configurable: true });
    return f;
  }
  _ms(d) {
    const t = d === undefined ? Date.now() : Number(d);
    if (Number.isNaN(t)) throw new RangeError('Invalid time value');
    return t;
  }
  formatToParts(d) {
    const s = this[KEY], flat = B.dateParts(s.asked, s.opts, this._ms(d));
    const out = [];
    for (let i = 0; i < flat.length; i += 2) out.push({ type: flat[i], value: flat[i + 1] });
    if (s.join !== undefined) {
      const time = p => p.type === 'hour' || p.type === 'dayPeriod', i = out.findIndex(time);
      if (i > 1 && out[i - 1].type === 'literal') out[i - 1].value = out[i - 1].value.replace(/[\s,،-]+$/, '') + s.join;
      else if (i > 0) out.splice(i, 0, { type: 'literal', value: s.join });
    }
    s.newer?.(out, s.comps);
    return out;
  }
  formatRange(a, b) {
    const x = this._ms(a), y = this._ms(b);
    if (x > y) throw new RangeError('Invalid time value');
    return B.dateRange(this[KEY].asked, this[KEY].opts, x, y);
  }
  formatRangeToParts(a, b) {
    const x = this._ms(a), y = this._ms(b);
    if (x > y) throw new RangeError('Invalid time value');
    return [...this.formatToParts(x), { type: 'literal', value: ' – ' }, ...this.formatToParts(y)];
  }
  resolvedOptions() {
    const s = this[KEY];
    const info = pairsObj(B.dateResolved(s.asked, s.opts));
    const r = { locale: s.asked === s.locale ? info.locale : s.locale, calendar: info.calendar, numberingSystem: info.numberingSystem, timeZone: s.tz ?? (/^(?:Etc\/)?(?:GMT|UTC)$/.test(info.timeZone) ? 'UTC' : info.timeZone) };
    if (info.hourCycle) { r.hourCycle = info.hourCycle; r.hour12 = info.hourCycle === 'h11' || info.hourCycle === 'h12'; }
    if (s.ds) r.dateStyle = s.ds;
    if (s.ts) r.timeStyle = s.ts;
    if (!s.ds && !s.ts) for (const k of Object.keys(s.comps)) r[k] = s.comps[k];
    return r;
  }
  static supportedLocalesOf(l) { return supportedLocales(l); }
}
Object.defineProperty(DateTimeFormat.prototype, Symbol.toStringTag, { value: 'Intl.DateTimeFormat' });

// --- Collator -----------------------------------------------------------------
class Collator {
  constructor(locales, options) {
    options = options === undefined ? {} : Object(options);
    const locale = pickLocale(locales);
    const sensitivity = opt(options, 'sensitivity', 'variant');
    if (!['base', 'accent', 'case', 'variant'].includes(sensitivity)) throw rangeErr('sensitivity', sensitivity);
    const usage = opt(options, 'usage', 'sort');
    if (!['sort', 'search'].includes(usage)) throw rangeErr('usage', usage);
    const caseFirst = opt(options, 'caseFirst', 'false');
    if (!['upper', 'lower', 'false'].includes(caseFirst)) throw rangeErr('caseFirst', caseFirst);
    this[KEY] = {
      locale, usage, sensitivity, caseFirst,
      numeric: !!options.numeric, ignorePunctuation: !!options.ignorePunctuation,
      opts: pairStr([['sensitivity', sensitivity], ['numeric', options.numeric ? '1' : '0'], ['ignorePunct', options.ignorePunctuation ? '1' : '0'], ['caseFirst', caseFirst], ['usage', usage]]),
    };
  }
  get compare() {
    const s = this[KEY];
    const id = B.collId(s.locale, s.opts);
    const slow = id >= 0 ? (a, b) => B.collCompare(id, String(a), String(b)) : (a, b) => B.compare(s.locale, s.opts, String(a), String(b));
    // The default collator: printable-ASCII strings are compared in C.
    const plain = s.locale === B.defaultLocale() && s.usage === 'sort' && s.sensitivity === 'variant' && !s.numeric && !s.ignorePunctuation && s.caseFirst === 'false';
    const ascii = B.asciiCompare;
    const f = plain ? (a, b) => { const r = ascii(a, b); return r !== undefined ? r : slow(a, b); } : slow;
    Object.defineProperty(this, 'compare', { value: f });
    return f;
  }
  resolvedOptions() {
    const s = this[KEY];
    const info = pairsObj(B.collResolved(s.locale, s.opts));
    return { locale: info.locale, usage: info.usage, sensitivity: info.sensitivity, ignorePunctuation: info.ignorePunctuation === '1', collation: info.collation, numeric: info.numeric === '1', caseFirst: info.caseFirst };
  }
  static supportedLocalesOf(l) { return supportedLocales(l); }
}
Object.defineProperty(Collator.prototype, Symbol.toStringTag, { value: 'Intl.Collator' });

// --- PluralRules --------------------------------------------------------------
class PluralRules {
  constructor(locales, options) {
    options = options === undefined ? {} : Object(options);
    const locale = pickLocale(locales);
    const type = opt(options, 'type', 'cardinal');
    if (!['cardinal', 'ordinal'].includes(type)) throw rangeErr('type', type);
    const opts = pairStr([['type', type]]);
    this[KEY] = { locale, type, opts, minF: +(options.minimumFractionDigits === undefined ? 0 : options.minimumFractionDigits) };
  }
  select(n) {
    n = Number(n);
    const s = this[KEY];
    let v = n;
    if (s.minF > 0 && Number.isInteger(n)) v = n + 1e-9;
    return B.plural(s.locale, s.opts, v);
  }
  selectRange(a, b) { const x = this.select(a), y = this.select(b); return x === y ? x : 'other'; }
  resolvedOptions() {
    const s = this[KEY];
    return { locale: s.locale, type: s.type, minimumIntegerDigits: 1, minimumFractionDigits: s.minF, maximumFractionDigits: 3, pluralCategories: B.pluralCategories(s.locale, s.opts) };
  }
  static supportedLocalesOf(l) { return supportedLocales(l); }
}
Object.defineProperty(PluralRules.prototype, Symbol.toStringTag, { value: 'Intl.PluralRules' });

// --- RelativeTimeFormat -------------------------------------------------------
const RT_UNITS = ['second', 'minute', 'hour', 'day', 'week', 'month', 'quarter', 'year'];
// "2h ago": newer than the Windows data, which has "2 hr. ago".
const RT_NARROW = /(^|\d) (?:sec|min|hr|wk|mo|yr|qtrs?|days?)\b\.?/;
const terse = (s, text, unit) => (s.style === 'narrow' && /^en(-US)?$/.test(s.locale) ? text.replace(RT_NARROW, `$1${unit === 'month' ? 'mo' : unit[0]}`) : text);
const rtUnit = u => {
  u = String(u);
  if (u.endsWith('s')) u = u.slice(0, -1);
  if (!RT_UNITS.includes(u)) throw new RangeError(`Invalid unit argument for format() '${u}'`);
  return u;
};
class RelativeTimeFormat {
  constructor(locales, options) {
    options = options === undefined ? {} : Object(options);
    const locale = pickLocale(locales);
    const style = opt(options, 'style', 'long');
    if (!['long', 'short', 'narrow'].includes(style)) throw rangeErr('style', style);
    const numeric = opt(options, 'numeric', 'always');
    if (!['always', 'auto'].includes(numeric)) throw rangeErr('numeric', numeric);
    this[KEY] = { locale, style, numeric, opts: pairStr([['style', style], ['numeric', numeric]]) };
  }
  formatToParts(value, unit) {
    const u = rtUnit(unit);
    const flat = B.relativeParts(this[KEY].locale, this[KEY].opts, Number(value), u).map(p => terse(this[KEY], p, u));
    const out = [];
    for (let i = 0; i < flat.length; i += 2) {
      const p = { type: flat[i], value: flat[i + 1] };
      if (p.type === 'integer') p.unit = u;
      out.push(p);
    }
    return out;
  }
  format(value, unit) { const u = rtUnit(unit); return terse(this[KEY], B.relative(this[KEY].locale, this[KEY].opts, Number(value), u), u); }
  resolvedOptions() { const s = this[KEY]; return { locale: s.locale, style: s.style, numeric: s.numeric, numberingSystem: 'latn' }; }
  static supportedLocalesOf(l) { return supportedLocales(l); }
}
Object.defineProperty(RelativeTimeFormat.prototype, Symbol.toStringTag, { value: 'Intl.RelativeTimeFormat' });

// --- ListFormat ---------------------------------------------------------------
class ListFormat {
  constructor(locales, options) {
    options = options === undefined ? {} : Object(options);
    const locale = pickLocale(locales);
    const type = opt(options, 'type', 'conjunction');
    if (!['conjunction', 'disjunction', 'unit'].includes(type)) throw rangeErr('type', type);
    const style = opt(options, 'style', 'long');
    if (!['long', 'short', 'narrow'].includes(style)) throw rangeErr('style', style);
    this[KEY] = { locale, type, style, opts: pairStr([['type', type], ['style', style]]) };
  }
  formatToParts(list) {
    const items = Array.from(list, String);
    const flat = B.listParts(this[KEY].locale, this[KEY].opts, items);
    const out = [];
    for (let i = 0; i < flat.length; i += 2) out.push({ type: flat[i], value: flat[i + 1] });
    return out;
  }
  format(list) { return B.list(this[KEY].locale, this[KEY].opts, Array.from(list, String)); }
  resolvedOptions() { const s = this[KEY]; return { locale: s.locale, type: s.type, style: s.style }; }
  static supportedLocalesOf(l) { return supportedLocales(l); }
}
Object.defineProperty(ListFormat.prototype, Symbol.toStringTag, { value: 'Intl.ListFormat' });

// --- Locale -------------------------------------------------------------------
class Locale {
  constructor(tag) {
    if (tag === undefined) throw new TypeError('Missing locale parameter');
    this[KEY] = { tag: B.locale(String(tag), 'canonical')[0] };
  }
  _info() { const s = this[KEY]; return s.info || (s.info = pairsObj(B.locale(s.tag, 'info'))); }
  get language() { return this._info().language; }
  get script() { return this._info().script || undefined; }
  get region() { return this._info().region || undefined; }
  get baseName() { return this[KEY].tag.split('-u-')[0]; }
  get calendar() { return this._info().calendar || undefined; }
  get numberingSystem() { return this._info().numberingSystem || undefined; }
  get hourCycle() { return this._info().hourCycle || undefined; }
  maximize() { return new Locale(B.locale(this[KEY].tag, 'max')[0]); }
  minimize() { return new Locale(B.locale(this[KEY].tag, 'min')[0]); }
  getTextInfo() { return { direction: this._info().direction }; }
  get textInfo() { return this.getTextInfo(); }
  getWeekInfo() {
    const i = this._info();
    return { firstDay: +i.firstDay, minimalDays: +i.minimalDays, weekend: String(i.weekend || '').split(',').filter(Boolean).map(Number) };
  }
  get weekInfo() { return this.getWeekInfo(); }
  toString() { return this[KEY].tag; }
}
Object.defineProperty(Locale.prototype, Symbol.toStringTag, { value: 'Intl.Locale' });

// --- Segmenter ----------------------------------------------------------------
class Segmenter {
  constructor(locales, options) {
    options = options === undefined ? {} : Object(options);
    const locale = pickLocale(locales);
    const granularity = opt(options, 'granularity', 'grapheme');
    if (!['grapheme', 'word', 'sentence'].includes(granularity)) throw rangeErr('granularity', granularity);
    this[KEY] = { locale, granularity };
  }
  segment(input) {
    input = String(input);
    const g = this[KEY].granularity;
    const flat = B.segment(this[KEY].locale, g, input);
    const segs = [];
    let index = 0;
    for (let i = 0; i < flat.length; i += 2) {
      const segment = flat[i];
      const s = { segment, index, input };
      if (g === 'word') s.isWordLike = flat[i + 1] === '1';
      segs.push(s);
      index += segment.length;
    }
    return {
      [Symbol.iterator]() { return segs[Symbol.iterator](); },
      containing(i = 0) { return segs.find(x => i >= x.index && i < x.index + x.segment.length); },
    };
  }
  resolvedOptions() { return { locale: this[KEY].locale, granularity: this[KEY].granularity }; }
  static supportedLocalesOf(l) { return supportedLocales(l); }
}
Object.defineProperty(Segmenter.prototype, Symbol.toStringTag, { value: 'Intl.Segmenter' });

// --- DisplayNames -------------------------------------------------------------
const DN_TYPES = ['language', 'region', 'script', 'currency', 'calendar', 'dateTimeField'];
class DisplayNames {
  constructor(locales, options) {
    options = options === undefined ? {} : Object(options);
    if (options.type === undefined) throw new TypeError("Failed to construct 'DisplayNames': type is required");
    const type = String(options.type);
    if (!DN_TYPES.includes(type)) throw rangeErr('type', type);
    if (options.style !== undefined && options.style !== 'long' && options.style !== 'short' && options.style !== 'narrow') throw rangeErr('style', options.style);
    const fallback = opt(options, 'fallback', 'code');
    if (!['code', 'none'].includes(fallback)) throw rangeErr('fallback', fallback);
    this[KEY] = { locale: pickLocale(locales), type, fallback, style: opt(options, 'style', 'long'), opts: pairStr([['type', type]]) };
  }
  of(code) {
    const s = this[KEY];
    code = String(code);
    let key = code;
    if (s.type === 'language') key = code.split('-')[0].toLowerCase();
    else if (s.type === 'region') key = code.toUpperCase();
    else if (s.type === 'script') key = code.length === 4 ? code[0].toUpperCase() + code.slice(1).toLowerCase() : code;
    else if (s.type === 'currency') key = code.toUpperCase();
    const form = { region: /^(?:[A-Z]{2}|\d{3})$/, script: /^[A-Z][a-z]{3}$/, currency: /^[A-Z]{3}$/, language: /^[a-z]{2,8}$/ }[s.type];
    if (form && !form.test(key)) throw new RangeError('Invalid argument to Intl.DisplayNames.prototype.of');
    const r = B.display(s.locale, s.opts, key);
    return r === null || r === undefined ? (s.fallback === 'none' ? undefined : code) : r;
  }
  resolvedOptions() { const s = this[KEY]; return { locale: s.locale, style: s.style, type: s.type, fallback: s.fallback }; }
  static supportedLocalesOf(l) { return supportedLocales(l); }
}
Object.defineProperty(DisplayNames.prototype, Symbol.toStringTag, { value: 'Intl.DisplayNames' });

const IntlObj = {};
Object.defineProperty(IntlObj, Symbol.toStringTag, { value: 'Intl' });
Object.assign(IntlObj, {
  NumberFormat: callable(NumberFormat), DateTimeFormat: callable(DateTimeFormat), Collator: callable(Collator),
  PluralRules: callable(PluralRules), RelativeTimeFormat: callable(RelativeTimeFormat), ListFormat: callable(ListFormat),
  Locale: callable(Locale), Segmenter: callable(Segmenter), DisplayNames: callable(DisplayNames),
  getCanonicalLocales(l) { return B.canonicalize(localeList(l).map(String)); },
  supportedValuesOf(key) {
    key = String(key);
    if (!['calendar', 'collation', 'currency', 'numberingSystem', 'timeZone', 'unit'].includes(key)) throw new RangeError(`Invalid key : ${key}`);
    if (key === 'unit') return Object.keys(UNITS).sort();
    return B.supportedValues(key, B.defaultLocale());
  },
});
Intl = IntlObj;
const caseMap = (l, upper, s) => B.caseMap(pickLocale(l), upper, String(s));
I.IntlInternals = { DateTimeFormat, NumberFormat, Collator, caseMap, asciiCompare: B.asciiCompare };
} else {
// A minimal `Intl` with en-US data only (QuickJS ships none): enough for
// sites and i18n libraries to boot and format numbers, dates, plurals,
// relative times and lists the way Chrome's en-US does.
const KEY = Symbol('intl');
const firstLocale = l => {
  const list = l === undefined ? [] : typeof l === 'string' ? [l] : Array.from(l, String);
  const en = list.find(x => /^en(-|$)/i.test(x));
  return en ? canonical(en) : 'en-US';
};
function canonical(tag) {
  const parts = String(tag).replace(/_/g, '-').split('-');
  if (!parts[0] || !/^[a-z]{2,8}$/i.test(parts[0])) throw new RangeError(`Incorrect locale information provided`);
  return parts.map((p, i) => i === 0 ? p.toLowerCase() : p.length === 2 ? p.toUpperCase() : p.length === 4 ? p[0].toUpperCase() + p.slice(1).toLowerCase() : p.toLowerCase()).join('-');
}
const supportedLocalesOf = l => (l === undefined ? [] : typeof l === 'string' ? [l] : Array.from(l, String)).map(canonical).filter(x => /^en(-|$)/.test(x));
const opt = (o, k, def) => (o && o[k] !== undefined ? o[k] : def);
const NBSP = '\u00a0';

// --- NumberFormat ---------------------------------------------------------------
const CURRENCY = { USD: '$', EUR: '€', GBP: '£', JPY: '¥', CNY: 'CN¥', INR: '₹', CAD: 'CA$', AUD: 'A$', KRW: '₩', BRL: 'R$', MXN: 'MX$', ILS: '₪', VND: '₫', TWD: 'NT$', NZD: 'NZ$', HKD: 'HK$' };
const ZERO_DECIMAL = /^(JPY|KRW|VND|CLP|ISK|HUF|TWD|UGX|XAF|XOF)$/;
const UNIT_SHORT = { kilometer: 'km', meter: 'm', centimeter: 'cm', millimeter: 'mm', mile: 'mi', foot: 'ft', inch: 'in', kilogram: 'kg', gram: 'g', pound: 'lb', liter: 'L', milliliter: 'mL', second: 'sec', minute: 'min', hour: 'hr', day: 'day', week: 'wk', month: 'mth', year: 'yr', byte: 'byte', kilobyte: 'kB', megabyte: 'MB', gigabyte: 'GB', terabyte: 'TB', percent: '%', celsius: '°C', fahrenheit: '°F', 'kilometer-per-hour': 'km/h', 'mile-per-hour': 'mph' };
function group(int, on) { return on ? int.replace(/\B(?=(\d{3})+(?!\d))/g, ',') : int; }
function fixed(x, minF, maxF, minI, maxSig) {
  let s;
  if (maxSig !== undefined) {
    s = x === 0 ? '0' : String(Number(x.toPrecision(maxSig)));
    if (/e/.test(s)) s = Number(s).toFixed(Math.max(0, maxSig - Math.floor(Math.log10(x)) - 1));
  } else {
    s = x.toFixed(Math.min(100, maxF));
    if (/e/.test(s)) s = BigInt(Math.round(x)).toString();
    if (s.includes('.')) { s = s.replace(/0+$/, ''); const f = s.split('.')[1].length; if (f < minF) s += '0'.repeat(minF - f); s = s.replace(/\.$/, ''); }
  }
  if (minF > 0 && !s.includes('.')) s += '.' + '0'.repeat(minF);
  let [i, f] = s.split('.');
  if (i.length < minI) i = '0'.repeat(minI - i.length) + i;
  return [i, f];
}
class NumberFormat {
  constructor(locales, o) {
    o = Object(o === undefined ? {} : o);
    const style = opt(o, 'style', 'decimal');
    const currency = opt(o, 'currency', undefined);
    if (style === 'currency' && !currency) throw new TypeError('Currency code is required with currency style.');
    const cur = currency && String(currency).toUpperCase();
    const defMax = style === 'currency' ? (ZERO_DECIMAL.test(cur) ? 0 : 2) : style === 'percent' ? 0 : 3;
    const defMin = style === 'currency' ? defMax : 0;
    let minF = opt(o, 'minimumFractionDigits', undefined), maxF = opt(o, 'maximumFractionDigits', undefined);
    minF = minF === undefined ? Math.min(defMin, maxF === undefined ? defMin : +maxF) : +minF;
    maxF = maxF === undefined ? Math.max(minF, defMax) : +maxF;
    if (minF > maxF) throw new RangeError('maximumFractionDigits value is out of range.');
    const ms = opt(o, 'maximumSignificantDigits', undefined);
    this[KEY] = {
      locale: firstLocale(locales), style, currency: cur, currencyDisplay: opt(o, 'currencyDisplay', 'symbol'), unit: opt(o, 'unit', undefined), unitDisplay: opt(o, 'unitDisplay', 'short'),
      minF, maxF, minI: +opt(o, 'minimumIntegerDigits', 1), maxSig: ms === undefined ? undefined : +ms,
      grouping: opt(o, 'useGrouping', true) !== false && opt(o, 'useGrouping', true) !== 'false', notation: opt(o, 'notation', 'standard'), compactDisplay: opt(o, 'compactDisplay', 'short'),
      signDisplay: opt(o, 'signDisplay', 'auto'),
    };
  }
  get format() { const f = x => this.formatToParts(x).map(p => p.value).join(''); Object.defineProperty(this, 'format', { value: f }); return f; }
  formatToParts(x) {
    const s = this[KEY];
    let n = typeof x === 'bigint' ? Number(x) : Number(x);
    const parts = [];
    const neg = n < 0 || Object.is(n, -0);
    if (Number.isNaN(n)) return [{ type: 'nan', value: 'NaN' }];
    n = Math.abs(n);
    if (s.style === 'percent') n *= 100;
    let suffix = '';
    let minF = s.minF, maxF = s.maxF, maxSig = s.maxSig;
    if (s.notation === 'compact' && n >= 1000 && Number.isFinite(n)) {
      const units = s.compactDisplay === 'long' ? [' thousand', ' million', ' billion', ' trillion'] : ['K', 'M', 'B', 'T'];
      let e = Math.min(4, Math.floor(Math.log10(n) / 3));
      let v = n / 10 ** (3 * e);
      if (Number(v.toPrecision(2)) >= 1000 && e < 4) { e++; v /= 1000; }
      n = v;
      suffix = units[e - 1];
      if (maxSig === undefined && s.maxF === 3 && s.minF === 0) { maxF = n < 100 ? (n < 10 ? 1 : 0) : 0; minF = 0; if (n >= 10) maxSig = undefined; }
    } else if (s.notation === 'compact' && s.maxF === 3 && s.minF === 0 && maxSig === undefined) { maxSig = 2; if (n >= 100) maxSig = undefined, maxF = 0; }
    const sign = s.signDisplay === 'never' ? '' : neg && n !== 0 ? '-' : neg && s.signDisplay !== 'auto' ? '-' : s.signDisplay === 'always' || (s.signDisplay === 'exceptZero' && n !== 0) ? '+' : '';
    if (sign) parts.push({ type: sign === '-' ? 'minusSign' : 'plusSign', value: sign });
    const curSym = s.style === 'currency' ? (s.currencyDisplay === 'code' ? s.currency + NBSP : s.currencyDisplay === 'name' ? '' : (CURRENCY[s.currency] ?? s.currency + NBSP)) : '';
    if (curSym) parts.push({ type: 'currency', value: curSym });
    if (!Number.isFinite(n)) parts.push({ type: 'infinity', value: '∞' });
    else {
      const [i, f] = fixed(n, minF, maxF, s.minI, maxSig);
      const gi = group(i, s.grouping && !(s.notation === 'compact' && i.length < 5));
      gi.split(',').forEach((g, k) => { if (k) parts.push({ type: 'group', value: ',' }); parts.push({ type: 'integer', value: g }); });
      if (f) { parts.push({ type: 'decimal', value: '.' }); parts.push({ type: 'fraction', value: f }); }
    }
    if (suffix) parts.push({ type: 'compact', value: suffix.trim() === suffix ? suffix : suffix.trim() }), suffix.startsWith(' ') && parts.splice(parts.length - 1, 0, { type: 'literal', value: ' ' });
    if (s.style === 'percent') parts.push({ type: 'percentSign', value: '%' });
    if (s.style === 'currency' && s.currencyDisplay === 'name') parts.push({ type: 'literal', value: ' ' }, { type: 'currency', value: s.currency });
    if (s.style === 'unit' && s.unit) {
      const u = String(s.unit);
      if (u === 'percent') parts.push({ type: 'unit', value: '%' });
      else parts.push({ type: 'literal', value: s.unitDisplay === 'narrow' ? '' : ' ' }, { type: 'unit', value: s.unitDisplay === 'long' ? u + (n === 1 ? '' : 's') : (UNIT_SHORT[u] ?? u) });
    }
    return parts;
  }
  formatRange(a, b) { return `${this.format(a)}–${this.format(b)}`; }
  resolvedOptions() {
    const s = this[KEY];
    const r = { locale: s.locale, numberingSystem: 'latn', style: s.style, minimumIntegerDigits: s.minI, minimumFractionDigits: s.minF, maximumFractionDigits: s.maxF, useGrouping: s.grouping ? 'auto' : false, notation: s.notation, signDisplay: s.signDisplay, roundingMode: 'halfExpand' };
    if (s.currency) Object.assign(r, { currency: s.currency, currencyDisplay: s.currencyDisplay, currencySign: 'standard' });
    if (s.unit) Object.assign(r, { unit: s.unit, unitDisplay: s.unitDisplay });
    if (s.maxSig !== undefined) Object.assign(r, { minimumSignificantDigits: 1, maximumSignificantDigits: s.maxSig });
    return r;
  }
  static supportedLocalesOf(l) { return supportedLocalesOf(l); }
}
Object.defineProperty(NumberFormat.prototype, Symbol.toStringTag, { value: 'Intl.NumberFormat' });
// Chrome's `Intl.NumberFormat(…)` also works without `new`.
const callable = C => {
  const F = new Proxy(C, { apply(t, self, args) { return new C(...args); } });
  Object.defineProperty(C.prototype, 'constructor', { value: F, configurable: true, writable: true });
  return F;
};
const NumberFormatF = callable(NumberFormat);
const PluralRulesF = null;
void PluralRulesF;
// --- DateTimeFormat -------------------------------------------------------------------
const MONTHS = ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December'];
const DAYS = ['Sunday', 'Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday'];
const STYLES = { full: { weekday: 'long', month: 'long', day: 'numeric', year: 'numeric' }, long: { month: 'long', day: 'numeric', year: 'numeric' }, medium: { month: 'short', day: 'numeric', year: 'numeric' }, short: { month: 'numeric', day: 'numeric', year: '2-digit' } };
const TSTYLES = { full: { hour: 'numeric', minute: '2-digit', second: '2-digit', timeZoneName: 'long' }, long: { hour: 'numeric', minute: '2-digit', second: '2-digit', timeZoneName: 'short' }, medium: { hour: 'numeric', minute: '2-digit', second: '2-digit' }, short: { hour: 'numeric', minute: '2-digit' } };
const COMPONENTS = ['weekday', 'era', 'year', 'month', 'day', 'hour', 'minute', 'second', 'fractionalSecondDigits', 'timeZoneName', 'dayPeriod'];
function localZone() {
  const off = -new Date().getTimezoneOffset() / 60;
  return off === 0 ? 'UTC' : `Etc/GMT${off > 0 ? '-' : '+'}${Math.abs(off)}`;
}
class DateTimeFormat {
  constructor(locales, o, defaults = 'date') {
    o = Object(o === undefined ? {} : o);
    const s = { locale: firstLocale(locales), dateStyle: o.dateStyle, timeStyle: o.timeStyle, hour12: o.hour12 ?? (o.hourCycle ? o.hourCycle === 'h12' || o.hourCycle === 'h11' : true) };
    const tz = o.timeZone === undefined ? undefined : String(o.timeZone);
    s.utc = tz !== undefined && /^(utc|gmt|etc\/utc|etc\/gmt)$/i.test(tz);
    s.timeZone = tz === undefined ? localZone() : s.utc ? 'UTC' : tz;
    const c = {};
    for (const k of COMPONENTS) if (o[k] !== undefined) c[k] = o[k];
    if (s.dateStyle) Object.assign(c, STYLES[s.dateStyle]);
    if (s.timeStyle) Object.assign(c, TSTYLES[s.timeStyle]);
    const hasDate = c.weekday || c.year || c.month || c.day, hasTime = c.hour || c.minute || c.second;
    if (!hasDate && !hasTime) {
      if (defaults !== 'time') Object.assign(c, { year: 'numeric', month: 'numeric', day: 'numeric' });
      if (defaults !== 'date') Object.assign(c, { hour: 'numeric', minute: '2-digit', second: '2-digit' });
    }
    s.c = c;
    this[KEY] = s;
  }
  get format() { const f = d => this.formatToParts(d).map(p => p.value).join(''); Object.defineProperty(this, 'format', { value: f }); return f; }
  formatToParts(date) {
    const s = this[KEY], c = s.c;
    const d = date === undefined ? new Date() : new Date(typeof date === 'object' ? +date : date);
    if (Number.isNaN(+d)) throw new RangeError('Invalid time value');
    const g = s.utc ? { y: d.getUTCFullYear(), m: d.getUTCMonth(), d: d.getUTCDate(), w: d.getUTCDay(), h: d.getUTCHours(), mi: d.getUTCMinutes(), sec: d.getUTCSeconds(), ms: d.getUTCMilliseconds() }
      : { y: d.getFullYear(), m: d.getMonth(), d: d.getDate(), w: d.getDay(), h: d.getHours(), mi: d.getMinutes(), sec: d.getSeconds(), ms: d.getMilliseconds() };
    const p = [];
    const lit = v => p.push({ type: 'literal', value: v });
    const pad = (n, k) => String(n).padStart(k, '0');
    const textMonth = c.month === 'long' || c.month === 'short' || c.month === 'narrow';
    const monthStr = c.month === 'long' ? MONTHS[g.m] : c.month === 'short' ? MONTHS[g.m].slice(0, 3) : c.month === 'narrow' ? MONTHS[g.m][0] : c.month === '2-digit' ? pad(g.m + 1, 2) : String(g.m + 1);
    const dayStr = c.day === '2-digit' ? pad(g.d, 2) : String(g.d);
    const yearStr = c.year === '2-digit' ? pad(g.y % 100, 2) : String(g.y);
    const weekdayStr = c.weekday === 'long' ? DAYS[g.w] : c.weekday === 'short' ? DAYS[g.w].slice(0, 3) : c.weekday === 'narrow' ? DAYS[g.w][0] : '';
    const dparts = [];
    if (c.weekday) dparts.push(['weekday', weekdayStr]);
    let hasDate = false;
    if (c.month || c.day || c.year) {
      hasDate = true;
      if (c.weekday) dparts.push(['literal', ', ']);
      if (textMonth) {
        if (c.month) dparts.push(['month', monthStr]);
        if (c.day) dparts.push(['literal', ' '], ['day', dayStr]);
        if (c.year) dparts.push(['literal', c.day ? ', ' : ' '], ['year', yearStr]);
      } else {
        const seq = [];
        if (c.month) seq.push(['month', monthStr]);
        if (c.day) seq.push(['day', dayStr]);
        if (c.year) seq.push(['year', yearStr]);
        seq.forEach((x, i) => { if (i) dparts.push(['literal', '/']); dparts.push(x); });
      }
    }
    for (const [type, value] of dparts) p.push({ type, value });
    if (c.hour || c.minute || c.second) {
      if (dparts.length) lit(s.dateStyle === 'long' || s.dateStyle === 'full' ? ' at ' : ', ');
      const h12 = s.hour12 && c.hour;
      if (c.hour) p.push({ type: 'hour', value: h12 ? String(g.h % 12 || 12) : c.hour === '2-digit' || c.minute ? pad(g.h, 2) : String(g.h) });
      if (c.minute) { if (c.hour) lit(':'); p.push({ type: 'minute', value: c.hour || c.minute === '2-digit' ? pad(g.mi, 2) : String(g.mi) }); }
      if (c.second) { if (c.hour || c.minute) lit(':'); p.push({ type: 'second', value: c.hour || c.minute || c.second === '2-digit' ? pad(g.sec, 2) : String(g.sec) }); }
      if (c.fractionalSecondDigits) { lit('.'); p.push({ type: 'fractionalSecond', value: pad(g.ms, 3).slice(0, c.fractionalSecondDigits) }); }
      if (h12) { lit(' '); p.push({ type: 'dayPeriod', value: g.h < 12 ? 'AM' : 'PM' }); }
      if (c.timeZoneName) { lit(' '); p.push({ type: 'timeZoneName', value: s.utc ? (c.timeZoneName === 'long' ? 'Coordinated Universal Time' : 'UTC') : (() => { const off = -d.getTimezoneOffset(); return off === 0 ? 'GMT' : `GMT${off > 0 ? '+' : '-'}${Math.floor(Math.abs(off) / 60)}${Math.abs(off) % 60 ? ':' + pad(Math.abs(off) % 60, 2) : ''}`; })() }); }
    } else if (!hasDate && !c.weekday) {
      p.push({ type: 'literal', value: '' });
    }
    return p;
  }
  formatRange(a, b) { return `${this.format(a)} – ${this.format(b)}`; }
  resolvedOptions() {
    const s = this[KEY];
    const r = { locale: s.locale, calendar: 'gregory', numberingSystem: 'latn', timeZone: s.timeZone };
    if (s.c.hour) Object.assign(r, { hourCycle: s.hour12 ? 'h12' : 'h23', hour12: s.hour12 });
    for (const k of COMPONENTS) if (s.c[k] !== undefined && !s.dateStyle && !s.timeStyle) r[k] = s.c[k];
    if (s.dateStyle) r.dateStyle = s.dateStyle;
    if (s.timeStyle) r.timeStyle = s.timeStyle;
    return r;
  }
  static supportedLocalesOf(l) { return supportedLocalesOf(l); }
}
Object.defineProperty(DateTimeFormat.prototype, Symbol.toStringTag, { value: 'Intl.DateTimeFormat' });
const DateTimeFormatF = callable(DateTimeFormat);

// --- Collator -------------------------------------------------------------------------
const base = s => s.normalize('NFD').replace(/[\u0300-\u036f]/g, '');
function cmpNumeric(a, b) {
  const ra = a.match(/\d+|\D+/g) || [], rb = b.match(/\d+|\D+/g) || [];
  for (let i = 0; i < Math.min(ra.length, rb.length); i++) {
    const x = ra[i], y = rb[i];
    if (/^\d/.test(x) && /^\d/.test(y)) { const d = Number(x) - Number(y); if (d) return d < 0 ? -1 : 1; } else if (x !== y) return x < y ? -1 : 1;
  }
  return ra.length - rb.length;
}
class Collator {
  constructor(locales, o) {
    o = Object(o === undefined ? {} : o);
    this[KEY] = { locale: firstLocale(locales), numeric: !!o.numeric, sensitivity: o.sensitivity || 'variant', ignorePunctuation: !!o.ignorePunctuation, caseFirst: o.caseFirst || 'false', usage: o.usage || 'sort' };
  }
  get compare() {
    const s = this[KEY];
    const f = (a, b) => {
      a = String(a); b = String(b);
      if (s.ignorePunctuation) { a = a.replace(/[\p{P}\s]/gu, ''); b = b.replace(/[\p{P}\s]/gu, ''); }
      const ka = base(a).toLowerCase(), kb = base(b).toLowerCase();
      const c = s.numeric ? cmpNumeric(ka, kb) : ka < kb ? -1 : ka > kb ? 1 : 0;
      if (c) return c < 0 ? -1 : 1;
      if (s.sensitivity === 'base') return 0;
      const aa = a.toLowerCase(), ab = b.toLowerCase();
      if (aa !== ab) return aa < ab ? -1 : 1;
      if (s.sensitivity === 'accent') return 0;
      if (a === b) return 0;
      const upperFirst = s.caseFirst === 'upper';
      for (let i = 0; i < Math.min(a.length, b.length); i++) {
        if (a[i] !== b[i]) { const lower = a[i] === a[i].toLowerCase(); return (lower !== upperFirst) ? -1 : 1; }
      }
      return a.length - b.length < 0 ? -1 : 1;
    };
    Object.defineProperty(this, 'compare', { value: f });
    return f;
  }
  resolvedOptions() { const s = this[KEY]; return { locale: s.locale, usage: s.usage, sensitivity: s.sensitivity, ignorePunctuation: s.ignorePunctuation, collation: 'default', numeric: s.numeric, caseFirst: s.caseFirst }; }
  static supportedLocalesOf(l) { return supportedLocalesOf(l); }
}
const CollatorF = callable(Collator);

// --- PluralRules ------------------------------------------------------------------------
class PluralRules {
  constructor(locales, o) { o = Object(o === undefined ? {} : o); this[KEY] = { locale: firstLocale(locales), type: o.type || 'cardinal', minF: +(o.minimumFractionDigits ?? 0) }; }
  select(n) {
    n = Number(n);
    const s = this[KEY];
    if (s.type === 'ordinal') {
      const a = Math.abs(n), t = a % 10, h = a % 100;
      if (!Number.isInteger(a)) return 'other';
      return t === 1 && h !== 11 ? 'one' : t === 2 && h !== 12 ? 'two' : t === 3 && h !== 13 ? 'few' : 'other';
    }
    return Math.abs(n) === 1 && s.minF === 0 ? 'one' : 'other';
  }
  selectRange(a, b) { return this.select(b); }
  resolvedOptions() { const s = this[KEY]; return { locale: s.locale, type: s.type, minimumIntegerDigits: 1, minimumFractionDigits: s.minF, maximumFractionDigits: 3, pluralCategories: s.type === 'ordinal' ? ['few', 'one', 'two', 'other'] : ['one', 'other'] }; }
  static supportedLocalesOf(l) { return supportedLocalesOf(l); }
}

// --- RelativeTimeFormat ---------------------------------------------------------------
const RT_UNITS = ['second', 'minute', 'hour', 'day', 'week', 'month', 'quarter', 'year'];
const RT_SHORT = { second: 'sec.', minute: 'min.', hour: 'hr.', day: ['day', 'days'], week: 'wk.', month: 'mo.', quarter: ['qtr.', 'qtrs.'], year: 'yr.' };
const RT_AUTO = { day: { '-1': 'yesterday', 0: 'today', 1: 'tomorrow' }, second: { 0: 'now' } };
class RelativeTimeFormat {
  constructor(locales, o) { o = Object(o === undefined ? {} : o); this[KEY] = { locale: firstLocale(locales), numeric: o.numeric || 'always', style: o.style || 'long', nf: new NumberFormat('en-US') }; }
  formatToParts(v, unit) {
    const s = this[KEY];
    unit = String(unit).replace(/s$/, '');
    if (!RT_UNITS.includes(unit)) throw new RangeError(`Invalid unit argument for format() '${unit}'`);
    v = Number(v);
    if (s.numeric === 'auto') {
      const special = RT_AUTO[unit] && RT_AUTO[unit][v];
      if (special) return [{ type: 'literal', value: special }];
      if (v === 0 || v === -1 || v === 1) {
        if (unit === 'hour' || unit === 'minute') { if (v === 0) return [{ type: 'literal', value: `this ${unit}` }]; }
        else if (unit !== 'second') return [{ type: 'literal', value: `${v === 0 ? 'this' : v < 0 ? 'last' : 'next'} ${unit}` }];
      }
    }
    const a = Math.abs(v);
    const num = s.nf.format(a);
    let name;
    if (s.style === 'long') name = a === 1 ? unit : unit + 's';
    else { const sh = RT_SHORT[unit]; name = Array.isArray(sh) ? sh[a === 1 ? 0 : 1] : sh; }
    const neg = v < 0 || Object.is(v, -0);
    return neg ? [{ type: 'integer', value: num, unit }, { type: 'literal', value: ` ${name} ago` }] : [{ type: 'literal', value: 'in ' }, { type: 'integer', value: num, unit }, { type: 'literal', value: ` ${name}` }];
  }
  format(v, unit) { return this.formatToParts(v, unit).map(p => p.value).join(''); }
  resolvedOptions() { const s = this[KEY]; return { locale: s.locale, style: s.style, numeric: s.numeric, numberingSystem: 'latn' }; }
  static supportedLocalesOf(l) { return supportedLocalesOf(l); }
}

// --- ListFormat --------------------------------------------------------------------------
class ListFormat {
  constructor(locales, o) { o = Object(o === undefined ? {} : o); this[KEY] = { locale: firstLocale(locales), type: o.type || 'conjunction', style: o.style || 'long' }; }
  formatToParts(list) {
    const s = this[KEY];
    const items = Array.from(list, String);
    const word = s.type === 'unit' ? '' : s.type === 'disjunction' ? 'or' : s.style === 'long' ? 'and' : s.style === 'short' ? '&' : '';
    const parts = [];
    items.forEach((v, i) => {
      if (i) {
        const last = i === items.length - 1;
        let sep;
        if (!last || !word) sep = s.type === 'unit' && s.style === 'narrow' ? ' ' : ', ';
        else sep = items.length === 2 ? ` ${word} ` : `, ${word} `;
        parts.push({ type: 'literal', value: sep });
      }
      parts.push({ type: 'element', value: v });
    });
    return parts;
  }
  format(list) { return this.formatToParts(list).map(p => p.value).join(''); }
  resolvedOptions() { const s = this[KEY]; return { locale: s.locale, type: s.type, style: s.style }; }
  static supportedLocalesOf(l) { return supportedLocalesOf(l); }
}

// --- Locale, Segmenter, DisplayNames ------------------------------------------------------
class Locale {
  constructor(tag, o) {
    const t = canonical(typeof tag === 'object' && tag !== null ? tag.toString() : tag);
    const parts = t.split('-');
    const s = { language: parts[0], script: undefined, region: undefined };
    for (const p of parts.slice(1)) { if (/^[A-Z][a-z]{3}$/.test(p)) s.script = p; else if (/^([A-Z]{2}|\d{3})$/.test(p)) s.region = p; }
    if (o) { if (o.language) s.language = o.language; if (o.script) s.script = o.script; if (o.region) s.region = o.region; }
    this[KEY] = s;
  }
  get language() { return this[KEY].language; }
  get script() { return this[KEY].script; }
  get region() { return this[KEY].region; }
  get baseName() { const s = this[KEY]; return [s.language, s.script, s.region].filter(Boolean).join('-'); }
  get calendar() { return undefined; }
  get numberingSystem() { return undefined; }
  get hourCycle() { return undefined; }
  toString() { return this.baseName; }
  maximize() { return this; }
  minimize() { return this; }
  getTextInfo() { return { direction: /^(ar|he|fa|ur)$/.test(this.language) ? 'rtl' : 'ltr' }; }
  get textInfo() { return this.getTextInfo(); }
  getWeekInfo() { return { firstDay: 7, weekend: [6, 7], minimalDays: 1 }; }
  get weekInfo() { return this.getWeekInfo(); }
}
const WORD = /[\p{L}\p{N}_]+(?:['’.][\p{L}\p{N}_]+)*|\s+|[^\p{L}\p{N}_\s]/gu;
class Segmenter {
  constructor(locales, o) { o = Object(o === undefined ? {} : o); this[KEY] = { locale: firstLocale(locales), granularity: o.granularity || 'grapheme' }; }
  segment(input) {
    input = String(input);
    const g = this[KEY].granularity;
    const segs = [];
    if (g === 'word') {
      for (const m of input.matchAll(WORD)) segs.push({ segment: m[0], index: m.index, input, isWordLike: /[\p{L}\p{N}_]/u.test(m[0]) });
    } else if (g === 'sentence') {
      for (const m of input.matchAll(/[^.!?]+(?:[.!?]+|$)\s*|[.!?]+\s*/g)) if (m[0]) segs.push({ segment: m[0], index: m.index, input });
    } else {
      let i = 0;
      for (const m of input.matchAll(/\P{M}\p{M}*|\p{M}+/gu)) { segs.push({ segment: m[0], index: i, input }); i += m[0].length; }
    }
    return {
      [Symbol.iterator]() { return segs[Symbol.iterator](); },
      containing(i = 0) { return segs.find(x => i >= x.index && i < x.index + x.segment.length); },
    };
  }
  resolvedOptions() { return { locale: this[KEY].locale, granularity: this[KEY].granularity }; }
  static supportedLocalesOf(l) { return supportedLocalesOf(l); }
}
const LANGS = { en: 'English', de: 'German', fr: 'French', es: 'Spanish', it: 'Italian', ja: 'Japanese', zh: 'Chinese', ru: 'Russian', pt: 'Portuguese', nl: 'Dutch', ko: 'Korean', ar: 'Arabic' };
const REGIONS = { US: 'United States', GB: 'United Kingdom', DE: 'Germany', FR: 'France', CH: 'Switzerland', JP: 'Japan', CN: 'China', CA: 'Canada', AU: 'Australia', IN: 'India' };
class DisplayNames {
  constructor(locales, o) {
    o = Object(o === undefined ? {} : o);
    if (!o.type) throw new TypeError("Failed to construct 'DisplayNames': type is required");
    this[KEY] = { locale: firstLocale(locales), type: o.type, fallback: o.fallback || 'code' };
  }
  of(code) {
    code = String(code);
    const t = this[KEY].type;
    const v = t === 'language' ? LANGS[code.split('-')[0]] : t === 'region' ? REGIONS[code.toUpperCase()] : t === 'currency' ? code.toUpperCase() : undefined;
    return v ?? (this[KEY].fallback === 'none' ? undefined : code);
  }
  resolvedOptions() { const s = this[KEY]; return { locale: s.locale, style: 'long', type: s.type, fallback: s.fallback }; }
  static supportedLocalesOf(l) { return supportedLocalesOf(l); }
}

Intl = {};
Object.defineProperty(Intl, Symbol.toStringTag, { value: 'Intl' });
Object.assign(Intl, {
  NumberFormat: NumberFormatF, DateTimeFormat: DateTimeFormatF, Collator: CollatorF, PluralRules, RelativeTimeFormat, ListFormat, Locale, Segmenter, DisplayNames,
  getCanonicalLocales(l) { return l === undefined ? [] : (typeof l === 'string' ? [l] : Array.from(l, String)).map(canonical); },
  supportedValuesOf(k) { return { calendar: ['gregory'], collation: ['default'], currency: Object.keys(CURRENCY).sort(), numberingSystem: ['latn'], timeZone: ['UTC'], unit: Object.keys(UNIT_SHORT).sort() }[k] || []; },
});
I.IntlInternals = { DateTimeFormat, NumberFormat, Collator, caseMap: (l, upper, s) => upper ? String(s).toUpperCase() : String(s).toLowerCase(), asciiCompare: () => undefined };
}
// Intl's members are not enumerable (`Object.keys(Intl)` is empty in Chrome).
for (const k of Object.keys(Intl)) Object.defineProperty(Intl, k, { enumerable: false });
({ Intl });
}
//# chunk range
'use strict';
{
const { I, N } = this;
I.loadChunk('dom');
const G = globalThis;
// `innerHTML` set without the page's accessor (see the `extra` chunk).
const rawInnerHTML = (el, v) => { const id = N.content(I.nid(el)); I.replaceChildrenWith(id, () => N.setInnerHTML(id, v)); };
const { ID, KEY, OWNER, getters, defineProps, illegal, domErr, document, scrollPos } = I;
// DOM Ranges and the Selection.
const isNode = n => n !== null && typeof n === 'object' && ID in n;
const checkNode = n => { if (n instanceof I.ours.Attr) throw domErr('InvalidNodeTypeError', 'The node provided is an attribute.'); if (!isNode(n)) throw new TypeError("parameter 1 is not of type 'Node'."); };
const isCharData = n => n.nodeType === 3 || n.nodeType === 4 || n.nodeType === 7 || n.nodeType === 8;
const nodeLength = n => (isCharData(n) ? n.data.length : n.nodeType === 10 ? 0 : n.childNodes.length);
const indexOf = n => { let i = 0; for (let c = n.previousSibling; c; c = c.previousSibling) i++; return i; };
const rootOf = n => { while (n.parentNode) n = n.parentNode; return n; };
const contains = (a, b) => { for (let n = b; n; n = n.parentNode) if (n === a) return true; return false; };
// Boundary point order: -1 before, 0 equal, 1 after (same root assumed).
function cmp(a, ao, b, bo) {
  if (a === b) return ao === bo ? 0 : ao < bo ? -1 : 1;
  if (a.compareDocumentPosition(b) & 2) return -cmp(b, bo, a, ao);
  if (contains(a, b)) {
    let child = b;
    while (child.parentNode !== a) child = child.parentNode;
    if (indexOf(child) < ao) return 1;
  }
  return -1;
}
class AbstractRange {
  constructor() { illegal(); }
}
getters(AbstractRange.prototype, {
  startContainer() { return this[KEY].sc; },
  startOffset() { return this[KEY].so; },
  endContainer() { return this[KEY].ec; },
  endOffset() { return this[KEY].eo; },
  collapsed() { const s = this[KEY]; return s.sc === s.ec && s.so === s.eo; },
});
class StaticRange extends AbstractRange {
  constructor(init) {
    if (init === null || typeof init !== 'object') throw new TypeError("Failed to construct 'StaticRange': 1 argument required.");
    for (const k of ['startContainer', 'endContainer']) {
      checkNode(init[k]);
      if (init[k].nodeType === 10 || init[k].nodeType === 2) throw domErr('InvalidNodeTypeError', 'The supplied node is of an invalid type.');
    }
    const self = Object.create(new.target.prototype);
    self[KEY] = { sc: init.startContainer, so: Number(init.startOffset) >>> 0, ec: init.endContainer, eo: Number(init.endOffset) >>> 0 };
    return self;
  }
}
// The boundaries of the ranges there are. The tree changes move them: the
// prelude tells `I.ranges`, which is there while there are ranges.
const states = [], here = document[OWNER];
const keep = s => { states.push(new WeakRef(s)); I.ranges = follow; return s; };
const eachEnd = f => {
  let n = 0;
  for (const w of states) {
    const s = w.deref();
    if (!s) continue;
    states[n++] = w;
    const { sc, so, ec, eo } = s;
    if (sc[OWNER] === here) f(s, 'sc', 'so', sc[ID]);
    if (ec[OWNER] === here) f(s, 'ec', 'eo', ec[ID]);
    if (sc !== s.sc || so !== s.so || ec !== s.ec || eo !== s.eo) moved(s);
  }
  states.length = n;
  if (!n) I.ranges = null;
};
const childIndex = (p, id) => N.childIds(p).indexOf(id);
const follow = {
  // `id` leaves its parent, or with `all` all children of `id` do.
  left(id, all) {
    const p = all ? id : N.parent(id);
    if (p == null) return;
    let at = all ? 0 : -1, last = -1, inside = false;
    const leaf = N.first(id) == null;
    eachEnd((s, c, o, n) => {
      const same = n === p;
      if (same) { if (!s[o]) return; }
      else {
        if (n !== last) { last = n; inside = n === id || !leaf && N.contains(id, n); }
        if (!inside) return;
      }
      if (at < 0) at = childIndex(p, id);
      if (!same) { s[c] = I.wrap(p); s[o] = at; } else if (all) s[o] = 0; else if (s[o] > at) s[o]--;
    });
  },
  entered(p, added) {
    let at = -1;
    eachEnd((s, c, o, n) => {
      if (n !== p || !s[o]) return;
      if (at < 0) at = childIndex(p, added[0]);
      if (s[o] > at) s[o] += added.length;
    });
  },
  // `gone` units at `at` of text `id` became `put` ones.
  data(id, at, gone, put) {
    eachEnd((s, c, o, n) => { if (n === id && s[o] > at) s[o] = s[o] <= at + gone ? at : s[o] + put - gone; });
  },
  split(node, at, rest) {
    const p = N.parent(node[ID]), i = childIndex(p, node[ID]);
    eachEnd((s, c, o, n) => {
      if (n === node[ID] && s[o] > at) { s[c] = rest; s[o] -= at; } else if (n === p && s[o] === i + 1) s[o]++;
    });
  },
  // The text of `node` is now that of `into` from `at`.
  joined(node, into, at) {
    const p = N.parent(node[ID]), i = childIndex(p, node[ID]);
    eachEnd((s, c, o, n) => {
      if (n === node[ID]) { s[c] = into; s[o] += at; } else if (n === p && s[o] === i) { s[c] = into; s[o] = at; }
    });
  },
};
// (Highlights follow the ranges in them, the selection its own.)
const moved = s => { if (I.rangeMoved) I.rangeMoved(); if (sel.range && s === sel.range[KEY]) { if (!inDocument(s.sc)) sel.range = null; changed(); } };
function newRange(sc, so, ec, eo) {
  const r = Object.create(Range.prototype);
  r[KEY] = keep({ sc, so, ec, eo });
  return r;
}
function boundary(node, offset) {
  checkNode(node);
  if (node.nodeType === 10) throw domErr('InvalidNodeTypeError', 'The node provided is of type DocumentType.');
  offset = Number(offset) >>> 0;
  if (offset > nodeLength(node)) throw domErr('IndexSizeError', node.nodeType === 1 || node.nodeType === 9 || node.nodeType === 11 ? `There is no child at offset ${offset}.` : `The offset ${offset} is larger than the node's length (${nodeLength(node)}).`);
  return offset;
}
function setStart(r, node, offset) {
  offset = boundary(node, offset);
  const s = r[KEY];
  s.sc = node; s.so = offset;
  if (rootOf(s.ec) !== rootOf(node) || cmp(node, offset, s.ec, s.eo) > 0) { s.ec = node; s.eo = offset; }
  moved(s);
}
function setEnd(r, node, offset) {
  offset = boundary(node, offset);
  const s = r[KEY];
  s.ec = node; s.eo = offset;
  if (rootOf(s.sc) !== rootOf(node) || cmp(node, offset, s.sc, s.so) < 0) { s.sc = node; s.so = offset; }
  moved(s);
}
const parentOrThrow = n => { checkNode(n); const p = n.parentNode; if (!p) throw domErr('InvalidNodeTypeError', 'the given Node has no parent.'); return p; };
const live = r => r[KEY];
const isContained = (n, s) => rootOf(n) === rootOf(s.sc) && cmp(n, 0, s.sc, s.so) > 0 && cmp(n, nodeLength(n), s.ec, s.eo) < 0;
const isPartial = (n, s) => contains(n, s.sc) !== contains(n, s.ec);
function commonAncestor(s) {
  let ca = s.sc;
  while (!contains(ca, s.ec)) ca = ca.parentNode;
  return ca;
}
// The new boundary after removing the range's contents.
function collapsePoint(s) {
  if (contains(s.sc, s.ec)) return [s.sc, s.so];
  let ref = s.sc;
  while (ref.parentNode && !contains(ref.parentNode, s.ec)) ref = ref.parentNode;
  return [ref.parentNode, indexOf(ref) + 1];
}
// Children of the common ancestor: first/last partially contained ones and
// the contained ones between them.
function split(s) {
  const ca = commonAncestor(s);
  let first = null, last = null;
  const inner = [];
  if (!contains(s.sc, s.ec)) for (let c = ca.firstChild; c; c = c.nextSibling) if (contains(c, s.sc)) { first = c; break; }
  if (!contains(s.ec, s.sc)) for (let c = ca.lastChild; c; c = c.previousSibling) if (contains(c, s.ec)) { last = c; break; }
  for (let c = ca.firstChild; c; c = c.nextSibling) if (isContained(c, s)) inner.push(c);
  if (inner.some(c => c.nodeType === 10)) throw domErr('HierarchyRequestError', 'The Range contains a doctype node.');
  return [first, last, inner];
}
function charClone(n, from, count, remove) {
  const c = n.cloneNode(false);
  c.data = n.substringData(from, count);
  if (remove) n.replaceData(from, count, '');
  return c;
}
// cloneContents (remove = false) / extractContents (remove = true).
function contents(r, remove) {
  const own = r[KEY], s = { ...own };
  const frag = (s.sc.ownerDocument || s.sc).createDocumentFragment();
  if (s.sc === s.ec && s.so === s.eo) return frag;
  if (s.sc === s.ec && isCharData(s.sc)) {
    frag.appendChild(charClone(s.sc, s.so, s.eo - s.so, remove));
    return frag;
  }
  const [first, last, inner] = split(s);
  const [nn, no] = remove ? collapsePoint(s) : [null, 0];
  if (first && isCharData(first)) frag.appendChild(charClone(s.sc, s.so, nodeLength(s.sc) - s.so, remove));
  else if (first) {
    const c = frag.appendChild(first.cloneNode(false));
    c.appendChild(contents({ [KEY]: { sc: s.sc, so: s.so, ec: first, eo: nodeLength(first) } }, remove));
  }
  for (const n of inner) frag.appendChild(remove ? n : n.cloneNode(true));
  if (last && isCharData(last)) frag.appendChild(charClone(s.ec, 0, s.eo, remove));
  else if (last) {
    const c = frag.appendChild(last.cloneNode(false));
    c.appendChild(contents({ [KEY]: { sc: last, so: 0, ec: s.ec, eo: s.eo } }, remove));
  }
  if (remove) put(own, nn, no, nn, no);
  return frag;
}
const put = (s, sc, so, ec, eo) => { s.sc = sc; s.so = so; s.ec = ec; s.eo = eo; moved(s); };
// The nodes whose boxes make up the range's client rects.
function rectNodes(s) {
  if (s.sc === s.ec && isCharData(s.sc)) return [s.sc];
  const out = [];
  if (isCharData(s.sc)) out.push(s.sc);
  const walk = p => {
    for (let c = p.firstChild; c; c = c.nextSibling) {
      if (isContained(c, s)) out.push(c);
      else if (isPartial(c, s)) walk(c);
    }
  };
  walk(commonAncestor(s));
  if (isCharData(s.ec) && s.ec !== s.sc) out.push(s.ec);
  return out;
}
function clientRects(r) {
  const s = live(r);
  const sp = scrollPos();
  const out = [];
  for (const n of rectNodes(s)) {
    if (n.nodeType !== 1 && n.nodeType !== 3) continue;
    // Of a text node, only the part inside.
    const from = n === s.sc ? s.so : 0, to = n === s.ec ? s.eo : Infinity;
    const f = n.nodeType === 3 ? N.textRects(n[ID], from, Math.min(to, n.length)) : N.rects(n[ID]);
    for (let i = 0; i < f.length; i += 4) out.push(new I.ours.DOMRect(f[i] - sp[0], f[i + 1] - sp[1], f[i + 2], f[i + 3]));
  }
  if (!I.rectList) I.loadChunk('dom');
  return I.rectList(out);
}
class Range extends AbstractRange {
  constructor() {
    const self = Object.create(new.target.prototype);
    self[KEY] = keep({ sc: document, so: 0, ec: document, eo: 0 });
    return self;
  }
}
const HOW = { START_TO_START: 0, START_TO_END: 1, END_TO_END: 2, END_TO_START: 3 };
Object.assign(Range, HOW);
for (const k of Object.keys(HOW)) Object.defineProperty(Range.prototype, k, { value: HOW[k] });
getters(Range.prototype, {
  commonAncestorContainer() { return commonAncestor(live(this)); },
});
defineProps(Range.prototype, {
  setStart(node, offset) { setStart(this, node, offset); },
  setEnd(node, offset) { setEnd(this, node, offset); },
  setStartBefore(node) { const p = parentOrThrow(node); setStart(this, p, indexOf(node)); },
  setStartAfter(node) { const p = parentOrThrow(node); setStart(this, p, indexOf(node) + 1); },
  setEndBefore(node) { const p = parentOrThrow(node); setEnd(this, p, indexOf(node)); },
  setEndAfter(node) { const p = parentOrThrow(node); setEnd(this, p, indexOf(node) + 1); },
  collapse(toStart = false) {
    const s = this[KEY];
    if (toStart) put(s, s.sc, s.so, s.sc, s.so); else put(s, s.ec, s.eo, s.ec, s.eo);
  },
  selectNode(node) {
    const p = parentOrThrow(node);
    const i = indexOf(node);
    put(this[KEY], p, i, p, i + 1);
  },
  selectNodeContents(node) {
    checkNode(node);
    if (node.nodeType === 10) throw domErr('InvalidNodeTypeError', 'The node provided is of type DocumentType.');
    put(this[KEY], node, 0, node, nodeLength(node));
  },
  compareBoundaryPoints(how, source) {
    how = (Number(how) >>> 0) & 0xffff;
    if (how > 3) throw domErr('NotSupportedError', 'The comparison method provided must be one of the Range constants.');
    if (!(source instanceof Range)) throw new TypeError("parameter 2 is not of type 'Range'.");
    const a = live(this), b = live(source);
    if (rootOf(a.sc) !== rootOf(b.sc)) throw domErr('WrongDocumentError', 'The source range is in a different document than this range.');
    switch (how) {
      case 0: return cmp(a.sc, a.so, b.sc, b.so);
      case 1: return cmp(a.ec, a.eo, b.sc, b.so);
      case 2: return cmp(a.ec, a.eo, b.ec, b.eo);
      default: return cmp(a.sc, a.so, b.ec, b.eo);
    }
  },
  comparePoint(node, offset) {
    checkNode(node);
    const s = live(this);
    if (rootOf(node) !== rootOf(s.sc)) throw domErr('WrongDocumentError', 'The node provided and the Range are not in the same tree.');
    offset = boundary(node, offset);
    if (cmp(node, offset, s.sc, s.so) < 0) return -1;
    if (cmp(node, offset, s.ec, s.eo) > 0) return 1;
    return 0;
  },
  isPointInRange(node, offset) {
    checkNode(node);
    const s = live(this);
    if (rootOf(node) !== rootOf(s.sc)) return false;
    offset = boundary(node, offset);
    return cmp(node, offset, s.sc, s.so) >= 0 && cmp(node, offset, s.ec, s.eo) <= 0;
  },
  intersectsNode(node) {
    checkNode(node);
    const s = live(this);
    if (rootOf(node) !== rootOf(s.sc)) return false;
    const p = node.parentNode;
    if (!p) return true;
    const i = indexOf(node);
    return cmp(p, i, s.ec, s.eo) < 0 && cmp(p, i + 1, s.sc, s.so) > 0;
  },
  cloneRange() { const s = this[KEY]; return newRange(s.sc, s.so, s.ec, s.eo); },
  detach() {},
  deleteContents() {
    const s = { ...this[KEY] };
    if (s.sc === s.ec && s.so === s.eo) return;
    if (s.sc === s.ec && isCharData(s.sc)) { s.sc.replaceData(s.so, s.eo - s.so, ''); return; }
    const remove = [];
    const walk = p => {
      for (let c = p.firstChild; c; c = c.nextSibling) {
        if (isContained(c, s)) remove.push(c);
        else if (isPartial(c, s)) walk(c);
      }
    };
    walk(commonAncestor(s));
    const [nn, no] = collapsePoint(s);
    if (isCharData(s.sc)) s.sc.replaceData(s.so, nodeLength(s.sc) - s.so, '');
    for (const n of remove) if (n.parentNode) n.parentNode.removeChild(n);
    if (isCharData(s.ec)) s.ec.replaceData(0, s.eo, '');
    put(this[KEY], nn, no, nn, no);
  },
  extractContents() { return contents(this, true); },
  cloneContents() { return contents(this, false); },
  insertNode(node) {
    checkNode(node);
    const s = this[KEY], { sc, so } = s;
    const t = sc.nodeType, text = t === 3 || t === 4;
    if (t === 7 || t === 8 || (text && !sc.parentNode) || sc === node) throw domErr('HierarchyRequestError', 'The node to be inserted is not allowed here.');
    let ref = text ? sc : sc.childNodes[so] || null;
    const parent = ref ? ref.parentNode : sc;
    if (node[OWNER] === parent[OWNER]) N.checkInsert(parent[ID], node[ID], ref && ref[ID]);
    if (text) ref = sc.splitText(so);
    if (node === ref) ref = ref.nextSibling;
    if (node.parentNode) node.parentNode.removeChild(node);
    let offset = ref ? indexOf(ref) : nodeLength(parent);
    offset += node.nodeType === 11 ? nodeLength(node) : 1;
    const collapsed = s.sc === s.ec && s.so === s.eo;
    parent.insertBefore(node, ref);
    if (collapsed) put(s, s.sc, s.so, parent, offset);
  },
  surroundContents(newParent) {
    checkNode(newParent);
    const s = live(this);
    const walk = p => {
      for (let c = p.firstChild; c; c = c.nextSibling) {
        if (isPartial(c, s)) { if (c.nodeType !== 3 && c.nodeType !== 4) throw domErr('InvalidStateError', 'The Range has partially selected a non-Text node.'); walk(c); }
      }
    };
    walk(commonAncestor(s));
    if ([9, 10, 11].includes(newParent.nodeType)) throw domErr('InvalidNodeTypeError', 'The node provided is of an invalid type.');
    const frag = this.extractContents();
    while (newParent.firstChild) newParent.removeChild(newParent.firstChild);
    this.insertNode(newParent);
    newParent.appendChild(frag);
    this.selectNode(newParent);
  },
  createContextualFragment(markup) {
    if (I.sink) markup = I.sink.html(markup, 'Range', 'createContextualFragment');
    const s = this[KEY];
    let ctx = s.sc.nodeType === 1 ? s.sc : s.sc.parentNode;
    if (!ctx || ctx.nodeType !== 1 || ctx.localName === 'html') ctx = null;
    const el = I.make(ctx && ctx.namespaceURI === 'http://www.w3.org/1999/xhtml' ? ctx.localName : 'body');
    rawInnerHTML(el, String(markup));
    const frag = document.createDocumentFragment();
    while (el.firstChild) frag.appendChild(el.firstChild);
    // Unlike `innerHTML`, its scripts are not "already started": they run
    // when the fragment is inserted (IMDb inserts ad slots, their
    // `register_ad` scripts included, this way). Fresh elements stand in
    // for the parser's inert ones.
    for (const old of frag.querySelectorAll('script')) {
      if (old.namespaceURI !== 'http://www.w3.org/1999/xhtml') continue;
      const n = I.make('script');
      for (const a of old.attributes) I.setAttr(n[ID], a.name, a.value);
      n.textContent = old.textContent;
      old.replaceWith(n);
    }
    return frag;
  },
  getClientRects() { return clientRects(this); },
  getBoundingClientRect() {
    const rs = clientRects(this);
    if (!rs.length) return new I.ours.DOMRect(0, 0, 0, 0);
    let x0 = Infinity, y0 = Infinity, x1 = -Infinity, y1 = -Infinity;
    for (const r of rs) { x0 = Math.min(x0, r.left); y0 = Math.min(y0, r.top); x1 = Math.max(x1, r.right); y1 = Math.max(y1, r.bottom); }
    return new I.ours.DOMRect(x0, y0, x1 - x0, y1 - y0);
  },
  toString() {
    const s = live(this);
    if (s.sc === s.ec && s.sc.nodeType === 3) return s.sc.data.slice(s.so, s.eo);
    let out = s.sc.nodeType === 3 ? s.sc.data.slice(s.so) : '';
    const walk = p => {
      for (let c = p.firstChild; c; c = c.nextSibling) {
        if (c.nodeType === 3) { if (isContained(c, s)) out += c.data; }
        else if (isContained(c, s) || isPartial(c, s)) walk(c);
      }
    };
    walk(commonAncestor(s));
    if (s.ec.nodeType === 3 && s.ec !== s.sc) out += s.ec.data.slice(0, s.eo);
    return out;
  },
});
// The document's selection: at most one range, shared with the page (user
// drags arrive through `I.setUserSelection`; script changes are reported
// so the page paints them).
class Selection {
  constructor() { illegal(); }
}
const sel = { range: null, backward: false };
let fromUser = false;
const anchor = () => (sel.range ? (sel.backward ? [sel.range[KEY].ec, sel.range[KEY].eo] : [sel.range[KEY].sc, sel.range[KEY].so]) : [null, 0]);
const focus = () => (sel.range ? (sel.backward ? [sel.range[KEY].sc, sel.range[KEY].so] : [sel.range[KEY].ec, sel.range[KEY].eo]) : [null, 0]);
// The selection as `s` has it, that of the document or of one shadow tree: a
// boundary in a tree further in is at the host, one outside is nowhere.
// (`null`: the tree the selection is in.)
const inTree = (node, offset, root) => {
  if (root === null) return [node, offset];
  for (let r; (r = rootOf(node)) !== root;) { if (!r.host) return null; offset = indexOf(r.host); node = r.host.parentNode; }
  return [node, offset];
};
const seen = s => {
  if (!sel.range) return null;
  const { sc, so, ec, eo } = live(sel.range), root = s[KEY];
  const a = inTree(sc, so, root), b = inTree(ec, eo, root);
  if (!a || !b) return null;
  if (a[0] === sc && b[0] === ec) return sel.range;
  return newRange(...a, ...b);
};
const anchorOf = s => { const r = seen(s); return !r ? [null, 0] : sel.backward ? [r[KEY].ec, r[KEY].eo] : [r[KEY].sc, r[KEY].so]; };
const focusOf = s => { const r = seen(s); return !r ? [null, 0] : sel.backward ? [r[KEY].sc, r[KEY].so] : [r[KEY].ec, r[KEY].eo]; };
// In the document or in a shadow tree of it.
const isShown = node => { let r = rootOf(node); while (r.host) r = rootOf(r.host); return r === document; };
let changeQueued = false;
let last = [];
const changed = () => {
  // (An event only for another selection.)
  const now = sel.range ? [...anchor(), ...focus()] : [];
  if (now.length === last.length && now.every((v, i) => v === last[i])) return;
  last = now;
  if (!fromUser) {
    const [a, ao] = anchor(), [f, fo] = focus();
    if (a && f && isShown(a) && isShown(f)) N.setSelection(a[ID], ao, f[ID], fo);
    else N.setSelection(-1, 0, -1, 0);
  }
  if (changeQueued) return;
  changeQueued = true;
  setTimeout(() => { changeQueued = false; I.dispatch(document, new I.Event('selectionchange')); }, 0);
};
// (The selection never leaves its document.)
const inDocument = n => n[OWNER] === here && N.connected(n[ID]);
function collapseTo(node, offset) {
  if (node === null || node === undefined) { if (sel.range) { sel.range = null; changed(); } return; }
  offset = boundary(node, offset);
  if (!inDocument(node)) return;
  const r = new Range();
  r.setStart(node, offset);
  sel.range = r; sel.backward = false;
  changed();
}
// `range.expand(unit)`: to the word, sentence, block or document around it.
const blockAround = n => {
  let b = n.nodeType === 1 ? n : n.parentNode;
  while (b && b.nodeType === 1 && b.parentNode && b.parentNode.nodeType === 1 && /^(inline|contents|none)/.test(b.isConnected ? I.styleOf(b).display : '')) b = b.parentNode;
  return b || n;
};
defineProps(Range.prototype, { expand(unit = '') {
  unit = String(unit).toLowerCase();
  const s = live(this);
  if (unit === 'document') { const b = document.body || document.documentElement; if (b) { setStart(this, b, 0); setEnd(this, b, nodeLength(b)); } return; }
  if (unit !== 'word' && unit !== 'sentence' && unit !== 'block') return;
  const bound = (node, offset, end) => {
    const walker = document.createTreeWalker(blockAround(node), 4), nodes = [];
    for (let t; (t = walker.nextNode());) nodes.push(t);
    if (!nodes.length) return [node, offset];
    // The offset in the block's text, and back.
    let at = 0;
    for (const t of nodes) { if (t === node) { at += offset; break; } if (cmp(t, 0, node, offset) < 0) at += t.length; else break; }
    const text = nodes.map(t => t.data).join('');
    let to = end ? text.length : 0;
    if (unit !== 'block') {
      for (const part of new G.Intl.Segmenter(undefined, { granularity: unit }).segment(text)) {
        const stop = part.index + part.segment.length;
        if (part.index <= at && (at < stop || stop === text.length)) { to = end ? stop : part.index; break; }
      }
    }
    for (const t of nodes) { if (to < t.length || (end && to === t.length) || t === nodes[nodes.length - 1]) return [t, Math.min(to, t.length)]; to -= t.length; }
  };
  const start = bound(s.sc, s.so, false), stop = bound(s.ec, s.eo, true);
  setStart(this, ...start);
  setEnd(this, ...stop);
} });
getters(Selection.prototype, {
  anchorNode() { return anchorOf(this)[0]; },
  anchorOffset() { return anchorOf(this)[1]; },
  focusNode() { return focusOf(this)[0]; },
  focusOffset() { return focusOf(this)[1]; },
  isCollapsed() { const r = seen(this); return !r || r.collapsed; },
  rangeCount() { return seen(this) ? 1 : 0; },
  baseNode() { return anchorOf(this)[0]; },
  baseOffset() { return anchorOf(this)[1]; },
  extentNode() { return focusOf(this)[0]; },
  extentOffset() { return focusOf(this)[1]; },
  type() { return !seen(this) ? 'None' : sel.range.collapsed ? 'Caret' : 'Range'; },
  direction() { return !sel.range || sel.range.collapsed ? 'none' : sel.backward ? 'backward' : 'forward'; },
});
defineProps(Selection.prototype, {
  getRangeAt(i) {
    const range = seen(this);
    if (Number(i) !== 0 || !range) throw domErr('IndexSizeError', `${i} is not a valid index.`);
    return range;
  },
  addRange(r) {
    if (!(r instanceof Range)) throw new TypeError("parameter 1 is not of type 'Range'.");
    if (sel.range || !isShown(r[KEY].sc)) return;
    sel.range = r; sel.backward = false;
    changed();
  },
  removeRange(r) {
    if (r !== sel.range || !r) throw domErr('NotFoundError', 'The given range isn\'t in document.');
    sel.range = null;
    changed();
  },
  removeAllRanges() { if (sel.range) { sel.range = null; changed(); } },
  empty() { this.removeAllRanges(); },
  collapse(node, offset = 0) { collapseTo(node, offset); },
  setPosition(node, offset = 0) { collapseTo(node, offset); },
  collapseToStart() {
    if (!sel.range) throw domErr('InvalidStateError', 'There is no selection to collapse.');
    const s = sel.range[KEY]; collapseTo(s.sc, s.so);
  },
  collapseToEnd() {
    if (!sel.range) throw domErr('InvalidStateError', 'There is no selection to collapse.');
    const s = sel.range[KEY]; collapseTo(s.ec, s.eo);
  },
  extend(node, offset = 0) {
    if (!sel.range) throw domErr('InvalidStateError', 'This Selection object doesn\'t have any Ranges.');
    checkNode(node);
    if (!inDocument(node)) return;
    const [an, ao] = anchor();
    this.setBaseAndExtent(an, ao, node, offset);
  },
  setBaseAndExtent(an, ao, fn, fo) {
    if (an === null || fn === null) { this.removeAllRanges(); return; }
    ao = boundary(an, ao); fo = boundary(fn, fo);
    if (!inDocument(an) || !inDocument(fn)) return;
    const r = new Range();
    const backward = rootOf(an) === rootOf(fn) && cmp(fn, fo, an, ao) < 0;
    if (backward) { r.setStart(fn, fo); r.setEnd(an, ao); } else { r.setStart(an, ao); r.setEnd(fn, fo); }
    sel.range = r; sel.backward = backward;
    changed();
  },
  selectAllChildren(node) {
    boundary(node, 0);
    if (!inDocument(node)) return;
    const r = new Range();
    r.selectNodeContents(node);
    sel.range = r; sel.backward = false;
    changed();
  },
  deleteFromDocument() { if (sel.range) sel.range.deleteContents(); },
  // The selection in tree order; a boundary in a shadow tree the caller does
  // not name is moved out to the host.
  getComposedRanges(...options) {
    const first = options[0];
    // (Without the chunk there is no shadow root.)
    I.loadChunk('wc');
    let roots = I.isA(first, 11) ? options : first === undefined || first === null ? [] : first.shadowRoots === undefined ? [] : [...first.shadowRoots];
    const bad = () => new TypeError("Failed to execute 'getComposedRanges' on 'Selection': Failed to read the 'shadowRoots' property from 'GetComposedRangesOptions': Failed to convert value to 'ShadowRoot'.");
    if (!roots.every(r => I.isA(r, 11))) throw bad();
    if (!sel.range) return [];
    const s = live(sel.range);
    const known = root => roots.some(r => r === root || contains(root, r) || (r.host && contains(root, r.host)));
    const out = (node, offset, after) => {
      for (let root; (root = rootOf(node)).host && !known(root);) { offset = indexOf(root.host) + (after ? 1 : 0); node = root.host.parentNode; }
      return [node, offset];
    };
    const [sc, so] = out(s.sc, s.so, false), [ec, eo] = out(s.ec, s.eo, true);
    return [new StaticRange({ startContainer: sc, startOffset: so, endContainer: ec, endOffset: eo })];
  },
  containsNode(node, partial = false) {
    if (!sel.range) return false;
    const s = live(sel.range);
    if (rootOf(node) !== rootOf(s.sc)) return false;
    if (partial) return sel.range.intersectsNode(node);
    const p = node.parentNode;
    if (!p) return false;
    const i = indexOf(node);
    return cmp(p, i, s.sc, s.so) >= 0 && cmp(p, i + 1, s.ec, s.eo) <= 0;
  },
  modify(alter, direction, granularity) {
    if (!sel.range) return;
    const a = String(alter).toLowerCase(), d = String(direction).toLowerCase();
    if (a !== 'move' && a !== 'extend') return;
    const forward = d === 'forward' || d === 'right';
    if (!forward && d !== 'backward' && d !== 'left') return;
    const r = N.modifySelection(a === 'extend', forward, String(granularity).toLowerCase());
    if (r) this.setBaseAndExtent(I.wrap(r[0]), r[1], I.wrap(r[2]), r[3]);
  },
  // Rendered text with block line breaks (`innerText`-like), as Chrome.
  toString() {
    if (!sel.range) return '';
    const s = sel.range[KEY];
    if (!seen(this)) return '';
    const text = isShown(s.sc) && isShown(s.ec) ? N.selectionText() : undefined;
    return text ?? sel.range.toString();
  },
});
for (const [C, tag] of [[AbstractRange, 'AbstractRange'], [StaticRange, 'StaticRange'], [Range, 'Range'], [Selection, 'Selection']]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: tag, configurable: true });
I.setUserSelection = (a, ao, f, fo) => {
  fromUser = true;
  try {
    if (a < 0) sel.range = null;
    else {
      const an = I.wrap(a), fn = I.wrap(f);
      const backward = cmp(fn, fo, an, ao) < 0;
      sel.range = backward ? newRange(fn, fo, an, ao) : newRange(an, ao, fn, fo);
      sel.backward = backward;
    }
    changed();
  } finally { fromUser = false; }
};
// (A shadow root's `getSelection()` is an object of its own.)
I.selectionOf = root => { const s = Object.create(Selection.prototype); s[KEY] = root; return s; };
I.selection = I.selectionOf(document);
({ AbstractRange, StaticRange, Range, Selection });
}
//# chunk svg
'use strict';
{
const { I, N } = this;
const G = globalThis;
const { ID, KEY, getters, defineProps, illegal, domErr, wrap } = I;
const SVGElement = I.SVGElement;
// An attribute as it is drawn: animated, or its own.
const shown = (id, name) => (I.smilValue ? I.smilValue(id, name) : null) ?? N.getAttr(id, name);
const num = (el, name, dflt = 0) => {
  const v = N.getAttr(el[ID], name);
  if (v === null || v === '') return dflt;
  const n = parseFloat(v);
  return isNaN(n) ? dflt : n;
};
const setNum = (el, name, v) => I.setAttr(el[ID], name, String(v));

// --- Standalone SVG value types --------------------------------------------
class SVGAnimatedString { constructor() { illegal(); } }
class SVGLength { constructor() { illegal(); } }
for (const [k, v] of [['SVG_LENGTHTYPE_NUMBER', 1], ['SVG_LENGTHTYPE_PERCENTAGE', 2], ['SVG_LENGTHTYPE_EMS', 3], ['SVG_LENGTHTYPE_EXS', 4], ['SVG_LENGTHTYPE_PX', 5], ['SVG_LENGTHTYPE_CM', 6], ['SVG_LENGTHTYPE_MM', 7], ['SVG_LENGTHTYPE_IN', 8], ['SVG_LENGTHTYPE_PT', 9], ['SVG_LENGTHTYPE_PC', 10]]) { SVGLength[k] = v; SVGLength.prototype[k] = v; }
class SVGAnimatedLength {
  constructor() { illegal(); }
}
getters(SVGAnimatedLength.prototype, {
  baseVal() { return lengthVal(this[KEY]); },
  animVal() { const k = this[KEY]; return lengthVal(k.shown || (k.shown = { el: k.el, name: k.name, live: true })); },
});
function lengthVal(k) { if (!k.length) { I.loadChunk('svgparts'); k.length = Object.create(SVGLength.prototype); k.length[KEY] = { el: k.el, name: k.name, live: k.live }; } return k.length; }
function animLen(el, name) { const o = Object.create(SVGAnimatedLength.prototype); o[KEY] = { el, name }; return o; }
class SVGRect { constructor() { illegal(); } }
const rectFields = (el, read) => el[KEY] && el[KEY].rect;
function svgRectObj(get, set) {
  const o = Object.create(SVGRect.prototype);
  o[KEY] = { get, set };
  return o;
}
for (const f of ['x', 'y', 'width', 'height']) {
  Object.defineProperty(SVGRect.prototype, f, {
    get() { return this[KEY].get(f); },
    set(v) { this[KEY].set(f, +v || 0); },
    configurable: true, enumerable: true,
  });
}
class SVGAnimatedRect { constructor() { illegal(); } }
getters(SVGAnimatedRect.prototype, { baseVal() { return this[KEY].get(); }, animVal() { return this[KEY].get(true); } });
class SVGPoint {
  constructor() { illegal(); }
  matrixTransform(m) {
    const x = this.x, y = this.y;
    return pointObj(m.a * x + m.c * y + m.e, m.b * x + m.d * y + m.f);
  }
}
getters(SVGPoint.prototype, { x: [function () { return this[KEY].x; }, function (v) { this[KEY].x = +v || 0; }], y: [function () { return this[KEY].y; }, function (v) { this[KEY].y = +v || 0; }] });
const pointObj = (x, y) => { const o = Object.create(SVGPoint.prototype); o[KEY] = { x, y }; return o; };
class SVGMatrix {
  constructor() { illegal(); }
  multiply(m) { const a = this; return matrixObj(a.a * m.a + a.c * m.b, a.b * m.a + a.d * m.b, a.a * m.c + a.c * m.d, a.b * m.c + a.d * m.d, a.a * m.e + a.c * m.f + a.e, a.b * m.e + a.d * m.f + a.f); }
  inverse() {
    const d = this.a * this.d - this.b * this.c;
    if (!d) return matrixObj(0, 0, 0, 0, 0, 0);
    return matrixObj(this.d / d, -this.b / d, -this.c / d, this.a / d, (this.c * this.f - this.d * this.e) / d, (this.b * this.e - this.a * this.f) / d);
  }
  translate(x, y) { return this.multiply(matrixObj(1, 0, 0, 1, +x || 0, +y || 0)); }
  scale(s, sy) { return this.multiply(matrixObj(+s || 0, 0, 0, sy === undefined ? +s || 0 : +sy || 0, 0, 0)); }
  scaleNonUniform(sx, sy) { return this.scale(sx, sy); }
  rotate(deg) { const r = deg * Math.PI / 180, c = Math.cos(r), s = Math.sin(r); return this.multiply(matrixObj(c, s, -s, c, 0, 0)); }
  rotateFromVector(x, y) { return this.rotate(Math.atan2(y, x) * 180 / Math.PI); }
  flipX() { return this.multiply(matrixObj(-1, 0, 0, 1, 0, 0)); }
  flipY() { return this.multiply(matrixObj(1, 0, 0, -1, 0, 0)); }
  skewX(deg) { return this.multiply(matrixObj(1, 0, Math.tan(deg * Math.PI / 180), 1, 0, 0)); }
  skewY(deg) { return this.multiply(matrixObj(1, Math.tan(deg * Math.PI / 180), 0, 1, 0, 0)); }
}
const MATRIX_FIELDS = ['a', 'b', 'c', 'd', 'e', 'f'];
for (const f of MATRIX_FIELDS) Object.defineProperty(SVGMatrix.prototype, f, { get() { return this[KEY][f]; }, set(v) { this[KEY][f] = +v || 0; if (this[KEY].changed) this[KEY].changed(); }, configurable: true, enumerable: true });
const matrixObj = (a, b, c, d, e, f) => { const o = Object.create(SVGMatrix.prototype); o[KEY] = { a, b, c, d, e, f }; return o; };
class SVGTransform {
  constructor() { illegal(); }
  setMatrix(m) { setTransform(this, { type: 1, angle: 0, m: MATRIX_FIELDS.map(f => +m[f] || 0) }); }
  setTranslate(x, y) { setTransform(this, transformOf('translate', [+x || 0, +y || 0])); }
  setScale(sx, sy) { setTransform(this, transformOf('scale', [+sx || 0, +(sy ?? sx) || 0])); }
  setRotate(angle, cx, cy) { setTransform(this, transformOf('rotate', [+angle || 0, +cx || 0, +cy || 0])); }
  setSkewX(angle) { setTransform(this, transformOf('skewX', [+angle || 0])); }
  setSkewY(angle) { setTransform(this, transformOf('skewY', [+angle || 0])); }
}
// `[KEY]` is what `transformOf` returns, plus `changed()` in a list.
const transformObj = t => { const o = Object.create(SVGTransform.prototype); o[KEY] = t; return o; };
const setTransform = (o, t) => { const { changed } = o[KEY]; o[KEY] = Object.assign(t, { changed }); if (changed) changed(); };
getters(SVGTransform.prototype, {
  type() { return this[KEY].type; },
  // Writing to its fields makes this a matrix transform.
  matrix() {
    const o = matrixObj(...this[KEY].m);
    o[KEY].changed = () => this.setMatrix(o);
    return o;
  },
  angle() { return this[KEY].angle; },
});
for (const [k, v] of [['SVG_TRANSFORM_UNKNOWN', 0], ['SVG_TRANSFORM_MATRIX', 1], ['SVG_TRANSFORM_TRANSLATE', 2], ['SVG_TRANSFORM_SCALE', 3], ['SVG_TRANSFORM_ROTATE', 4], ['SVG_TRANSFORM_SKEWX', 5], ['SVG_TRANSFORM_SKEWY', 6]]) { SVGTransform[k] = v; SVGTransform.prototype[k] = v; }
class SVGTransformList { constructor() { illegal(); } }
getters(SVGTransformList.prototype, {
  numberOfItems() { return this[KEY].items.length; },
  length() { return this[KEY].items.length; },
});
// Replace `drop` items at `i` with `add` (copied when it is in a list).
const spliceTransforms = (list, i, drop, ...add) => {
  const k = list[KEY];
  add = add.map(t => {
    if (!(t instanceof SVGTransform)) throw new TypeError("parameter 1 is not of type 'SVGTransform'.");
    if (t[KEY].changed) t = transformObj({ ...t[KEY] });
    t[KEY].changed = k.changed;
    return t;
  });
  const out = k.items.splice(i, drop, ...add);
  for (const t of out) t[KEY].changed = undefined;
  k.changed();
  return add[0] || out[0];
};
const transformAt = (list, i) => {
  i >>>= 0;
  const n = list[KEY].items.length;
  if (i >= n) throw domErr('IndexSizeError', `The index provided (${i}) is greater than or equal to the maximum bound (${n}).`);
  return i;
};
defineProps(SVGTransformList.prototype, {
  clear() { if (this[KEY].items.length) spliceTransforms(this, 0, Infinity); },
  initialize(t) { return spliceTransforms(this, 0, Infinity, t); },
  getItem(i) { return this[KEY].items[transformAt(this, i)]; },
  insertItemBefore(t, i) { return spliceTransforms(this, Math.min(i >>> 0, this[KEY].items.length), 0, t); },
  replaceItem(t, i) { return spliceTransforms(this, transformAt(this, i), 1, t); },
  appendItem(t) { return spliceTransforms(this, this[KEY].items.length, 0, t); },
  removeItem(i) { return spliceTransforms(this, transformAt(this, i), 1); },
  createSVGTransformFromMatrix(m) { const t = transformObj({}); t.setMatrix(m); return t; },
  consolidate() {
    const { items } = this[KEY];
    if (!items.length) return null;
    return spliceTransforms(this, 0, Infinity, transformObj({ type: 1, angle: 0, m: items.reduce((m, t) => mul(m, t[KEY].m), IDENTITY) }));
  },
});
SVGTransformList.prototype[Symbol.iterator] = function () { return this[KEY].items.values(); };
class SVGAnimatedTransformList { constructor() { illegal(); } }
getters(SVGAnimatedTransformList.prototype, { baseVal() { return this[KEY].get(); }, animVal() { return this[KEY].get(true); } });
class SVGPreserveAspectRatio { constructor() { illegal(); } }
for (const [k, v] of [['SVG_PRESERVEASPECTRATIO_UNKNOWN', 0], ['SVG_PRESERVEASPECTRATIO_NONE', 1], ['SVG_PRESERVEASPECTRATIO_XMINYMIN', 2], ['SVG_PRESERVEASPECTRATIO_XMIDYMIN', 3], ['SVG_PRESERVEASPECTRATIO_XMAXYMIN', 4], ['SVG_PRESERVEASPECTRATIO_XMINYMID', 5], ['SVG_PRESERVEASPECTRATIO_XMIDYMID', 6], ['SVG_PRESERVEASPECTRATIO_XMAXYMID', 7], ['SVG_PRESERVEASPECTRATIO_XMINYMAX', 8], ['SVG_PRESERVEASPECTRATIO_XMIDYMAX', 9], ['SVG_PRESERVEASPECTRATIO_XMAXYMAX', 10]]) { SVGPreserveAspectRatio[k] = v; SVGPreserveAspectRatio.prototype[k] = v; }
for (const [k, v] of [['SVG_MEETORSLICE_UNKNOWN', 0], ['SVG_MEETORSLICE_MEET', 1], ['SVG_MEETORSLICE_SLICE', 2]]) { SVGPreserveAspectRatio[k] = v; SVGPreserveAspectRatio.prototype[k] = v; }
class SVGAnimatedEnumeration { constructor() { illegal(); } }
// `KEY`: [element, attribute, keywords of values 1…, default value].
getters(SVGAnimatedEnumeration.prototype, {
  baseVal: [function () { return enumOf(this[KEY], N.getAttr); }, function (v) {
    const [el, name, words] = this[KEY], word = words[(v >>> 0) - 1];
    if (!word) throw new TypeError(`Failed to set the 'baseVal' property on 'SVGAnimatedEnumeration': The enumeration value provided is ${v >>> 0 ? 'larger than the largest allowed value' : '0, which is not settable'}.`);
    I.setAttr(el[ID], name, word);
  }],
  animVal() { return enumOf(this[KEY], shown); },
});
const enumOf = ([el, name, words, initial], read) => { const i = words.indexOf(read(el[ID], name)); return i < 0 ? initial : i + 1; };
const animEnum = I.svgEnum = (el, name, words, initial = 1) => { const o = Object.create(SVGAnimatedEnumeration.prototype); o[KEY] = [el, name, words, initial]; return o; };
class SVGAnimatedNumber { constructor() { illegal(); } }
// `at`: the component of a one-or-two-number attribute (`stdDeviation`).
getters(SVGAnimatedNumber.prototype, {
  baseVal: [function () {
    const { el, name, initial = 0, at } = this[KEY];
    if (at === undefined) return num(el, name, initial);
    const pair = (N.getAttr(el[ID], name) || '').trim().split(/[\s,]+/).filter(Boolean).map(Number);
    return pair[at] ?? pair[0] ?? initial;
  }, function (v) {
    const { el, name, initial = 0, at } = this[KEY];
    if (at === undefined) { setNum(el, name, +v || 0); return; }
    const other = I.svgNumber(el, name, initial, 1 - at).baseVal;
    I.setAttr(el[ID], name, at ? `${other} ${+v || 0}` : `${+v || 0} ${other}`);
  }],
  animVal() { const { el, name, at } = this[KEY], v = at === undefined && I.smilValue ? I.smilValue(el[ID], name) : null; return v === null ? this.baseVal : parseFloat(v) * (/%\s*$/.test(v) ? 0.01 : 1) || 0; },
});
I.svgNumber = (el, name, initial, at) => { const o = Object.create(SVGAnimatedNumber.prototype); o[KEY] = { el, name, initial, at }; return o; };

defineProps(G, { SVGAnimatedString, SVGLength, SVGAnimatedLength, SVGRect, SVGAnimatedRect, SVGPoint, SVGMatrix, SVGTransform, SVGTransformList, SVGAnimatedTransformList, SVGPreserveAspectRatio, SVGAnimatedEnumeration, SVGAnimatedNumber });

// --- element classes --------------------------------------------------------
const PARENT = {
  SVGGraphicsElement: 'SVGElement', SVGGeometryElement: 'SVGGraphicsElement', SVGTextContentElement: 'SVGGraphicsElement',
  SVGSVGElement: 'SVGGraphicsElement', SVGGElement: 'SVGGraphicsElement', SVGUseElement: 'SVGGraphicsElement', SVGImageElement: 'SVGGraphicsElement',
  SVGAElement: 'SVGGraphicsElement', SVGSwitchElement: 'SVGGraphicsElement', SVGForeignObjectElement: 'SVGGraphicsElement',
  SVGPathElement: 'SVGGeometryElement', SVGRectElement: 'SVGGeometryElement', SVGCircleElement: 'SVGGeometryElement', SVGEllipseElement: 'SVGGeometryElement',
  SVGLineElement: 'SVGGeometryElement', SVGPolylineElement: 'SVGGeometryElement', SVGPolygonElement: 'SVGGeometryElement',
  SVGTextPositioningElement: 'SVGTextContentElement', SVGTextElement: 'SVGTextPositioningElement', SVGTSpanElement: 'SVGTextPositioningElement', SVGTextPathElement: 'SVGTextContentElement',
  SVGDefsElement: 'SVGGraphicsElement', SVGSymbolElement: 'SVGGraphicsElement', SVGMarkerElement: 'SVGElement', SVGMaskElement: 'SVGElement',
  SVGPatternElement: 'SVGElement', SVGClipPathElement: 'SVGElement', SVGGradientElement: 'SVGElement',
  SVGLinearGradientElement: 'SVGGradientElement', SVGRadialGradientElement: 'SVGGradientElement',
  SVGStopElement: 'SVGElement', SVGFilterElement: 'SVGElement', SVGTitleElement: 'SVGElement', SVGDescElement: 'SVGElement',
  SVGMetadataElement: 'SVGElement', SVGStyleElement: 'SVGElement', SVGScriptElement: 'SVGElement', SVGViewElement: 'SVGElement',
  SVGAnimationElement: 'SVGElement', SVGMPathElement: 'SVGElement',
  SVGAnimateElement: 'SVGAnimationElement', SVGAnimateTransformElement: 'SVGAnimationElement', SVGAnimateMotionElement: 'SVGAnimationElement', SVGSetElement: 'SVGAnimationElement',
};
const BY = { SVGElement };
for (const name of Object.keys(PARENT)) {
  const C = { [name]: class extends BY[PARENT[name]] {} }[name];
  BY[name] = C;
  Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  I.ours[name] = C;
  defineProps(G, { [name]: C });
}
const cls = name => BY[name];
// Tag → class, and the prototype `elementProto` returns for a wrapped node.
const TAGS = {};
for (const entry of 'svg:SVGSVGElement g:SVGGElement path:SVGPathElement rect:SVGRectElement circle:SVGCircleElement ellipse:SVGEllipseElement line:SVGLineElement polyline:SVGPolylineElement polygon:SVGPolygonElement text:SVGTextElement tspan:SVGTSpanElement textPath:SVGTextPathElement use:SVGUseElement image:SVGImageElement a:SVGAElement defs:SVGDefsElement symbol:SVGSymbolElement marker:SVGMarkerElement linearGradient:SVGLinearGradientElement radialGradient:SVGRadialGradientElement stop:SVGStopElement pattern:SVGPatternElement clipPath:SVGClipPathElement mask:SVGMaskElement filter:SVGFilterElement foreignObject:SVGForeignObjectElement title:SVGTitleElement desc:SVGDescElement metadata:SVGMetadataElement style:SVGStyleElement script:SVGScriptElement view:SVGViewElement switch:SVGSwitchElement animate:SVGAnimateElement animateTransform:SVGAnimateTransformElement animateMotion:SVGAnimateMotionElement set:SVGSetElement'.split(' ')) {
  const i = entry.indexOf(':');
  TAGS[entry.slice(0, i)] = BY[entry.slice(i + 1)];
}
I.svgProto = name => (TAGS[name] || (/^fe[A-Z]/.test(name) && (I.loadChunk('svgmore'), I.svgFilterClass(name))) || SVGElement).prototype;

// --- geometry ----------------------------------------------------------------
// Matrices are `[a, b, c, d, e, f]`, boxes `[x, y, width, height]`.
const IDENTITY = [1, 0, 0, 1, 0, 0];
const mul = (m, n) => [
  m[0] * n[0] + m[2] * n[1], m[1] * n[0] + m[3] * n[1], m[0] * n[2] + m[2] * n[3],
  m[1] * n[2] + m[3] * n[3], m[0] * n[4] + m[2] * n[5] + m[4], m[1] * n[4] + m[3] * n[5] + m[5],
];
// The box around box `b` mapped by `m`.
const mapBox = (m, b) => {
  const xs = [m[0] * b[0], m[0] * (b[0] + b[2])], ys = [m[1] * b[0], m[1] * (b[0] + b[2])];
  const xt = [m[2] * b[1], m[2] * (b[1] + b[3])], yt = [m[3] * b[1], m[3] * (b[1] + b[3])];
  const x = Math.min(...xs) + Math.min(...xt) + m[4], y = Math.min(...ys) + Math.min(...yt) + m[5];
  return [x, y, Math.max(...xs) + Math.max(...xt) + m[4] - x, Math.max(...ys) + Math.max(...yt) + m[5] - y];
};
const unite = (a, b) => {
  if (!a || !b) return a || b;
  const x = Math.min(a[0], b[0]), y = Math.min(a[1], b[1]);
  return [x, y, Math.max(a[0] + a[2], b[0] + b[2]) - x, Math.max(a[1] + a[3], b[1] + b[3]) - y];
};
// The parent when it belongs to the same SVG image.
const svgParent = el => {
  const p = N.parent(el[ID]);
  return p != null && N.kind(p) === 1 && N.ns(p) === 1 && N.name(p) !== 'foreignObject' ? wrap(p) : null;
};
const nameOf = el => N.name(el[ID]);
const isOuter = el => nameOf(el) === 'svg' && !svgParent(el);
const cssPx = (el, prop) => parseFloat(N.cs(el[ID], null, prop)) || 0;
// Border and padding of a box: left, top, right, bottom.
const edgesOf = el => ['left', 'top', 'right', 'bottom'].map(s => cssPx(el, `border-${s}-width`) + cssPx(el, `padding-${s}`));
const viewBoxNumbers = el => {
  const v = (shown(el[ID], 'viewBox') || '').trim().split(/[\s,]+/).map(parseFloat);
  return v.length === 4 && v.every(n => !isNaN(n)) ? v : null;
};
// The size of the viewport an `<svg>` element makes.
const viewportSize = el => {
  if (!isOuter(el)) return [lengthOf(el, 'width', '100%'), lengthOf(el, 'height', '100%')];
  const own = ['width', 'height'].map(p => parseFloat(N.cs(el[ID], null, p)));
  if (own.some(isNaN)) return [num(el, 'width', 300), num(el, 'height', 150)];
  if (N.cs(el[ID], null, 'box-sizing') !== 'border-box') return own;
  const e = edgesOf(el);
  return [own[0] - e[0] - e[2], own[1] - e[1] - e[3]];
};
// An attribute's `<length>` in user units.
const PER_UNIT = { px: 1, in: 96, cm: 96 / 2.54, mm: 96 / 25.4, q: 96 / 101.6, pt: 4 / 3, pc: 16 };
// `given`: this text instead of the attribute's.
function lengthOf(el, name, dflt, given) {
  // (`cx`, `r`, … as CSS properties win over the attributes.)
  const css = given === undefined && /^[cr]?[xyr]$/.test(name) && name.length + (name === 'r') === 2 ? N.cs(el[ID], null, name) : '';
  const text = given ?? (css && css !== '0px' && css !== 'auto' ? css : shown(el[ID], name) || dflt || '');
  const m = /^\s*([-+]?(?:\d+\.?\d*|\.\d+)(?:e[-+]?\d+)?)\s*([a-z%]*)/i.exec(text);
  if (!m) return 0;
  const n = parseFloat(m[1]), unit = m[2].toLowerCase();
  if (!unit) return n;
  if (unit === '%') {
    let svg = svgParent(el);
    while (svg && nameOf(svg) !== 'svg') svg = svgParent(svg);
    if (!svg) { svg = el; if (nameOf(el) !== 'svg') return 0; }
    const vb = viewBoxNumbers(svg);
    const [w, h] = vb ? [vb[2], vb[3]] : viewportSize(svg);
    const whole = /^(x|cx|x1|x2|dx|rx|width)$/.test(name) ? w : /^(y|cy|y1|y2|dy|ry|height)$/.test(name) ? h : Math.hypot(w, h) / Math.SQRT2;
    return n * whole / 100;
  }
  if (unit === 'em' || unit === 'rem') return n * cssPx(unit === 'em' ? el : I.document.documentElement, 'font-size');
  if (unit === 'ex') return n * cssPx(el, 'font-size') / 2;
  return n * (PER_UNIT[unit] || 1);
}
// viewBox → viewport (`preserveAspectRatio`).
const fitMatrix = (el, w, h) => {
  const vb = viewBoxNumbers(el);
  if (!vb || !(vb[2] > 0 && vb[3] > 0)) return IDENTITY;
  let sx = w / vb[2], sy = h / vb[3];
  const par = (shown(el[ID], 'preserveAspectRatio') || '').trim();
  if (!par.startsWith('none')) sx = sy = /\bslice\b/.test(par) ? Math.max(sx, sy) : Math.min(sx, sy);
  const at = /x(Min|Mid|Max)Y(Min|Mid|Max)/.exec(par) || [, 'Mid', 'Mid'];
  const part = { Min: 0, Mid: .5, Max: 1 };
  const free = par.startsWith('none') ? [0, 0] : [(w - vb[2] * sx) * part[at[1]], (h - vb[3] * sy) * part[at[2]]];
  return [sx, 0, 0, sy, free[0] - vb[0] * sx, free[1] - vb[1] * sy];
};
const attrMatrix = el => {
  let m = IDENTITY;
  for (const t of parseTransforms(shown(el[ID], 'transform'))) m = mul(m, t.m);
  return m;
};
// What an `<animateMotion>` adds before its own transform.
const motionMatrix = (el, m) => {
  const text = I.smilValue ? I.smilValue(el[ID], 'motion') : null;
  return text ? mul(parseTransforms(text).reduce((a, t) => mul(a, t.m), IDENTITY), m) : m;
};
// The element's own `transform`: the property, else the attribute.
const ownMatrix = el => {
  const css = N.svgTransform(el[ID]);
  return motionMatrix(el, css.length ? css : attrMatrix(el));
};
// The content box of an outermost `<svg>` → the window: its own CSS
// transform, scaled as the page scales it.
const placeMatrix = el => {
  const r = I.Element.prototype.getBoundingClientRect.call(el);
  const [w, h] = viewportSize(el), e = edgesOf(el);
  const size = [w + e[0] + e[2], h + e[1] + e[3]];
  const css = N.cs(el[ID], null, 'transform');
  const own = css && css.startsWith('matrix(') ? css.slice(7, -1).split(',').map(Number) : IDENTITY;
  const shape = mapBox([own[0], own[1], own[2], own[3], 0, 0], [0, 0, ...size]);
  const kx = shape[2] ? r.width / shape[2] : 1, ky = shape[3] ? r.height / shape[3] : 1;
  const m = [own[0] * kx, own[1] * ky, own[2] * kx, own[3] * ky, 0, 0];
  const c = mul(m, [1, 0, 0, 1, size[0] / 2, size[1] / 2]);
  m[4] = r.left + r.width / 2 - c[4];
  m[5] = r.top + r.height / 2 - c[5];
  return mul(m, [1, 0, 0, 1, e[0], e[1]]);
};
// User space of `el` → its nearest viewport, or the window.
const ctmOf = (el, screen) => {
  let m = IDENTITY;
  for (let e = el; e; e = svgParent(e)) {
    if (nameOf(e) !== 'svg') { m = mul(ownMatrix(e), m); continue; }
    m = mul(fitMatrix(e, ...viewportSize(e)), m);
    if (isOuter(e)) return screen ? mul(placeMatrix(e), m) : m;
    m = mul(mul(ownMatrix(e), [1, 0, 0, 1, lengthOf(e, 'x'), lengthOf(e, 'y')]), m);
    if (!screen && e !== el) return m;
  }
  return m;
};
// Path data as absolute `['M', x, y]`, `['L', x, y]`,
// `['C', x1, y1, x2, y2, x, y]` and `['Z', x, y]`, up to the first error.
const ARGS = { M: 2, L: 2, H: 1, V: 1, C: 6, S: 4, Q: 4, T: 2, A: 7, Z: 0 };
const parsePath = d => {
  const out = [], number = /[\s,]*([-+]?(?:\d+\.?\d*|\.\d+)(?:e[-+]?\d+)?)/iy, flag = /[\s,]*([01])/y, letter = /[\s,]*([a-z])/iy;
  let at = 0, cmd = '', x = 0, y = 0, sx = 0, sy = 0, cx = 0, cy = 0, last = '';
  const take = re => { re.lastIndex = at; const m = re.exec(d); if (m) at = re.lastIndex; return m && m[1]; };
  for (;;) {
    const l = take(letter);
    if (l) cmd = l;
    else if (!cmd || cmd === 'z' || cmd === 'Z') return out;
    const op = cmd.toUpperCase(), rel = op !== cmd;
    if (!(op in ARGS) || (!out.length && op !== 'M')) return out;
    const a = [];
    for (let i = 0; i < ARGS[op]; i++) {
      const v = take(op === 'A' && (i === 3 || i === 4) ? flag : number);
      if (v === null) return out;
      a.push(+v);
    }
    const ox = rel ? x : 0, oy = rel ? y : 0;
    const curve = (x1, y1, x2, y2, nx, ny) => { out.push(['C', x1, y1, x2, y2, nx, ny]); x = nx; y = ny; };
    const line = (nx, ny) => { out.push(['L', nx, ny]); x = nx; y = ny; };
    const quad = (qx, qy, nx, ny) => { cx = qx; cy = qy; curve(x + (qx - x) * 2 / 3, y + (qy - y) * 2 / 3, nx + (qx - nx) * 2 / 3, ny + (qy - ny) * 2 / 3, nx, ny); };
    if (op === 'M') { x = sx = a[0] + ox; y = sy = a[1] + oy; out.push(['M', x, y]); cmd = rel ? 'l' : 'L'; }
    else if (op === 'L') line(a[0] + ox, a[1] + oy);
    else if (op === 'H') line(a[0] + ox, y);
    else if (op === 'V') line(x, a[0] + oy);
    else if (op === 'C') { cx = a[2] + ox; cy = a[3] + oy; curve(a[0] + ox, a[1] + oy, cx, cy, a[4] + ox, a[5] + oy); }
    else if (op === 'S') { const near = last === 'C' || last === 'S'; const x1 = near ? 2 * x - cx : x, y1 = near ? 2 * y - cy : y; cx = a[0] + ox; cy = a[1] + oy; curve(x1, y1, cx, cy, a[2] + ox, a[3] + oy); }
    else if (op === 'Q') quad(a[0] + ox, a[1] + oy, a[2] + ox, a[3] + oy);
    else if (op === 'T') { const near = last === 'Q' || last === 'T'; quad(near ? 2 * x - cx : x, near ? 2 * y - cy : y, a[0] + ox, a[1] + oy); }
    else if (op === 'A') arcTo(x, y, a[0], a[1], a[2], a[3], a[4], a[5] + ox, a[6] + oy, curve, line);
    else { out.push(['Z', sx, sy]); x = sx; y = sy; }
    last = op;
  }
};
// An elliptical arc as cubic curves (SVG implementation notes B.2.4).
function arcTo(x0, y0, rx, ry, deg, large, sweep, x, y, curve, line) {
  rx = Math.abs(rx); ry = Math.abs(ry);
  if (x0 === x && y0 === y) return;
  if (!rx || !ry) return line(x, y);
  const phi = deg * Math.PI / 180, c = Math.cos(phi), s = Math.sin(phi);
  const hx = (x0 - x) / 2, hy = (y0 - y) / 2, px = c * hx + s * hy, py = c * hy - s * hx;
  const grow = Math.sqrt((px / rx) ** 2 + (py / ry) ** 2);
  if (grow > 1) { rx *= grow; ry *= grow; }
  const over = (rx * py) ** 2 + (ry * px) ** 2;
  const k = (large === sweep ? -1 : 1) * Math.sqrt(Math.max(0, ((rx * ry) ** 2 - over) / over));
  const qx = k * rx * py / ry, qy = -k * ry * px / rx;
  const mx = c * qx - s * qy + (x0 + x) / 2, my = s * qx + c * qy + (y0 + y) / 2;
  const from = Math.atan2((py - qy) / ry, (px - qx) / rx);
  let turn = Math.atan2((-py - qy) / ry, (-px - qx) / rx) - from;
  if (sweep && turn < 0) turn += 2 * Math.PI;
  if (!sweep && turn > 0) turn -= 2 * Math.PI;
  const n = Math.max(1, Math.ceil(Math.abs(turn) / (Math.PI / 2) - 1e-9)), step = turn / n, t = 4 / 3 * Math.tan(step / 4);
  const at = (a, da, db) => { const u = rx * (Math.cos(a) - da * Math.sin(a)), v = ry * (Math.sin(a) + db * Math.cos(a)); return [c * u - s * v + mx, s * u + c * v + my]; };
  for (let i = 0; i < n; i++) {
    const a = from + i * step, b = a + step;
    curve(...at(a, t, t), ...at(b, -t, -t), ...(i === n - 1 ? [x, y] : at(b, 0, 0)));
  }
}
const pointsOf = el => {
  const v = (shown(el[ID], 'points') || '').match(/[-+]?(?:\d+\.?\d*|\.\d+)(?:e[-+]?\d+)?/gi) || [];
  return Array.from({ length: v.length >> 1 }, (_, i) => [+v[2 * i], +v[2 * i + 1]]);
};
const ellipsePath = (cx, cy, rx, ry) => !(rx > 0 && ry > 0) ? '' :
  `M${cx + rx} ${cy}A${rx} ${ry} 0 0 1 ${cx} ${cy + ry}A${rx} ${ry} 0 0 1 ${cx - rx} ${cy}A${rx} ${ry} 0 0 1 ${cx} ${cy - ry}A${rx} ${ry} 0 0 1 ${cx + rx} ${cy}Z`;
// The outline of a basic shape as path data; null for other elements.
const outlineOf = el => {
  const l = (n, d) => lengthOf(el, n, d);
  switch (nameOf(el)) {
    case 'path': return shown(el[ID], 'd') || '';
    case 'rect': {
      const x = l('x'), y = l('y'), w = l('width'), h = l('height');
      if (!(w > 0 && h > 0)) return '';
      const has = n => shown(el[ID], n) !== null;
      const rx = Math.min(w / 2, l(has('rx') ? 'rx' : 'ry')), ry = Math.min(h / 2, l(has('ry') ? 'ry' : 'rx'));
      if (!(rx > 0 && ry > 0)) return `M${x} ${y}H${x + w}V${y + h}H${x}Z`;
      const arc = (dx, dy) => `a${rx} ${ry} 0 0 1 ${dx} ${dy}`;
      return `M${x + rx} ${y}H${x + w - rx}${arc(rx, ry)}V${y + h - ry}${arc(-rx, ry)}H${x + rx}${arc(-rx, -ry)}V${y + ry}${arc(rx, -ry)}Z`;
    }
    case 'circle': { const r = l('r'); return ellipsePath(l('cx'), l('cy'), r, r); }
    case 'ellipse': return ellipsePath(l('cx'), l('cy'), l(shown(el[ID], 'rx') === null ? 'ry' : 'rx'), l(shown(el[ID], 'ry') === null ? 'rx' : 'ry'));
    case 'line': return `M${l('x1')} ${l('y1')}L${l('x2')} ${l('y2')}`;
    case 'polyline': case 'polygon': {
      const p = pointsOf(el);
      return p.length ? 'M' + p.map(q => q.join(' ')).join('L') + (nameOf(el) === 'polygon' ? 'Z' : '') : '';
    }
  }
  return null;
};
// The exact box around path commands.
const pathBox = path => {
  let box = null, x = 0, y = 0;
  const add = (px, py) => { box = unite(box, [px, py, 0, 0]); };
  for (const [op, ...a] of path) {
    if (op === 'C') {
      const cubic = (i, t) => { const p = i ? y : x, u = 1 - t; return u * u * u * p + 3 * u * u * t * a[i] + 3 * u * t * t * a[i + 2] + t * t * t * a[i + 4]; };
      for (const i of [0, 1]) {
        const p = i ? y : x, qa = a[i + 4] - 3 * a[i + 2] + 3 * a[i] - p, qb = 2 * (a[i + 2] - 2 * a[i] + p), qc = a[i] - p;
        const root = Math.sqrt(qb * qb - 4 * qa * qc);
        for (const t of Math.abs(qa) < 1e-9 ? [-qc / qb] : [(-qb + root) / (2 * qa), (-qb - root) / (2 * qa)]) if (t > 0 && t < 1) add(cubic(0, t), cubic(1, t));
      }
    }
    add(a[a.length - 2], a[a.length - 1]);
    [x, y] = a.slice(-2);
  }
  return box;
};
// Path commands as polylines `{ points, closed }`; the last one asked for
// is kept (scripts walk along one path).
let flattened = { d: null };
const flatten = d => {
  if (flattened.d === d) return flattened;
  const lines = [];
  let cur = null, x = 0, y = 0;
  const start = () => { if (!cur) lines.push(cur = { points: [[x, y]], closed: false }); return cur.points; };
  for (const [op, ...a] of parsePath(d)) {
    if (op === 'M') cur = null;
    else if (op === 'L') start().push(a);
    else if (op === 'C') {
      const p = start();
      const n = Math.min(64, 8 + Math.ceil(Math.sqrt(Math.hypot(a[0] - x, a[1] - y) + Math.hypot(a[2] - a[0], a[3] - a[1]) + Math.hypot(a[4] - a[2], a[5] - a[3])) * 2));
      for (let i = 1; i <= n; i++) { const t = i / n, u = 1 - t, q = [u * u * u, 3 * u * u * t, 3 * u * t * t, t * t * t]; p.push([q[0] * x + q[1] * a[0] + q[2] * a[2] + q[3] * a[4], q[0] * y + q[1] * a[1] + q[2] * a[3] + q[3] * a[5]]); }
    }
    else if (cur) { cur.points.push(a); cur.closed = true; cur = null; }
    [x, y] = a.slice(-2);
  }
  let length = 0;
  for (const { points: p } of lines) for (let i = 1; i < p.length; i++) length += Math.hypot(p[i][0] - p[i - 1][0], p[i][1] - p[i - 1][1]);
  return flattened = { d, lines, length };
};
const pointAlong = (d, at) => {
  const f = flatten(d);
  let left = Math.max(0, Math.min(+at || 0, f.length)), end = [0, 0];
  for (const { points: p } of f.lines) for (let i = 1; i < p.length; i++) {
    const seg = Math.hypot(p[i][0] - p[i - 1][0], p[i][1] - p[i - 1][1]);
    if (left <= seg && seg) { const t = left / seg; return [p[i - 1][0] + (p[i][0] - p[i - 1][0]) * t, p[i - 1][1] + (p[i][1] - p[i - 1][1]) * t]; }
    left -= seg;
    end = p[i];
  }
  return end;
};
const inFill = (el, x, y) => {
  let winding = 0, crossings = 0;
  for (const { points: p } of flatten(outlineOf(el)).lines) for (let i = 0; i < p.length; i++) {
    const [ax, ay] = p[i], [bx, by] = p[(i + 1) % p.length];
    if ((ay <= y) !== (by <= y) && (x - ax) * (by - ay) / (by - ay) < (y - ay) * (bx - ax) / (by - ay)) { winding += by > ay ? 1 : -1; crossings++; }
  }
  return (N.cs(el[ID], null, 'fill-rule') || N.getAttr(el[ID], 'fill-rule')) === 'evenodd' ? crossings % 2 === 1 : winding !== 0;
};
const inStroke = (el, x, y) => {
  const reach = (parseFloat(N.cs(el[ID], null, 'stroke-width')) || num(el, 'stroke-width', 1)) / 2;
  return flatten(outlineOf(el)).lines.some(({ points: p }) => p.some((b, i) => {
    if (!i) return false;
    const a = p[i - 1], dx = b[0] - a[0], dy = b[1] - a[1], l2 = dx * dx + dy * dy;
    const t = l2 ? Math.max(0, Math.min(1, ((x - a[0]) * dx + (y - a[1]) * dy) / l2)) : 0;
    return Math.hypot(x - a[0] - t * dx, y - a[1] - t * dy) <= reach;
  }));
};
// The laid out text of the `<text>` around `el`: `{ el, text, font, x, y,
// width, ascent, descent }` runs, `el` each one's innermost element.
const textRuns = el => {
  let root = el;
  for (let p = svgParent(el); p && nameOf(root) !== 'text'; p = svgParent(p)) root = p;
  I.loadChunk('canvas');
  const runs = [];
  let x = 0, y = 0, chunk = 0, space = true;
  const endChunk = () => {
    if (runs.length > chunk) {
      const e = runs[chunk].el;
      const anchor = N.cs(e[ID], null, 'text-anchor') || inheritedAttr(e, 'text-anchor');
      const width = x - runs[chunk].x;
      const shift = anchor === 'middle' ? width / 2 : anchor === 'end' ? width : 0;
      for (let i = chunk; i < runs.length; i++) runs[i].x -= shift;
    }
    chunk = runs.length;
  };
  const visit = e => {
    const at = n => { const v = shown(e[ID], n); return v === null || !v.trim() ? null : lengthOf(e, n); };
    if (e !== root && NOT_RENDERED.has(nameOf(e))) return;
    const [ax, ay, dx, dy] = ['x', 'y', 'dx', 'dy'].map(at);
    if (ax !== null || ay !== null) endChunk();
    x = (ax ?? x) + (dx || 0); y = (ay ?? y) + (dy || 0);
    let font = null;
    for (let c = N.first(e[ID]); c != null; c = N.next(c)) {
      if (N.kind(c) === 1) { if (N.ns(c) === 1) visit(wrap(c)); continue; }
      if (N.kind(c) !== 3) continue;
      let text = N.text(c);
      if (!/^pre/.test(N.cs(e[ID], null, 'white-space'))) {
        text = text.replace(/[ \t\r\n]+/g, ' ');
        if (space) text = text.replace(/^ /, '');
      }
      if (!text) continue;
      space = text.endsWith(' ');
      font ??= ['font-style', 'font-weight', 'font-size', 'font-family'].map(p => N.cs(e[ID], null, p)).join(' ');
      const m = I.CV.measure(font, text, 0, 0, 0), spacing = cssPx(e, 'letter-spacing');
      const width = m[0] + spacing * text.length;
      runs.push({ el: e, text, font, spacing, x, y, width, ascent: m[3], descent: m[4] });
      x += width;
    }
  };
  visit(root);
  // The space before the end of the text is not shown.
  const end = runs[runs.length - 1];
  if (end && space && end.text.endsWith(' ')) {
    const width = advance(end, end.text.length - 1);
    x -= end.width - width; end.width = width; end.text = end.text.slice(0, -1);
  }
  endChunk();
  return el === root ? runs : runs.filter(r => { for (let e = r.el; e; e = svgParent(e)) if (e === el) return true; return false; });
};
// Width of the first `n` characters of a run.
const advance = (run, n) => n ? I.CV.measure(run.font, run.text.slice(0, n), 0, 0, 0)[0] + run.spacing * n : 0;
const inheritedAttr = (el, name) => { for (let e = el; e; e = svgParent(e)) { const v = N.getAttr(e[ID], name); if (v) return v; } return null; };
const runBox = r => [r.x, r.y - r.ascent, r.width, r.ascent + r.descent];
const NOT_RENDERED = new Set(['defs', 'symbol', 'clipPath', 'mask', 'marker', 'pattern', 'linearGradient', 'radialGradient', 'filter', 'title', 'desc', 'metadata', 'style', 'script', 'stop']);
const hidden = el => N.cs(el[ID], null, 'display') === 'none';
const childrenBox = el => {
  let box = null;
  for (const id of N.elementChildIds(el[ID])) {
    if (N.ns(id) !== 1) continue;
    const c = wrap(id);
    if (NOT_RENDERED.has(nameOf(c)) || hidden(c)) continue;
    const b = objectBox(c);
    if (!b) continue;
    let m = ownMatrix(c);
    if (nameOf(c) === 'svg') m = mul(mul(m, [1, 0, 0, 1, lengthOf(c, 'x'), lengthOf(c, 'y')]), fitMatrix(c, ...viewportSize(c)));
    box = unite(box, mapBox(m, b));
  }
  return box;
};
// The object bounding box (fill geometry, own user space); null: nothing.
function objectBox(el) {
  const l = n => lengthOf(el, n);
  switch (nameOf(el)) {
    case 'rect': case 'image': case 'foreignObject': return [l('x'), l('y'), Math.max(0, l('width')), Math.max(0, l('height'))];
    case 'circle': { const r = Math.max(0, l('r')); return [l('cx') - r, l('cy') - r, 2 * r, 2 * r]; }
    case 'text': case 'tspan': case 'textPath': return textRuns(el).map(runBox).reduce(unite, null);
    case 'use': {
      const href = shown(el[ID], 'href') || N.getAttr(el[ID], 'xlink:href') || '';
      const id = href[0] === '#' ? N.byIdIn(0, href.slice(1)) : null;
      const target = id != null && N.ns(id) === 1 ? wrap(id) : null;
      if (!target || target.contains(el)) return null;
      let m = [1, 0, 0, 1, l('x'), l('y')];
      let b;
      if (/^(symbol|svg)$/.test(nameOf(target))) {
        const vb = viewBoxNumbers(target);
        b = childrenBox(target);
        if (vb) m = mul(m, fitMatrix(target, N.getAttr(el[ID], 'width') ? l('width') : lengthOf(target, 'width', '100%'), N.getAttr(el[ID], 'height') ? l('height') : lengthOf(target, 'height', '100%')));
      } else { b = objectBox(target); m = mul(m, ownMatrix(target)); }
      return b && mapBox(m, b);
    }
    case 'svg': case 'g': case 'a': case 'switch': case 'symbol': case 'defs': case 'marker': case 'pattern': case 'mask': case 'clipPath': return childrenBox(el);
  }
  const d = outlineOf(el);
  return d === null ? null : pathBox(parsePath(d));
}
const rectOf = b => svgRectObj(f => (b || [0, 0, 0, 0])[['x', 'y', 'width', 'height'].indexOf(f)], () => {});
const bboxOf = el => rectOf(hidden(el) ? null : objectBox(el));
// Where a shape inside an image is in the window; null: not rendered.
const windowBox = el => {
  let outer = el;
  for (let e = el; e; e = svgParent(outer = e)) if (NOT_RENDERED.has(nameOf(e)) || hidden(e)) return null;
  if (nameOf(outer) !== 'svg' || !N.rects(outer[ID]).length) return null;
  return mapBox(ctmOf(el, true), objectBox(el) || [0, 0, 0, 0]);
};
// For observers: its box in the window and the size of its bounding box.
I.svgShapeBox = el => { const b = windowBox(el); return b ? [...b, ...(objectBox(el) || [0, 0, 0, 0]).slice(2)] : []; };
// (HTML inside `<foreignObject>` and outermost `<svg>`s are CSS boxes.)
const clientBoxes = el => { const b = windowBox(el); return b ? [new I.ours.DOMRect(...b)] : []; };

// --- members -----------------------------------------------------------------
defineProps(SVGElement.prototype, {
  focus(options = undefined) { I.loadChunk('dom'); return I.HTMLElement.prototype.focus.call(this, options); },
  blur() { I.loadChunk('dom'); return I.HTMLElement.prototype.blur.call(this); },
  getBBox() { return bboxOf(this); },
  getClientRects() { I.loadChunk('dom'); return isOuter(this) ? I.Element.prototype.getClientRects.call(this) : clientBoxes(this); },
  getBoundingClientRect() { I.loadChunk('dom'); return isOuter(this) ? I.Element.prototype.getBoundingClientRect.call(this) : clientBoxes(this)[0] || new I.ours.DOMRect(0, 0, 0, 0); },
});
getters(cls('SVGGraphicsElement').prototype, {
  nearestViewportElement() { return this.ownerSVGElement; },
  farthestViewportElement() { let e = this.ownerSVGElement; for (let p = e && N.parent(e[ID]); p != null && N.kind(p) === 1; p = N.parent(p)) { const i = N.wrap(p); if (i[3] === 1 && i[2] === 'svg') e = wrap(p); } return e; },
});
getters(SVGElement.prototype, {
  attributeStyleMap() { return I.memo(this, 'asm', () => { I.loadChunk('typed'); return I.styleMap(this); }); },
  ownerSVGElement() { for (let p = N.parent(this[ID]); p != null && N.kind(p) === 1; p = N.parent(p)) { const i = N.wrap(p); if (i[3] === 1 && i[2] === 'svg') return wrap(p); } return null; },
  viewportElement() { return this.ownerSVGElement; },
  className() { const o = Object.create(SVGAnimatedString.prototype); o[KEY] = { get: live => (live ? shown : N.getAttr)(this[ID], 'class') || '', set: v => I.setAttr(this[ID], 'class', String(v)) }; return o; },
  style: [function () { I.loadChunk('dom'); return I.memo(this, 'st', () => I.styleDecl(this[ID], false, null)); }, function (v) { I.loadChunk('dom'); this.style.cssText = v == null ? '' : String(v); }],
  tabIndex: [function () { const v = parseInt(N.getAttr(this[ID], 'tabindex'), 10); return isNaN(v) ? (this.localName === 'a' ? 0 : -1) : v; }, function (v) { I.setAttr(this[ID], 'tabindex', String(v | 0)); }],
});
const animString = (el, name) => { const o = Object.create(SVGAnimatedString.prototype); o[KEY] = { get: live => (live ? shown : N.getAttr)(el[ID], name) || '', set: v => I.setAttr(el[ID], name, String(v)) }; return o; };
I.svgString = animString;
I.svgLength = animLen;
getters(SVGAnimatedString.prototype, {
  baseVal: [function () { return this[KEY].get(); }, function (v) { this[KEY].set(v); }],
  animVal() { return this[KEY].get(true); },
});
for (const [C, tag] of [[SVGAnimatedString, 'SVGAnimatedString'], [SVGAnimatedLength, 'SVGAnimatedLength'], [SVGLength, 'SVGLength']]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: tag, configurable: true });
const geom = cls('SVGGraphicsElement').prototype;
defineProps(geom, {
  getBBox() { return bboxOf(this); },
  getCTM() { I.loadChunk('dom'); return matrixObj(...ctmOf(this, false)); },
  getScreenCTM() { I.loadChunk('dom'); return matrixObj(...ctmOf(this, true)); },
  getTransformToElement(el) { return this.getScreenCTM().inverse().multiply(el.getScreenCTM()); },
  hasExtension() { return false; },
});
getters(geom, {
  transform() { const o = Object.create(SVGAnimatedTransformList.prototype); o[KEY] = { get: () => transformListOf(this) }; return o; },
});
// The functions of a `transform` attribute: `{ type, angle, m }`; none when
// any of it is invalid.
function parseTransforms(text) {
  const out = [], re = /\s*,?\s*(\w+)\s*\(([^)]*)\)\s*/y;
  if (!text) return out;
  let at = 0;
  for (let f; (f = re.exec(text)); at = re.lastIndex) {
    const a = (f[2].match(/[-+]?(?:\d+\.?\d*|\.\d+)(?:e[-+]?\d+)?/gi) || []).map(Number);
    const t = transformOf(f[1], a);
    if (!t) return [];
    out.push(t);
  }
  return at === text.length ? out : [];
}
const radians = deg => deg * Math.PI / 180;
function transformOf(name, a) {
  const n = a.length;
  switch (name) {
    case 'matrix': return n === 6 ? { type: 1, angle: 0, m: a } : null;
    case 'translate': return n === 1 || n === 2 ? { type: 2, angle: 0, m: [1, 0, 0, 1, a[0], a[1] || 0] } : null;
    case 'scale': return n === 1 || n === 2 ? { type: 3, angle: 0, m: [a[0], 0, 0, a[1] ?? a[0], 0, 0] } : null;
    case 'rotate': {
      if (n !== 1 && n !== 3) return null;
      const c = Math.cos(radians(a[0])), s = Math.sin(radians(a[0])), [x, y] = [a[1] || 0, a[2] || 0];
      return { type: 4, angle: a[0], m: [c, s, -s, c, x - c * x + s * y, y - s * x - c * y], at: [x, y] };
    }
    case 'skewX': return n === 1 ? { type: 5, angle: a[0], m: [1, 0, Math.tan(radians(a[0])), 1, 0, 0] } : null;
    case 'skewY': return n === 1 ? { type: 6, angle: a[0], m: [1, Math.tan(radians(a[0])), 0, 1, 0, 0] } : null;
  }
  return null;
}
const writeTransform = ({ type, angle, m, at }) => type === 2 ? `translate(${m[4]} ${m[5]})` : type === 3 ? `scale(${m[0]} ${m[3]})`
  : type === 4 ? `rotate(${angle}${at && (at[0] || at[1]) ? ` ${at[0]} ${at[1]}` : ''})` : type === 5 ? `skewX(${angle})` : type === 6 ? `skewY(${angle})` : `matrix(${m.join(' ')})`;
// Its list writes the attribute when it changes.
for (const [C, tag] of [[SVGTransformList, 'SVGTransformList'], [SVGAnimatedTransformList, 'SVGAnimatedTransformList'], [SVGAnimatedRect, 'SVGAnimatedRect']]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: tag, configurable: true });
function transformListOf(el, name = 'transform', live = false) {
  const o = Object.create(SVGTransformList.prototype);
  const items = parseTransforms((live ? shown : N.getAttr)(el[ID], name)).map(transformObj);
  const changed = () => I.setAttr(el[ID], name, items.map(t => writeTransform(t[KEY])).join(' '));
  for (const t of items) t[KEY].changed = changed;
  o[KEY] = { items, changed };
  return o;
}
const geo = cls('SVGGeometryElement').prototype;
const at = p => p ? [+p.x || 0, +p.y || 0] : [0, 0];
defineProps(geo, {
  isPointInFill(point) { return inFill(this, ...at(point)); },
  isPointInStroke(point) { return inStroke(this, ...at(point)); },
  getTotalLength() { return flatten(outlineOf(this) || '').length; },
  getPointAtLength(distance) { return pointObj(...pointAlong(outlineOf(this) || '', distance)); },
});
const smil = () => { I.loadChunk('smil'); return I; };
const svgEl = cls('SVGSVGElement').prototype;
const viewBoxOf = (el, live) => {
  const v = ((live ? shown : N.getAttr)(el[ID], 'viewBox') || '').trim().split(/[\s,]+/).map(parseFloat);
  const has = v.length === 4 && v.every(n => !isNaN(n));
  const get = f => { const i = ['x', 'y', 'width', 'height'].indexOf(f); return has ? v[i] : 0; };
  const set = (f, nv) => {
    const i = ['x', 'y', 'width', 'height'].indexOf(f);
    const a = has ? v.slice() : [0, 0, 0, 0];
    a[i] = nv;
    I.setAttr(el[ID], 'viewBox', a.join(' '));
  };
  return svgRectObj(get, set);
};
getters(svgEl, {
  currentScale: [function () { return 1; }, function () {}],
  currentTranslate() { return pointObj(0, 0); },
  currentView() { return Object.create(SVGViewElementProto); },
});
const SVGViewElementProto = cls('SVGViewElement').prototype;
defineProps(svgEl, {
  createSVGPoint() { return pointObj(0, 0); },
  createSVGMatrix() { return matrixObj(1, 0, 0, 1, 0, 0); },
  createSVGRect() { const r = { x: 0, y: 0, width: 0, height: 0 }; return svgRectObj(f => r[f], (f, v) => { r[f] = v; }); },
  createSVGTransform() { return transformObj({ type: 1, angle: 0, m: IDENTITY }); },
  createSVGTransformFromMatrix(m) { const t = transformObj({}); t.setMatrix(m); return t; },
  createSVGAngle() { I.loadChunk('svgmore'); return I.svgAngle(); },
  createSVGNumber() { I.loadChunk('svgmore'); return I.svgNumberValue(0); },
  getElementById(id) { return wrap(N.byIdIn(this[ID], String(id))); },
  getCurrentTime() { return smil().svgClock.time(this); },
  animationsPaused() { return smil().svgClock.paused(this); },
  setCurrentTime(seconds) {
    const on = "Failed to execute 'setCurrentTime' on 'SVGSVGElement': ";
    if (!arguments.length) throw new TypeError(`${on}1 argument required, but only 0 present.`);
    seconds = +seconds;
    if (!Number.isFinite(seconds)) throw new TypeError(`${on}The provided float value is non-finite.`);
    smil().svgClock.seek(this, seconds);
  },
  pauseAnimations() { smil().svgClock.pause(this); },
  unpauseAnimations() { smil().svgClock.resume(this); },
  deselectAll() {},
  forceRedraw() {},
});
// `points` lists; gradient, filter and pattern keywords.
for (const name of ['SVGPolygonElement', 'SVGPolylineElement']) getters(cls(name).prototype, {
  points() { I.loadChunk('svgmore'); return I.svgPoints(this); },
  animatedPoints() { return this.points; },
});
const UNITS = ['userSpaceOnUse', 'objectBoundingBox'];
for (const [name, attrs] of [['SVGGradientElement', { gradientUnits: 2 }], ['SVGPatternElement', { patternUnits: 2, patternContentUnits: 1 }], ['SVGMaskElement', { maskUnits: 2, maskContentUnits: 1 }], ['SVGClipPathElement', { clipPathUnits: 1 }], ['SVGFilterElement', { filterUnits: 2, primitiveUnits: 1 }]]) {
  getters(cls(name).prototype, Object.fromEntries(Object.entries(attrs).map(([a, initial]) => [a, function () { return animEnum(this, a, UNITS, initial); }])));
}
getters(cls('SVGGradientElement').prototype, { spreadMethod() { return animEnum(this, 'spreadMethod', ['pad', 'reflect', 'repeat']); } });
['UNKNOWN', 'PAD', 'REFLECT', 'REPEAT'].forEach((k, value) => { for (const o of [cls('SVGGradientElement'), cls('SVGGradientElement').prototype]) Object.defineProperty(o, `SVG_SPREADMETHOD_${k}`, { value, enumerable: true }); });
// The text-measuring members.
const textP = cls('SVGTextContentElement').prototype;
// The run holding character `i` of an element's text, and its place there.
const charAt = (el, i) => {
  let k = i >>>= 0, total = 0;
  for (const r of textRuns(el)) { if (k < r.text.length) return [r, k]; k -= r.text.length; total += r.text.length; }
  throw domErr('IndexSizeError', `The charnum provided (${i}) is greater than or equal to the maximum bound (${total}).`);
};
getters(textP, { lengthAdjust() { return animEnum(this, 'lengthAdjust', ['spacing', 'spacingAndGlyphs']); } });
defineProps(textP, {
  getNumberOfChars() { return textRuns(this).reduce((n, r) => n + r.text.length, 0); },
  getComputedTextLength() { return textRuns(this).reduce((n, r) => n + r.width, 0); },
  getSubStringLength(from, count) {
    charAt(this, from);
    let total = 0;
    for (const r of textRuns(this)) {
      const a = Math.min(from, r.text.length), b = Math.min(from + count, r.text.length);
      total += advance(r, b) - advance(r, a);
      count -= b - a; from -= a;
    }
    return total;
  },
  getStartPositionOfChar(i) { const [r, k] = charAt(this, i); return pointObj(r.x + advance(r, k), r.y); },
  getEndPositionOfChar(i) { const [r, k] = charAt(this, i); return pointObj(r.x + advance(r, k + 1), r.y); },
  getExtentOfChar(i) { const [r, k] = charAt(this, i); const x = advance(r, k); return rectOf([r.x + x, r.y - r.ascent, advance(r, k + 1) - x, r.ascent + r.descent]); },
  getRotationOfChar(i) { charAt(this, i); return 0; },
  getCharNumAtPosition(point) {
    let n = 0;
    const [x, y] = at(point);
    for (const r of textRuns(this)) {
      if (y >= r.y - r.ascent && y <= r.y + r.descent) for (let k = 0; k < r.text.length; k++) if (x >= r.x + advance(r, k) && x < r.x + advance(r, k + 1)) return n + k;
      n += r.text.length;
    }
    return -1;
  },
  selectSubString() {},
});
for (const [C, tag] of [[SVGPoint, 'SVGPoint'], [SVGMatrix, 'SVGMatrix'], [SVGTransform, 'SVGTransform'], [SVGLength, 'SVGLength'], [SVGAnimatedLength, 'SVGAnimatedLength'], [SVGRect, 'SVGRect'], [SVGAnimatedString, 'SVGAnimatedString'], [SVGAnimatedNumber, 'SVGAnimatedNumber'], [SVGAnimatedEnumeration, 'SVGAnimatedEnumeration'], [SVGPreserveAspectRatio, 'SVGPreserveAspectRatio']]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: tag, configurable: true });
I.svgKit = { shown, flatten, pointAlong, outlineOf, lengthOf, cssPx, PER_UNIT, viewBoxOf, transformListOf, SVGLength, SVGAnimatedLength, SVGAnimatedRect, SVGAnimatedTransformList, SVGPreserveAspectRatio };
// Attribute members of the element classes, lengths with units: loaded when
// one of them is read.
Object.setPrototypeOf(SVGElement.prototype, I.Element.prototype);
// Not in a layer: scripts read these descriptors off the prototype
// (Transcend's airgap.js), which loads no layer.
for (const k of ['dataset', 'nonce', 'autofocus']) {
  const html = () => { I.loadChunk('dom'); return Object.getOwnPropertyDescriptor(I.HTMLElement.prototype, k); };
  const get = function () { return html().get.call(this); };
  getters(SVGElement.prototype, { [k]: k === 'dataset' ? get : [get, function (v) { html().set.call(this, v); }] });
}
for (const name of Object.keys(PARENT)) I.lateOwn(BY[name].prototype, 'svgparts');
I.lazyLayer(SVGElement.prototype, 'svgparts', ' x y width height x1 y1 x2 y2 cx cy r rx ry fx fy fr dx dy rotate viewBox preserveAspectRatio href target pathLength textLength gradientTransform patternTransform refX refY markerWidth markerHeight markerUnits orientType orientAngle setOrientToAuto setOrientToAngle offset crossOrigin decoding async type media title sheet disabled startOffset method spacing side zoomAndPan createSVGLength getIntersectionList getEnclosureList checkIntersection checkEnclosure suspendRedraw unsuspendRedraw unsuspendRedrawAll download ping rel relList hreflang referrerPolicy requiredExtensions systemLanguage targetElement onbegin onend onrepeat beginElement beginElementAt endElement endElementAt getCurrentTime getStartTime getSimpleDuration ');
({ SVGPoint, SVGMatrix, SVGTransform, SVGTransformList, SVGAnimatedTransformList, SVGLength, SVGAnimatedLength, SVGAnimatedRect, SVGRect, SVGAnimatedString, SVGAnimatedNumber, SVGAnimatedEnumeration, SVGPreserveAspectRatio });
}
//# chunk idb
'use strict';
{
const { I, N } = this;
const G = globalThis;
const { KEY, Event, getters, defineProps, illegal, domErr, dispatch, evClass, getHandler, setHandler } = I;
const schedule = fn => setTimeout(fn, 0);
const cloneValue = v => { I.loadChunk('win'); return I.structuredCloneLite(v); };
const err = (name, m) => domErr(name, m);
// Persistence (Rust `idb_store.rs`): each committed transaction appends its
// operations, as one structured-clone string, before `complete`; a database
// loads on first open. `gen` orders writes across realms: a stale copy
// reloads before its next transaction.
const ser = v => { if (!I.serialize) I.loadChunk('worker'); return I.serialize(v, undefined, true); };
const deser = t => { if (!I.deserialize) I.loadChunk('worker'); return I.deserialize(t); };

// --- keys -------------------------------------------------------------------
const isBinary = k => k instanceof ArrayBuffer || ArrayBuffer.isView(k);
const bytes = k => new Uint8Array(k instanceof ArrayBuffer ? k : k.buffer, k instanceof ArrayBuffer ? 0 : k.byteOffset, k instanceof ArrayBuffer ? k.byteLength : k.byteLength);
function keyRank(k) {
  if (typeof k === 'number') { if (!isFinite(k)) throw err('DataError', 'The parameter is not a valid key.'); return 0; }
  if (k instanceof Date) { if (isNaN(k.getTime())) throw err('DataError', 'The parameter is not a valid key.'); return 1; }
  if (typeof k === 'string') return 2;
  if (isBinary(k)) return 3;
  if (Array.isArray(k)) return 4;
  throw err('DataError', 'The parameter is not a valid key.');
}
const copyKey = k => {
  const r = keyRank(k);
  if (r === 0) return k === 0 ? 0 : k;
  if (r === 1) return new Date(k.getTime());
  if (r === 2) return k;
  if (r === 3) return bytes(k).slice();
  const out = [];
  for (const x of k) out.push(copyKey(x));
  return out;
};
const cmp = (a, b) => {
  const ra = keyRank(a), rb = keyRank(b);
  if (ra !== rb) return ra < rb ? -1 : 1;
  if (ra === 0) return a < b ? -1 : a > b ? 1 : 0;
  if (ra === 1) return a.getTime() < b.getTime() ? -1 : a.getTime() > b.getTime() ? 1 : 0;
  if (ra === 2) return a < b ? -1 : a > b ? 1 : 0;
  if (ra === 3) {
    const x = bytes(a), y = bytes(b), n = Math.min(x.length, y.length);
    for (let i = 0; i < n; i++) if (x[i] !== y[i]) return x[i] < y[i] ? -1 : 1;
    return x.length === y.length ? 0 : x.length < y.length ? -1 : 1;
  }
  const n = Math.min(a.length, b.length);
  for (let i = 0; i < n; i++) { const c = cmp(a[i], b[i]); if (c) return c; }
  return a.length === b.length ? 0 : a.length < b.length ? -1 : 1;
};

class IDBKeyRange {
  constructor() { illegal(); }
  static only(v) { return range(v, v, false, false); }
  static lowerBound(v, open) { return range(v, undefined, !!open, true); }
  static upperBound(v, open) { return range(undefined, v, true, !!open); }
  static bound(l, u, lo, uo) { if (cmp(l, u) > 0) throw err('DataError', 'The lower bound is greater than the upper bound.'); return range(l, u, !!lo, !!uo); }
}
const range = (l, u, lo, uo) => { const o = Object.create(IDBKeyRange.prototype); o[KEY] = { lower: l === undefined ? undefined : copyKey(l), upper: u === undefined ? undefined : copyKey(u), lowerOpen: lo, upperOpen: uo, hasLower: l !== undefined, hasUpper: u !== undefined }; return o; };
getters(IDBKeyRange.prototype, {
  lower() { return this[KEY].hasLower ? copyKey(this[KEY].lower) : undefined; },
  upper() { return this[KEY].hasUpper ? copyKey(this[KEY].upper) : undefined; },
  lowerOpen() { return this[KEY].lowerOpen; },
  upperOpen() { return this[KEY].upperOpen; },
});
defineProps(IDBKeyRange.prototype, {
  includes(k) { const s = this[KEY]; k = copyKey(k); if (s.hasLower) { const c = cmp(k, s.lower); if (c < 0 || (c === 0 && s.lowerOpen)) return false; } if (s.hasUpper) { const c = cmp(k, s.upper); if (c > 0 || (c === 0 && s.upperOpen)) return false; } return true; },
});
const isRange = q => q != null && q instanceof IDBKeyRange;

// --- object stores / records --------------------------------------------------
const search = (records, key) => {
  let lo = 0, hi = records.length;
  while (lo < hi) { const mid = (lo + hi) >>> 1; if (cmp(records[mid].key, key) < 0) lo = mid + 1; else hi = mid; }
  return lo;
};
// `getAll(query, count)` and its form with options; the records (or index
// entries) `list` gives for the query, in the asked direction.
class IDBRecord { constructor() { illegal(); } }
getters(IDBRecord.prototype, { key() { return this[KEY].key; }, primaryKey() { return this[KEY].primaryKey; }, value() { return this[KEY].value; } });
const DIRECTIONS = ['next', 'nextunique', 'prev', 'prevunique'];
function manyOf(list, query, count, all) {
  let direction = 'next';
  const plain = query !== null && typeof query === 'object' && !isRange(query) && !Array.isArray(query) && !(query instanceof Date) && !ArrayBuffer.isView(query) && Object.prototype.toString.call(query) !== '[object ArrayBuffer]';
  if (all && query !== undefined && query !== null && !plain) throw new TypeError(`${N.failed()}The provided value is not of type 'IDBGetAllOptions'.`);
  const number = (v, from) => { if (v === undefined) return 0; v = Math.trunc(Number(v)); if (!(v >= 0 && v <= 0xffffffff)) throw new TypeError(`${N.failed()}${from}Value is outside the 'unsigned long' value range.`); return v; };
  if (plain || all) {
    const o = query ?? {}, from = k => `Failed to read the '${k}' property from 'IDBGetAllOptions': `;
    const n = number(o.count, from('count')), d = o.direction;
    if (d !== undefined && !DIRECTIONS.includes(String(d))) throw new TypeError(`${N.failed()}${from('direction')}The provided value '${d}' is not a valid enum value of type IDBCursorDirection.`);
    count = n; direction = d === undefined ? 'next' : String(d); query = o.query;
  } else count = number(count, '');
  let found = list(query ?? undefined);
  if (direction.endsWith('unique')) found = found.filter((r, i) => !i || cmp(r.key, found[i - 1].key) !== 0);
  if (direction.startsWith('prev')) found = found.slice().reverse();
  return count ? found.slice(0, count) : found;
}
const recordOf = (key, primaryKey, value) => { const r = Object.create(IDBRecord.prototype); r[KEY] = { key: copyKey(key), primaryKey: copyKey(primaryKey), value: cloneValue(value) }; return r; };
const select = (records, query) => {
  if (query === undefined) return records.slice();
  if (isRange(query)) return records.filter(r => query.includes(r.key));
  const k = copyKey(query);
  const i = search(records, k);
  return i < records.length && cmp(records[i].key, k) === 0 ? [records[i]] : [];
};
function getPath(v, path) {
  const parts = String(path).split('.');
  let cur = v;
  for (const p of parts) { if (cur == null || typeof cur !== 'object') return undefined; cur = cur[p]; }
  return cur;
}
function extractKeyPath(value, keyPath) {
  if (Array.isArray(keyPath)) {
    const out = [];
    for (const p of keyPath) { const v = getPath(value, p); if (v === undefined) return undefined; out.push(copyKey(v)); }
    return out;
  }
  const v = getPath(value, keyPath);
  return v === undefined ? undefined : copyKey(v);
}
function assignKeyPath(value, keyPath, key) {
  if (typeof keyPath !== 'string' || keyPath.includes('.')) return;
  try { value[keyPath] = key; } catch (_) {}
}
function validKeyPath(kp) {
  const ok = p => typeof p === 'string' && p.length > 0 && !p.includes('..') && !p.startsWith('.') && !p.endsWith('.');
  if (Array.isArray(kp)) return kp.length > 0 && kp.every(ok);
  return ok(kp);
}
const newStore = (name, keyPath, autoIncrement) => ({ name, keyPath, autoIncrement, nextKey: 1, records: [], indexes: new Map(), deleted: false });
const newIndex = (name, store, keyPath, unique, multiEntry) => ({ name, store, keyPath, unique, multiEntry });
const logOp = (tx, op) => { const o = tx[KEY].ops; if (o) o.push(op); };
function applyOp(data, op) {
  const sd = data.stores.get(op[1]);
  switch (op[0]) {
    case 'cs': data.stores.set(op[1], newStore(op[1], op[2], op[3])); break;
    case 'ds': data.stores.delete(op[1]); break;
    case 'ci': if (sd) sd.indexes.set(op[2], newIndex(op[2], sd, op[3], op[4], op[5])); break;
    case 'di': if (sd) sd.indexes.delete(op[2]); break;
    case 'rs': if (sd) { data.stores.delete(op[1]); sd.name = op[2]; data.stores.set(op[2], sd); } break;
    case 'ri': { const idx = sd && sd.indexes.get(op[2]); if (idx) { sd.indexes.delete(op[2]); idx.name = op[3]; sd.indexes.set(op[3], idx); } break; }
    case 'p': if (sd) {
      const i = search(sd.records, op[2]);
      if (i < sd.records.length && cmp(sd.records[i].key, op[2]) === 0) sd.records[i] = { key: op[2], value: op[3] };
      else sd.records.splice(i, 0, { key: op[2], value: op[3] });
      if (op[4] > sd.nextKey) sd.nextKey = op[4];
    } break;
    case 'd': if (sd) for (const k of op[2]) { const i = search(sd.records, k); if (i < sd.records.length && cmp(sd.records[i].key, k) === 0) sd.records.splice(i, 1); } break;
    case 'c': if (sd) sd.records.length = 0; break;
  }
}
function loadData(data) {
  const r = N.idbLoad(data.name);
  data.gen = r[0]; data.version = r[1]; data.stores = new Map();
  for (const text of r[2]) {
    let rec;
    try { rec = deser(text); } catch (_) { continue; }
    if (rec[0] === 'S') {
      data.stores = new Map();
      for (const [name, keyPath, autoIncrement, nextKey, idxs, recs] of rec[1]) {
        const sd = newStore(name, keyPath, autoIncrement);
        sd.nextKey = nextKey;
        for (const [n, kp, u, m] of idxs) sd.indexes.set(n, newIndex(n, sd, kp, u, m));
        for (const [key, value] of recs) sd.records.push({ key, value });
        data.stores.set(name, sd);
      }
    } else for (const op of rec[1]) { try { applyOp(data, op); } catch (_) {} }
  }
}
// Another realm wrote (or deleted) the database since this copy was read.
const refresh = data => { if (!data.txs && N.idbGen(data.name) !== data.gen) loadData(data); };
function persist(k) {
  const data = k.data, version = k.versionchange ? k.db[KEY].version : data.version;
  let r;
  try { r = N.idbAppend(data.name, data.gen, version, ser(['L', k.ops])); } catch (_) { return; }
  data.gen = r[1] ? -1 : r[0];
  if (!r[2]) return;
  const stores = [];
  for (const sd of data.stores.values()) stores.push([sd.name, sd.keyPath, sd.autoIncrement, sd.nextKey, [...sd.indexes.values()].map(i => [i.name, i.keyPath, i.unique, i.multiEntry]), sd.records.map(x => [x.key, x.value])]);
  try { N.idbSnapshot(data.name, data.gen, version, ser(['S', stores])); } catch (_) {}
}
const indexEntriesOf = (idx, records) => {
  const out = [];
  for (const rec of records) {
    let k = extractKeyPath(rec.value, idx.keyPath);
    if (k === undefined) continue;
    if (idx.multiEntry && Array.isArray(k)) {
      const seen = [];
      for (const one of k) {
        try { const ck = copyKey(one); if (seen.some(x => cmp(x, ck) === 0)) continue; seen.push(ck); out.push({ key: ck, primaryKey: rec.key, value: rec.value }); } catch (_) {}
      }
    } else {
      try { out.push({ key: copyKey(k), primaryKey: rec.key, value: rec.value }); } catch (_) {}
    }
  }
  out.sort((a, b) => cmp(a.key, b.key) || cmp(a.primaryKey, b.primaryKey));
  return out;
};

// --- requests / transactions ---------------------------------------------------
class IDBRequest { constructor() { illegal(); } }
class IDBOpenDBRequest extends IDBRequest { constructor() { illegal(); } }
class IDBDatabase { constructor() { illegal(); } }
class IDBTransaction { constructor() { illegal(); } }
class IDBObjectStore { constructor() { illegal(); } }
class IDBIndex { constructor() { illegal(); } }
class IDBCursor { constructor() { illegal(); } }
class IDBCursorWithValue extends IDBCursor { constructor() { illegal(); } }
const IDBVersionChangeEvent = evClass(Event, 'IDBVersionChangeEvent', { oldVersion: 0, newVersion: null, dataLoss: 'none', dataLossMessage: '' });
I.IDBVersionChangeEvent = IDBVersionChangeEvent;
for (const C of [IDBRequest, IDBDatabase, IDBTransaction]) Object.setPrototypeOf(C.prototype, I.handlerProxy);
const handlerProps = (proto, types) => {
  for (const t of types) Object.defineProperty(proto, 'on' + t, {
    get() { return getHandler(this, t); },
    set(v) { setHandler(this, t, v); },
    configurable: true, enumerable: true,
  });
};
// Array-like, not an Array (as in Chrome).
const DOMStringListProto = {
  contains(s) { for (let i = 0; i < this.length; i++) if (this[i] === String(s)) return true; return false; },
  item(i) { return this[i >>> 0] ?? null; },
  sort() { return this; },
};
Object.defineProperty(DOMStringListProto, Symbol.toStringTag, { value: 'DOMStringList', configurable: true });
DOMStringListProto[Symbol.iterator] = Array.prototype.values;
const stringList = names => {
  if (!I.stringList && I.document) I.loadChunk('win');
  if (I.stringList) return I.stringList(names); // (none in workers)
  const list = {};
  for (let i = 0; i < names.length; i++) list[i] = names[i];
  Object.defineProperty(list, 'length', { value: names.length, configurable: true });
  return Object.setPrototypeOf(list, DOMStringListProto);
};
for (const [C, tag] of [[IDBRequest, 'IDBRequest'], [IDBOpenDBRequest, 'IDBOpenDBRequest'], [IDBDatabase, 'IDBDatabase'], [IDBTransaction, 'IDBTransaction'], [IDBObjectStore, 'IDBObjectStore'], [IDBIndex, 'IDBIndex'], [IDBCursor, 'IDBCursor'], [IDBCursorWithValue, 'IDBCursorWithValue'], [IDBKeyRange, 'IDBKeyRange'], [IDBVersionChangeEvent, 'IDBVersionChangeEvent']]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: tag, configurable: true });

getters(IDBRequest.prototype, {
  result() { return this[KEY].result; },
  error() { return this[KEY].error; },
  source() { return this[KEY].source; },
  transaction() { return this[KEY].transaction; },
  readyState() { return this[KEY].readyState; },
});
handlerProps(IDBRequest.prototype, ['success', 'error']);
handlerProps(IDBOpenDBRequest.prototype, ['blocked', 'upgradeneeded']);
handlerProps(IDBTransaction.prototype, ['complete', 'error', 'abort']);
handlerProps(IDBDatabase.prototype, ['abort', 'close', 'error', 'versionchange']);

function fire(target, type, bubbles, cancelable, init) {
  const ev = init ? new IDBVersionChangeEvent(type, init) : new Event(type, { bubbles, cancelable });
  return dispatch(target, ev);
}
function mkRequest(source, tx) {
  const r = Object.create(IDBRequest.prototype);
  r[KEY] = { source, transaction: tx || null, readyState: 'pending', result: undefined, error: null };
  if (tx) tx[KEY].pending++;
  return r;
}
function finishSuccess(req, result) {
  const k = req[KEY], tx = k.transaction;
  schedule(() => {
    if (tx && tx[KEY].state !== 'active') { finishAbortError(req); return; }
    k.readyState = 'done'; k.result = result; k.error = null;
    fire(req, 'success', true, false);
    if (tx) { tx[KEY].pending--; maybeCommit(tx); }
  });
}
function finishAbortError(req) {
  const k = req[KEY];
  k.readyState = 'done'; k.result = undefined; k.error = k.transaction ? k.transaction[KEY].error || err('AbortError', 'The transaction was aborted.') : err('AbortError', 'The transaction was aborted.');
  fire(req, 'error', true, true);
}
function finishError(req, name, msg) {
  const k = req[KEY], tx = k.transaction;
  schedule(() => {
    if (tx && tx[KEY].state !== 'active') { finishAbortError(req); return; }
    k.readyState = 'done'; k.result = undefined; k.error = err(name, msg);
    const handled = !fire(req, 'error', true, true);
    if (tx) { tx[KEY].pending--; if (!handled) abortTx(tx, k.error); else maybeCommit(tx); }
  });
}
function maybeCommit(tx) {
  const k = tx[KEY];
  if (k.state !== 'active' || k.commitScheduled || k.pending > 0) return;
  k.commitScheduled = true;
  schedule(() => {
    k.commitScheduled = false;
    if (k.state !== 'active' || k.pending > 0) return;
    k.state = 'finished';
    k.data.txs--;
    if (k.versionchange || (k.ops && k.ops.length)) persist(k);
    fire(tx, 'complete', false, false);
    if (k.onCommit) k.onCommit();
  });
}
function snapshot(data) {
  const m = new Map();
  for (const [name, sd] of data.stores) m.set(name, { sd, records: sd.records.slice(), nextKey: sd.nextKey, indexes: new Map(sd.indexes) });
  return m;
}
function restore(data, snap) {
  data.stores = new Map();
  for (const [name, s] of snap) { s.sd.name = name; s.sd.records = s.records; s.sd.nextKey = s.nextKey; s.sd.indexes = s.indexes; for (const [n, idx] of s.indexes) idx.name = n; data.stores.set(name, s.sd); }
}
function txActive(tx, write) {
  const k = tx[KEY];
  if (k.state !== 'active') throw err('TransactionInactiveError', 'The transaction is not active.');
  if (write && k.mode === 'readonly') throw err('ReadOnlyError', 'The transaction is read-only.');
}
function abortTx(tx, why) {
  const k = tx[KEY];
  if (k.state !== 'active') return;
  k.state = 'aborted';
  k.data.txs--;
  if (k.snapshots) restore(k.data, k.snapshots);
  k.error = why || err('AbortError', 'The transaction was aborted.');
  fire(tx, 'abort', true, false);
  k.state = 'finished';
  if (k.onAbort) k.onAbort(k.error);
}
function mkTx(dbObj, mode, names, versionchange) {
  const dbk = dbObj[KEY], data = dbk.data;
  const tx = Object.create(IDBTransaction.prototype);
  tx[KEY] = { db: dbObj, data, mode, names: names ? names.slice() : null, versionchange: !!versionchange, state: 'active', pending: 0, commitScheduled: false, error: null, snapshots: mode === 'readonly' ? null : snapshot(data), ops: mode === 'readonly' ? null : [], onCommit: null, onAbort: null, cache: new Map() };
  data.txs++;
  return tx;
}
getters(IDBTransaction.prototype, {
  db() { return this[KEY].db; },
  mode() { return this[KEY].mode; },
  durability() { return 'default'; },
  error() { return this[KEY].error; },
  objectStoreNames() { const k = this[KEY]; const names = (k.names ? k.names.filter(n => k.data.stores.has(n)) : [...k.data.stores.keys()]).sort(); return stringList(names); },
});
defineProps(IDBTransaction.prototype, {
  objectStore(name) {
    const k = this[KEY];
    txActive(this, false);
    name = String(name);
    if (k.names && !k.names.includes(name)) throw err('NotFoundError', `The specified object store '${name}' was not found in this transaction.`);
    const sd = k.data.stores.get(name);
    if (!sd) throw err('NotFoundError', `The specified object store '${name}' was not found.`);
    let o = k.cache.get(name);
    if (!o) { o = mkStoreObj(this, sd); k.cache.set(name, o); }
    return o;
  },
  abort() { txActive(this, false); abortTx(this, err('AbortError', 'The transaction was aborted.')); },
  commit() {
    const k = this[KEY];
    txActive(this, false);
    k.explicit = true;
    maybeCommit(this);
  },
});

// --- connections ---------------------------------------------------------------
function mkDb(data) {
  const db = Object.create(IDBDatabase.prototype);
  db[KEY] = { data, version: data.version, closed: false, tx: null };
  data.conns.add(db);
  return db;
}
getters(IDBDatabase.prototype, {
  name() { return this[KEY].data.name; },
  version() { return this[KEY].version; },
  objectStoreNames() { return stringList([...this[KEY].data.stores.keys()].sort()); },
});
defineProps(IDBDatabase.prototype, {
  createObjectStore(name, opts = {}) {
    const k = this[KEY], tx = k.tx;
    if (!tx || !tx[KEY].versionchange || tx[KEY].state !== 'active') throw err('InvalidStateError', 'A version change transaction is running.');
    name = String(name);
    if (k.data.stores.has(name)) throw err('ConstraintError', `An object store named '${name}' already exists.`);
    const keyPath = opts.keyPath === undefined ? null : opts.keyPath;
    if (keyPath !== null && !validKeyPath(keyPath)) throw err('SyntaxError', 'The keyPath argument contains an invalid key path.');
    const autoIncrement = !!opts.autoIncrement;
    if (autoIncrement && Array.isArray(keyPath)) throw err('InvalidAccessError', 'The autoIncrement option cannot be used with an array key path.');
    const sd = newStore(name, keyPath, autoIncrement);
    k.data.stores.set(name, sd);
    logOp(tx, ['cs', name, keyPath, autoIncrement]);
    return mkStoreObj(tx, sd);
  },
  deleteObjectStore(name) {
    const k = this[KEY], tx = k.tx;
    if (!tx || !tx[KEY].versionchange || tx[KEY].state !== 'active') throw err('InvalidStateError', 'A version change transaction is running.');
    name = String(name);
    if (!k.data.stores.has(name)) throw err('NotFoundError', `The specified object store '${name}' was not found.`);
    const sd = k.data.stores.get(name);
    sd.deleted = true;
    k.data.stores.delete(name);
    logOp(tx, ['ds', name]);
  },
  transaction(names, mode = 'readonly') {
    const k = this[KEY];
    if (k.closed) throw err('InvalidStateError', 'The database connection is closed.');
    mode = String(mode);
    if (mode !== 'readonly' && mode !== 'readwrite') throw new TypeError(`The provided value '${mode}' is not a valid enum value of type IDBTransactionMode.`);
    refresh(k.data);
    const list = names === undefined ? [] : typeof names === 'string' ? [names] : [...names].map(String);
    for (const n of list) if (!k.data.stores.has(n)) throw err('NotFoundError', `The specified object store '${n}' was not found.`);
    const tx = mkTx(this, mode, [...new Set(list)], false);
    schedule(() => maybeCommit(tx));
    return tx;
  },
  close() {
    const k = this[KEY];
    if (k.closed) return;
    k.closed = true;
    k.data.conns.delete(this);
    const go = k.data.blocked;
    if (go && k.data.conns.size === 0) { k.data.blocked = null; go(); }
  },
});

// --- object stores ---------------------------------------------------------------
function mkStoreObj(tx, sd) {
  const o = Object.create(IDBObjectStore.prototype);
  o[KEY] = { tx, sd };
  return o;
}
const storeOf = o => o[KEY].sd;
const txOf = o => o[KEY].tx;
// Renaming, in a version change only.
const renaming = (o, tx, name, taken, on) => {
  const fail = (kind, why) => err(kind, `Failed to set the 'name' property on '${on}': ${why}`);
  if (!tx[KEY].versionchange) throw fail('InvalidStateError', 'The database is not running a version change transaction.');
  if (tx[KEY].state !== 'active') throw fail('TransactionInactiveError', 'The transaction is not active.');
  if (taken(name)) throw fail('ConstraintError', `An ${on === 'IDBIndex' ? 'index' : 'object store'} with the specified name already exists.`);
};
getters(IDBObjectStore.prototype, {
  name: [function () { return storeOf(this).name; }, function (name) {
    const sd = storeOf(this), tx = txOf(this), { stores } = tx[KEY].data, old = sd.name;
    name = String(name);
    renaming(this, tx, name, n => n !== old && stores.has(n), 'IDBObjectStore');
    if (name === old) return;
    stores.delete(old);
    stores.set(name, sd);
    sd.name = name;
    logOp(tx, ['rs', old, name]);
  }],
  keyPath() { return storeOf(this).keyPath; },
  autoIncrement() { return storeOf(this).autoIncrement; },
  transaction() { return txOf(this); },
  indexNames() { return stringList([...storeOf(this).indexes.keys()].sort()); },
});
const manyFrom = (o, query, count, all, value) => {
  const tx = txOf(o), sd = storeOf(o);
  txActive(tx, false);
  const found = manyOf(q => select(sd.records, q), query, count, all), req = mkRequest(o, tx);
  finishSuccess(req, found.map(value));
  return req;
};
const manyIn = (index, query, count, all, value) => {
  const o = index[KEY];
  txActive(o.tx, false);
  const found = manyOf(q => idxSelect(o.idx, q), query, count, all), req = mkRequest(index, o.tx);
  finishSuccess(req, found.map(value));
  return req;
};
defineProps(IDBObjectStore.prototype, {
  add(value, key) { return storeWrite(this, value, key, false); },
  put(value, key) { return storeWrite(this, value, key, true); },
  delete(query) {
    const tx = txOf(this), sd = storeOf(this);
    txActive(tx, true);
    if (query === undefined) throw err('DataError', 'The parameter is not a valid key.');
    const req = mkRequest(this, tx);
    const hits = select(sd.records, query);
    for (const r of hits) { const i = sd.records.indexOf(r); if (i >= 0) sd.records.splice(i, 1); }
    sd.records.sort((a, b) => cmp(a.key, b.key));
    if (hits.length) logOp(tx, ['d', sd.name, hits.map(r => r.key)]);
    finishSuccess(req, undefined);
    return req;
  },
  clear() {
    const tx = txOf(this), sd = storeOf(this);
    txActive(tx, true);
    const req = mkRequest(this, tx);
    sd.records.length = 0;
    logOp(tx, ['c', sd.name]);
    finishSuccess(req, undefined);
    return req;
  },
  get(query) {
    const tx = txOf(this), sd = storeOf(this);
    txActive(tx, false);
    const req = mkRequest(this, tx);
    const r = select(sd.records, query)[0];
    finishSuccess(req, r ? cloneValue(r.value) : undefined);
    return req;
  },
  getKey(query) {
    const tx = txOf(this), sd = storeOf(this);
    txActive(tx, false);
    const req = mkRequest(this, tx);
    const r = select(sd.records, query)[0];
    finishSuccess(req, r ? copyKey(r.key) : undefined);
    return req;
  },
  getAll(query, count) { return manyFrom(this, query, count, false, r => cloneValue(r.value)); },
  getAllKeys(query, count) { return manyFrom(this, query, count, false, r => copyKey(r.key)); },
  getAllRecords(options) { return manyFrom(this, options, undefined, true, r => recordOf(r.key, r.key, r.value)); },
  count(query) {
    const tx = txOf(this), sd = storeOf(this);
    txActive(tx, false);
    const req = mkRequest(this, tx);
    finishSuccess(req, select(sd.records, query).length);
    return req;
  },
  openCursor(query, direction) { return openCursor(this, query, direction, true); },
  openKeyCursor(query, direction) { return openCursor(this, query, direction, false); },
  createIndex(name, keyPath, opts = {}) {
    const tx = txOf(this), sd = storeOf(this);
    txActive(tx, true);
    if (!tx[KEY].versionchange) throw err('InvalidStateError', 'A version change transaction is running.');
    name = String(name);
    if (sd.indexes.has(name)) throw err('ConstraintError', `An index named '${name}' already exists.`);
    if (!validKeyPath(keyPath)) throw err('SyntaxError', 'The keyPath argument contains an invalid key path.');
    const multiEntry = !!opts.multiEntry;
    if (multiEntry && Array.isArray(keyPath)) throw err('InvalidAccessError', 'The multiEntry option cannot be used with an array key path.');
    const idx = newIndex(name, sd, keyPath, !!opts.unique, multiEntry);
    sd.indexes.set(name, idx);
    logOp(tx, ['ci', sd.name, name, keyPath, idx.unique, multiEntry]);
    return mkIndexObj(tx, idx);
  },
  index(name) {
    const tx = txOf(this), sd = storeOf(this);
    txActive(tx, false);
    name = String(name);
    const idx = sd.indexes.get(name);
    if (!idx) throw err('NotFoundError', `The specified index '${name}' was not found.`);
    return mkIndexObj(tx, idx);
  },
  deleteIndex(name) {
    const tx = txOf(this), sd = storeOf(this);
    txActive(tx, true);
    if (!tx[KEY].versionchange) throw err('InvalidStateError', 'A version change transaction is running.');
    name = String(name);
    if (!sd.indexes.has(name)) throw err('NotFoundError', `The specified index '${name}' was not found.`);
    sd.indexes.delete(name);
    logOp(tx, ['di', sd.name, name]);
  },
});
function storeWrite(store, value, keyArg, overwrite) {
  const tx = txOf(store), sd = storeOf(store);
  txActive(tx, true);
  const req = mkRequest(store, tx);
  let stored, key;
  try {
    stored = cloneValue(value);
    if (sd.keyPath !== null) {
      if (keyArg !== undefined) throw err('DataError', 'The object store uses in-line keys and the key parameter was provided.');
      const ek = extractKeyPath(stored, sd.keyPath);
      if (ek === undefined) {
        if (!sd.autoIncrement) throw err('DataError', 'The object store uses in-line keys and the result of evaluating the key path is undefined.');
        if (Array.isArray(sd.keyPath)) throw err('InvalidAccessError', 'A key generator cannot be used with an array key path.');
        key = sd.nextKey;
        assignKeyPath(stored, sd.keyPath, key);
      } else key = ek;
    } else if (keyArg === undefined) {
      if (!sd.autoIncrement) throw err('DataError', 'The object store uses out-of-line keys and has no key generator and the key parameter was not provided.');
      key = sd.nextKey;
    } else key = copyKey(keyArg);
  } catch (e) {
    tx[KEY].pending--;
    throw e;
  }
  const pos = search(sd.records, key);
  const exists = pos < sd.records.length && cmp(sd.records[pos].key, key) === 0;
  let problem = null;
  if (exists && !overwrite) problem = ['ConstraintError', 'A record with that key already exists.'];
  if (!problem) for (const idx of sd.indexes.values()) {
    if (!idx.unique) continue;
    const seen = [];
    let bad = false;
    let nk;
    try { nk = extractKeyPath(stored, idx.keyPath); } catch (_) { nk = undefined; }
    if (nk !== undefined) {
      const list = idx.multiEntry && Array.isArray(nk) ? nk : [nk];
      for (const one of list) {
        let ck; try { ck = copyKey(one); } catch (_) { continue; }
        if (seen.some(x => cmp(x, ck) === 0)) { bad = true; break; }
        seen.push(ck);
        for (const rec of sd.records) {
          if (exists && pos < sd.records.length && rec === sd.records[pos]) continue;
          if (rec.key !== undefined && cmp(rec.key, key) === 0 && exists) continue;
          let rk; try { rk = extractKeyPath(rec.value, idx.keyPath); } catch (_) { continue; }
          if (rk === undefined) continue;
          const rl = idx.multiEntry && Array.isArray(rk) ? rk : [rk];
          for (const other of rl) { try { if (cmp(copyKey(other), ck) === 0) { bad = true; break; } } catch (_) {} }
          if (bad) break;
        }
        if (bad) break;
      }
    }
    if (bad) { problem = ['ConstraintError', `A record with a unique index key already exists in index '${idx.name}'.`]; break; }
  }
  if (problem) { finishError(req, problem[0], problem[1]); return req; }
  if (sd.autoIncrement && typeof key === 'number' && key >= sd.nextKey) sd.nextKey = Math.floor(key) + 1;
  if (exists) sd.records[pos] = { key, value: stored };
  else sd.records.splice(pos, 0, { key, value: stored });
  logOp(tx, ['p', sd.name, key, stored, sd.nextKey]);
  finishSuccess(req, copyKey(key));
  return req;
}

// --- indexes -------------------------------------------------------------------
function mkIndexObj(tx, idx) {
  const o = Object.create(IDBIndex.prototype);
  o[KEY] = { tx, idx };
  return o;
}
getters(IDBIndex.prototype, {
  name: [function () { return this[KEY].idx.name; }, function (name) {
    const { tx, idx } = this[KEY], { indexes } = idx.store, old = idx.name;
    name = String(name);
    renaming(this, tx, name, n => n !== old && indexes.has(n), 'IDBIndex');
    if (name === old) return;
    indexes.delete(old);
    indexes.set(name, idx);
    idx.name = name;
    logOp(tx, ['ri', idx.store.name, old, name]);
  }],
  keyPath() { return this[KEY].idx.keyPath; },
  multiEntry() { return this[KEY].idx.multiEntry; },
  unique() { return this[KEY].idx.unique; },
  objectStore() { return mkStoreObj(this[KEY].tx, this[KEY].idx.store); },
});
defineProps(IDBIndex.prototype, {
  get(query) { const o = this[KEY]; txActive(o.tx, false); const req = mkRequest(this, o.tx); const e = idxSelect(o.idx, query)[0]; finishSuccess(req, e ? cloneValue(e.value) : undefined); return req; },
  getKey(query) { const o = this[KEY]; txActive(o.tx, false); const req = mkRequest(this, o.tx); const e = idxSelect(o.idx, query)[0]; finishSuccess(req, e ? copyKey(e.primaryKey) : undefined); return req; },
  getAll(query, count) { return manyIn(this, query, count, false, e => cloneValue(e.value)); },
  getAllKeys(query, count) { return manyIn(this, query, count, false, e => copyKey(e.primaryKey)); },
  getAllRecords(options) { return manyIn(this, options, undefined, true, e => recordOf(e.key, e.primaryKey, e.value)); },
  count(query) { const o = this[KEY]; txActive(o.tx, false); const req = mkRequest(this, o.tx); finishSuccess(req, idxSelect(o.idx, query).length); return req; },
  openCursor(query, direction) { return openCursor(this, query, direction, true); },
  openKeyCursor(query, direction) { return openCursor(this, query, direction, false); },
});
function idxEntries(idx) { return indexEntriesOf(idx, idx.store.records); }
function inRange(e, range) { return !isRange(range) || range.includes(e.key); }
function idxSelect(idx, query) {
  const entries = idxEntries(idx);
  if (query === undefined) return entries;
  if (isRange(query)) return entries.filter(e => query.includes(e.key));
  const k = copyKey(query);
  return entries.filter(e => cmp(e.key, k) === 0);
}

// --- cursors ---------------------------------------------------------------------
getters(IDBCursor.prototype, {
  key() { return this[KEY].key === undefined ? undefined : copyKey(this[KEY].key); },
  primaryKey() { return this[KEY].primaryKey === undefined ? null : copyKey(this[KEY].primaryKey); },
  source() { return this[KEY].source; },
  direction() { return this[KEY].direction; },
  request() { return this[KEY].request; },
});
getters(IDBCursorWithValue.prototype, { value() { const v = this[KEY].value; return v === undefined ? undefined : cloneValue(v); } });
defineProps(IDBCursor.prototype, {
  continue(key) { return cursorAdvance(this, 1, key, undefined, false); },
  continuePrimaryKey(key, primaryKey) { return cursorAdvance(this, 1, key, primaryKey, true); },
  advance(count) { return cursorAdvance(this, +count | 0, undefined, undefined, false); },
  update(value) {
    const k = this[KEY];
    txActive(k.tx, true);
    if (k.value === undefined) throw err('InvalidStateError', 'The cursor is positioned before the first record.');
    const store = mkStoreObj(k.tx, k.sd);
    return storeWrite(store, value, k.sd.keyPath !== null ? undefined : k.primaryKey, true);
  },
  delete() {
    const k = this[KEY];
    txActive(k.tx, true);
    const req = mkRequest(this, k.tx);
    const sd = k.sd;
    const i = search(sd.records, k.primaryKey);
    if (i < sd.records.length && cmp(sd.records[i].key, k.primaryKey) === 0) { sd.records.splice(i, 1); logOp(k.tx, ['d', sd.name, [k.primaryKey]]); }
    finishSuccess(req, undefined);
    return req;
  },
});
function openCursor(source, query, direction, withValue) {
  const tx = source[KEY].tx, sd = source[KEY].sd || source[KEY].idx.store;
  txActive(tx, false);
  direction = direction === undefined ? 'next' : String(direction);
  if (!/^(next|nextunique|prev|prevunique)$/.test(direction)) throw new TypeError(`The provided value '${direction}' is not a valid enum value of type IDBCursorDirection.`);
  const req = mkRequest(source, tx);
  const idx = source[KEY].idx;
  schedule(() => {
    if (tx[KEY].state !== 'active') { finishAbortError(req); return; }
    let list = idx ? idxEntries(idx) : sd.records.map(r => ({ key: r.key, primaryKey: r.key, value: r.value }));
    if (query !== undefined && query !== null) {
      if (isRange(query)) list = list.filter(e => query.includes(e.key));
      else { const k = copyKey(query); list = list.filter(e => cmp(e.key, k) === 0); }
    }
    const c = Object.create(withValue ? IDBCursorWithValue.prototype : IDBCursor.prototype);
    c[KEY] = { source, sd, list, idx, tx, request: req, direction, dir: direction.startsWith('prev') ? -1 : 1, unique: direction.endsWith('unique'), pos: direction.startsWith('prev') ? list.length : -1, lastKey: undefined, key: undefined, primaryKey: undefined, value: undefined };
    const found = stepCursor(c);
    req[KEY].result = found ? c : null;
    req[KEY].readyState = 'done';
    fire(req, 'success', true, false);
    tx[KEY].pending--;
    maybeCommit(tx);
  });
  return req;
}
function stepCursor(c) {
  const s = c[KEY];
  while (true) {
    s.pos += s.dir;
    if (s.pos < 0 || s.pos >= s.list.length) { s.key = s.primaryKey = s.value = undefined; return false; }
    const e = s.list[s.pos];
    if (s.unique && s.lastKey !== undefined && cmp(e.key, s.lastKey) === 0) continue;
    s.lastKey = e.key; s.key = e.key; s.primaryKey = e.primaryKey; s.value = e.value;
    return true;
  }
}
function cursorAdvance(c, count, key, primaryKey, withPrimary) {
  const s = c[KEY];
  txActive(s.tx, false);
  if (count < 0) throw new TypeError('The count parameter must be a positive integer.');
  const req = s.request;
  s.tx[KEY].pending++;
  req[KEY].readyState = 'pending';
  schedule(() => {
    if (s.tx[KEY].state !== 'active') { finishAbortError(req); return; }
    let found = false;
    if (key === undefined) {
      for (let i = 0; i < count; i++) { if (!stepCursor(c)) break; found = s.key !== undefined; }
      found = s.key !== undefined;
    } else {
      const target = copyKey(key);
      const pk = primaryKey === undefined ? undefined : copyKey(primaryKey);
      while (stepCursor(c)) {
        const ck = cmp(s.key, target);
        if (s.dir > 0 ? ck > 0 : ck < 0) { found = true; break; }
        if (ck === 0) {
          if (withPrimary) { if (pk !== undefined && (s.dir > 0 ? cmp(s.primaryKey, pk) > 0 : cmp(s.primaryKey, pk) < 0)) { found = true; break; } }
          else { found = true; break; }
        }
      }
    }
    req[KEY].result = found ? c : null;
    req[KEY].readyState = 'done';
    fire(req, 'success', true, false);
    s.tx[KEY].pending--;
    maybeCommit(s.tx);
  });
  return undefined;
}

// --- factory ---------------------------------------------------------------------
const dbs = new Map();
class IDBFactory { constructor() { illegal(); } }
Object.defineProperty(IDBFactory.prototype, Symbol.toStringTag, { value: 'IDBFactory', configurable: true });

// Documents with an opaque origin (`data:` pages, sandboxed frames) have no
// databases.
const allowed = method => { if (!N.idbAllowed()) throw domErr('SecurityError', `Failed to execute '${method}' on 'IDBFactory': access to the Indexed Database API is denied in this context.`); };
// The requests to open or delete a database run one after another: the next
// starts when the one before it is answered (its upgrade included).
const queues = new Map(); // name → what waits
function inTurn(req, run) {
  const { name } = req[KEY], waiting = queues.get(name);
  if (waiting) { waiting.push(run); return; }
  queues.set(name, []);
  schedule(run);
}
function answer(req, type, bubbles) {
  fire(req, type, bubbles, bubbles);
  const { name } = req[KEY], next = queues.get(name).shift();
  if (next) schedule(next); else queues.delete(name);
}
function runOpen(req) {
  const k = req[KEY];
  const name = k.name;
  let data = dbs.get(name);
  if (!data) { data = { name, version: 0, stores: new Map(), conns: new Set(), blocked: null, gen: 0, txs: 0 }; loadData(data); dbs.set(name, data); }
  else refresh(data);
  const want = k.version === undefined ? (data.version || 1) : k.version;
  if (want < data.version) { openFail(req, 'VersionError', `The requested version (${want}) is less than the existing version (${data.version}).`); return; }
  if (want === data.version) { openSuccess(req, mkDb(data)); return; }
  const conns = [...data.conns];
  if (conns.length) {
    for (const db of conns) fire(db, 'versionchange', false, false, { oldVersion: data.version, newVersion: want });
    if (data.conns.size) {
      fire(req, 'blocked', false, false, { oldVersion: data.version, newVersion: want });
      data.blocked = () => { data.blocked = null; startUpgrade(req, data, want); };
      return;
    }
  }
  startUpgrade(req, data, want);
}
function startUpgrade(req, data, want) {
  const db = mkDb(data);
  db[KEY].version = want;
  const tx = mkTx(db, 'versionchange', null, true);
  db[KEY].tx = tx;
  req[KEY].result = db;
  req[KEY].transaction = tx;
  tx[KEY].onCommit = () => {
    data.version = want;
    db[KEY].version = want;
    db[KEY].tx = null;
    req[KEY].readyState = 'done';
    req[KEY].result = db;
    answer(req, 'success', false);
  };
  tx[KEY].onAbort = why => {
    db[KEY].tx = null;
    db[KEY].version = data.version;
    db[KEY].closed = true;
    data.conns.delete(db);
    req[KEY].readyState = 'done';
    req[KEY].error = why;
    answer(req, 'error', true);
  };
  schedule(() => {
    try { fire(req, 'upgradeneeded', false, false, { oldVersion: data.version, newVersion: want }); } catch (_) {}
    if (tx[KEY].state === 'active') maybeCommit(tx);
  });
}
function openSuccess(req, db) {
  req[KEY].readyState = 'done';
  req[KEY].result = db;
  answer(req, 'success', false);
}
function openFail(req, name, msg) {
  req[KEY].readyState = 'done';
  req[KEY].error = err(name, msg);
  answer(req, 'error', true);
}
const factoryObj = Object.create(IDBFactory.prototype);
defineProps(IDBFactory.prototype, {
  open(name, version) {
    const req = Object.create(IDBOpenDBRequest.prototype);
    name = String(name);
    let v;
    if (version !== undefined) {
      v = Number(version);
      if (!(v > 0) || Math.floor(v) !== v) throw new TypeError('The version provided must be a positive integer.');
    }
    allowed('open');
    req[KEY] = { source: null, transaction: null, readyState: 'pending', result: undefined, error: null, kind: 'open', name, version: v };
    inTurn(req, () => runOpen(req));
    return req;
  },
  deleteDatabase(name) {
    allowed('deleteDatabase');
    const req = Object.create(IDBOpenDBRequest.prototype);
    name = String(name);
    req[KEY] = { source: null, transaction: null, readyState: 'pending', result: undefined, error: null, kind: 'delete', name };
    const run = () => {
      const data = dbs.get(name);
      const gone = () => { dbs.delete(name); N.idbDelete(name); openSuccess(req, undefined); };
      if (!data || !data.conns.size) { gone(); return; }
      for (const db of [...data.conns]) fire(db, 'versionchange', false, false, { oldVersion: data.version, newVersion: null });
      if (data.conns.size) {
        fire(req, 'blocked', false, false, { oldVersion: data.version, newVersion: null });
        data.blocked = () => { data.blocked = null; if (!data.conns.size) gone(); };
        return;
      }
      gone();
    };
    inTurn(req, run);
    return req;
  },
  async databases() {
    allowed('databases');
    const out = new Map();
    for (const [name, version] of N.idbList()) out.set(name, version);
    for (const d of dbs.values()) if (d.version) out.set(d.name, d.version);
    return [...out].map(([name, version]) => ({ name, version }));
  },
  cmp(a, b) { return cmp(copyKey(a), copyKey(b)); },
});
const factory = Object.create(IDBFactory.prototype);
({ indexedDB: factory, IDBFactory, IDBRequest, IDBOpenDBRequest, IDBDatabase, IDBTransaction, IDBObjectStore, IDBIndex, IDBCursor, IDBCursorWithValue, IDBKeyRange, IDBRecord, IDBVersionChangeEvent });
}
//# chunk audio
'use strict';
{
// Web Audio: real render graph. The JS classes keep the WebIDL surface and
// send tiny commands to the Rust audio thread (`A`, built by `audio.rs`);
// nothing here runs on the audio thread. Contexts start suspended until the
// document has sticky activation (autoplay policy), like browsers.
const { I, N } = this;
const G = globalThis;
const { KEY, EventTarget, Event, dispatch, domErr, defineProps, illegal, getHandler, setHandler } = I;
const A = I.audio || (I.audio = N.audio());
const LIVE = A.available();
const PARAM = Symbol('param');
const NODE = Symbol('node');
const RATE = LIVE ? A.deviceRate() : 48000;
// Node kind codes shared with `crates/script/src/audio.rs`.
const K_GAIN = 0, K_OSC = 1, K_BUFFER = 2, K_CONST = 3, K_BIQUAD = 4, K_IIR = 5, K_DELAY = 6,
  K_PANNER = 7, K_PANNER3D = 8, K_SPLIT = 9, K_MERGE = 10, K_ANALYSER = 11, K_CONVOLVER = 12,
  K_COMPRESSOR = 13, K_SHAPER = 14, K_SCRIPT = 15, K_MEDIA = 16, K_STREAM_SRC = 17, K_STREAM_DST = 18, K_WORKLET = 19;
const OSC_TYPES = { sine: 0, square: 1, sawtooth: 2, triangle: 3 };
const BIQUAD_TYPES = { lowpass: 0, highpass: 1, bandpass: 2, lowshelf: 3, highshelf: 4, peaking: 5, notch: 6, allpass: 7 };
const handlers = (C, ...types) => {
  for (const t of types) Object.defineProperty(C.prototype, 'on' + t, { get() { return getHandler(this, t); }, set(f) { setHandler(this, t, f); }, configurable: true });
};
// Constructors and factories set the start of the messages of what they call,
// and the dictionary they read.
let within = '', dict = '';
const at = prefix => within || prefix;
const during = (prefix, f) => {
  const before = [within, dict];
  if (!within) within = prefix;
  try { return f(); } finally { [within, dict] = before; }
};
const make = (method, f) => during(`Failed to execute '${method}' on 'BaseAudioContext': `, f);
const need = (n, args, what) => { if (args.length < n) throw new TypeError(`${what}${n} argument${n > 1 ? 's' : ''} required, but only ${args.length} present.`); };
const member = (name, message) => new TypeError(`${within}Failed to read the '${name}' property from '${dict}': ${message}`);
const options = (o, name) => {
  dict = name;
  if (o !== undefined && o !== null && typeof o !== 'object' && typeof o !== 'function') throw new TypeError(`${within}The provided value is not of type '${name}'.`);
  return o ?? {};
};
const required = (o, name) => { const v = o[name]; if (v === undefined) throw member(name, 'Required member is undefined.'); return v; };
const choice = (o, name, def, known, type) => {
  if (o[name] === undefined) return def;
  const v = String(o[name]);
  if (!known.includes(v)) throw member(name, `The provided value '${v}' is not a valid enum value of type ${type}.`);
  return v;
};
const number = (v, what, type = 'double') => {
  v = +v;
  if (!isFinite(v)) throw new TypeError(`${what}The provided ${type} value is non-finite.`);
  return v;
};
const engineOf = ctx => { const k = ctx[KEY]; return LIVE && k && k.engine ? k.engine : 0; };
const stateOf = ctx => {
  const k = ctx[KEY];
  if (!k) return 'suspended';
  // (The offline render stops on its own thread; the page learns of it from
  // a task and keeps the state itself.)
  if (k.engine && !k.offline) {
    const s = A.state(k.engine);
    return s === 1 ? 'running' : s === 2 ? 'closed' : 'suspended';
  }
  return k.state;
};
// ---------------------------------------------------------------------------
// AudioParam
// ---------------------------------------------------------------------------
const finite = (v, what) => {
  v = +v;
  if (!isFinite(v)) throw new TypeError(`Failed to execute '${what}' on 'AudioParam': The provided float value is non-finite.`);
  return v;
};
// The engine's id of a node, shared by the node and its parameters. Once the
// page holds neither, the engine frees the node as soon as it is silent.
const droppedNodes = new FinalizationRegistry(([e, nid]) => {
  A.release(e, nid);
  if (reaping.has(e)) return;
  // Free their memory in batches, also when the page makes no more nodes.
  reaping.add(e);
  const reap = () => { if (A.reap(e)) setTimeout(reap, 20); else reaping.delete(e); };
  setTimeout(reap, 100);
});
const reaping = new Set();
const nodeRef = ctx => {
  const e = engineOf(ctx), ref = { nid: e ? A.nodeId(e) : ctx[KEY].nextNode++ };
  if (e) droppedNodes.register(ref, [e, ref.nid]);
  return ref;
};
class AudioParam {
  constructor(token, ctx, node, idx, value, min = -3.4028234663852886e38, max = 3.4028234663852886e38, rate = 'a-rate', fixed = '') {
    if (token !== PARAM) illegal();
    this[KEY] = { ctx, node, idx, value: +value, def: +value, min, max, rate, fixed, spans: [] };
  }
  get value() {
    const k = this[KEY], e = engineOf(k.ctx);
    const v = e && k.node > 0 ? A.paramValue(e, k.node, k.idx) : NaN;
    return v === v ? v : k.value;
  }
  set value(v) {
    v = +v;
    if (!isFinite(v)) throw new TypeError("Failed to set the 'value' property on 'AudioParam': The provided float value is non-finite.");
    const k = this[KEY];
    claim(this, 'value', k.ctx.currentTime);
    k.value = Math.min(k.max, Math.max(k.min, Math.fround(v)));
    const e = engineOf(k.ctx);
    if (e && k.node > 0) A.paramSet(e, k.node, k.idx, k.value);
  }
  get defaultValue() { return this[KEY].def; }
  get minValue() { return this[KEY].min; }
  get maxValue() { return this[KEY].max; }
  get automationRate() { return this[KEY].rate; }
  set automationRate(v) {
    const k = this[KEY];
    v = String(v);
    if (v !== 'a-rate' && v !== 'k-rate') return;
    if (k.fixed) throw domErr('InvalidStateError', `Failed to set the 'automationRate' property on 'AudioParam': ${k.fixed}.automationRate is fixed and cannot be changed to "${v}"`);
    k.rate = v;
    const e = engineOf(k.ctx);
    if (e && k.node > 0) A.paramRate(e, k.node, k.idx, v === 'k-rate');
  }
}
const paramErr = what => `Failed to execute '${what}' on 'AudioParam': `;
const eventTime = (t, what) => {
  t = finite(t, what);
  if (t < 0) throw new RangeError(paramErr(what) + `Time must be a finite non-negative number: ${t}`);
  return t;
};
// Scheduled events `[start, end]` (equal except for value curves): nothing
// may be scheduled inside a curve, nor a curve over other events.
const claim = (param, what, start, duration = 0) => {
  const k = param[KEY], now = k.ctx.currentTime;
  start = Math.max(start, now);
  const end = start + duration;
  if (k.spans.length > 32) k.spans = k.spans.filter(s => s[1] >= now);
  for (const [a, b] of k.spans) {
    if (duration ? (b > a ? start < b && a < end : a > start && a < end) : b > a && start >= a && start < b) throw domErr('NotSupportedError', paramErr(what) + `the event at ${start} overlaps a value curve or event at ${a}`);
  }
  k.spans.push([start, end]);
};
const schedule = (param, code, time, value, extra) => {
  const k = param[KEY];
  const e = engineOf(k.ctx);
  if (e && k.node > 0) A.paramEvent(e, (k.node << 8) | k.idx, code, time, value, extra || 0);
  return param;
};
defineProps(AudioParam.prototype, {
  setValueAtTime(v, t) {
    const what = 'setValueAtTime';
    v = finite(v, what); t = eventTime(t, what); claim(this, what, t);
    return schedule(this, 0, t, v);
  },
  linearRampToValueAtTime(v, t) {
    const what = 'linearRampToValueAtTime';
    v = finite(v, what); t = eventTime(t, what); claim(this, what, t);
    return schedule(this, 1, t, v);
  },
  exponentialRampToValueAtTime(v, t) {
    v = finite(v, 'exponentialRampToValueAtTime');
    if (v === 0) throw new RangeError("Failed to execute 'exponentialRampToValueAtTime' on 'AudioParam': The float target value provided (0) should not be in the range (-1.4013e-45, 1.4013e-45).");
    t = eventTime(t, 'exponentialRampToValueAtTime'); claim(this, 'exponentialRampToValueAtTime', t);
    return schedule(this, 2, t, v);
  },
  setTargetAtTime(v, t, c) {
    const what = 'setTargetAtTime';
    v = finite(v, what); t = eventTime(t, what); c = finite(c, what);
    if (c < 0) throw new RangeError(paramErr(what) + `Time constant must be a finite non-negative number: ${c}`);
    claim(this, what, t);
    return schedule(this, 3, t, v, c);
  },
  setValueCurveAtTime(curve, t, d) {
    const what = 'setValueCurveAtTime', values = Float32Array.from(curve);
    t = eventTime(t, what);
    d = finite(d, what);
    if (d <= 0) throw new RangeError(paramErr(what) + `Duration must be a finite positive number: ${d}`);
    if (values.length < 2) throw domErr('InvalidStateError', paramErr(what) + `The curve length provided (${values.length}) is less than the minimum bound (2).`);
    claim(this, what, t, d);
    const k = this[KEY];
    const e = engineOf(k.ctx);
    if (e && k.node > 0) A.paramCurve(e, k.node, k.idx, t, d, values);
    return this;
  },
  cancelScheduledValues(t) {
    const k = this[KEY];
    t = eventTime(t, 'cancelScheduledValues');
    k.spans = k.spans.filter(s => s[0] < t && !(s[1] > t));
    return schedule(this, 4, t, 0);
  },
  cancelAndHoldAtTime(t) {
    const k = this[KEY];
    t = eventTime(t, 'cancelAndHoldAtTime');
    k.spans = k.spans.filter(s => s[0] <= t).map(s => [s[0], Math.min(s[1], t)]);
    return schedule(this, 5, t, 0);
  },
});
// A node's parameter `idx` with its default and the value given in the
// node's options `o`; `fixed` names parameters whose automation rate is fixed.
const param = (ctx, node, idx, def, o, name, min, max, rate, fixed) => {
  const p = new AudioParam(PARAM, ctx, node, idx, Math.fround(def), min, max, rate, fixed), k = p[KEY];
  if (o[name] !== undefined) {
    const v = +o[name];
    if (!isFinite(v)) throw member(name, 'The provided float value is non-finite.');
    k.value = Math.min(k.max, Math.max(k.min, Math.fround(v)));
  }
  return p;
};
const MAX_DETUNE = 153600;
// ---------------------------------------------------------------------------
// Graph nodes
// ---------------------------------------------------------------------------
const MODES = { max: 0, 'clamped-max': 1, explicit: 2 };
const channelErr = (prop, msg, type = 'NotSupportedError') => domErr(type, at(`Failed to set the '${prop}' property on 'AudioNode': `) + msg);
// Channel settings some nodes restrict: up to two channels without `max`
// (`name`), or nothing to change at all (`fixed`, with the error type).
const CHANNEL_RULES = new Map([
  [K_COMPRESSOR, { name: 'DynamicsCompressor' }], [K_PANNER, { name: 'StereoPanner' }], [K_PANNER3D, { name: 'Panner' }], [K_CONVOLVER, { name: 'ConvolverNode' }],
  [K_SPLIT, { fixed: 'ChannelSplitter', error: 'InvalidStateError' }], [K_MERGE, { fixed: 'ChannelMerger', error: 'InvalidStateError' }], [K_SCRIPT, { fixed: 'ScriptProcessor', error: 'NotSupportedError' }],
]);
const sendChannels = k => {
  const e = engineOf(k.ctx);
  if (e) A.channels(e, k.nid, k.channelCount, MODES[k.mode], k.interp === 'discrete' ? 1 : 0);
};
class AudioNode extends EventTarget {
  constructor(token, ctx, ins = 1, outs = 1) {
    if (token !== NODE) illegal();
    super();
    const ref = nodeRef(ctx);
    this[KEY] = { ctx, ins, outs, ref, nid: ref.nid, kind: -1, channelCount: 2, mode: 'max', interp: 'speakers', wires: [], plist: [], after: [] };
  }
  get context() { return this[KEY].ctx; }
  get numberOfInputs() { return this[KEY].ins; }
  get numberOfOutputs() { return this[KEY].outs; }
  get channelCount() { return this[KEY].channelCount; }
  set channelCount(v) {
    const k = this[KEY], rule = CHANNEL_RULES.get(k.kind);
    v = v >>> 0;
    if (rule && rule.fixed) {
      if (v !== k.channelCount) throw channelErr('channelCount', `${rule.fixed}: channelCount cannot be changed from ${k.channelCount}`, rule.error);
      return;
    }
    const device = k.nid === 0 && !k.ctx[KEY].offline;
    const most = rule ? 2 : device ? this.maxChannelCount : k.kind === K_STREAM_DST ? 8 : 32;
    if (v < 1 || v > most) throw channelErr('channelCount', `The channel count provided (${v}) is outside the range [1, ${most}].`, device && v ? 'IndexSizeError' : 'NotSupportedError');
    k.channelCount = v;
    sendChannels(k);
  }
  get channelCountMode() { return this[KEY].mode; }
  set channelCountMode(v) {
    const k = this[KEY], rule = CHANNEL_RULES.get(k.kind);
    v = String(v);
    if (MODES[v] === undefined) return;
    if (rule && rule.fixed) {
      if (v !== k.mode) throw channelErr('channelCountMode', `${rule.fixed}: channelCountMode cannot be changed from '${k.mode}'`, rule.error);
      return;
    }
    if (rule && v === 'max') throw channelErr('channelCountMode', `${rule.name}: 'max' is not allowed`);
    k.mode = v;
    sendChannels(k);
  }
  get channelInterpretation() { return this[KEY].interp; }
  set channelInterpretation(v) {
    const k = this[KEY];
    v = String(v);
    if (v !== 'speakers' && v !== 'discrete') return;
    if (k.kind === K_SPLIT && v !== 'discrete') throw channelErr('channelInterpretation', "ChannelSplitter: channelInterpretation cannot be changed from 'discrete'", 'InvalidStateError');
    k.interp = v;
    sendChannels(k);
  }
  connect(dest, output = 0, input = 0) {
    const k = this[KEY], what = "Failed to execute 'connect' on 'AudioNode': ";
    const isNode = dest instanceof AudioNode;
    if (!isNode && !(dest instanceof AudioParam)) throw new TypeError(what + 'Overload resolution failed.');
    const d = dest[KEY];
    output = output >>> 0; input = isNode ? input >>> 0 : 0;
    if (output >= k.outs) throw domErr('IndexSizeError', what + `output index (${output}) exceeds number of outputs (${k.outs}).`);
    if (isNode && input >= d.ins) throw domErr('IndexSizeError', what + `input index (${input}) exceeds number of inputs (${d.ins}).`);
    if (d.ctx !== k.ctx) throw domErr('InvalidAccessError', what + `cannot connect to an ${isNode ? 'AudioNode' : 'AudioParam'} belonging to a different audio context.`);
    if (k.wires.some(w => w[0] === dest && w[1] === output && w[2] === input)) return isNode ? dest : undefined;
    k.wires.push([dest, output, input]);
    const e = engineOf(k.ctx);
    if (e) A.connect(e, k.nid, isNode ? d.nid : d.node, output, input, isNode ? 255 : d.idx);
    return isNode ? dest : undefined;
  }
  // disconnect(), (output), (destination[, output[, input]]).
  disconnect(dest, output, input) {
    const k = this[KEY], what = "Failed to execute 'disconnect' on 'AudioNode': ";
    const target = typeof dest === 'object' && dest !== null;
    if (target && !(dest instanceof AudioNode) && !(dest instanceof AudioParam)) throw new TypeError(what + 'Overload resolution failed.');
    if (!target && dest !== undefined) output = dest;
    if (output !== undefined) {
      output = output >>> 0;
      if (output >= k.outs) throw domErr('IndexSizeError', what + `The output index provided (${output}) is outside the range [0, ${k.outs - 1}].`);
    }
    if (target && input !== undefined) {
      input = input >>> 0;
      if (dest instanceof AudioNode && input >= dest[KEY].ins) throw domErr('IndexSizeError', what + `The input index provided (${input}) is outside the range [0, ${dest[KEY].ins - 1}].`);
    }
    const cut = w => (!target || w[0] === dest) && (output === undefined || w[1] === output) && (!target || input === undefined || w[2] === input);
    const wires = k.wires.filter(cut);
    if (target && !wires.length) throw domErr('InvalidAccessError', what + (output === undefined ? 'the given destination is not connected.' : `output (${output}) is not connected to the given destination.`));
    k.wires = k.wires.filter(w => !cut(w));
    const e = engineOf(k.ctx);
    if (e) for (const [d, o, i] of wires) {
      const t = d[KEY];
      if (d instanceof AudioNode) A.disconnect(e, k.nid, t.nid, o, i, 255);
      else A.disconnect(e, k.nid, t.node, o, 0, t.idx);
    }
  }
}
// (Nothing here may tie a node into a reference cycle: without one it is
// freed the moment the page drops it, not at the next collection.)
const register = (node, kindCode) => {
  const k = node[KEY], after = k.after;
  k.after = null;
  for (const p of k.plist) p[KEY].ref = k.ref;
  const e = engineOf(k.ctx);
  if (!e) return;
  const count = kindCode === K_SPLIT ? k.outs : kindCode === K_MERGE ? k.ins : 1;
  A.createNode(e, k.nid, kindCode, count);
  for (const p of k.plist) A.paramInit(e, k.nid, p[KEY].idx, p[KEY].value);
  for (const fn of after) fn(e, k.nid);
};
// `AudioNodeOptions` through the checked setters.
const channelOptions = (node, o) => {
  for (const n of ['channelCount', 'channelCountMode', 'channelInterpretation']) if (o[n] !== undefined) node[n] = o[n];
};
// (`requires`: arguments the constructor needs.)
function defNode(name, kindCode, ins, outs, init, Base = AudioNode, requires = 1) {
  const C = class extends Base {
    constructor(ctx, opts) {
      const what = at(`Failed to construct '${name}': `);
      if (!within) need(requires, arguments, what);
      if (!(ctx instanceof BaseAudioContext)) throw new TypeError(what + "parameter 1 is not of type 'BaseAudioContext'.");
      super(NODE, ctx, ins, outs);
      during(what, () => {
        const k = this[KEY], o = options(opts, name.replace(/Node$/, 'Options'));
        k.kind = kindCode;
        if (CHANNEL_RULES.has(kindCode)) k.mode = CHANNEL_RULES.get(kindCode).fixed ? 'explicit' : 'clamped-max';
        init.call(this, k, o, ctx);
        register(this, kindCode);
        channelOptions(this, o);
      });
    }
  };
  Object.defineProperty(C, 'name', { value: name });
  Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  return C;
}
const paramProps = (C, names) => { for (const n of names) Object.defineProperty(C.prototype, n, { get() { return this[KEY][n]; }, configurable: true, enumerable: true }); };
const nodeOption = (node, option, value) => {
  const k = node[KEY];
  const e = engineOf(k.ctx);
  if (e) A.setOption(e, k.nid, option, value);
};
// The engine decides when a source is over and reports it; a timer per
// context asks for the reports around the time the next source should end
// (automation may move it). Offline renders ask while they run. Without an
// engine the expected time counts.
const deliverEnded = ctx => {
  const k = ctx[KEY], now = k.engine ? 0 : ctx.currentTime;
  const ids = k.engine ? A.takeEnded(k.engine) : [...k.sources].filter(([, n]) => n[KEY].endAt <= now).map(([id]) => id);
  for (const id of ids) {
    const node = k.sources.get(id);
    if (k.sources.delete(id)) dispatch(node, new Event('ended'));
  }
};
const watchEnds = ctx => {
  const k = ctx[KEY];
  clearTimeout(k.endTimer);
  k.nextEnd = Infinity;
  if (k.offline || stateOf(ctx) !== 'running') return;
  for (const n of k.sources.values()) k.nextEnd = Math.min(k.nextEnd, n[KEY].endAt);
  if (k.nextEnd === Infinity) return;
  const due = (k.nextEnd - ctx.currentTime) * 1000;
  k.endTimer = setTimeout(() => { deliverEnded(ctx); watchEnds(ctx); }, Math.min(250, Math.max(10, due < 0 ? -due / 4 : due)));
};
const expectEnd = (node, at) => {
  const k = node[KEY], c = k.ctx[KEY];
  k.endAt = at;
  if (at !== c.nextEnd) watchEnds(k.ctx);
};
class AudioScheduledSourceNode extends AudioNode {
  start(when = 0) { startSource(this, when, 0); }
  stop(when = 0) {
    const k = this[KEY];
    if (!k.started) throw domErr('InvalidStateError', "Failed to execute 'stop' on 'AudioScheduledSourceNode': cannot call stop without calling start first.");
    when = number(when, "Failed to execute 'stop' on 'AudioScheduledSourceNode': ");
    if (when < 0) throw new RangeError("Failed to execute 'stop' on 'AudioScheduledSourceNode': The stop time provided (" + when + ') is less than the minimum bound (0).');
    k.stopAt = when;
    const e = engineOf(k.ctx);
    if (e) A.stop(e, k.nid, k.stopAt);
    if (k.ctx[KEY].sources.has(k.nid)) expectEnd(this, Math.min(k.naturalEnd, k.stopAt));
  }
}
function startSource(node, when, offset, duration) {
  const k = node[KEY];
  if (k.started) throw domErr('InvalidStateError', "Failed to execute 'start' on 'AudioScheduledSourceNode': cannot call start more than once.");
  when = number(when, `Failed to execute 'start' on '${k.kind === K_BUFFER ? 'AudioBufferSourceNode' : 'AudioScheduledSourceNode'}': `);
  if (when < 0) throw new RangeError("Failed to execute 'start' on 'AudioScheduledSourceNode': The start time provided (" + when + ') is less than the minimum bound (0).');
  k.started = true;
  k.startAt = Math.max(when, k.ctx.currentTime);
  const e = engineOf(k.ctx);
  if (e) A.start(e, k.nid, k.startAt, offset, duration === undefined ? null : duration);
  k.ctx[KEY].sources.set(k.nid, node);
  k.naturalEnd = k.startAt + (k.kind === K_BUFFER ? naturalLength(k, offset, duration === undefined ? Infinity : duration) : Infinity);
  expectEnd(node, k.naturalEnd);
}
handlers(AudioScheduledSourceNode, 'ended');
const GainNode = defNode('GainNode', K_GAIN, 1, 1, function (k, o, ctx) { k.gain = param(ctx, k.nid, 0, 1, o, 'gain'); k.plist.push(k.gain); });
paramProps(GainNode, ['gain']);
const OscillatorNode = defNode('OscillatorNode', K_OSC, 0, 1, function (k, o, ctx) {
  const nyquist = ctx.sampleRate / 2;
  k.frequency = param(ctx, k.nid, 0, 440, o, 'frequency', -nyquist, nyquist); k.detune = param(ctx, k.nid, 1, 0, o, 'detune', -MAX_DETUNE, MAX_DETUNE);
  k.plist.push(k.frequency, k.detune);
  k.type = choice(o, 'type', 'sine', [...Object.keys(OSC_TYPES), 'custom'], 'OscillatorType');
  if (k.type === 'custom' && !o.periodicWave) throw domErr('InvalidStateError', within + 'A PeriodicWave must be specified if the type is set to "custom"');
  k.after.push((e, nid) => {
    if (o.periodicWave) this.setPeriodicWave(o.periodicWave);
    else if (k.type !== 'sine') A.setOption(e, nid, 0, OSC_TYPES[k.type]);
  });
}, AudioScheduledSourceNode);
paramProps(OscillatorNode, ['frequency', 'detune']);
Object.defineProperty(OscillatorNode.prototype, 'type', {
  get() { return this[KEY].type; },
  set(v) {
    v = String(v);
    if (OSC_TYPES[v] !== undefined) { this[KEY].type = v; nodeOption(this, 0, OSC_TYPES[v]); }
    else if (v === 'custom') throw domErr('InvalidStateError', "Failed to set the 'type' property on 'OscillatorNode': 'type' cannot be set directly to 'custom'.  Use setPeriodicWave() to create a custom Oscillator type.");
  },
  configurable: true,
});
OscillatorNode.prototype.setPeriodicWave = function (wave) {
  if (!(wave instanceof PeriodicWave)) throw new TypeError("Failed to execute 'setPeriodicWave' on 'OscillatorNode': parameter 1 is not of type 'PeriodicWave'.");
  const k = this[KEY], e = engineOf(k.ctx);
  if (e) A.setWave(e, k.nid, wave[KEY].real, wave[KEY].imag, wave[KEY].normalize);
  k.type = 'custom';
};
const naturalLength = (k, offset, duration) => {
  if (!k.buffer) return 0;
  const speed = Math.max(1e-6, Math.abs(k.playbackRate.value) * 2 ** (k.detune.value / 1200));
  return Math.min(k.loop ? Infinity : Math.max(0, k.buffer.duration - offset), duration) / speed;
};
const AudioBufferSourceNode = defNode('AudioBufferSourceNode', K_BUFFER, 0, 1, function (k, o, ctx) {
  k.buffer = o.buffer ?? null;
  k.playbackRate = param(ctx, k.nid, 0, 1, o, 'playbackRate', undefined, undefined, 'k-rate', 'AudioBufferSource.playbackRate');
  k.detune = param(ctx, k.nid, 1, 0, o, 'detune', undefined, undefined, 'k-rate', 'AudioBufferSource.detune');
  k.plist.push(k.playbackRate, k.detune);
  k.loop = !!o.loop; k.loopStart = +o.loopStart || 0; k.loopEnd = +o.loopEnd || 0;
  k.after.push((e, nid) => {
    if (k.loop) A.setOption(e, nid, 0, 1);
    if (k.loopStart) A.setOption(e, nid, 1, k.loopStart);
    if (k.loopEnd) A.setOption(e, nid, 2, k.loopEnd);
  });
}, AudioScheduledSourceNode);
paramProps(AudioBufferSourceNode, ['playbackRate', 'detune']);
AudioBufferSourceNode.prototype.start = function (when = 0, offset = 0, duration) {
  const k = this[KEY];
  const what = "Failed to execute 'start' on 'AudioBufferSourceNode': ";
  offset = number(offset, what);
  if (duration !== undefined) duration = number(duration, what);
  if (offset < 0) throw new RangeError(`${what}The offset provided (${offset}) is less than the minimum bound (0).`);
  if (duration < 0) throw new RangeError(`${what}The duration provided (${duration}) is less than the minimum bound (0).`);
  if (k.buffer) uploadBuffer(k.ctx, k.nid, k.buffer);
  startSource(this, when, offset, duration);
};
Object.defineProperty(AudioBufferSourceNode.prototype, 'buffer', {
  get() { return this[KEY].buffer; },
  set(v) {
    if (v !== null && !(v instanceof AudioBuffer)) throw new TypeError("Failed to set the 'buffer' property on 'AudioBufferSourceNode': The provided value is not of type 'AudioBuffer'.");
    const k = this[KEY];
    if (k.buffer && v) throw domErr('InvalidStateError', "Failed to set the 'buffer' property on 'AudioBufferSourceNode': Cannot set buffer to non-null after it has been already been set to a non-null buffer.");
    k.buffer = v;
    // Before `start()` the samples may still change.
    if (v && k.started) uploadBuffer(k.ctx, k.nid, v);
  },
  configurable: true,
});
Object.defineProperty(AudioBufferSourceNode.prototype, 'loop', {
  get() { return this[KEY].loop; },
  set(v) { v = !!v; this[KEY].loop = v; nodeOption(this, 0, v ? 1 : 0); },
  configurable: true,
});
Object.defineProperty(AudioBufferSourceNode.prototype, 'loopStart', {
  get() { return this[KEY].loopStart; },
  set(v) { v = +v; this[KEY].loopStart = v; nodeOption(this, 1, v); },
  configurable: true,
});
Object.defineProperty(AudioBufferSourceNode.prototype, 'loopEnd', {
  get() { return this[KEY].loopEnd; },
  set(v) { v = +v; this[KEY].loopEnd = v; nodeOption(this, 2, v); },
  configurable: true,
});
const ConstantSourceNode = defNode('ConstantSourceNode', K_CONST, 0, 1, function (k, o, ctx) { k.offset = param(ctx, k.nid, 0, 1, o, 'offset'); k.plist.push(k.offset); }, AudioScheduledSourceNode);
paramProps(ConstantSourceNode, ['offset']);
const AnalyserNode = defNode('AnalyserNode', K_ANALYSER, 1, 1, function (k, o) {
  k.fftSize = validFft(o.fftSize ?? 2048);
  for (const [n, d] of [['minDecibels', -100], ['maxDecibels', -30], ['smoothingTimeConstant', 0.8]]) {
    k[n] = +(o[n] ?? d);
    if (!isFinite(k[n])) throw member(n, 'The provided double value is non-finite.');
  }
  if (k.minDecibels >= k.maxDecibels) throw domErr('IndexSizeError', `${within}maxDecibels (${k.maxDecibels}) must be greater than or equal to minDecibels (${k.minDecibels}).`);
  validSmoothing(k.smoothingTimeConstant);
});
const validFft = v => {
  v = v >>> 0;
  if (v < 32 || v > 32768 || (v & (v - 1))) throw domErr('IndexSizeError', at(setting('fftSize')) + `The FFT size provided (${v}) is outside the range [32, 32768].`);
  return v;
};
const setting = name => `Failed to set the '${name}' property on 'AnalyserNode': `;
const validSmoothing = v => {
  if (v < 0 || v > 1) throw domErr('IndexSizeError', at(setting('smoothingTimeConstant')) + `The smoothing value provided (${v}) is outside the range [0, 1].`);
};
const notBeyond = (name, v, bound, over, side, than) => {
  if (over || v === bound) throw domErr('IndexSizeError', `${setting(name)}The ${name} provided (${v}) is ${than} than ${over ? '' : 'or equal to '}the ${side} bound (${bound}).`);
};
Object.defineProperty(AnalyserNode.prototype, 'fftSize', {
  get() { return this[KEY].fftSize; },
  set(v) { this[KEY].fftSize = validFft(v); },
  configurable: true,
});
Object.defineProperty(AnalyserNode.prototype, 'minDecibels', {
  get() { return this[KEY].minDecibels; },
  set(v) { const k = this[KEY]; v = number(v, setting('minDecibels')); notBeyond('minDecibels', v, k.maxDecibels, v > k.maxDecibels, 'maximum', 'greater'); k.minDecibels = v; },
  configurable: true,
});
Object.defineProperty(AnalyserNode.prototype, 'maxDecibels', {
  get() { return this[KEY].maxDecibels; },
  set(v) { const k = this[KEY]; v = number(v, setting('maxDecibels')); notBeyond('maxDecibels', v, k.minDecibels, v < k.minDecibels, 'minimum', 'less'); k.maxDecibels = v; },
  configurable: true,
});
Object.defineProperty(AnalyserNode.prototype, 'smoothingTimeConstant', {
  get() { return this[KEY].smoothingTimeConstant; },
  set(v) { v = number(v, setting('smoothingTimeConstant')); validSmoothing(v); this[KEY].smoothingTimeConstant = v; },
  configurable: true,
});
Object.defineProperty(AnalyserNode.prototype, 'frequencyBinCount', { get() { return this[KEY].fftSize / 2; }, configurable: true });
const analyserValues = (node, mode) => {
  const k = node[KEY], e = engineOf(k.ctx);
  if (!e) return null;
  const ab = A.analyser(e, (k.nid << 8) | mode, k.fftSize, k.minDecibels, k.maxDecibels, k.smoothingTimeConstant);
  if (!ab || ab.byteLength === 0) return null;
  return (mode === 0 || mode === 2) ? new Uint8Array(ab) : new Float32Array(ab);
};
const copyAnalyser = (node, mode, dest, empty) => {
  const values = analyserValues(node, mode);
  if (!values) { dest.fill(empty); return; }
  const n = Math.min(dest.length, values.length);
  for (let i = 0; i < n; i++) dest[i] = values[i];
  for (let i = n; i < dest.length; i++) dest[i] = empty;
};
defineProps(AnalyserNode.prototype, {
  getFloatFrequencyData(a) { copyAnalyser(this, 3, a, -Infinity); },
  getByteFrequencyData(a) { copyAnalyser(this, 2, a, 0); },
  getFloatTimeDomainData(a) { copyAnalyser(this, 1, a, 0); },
  getByteTimeDomainData(a) { copyAnalyser(this, 0, a, 128); },
});
const BiquadFilterNode = defNode('BiquadFilterNode', K_BIQUAD, 1, 1, function (k, o, ctx) {
  k.type = choice(o, 'type', 'lowpass', Object.keys(BIQUAD_TYPES), 'BiquadFilterType');
  k.frequency = param(ctx, k.nid, 0, 350, o, 'frequency', 0, ctx.sampleRate / 2); k.detune = param(ctx, k.nid, 1, 0, o, 'detune', -MAX_DETUNE, MAX_DETUNE);
  k.Q = param(ctx, k.nid, 2, 1, o, 'Q'); k.gain = param(ctx, k.nid, 3, 0, o, 'gain', undefined, 1541.273681640625);
  k.plist.push(k.frequency, k.detune, k.Q, k.gain);
  k.after.push((e, nid) => A.setOption(e, nid, 0, BIQUAD_TYPES[k.type]));
});
paramProps(BiquadFilterNode, ['frequency', 'detune', 'Q', 'gain']);
Object.defineProperty(BiquadFilterNode.prototype, 'type', {
  get() { return this[KEY].type; },
  set(v) { v = String(v); if (BIQUAD_TYPES[v] !== undefined) { this[KEY].type = v; nodeOption(this, 0, BIQUAD_TYPES[v]); } },
  configurable: true,
});
// `compute()` gives the engine's `[magnitudes, phases]`.
const frequencyResponse = (f, mag, phase, name, compute) => {
  for (const [a, n] of [[mag, 'magResponse'], [phase, 'phaseResponse']]) if (a.length !== f.length) throw domErr('InvalidAccessError', `Failed to execute 'getFrequencyResponse' on '${name}': The ${n} length provided (${a.length}) does not match the frequencyHz length (${f.length}).`);
  const r = LIVE ? compute() : null;
  if (!r) { mag.fill(1); phase.fill(0); return; }
  mag.set(new Float32Array(r[0])); phase.set(new Float32Array(r[1]));
};
BiquadFilterNode.prototype.getFrequencyResponse = function (f, mag, phase) {
  const k = this[KEY];
  frequencyResponse(f, mag, phase, 'BiquadFilterNode', () => A.biquadResponse(BIQUAD_TYPES[k.type], [k.frequency.value, k.detune.value, k.Q.value, k.gain.value], k.ctx.sampleRate, f));
};
const IIRFilterNode = defNode('IIRFilterNode', K_IIR, 1, 1, function (k, o, ctx) {
  const what = within;
  k.feedback = Float64Array.from(required(o, 'feedback'));
  k.feedforward = Float64Array.from(required(o, 'feedforward'));
  for (const [a, n] of [[k.feedforward, 'feedforward'], [k.feedback, 'feedback']]) if (!a.length || a.length > 20) throw domErr('NotSupportedError', what + `The number of ${n} coefficients provided (${a.length}) is outside the range [1, 20].`);
  if (k.feedback[0] === 0) throw domErr('InvalidStateError', what + 'First feedback coefficient cannot be zero.');
  if (k.feedforward.every(c => c === 0)) throw domErr('InvalidStateError', what + 'At least one feedforward coefficient must be non-zero.');
  k.after.push((e, nid) => A.setIIR(e, nid, k.feedforward, k.feedback));
}, AudioNode, 2);
IIRFilterNode.prototype.getFrequencyResponse = function (f, mag, phase) {
  const k = this[KEY];
  frequencyResponse(f, mag, phase, 'IIRFilterNode', () => A.iirResponse(k.feedforward, k.feedback, k.ctx.sampleRate, f));
};
const DelayNode = defNode('DelayNode', K_DELAY, 1, 1, function (k, o, ctx) {
  k.maxDelayTime = +(o.maxDelayTime ?? 1);
  if (!(k.maxDelayTime > 0 && k.maxDelayTime < 180)) throw domErr('NotSupportedError', `${within}The max delay time provided (${k.maxDelayTime}) is outside the range (0, 180).`);
  k.delayTime = param(ctx, k.nid, 0, 0, o, 'delayTime', 0, k.maxDelayTime);
  k.plist.push(k.delayTime);
  k.after.push((e, nid) => A.setOption(e, nid, 0, k.maxDelayTime));
});
paramProps(DelayNode, ['delayTime']);
const DynamicsCompressorNode = defNode('DynamicsCompressorNode', K_COMPRESSOR, 1, 1, function (k, o, ctx) {
  [['threshold', -24, -100, 0], ['knee', 30, 0, 40], ['ratio', 12, 1, 20], ['attack', 0.003, 0, 1], ['release', 0.25, 0, 1]].forEach(([n, d, min, max], idx) => {
    k[n] = param(ctx, k.nid, idx, d, o, n, min, max, 'k-rate', 'DynamicsCompressor.' + n);
    k.plist.push(k[n]);
  });
});
paramProps(DynamicsCompressorNode, ['threshold', 'knee', 'ratio', 'attack', 'release']);
Object.defineProperty(DynamicsCompressorNode.prototype, 'reduction', { get() { const k = this[KEY], e = engineOf(k.ctx); return e ? A.reduction(e, k.nid) : 0; }, configurable: true, enumerable: true });
const StereoPannerNode = defNode('StereoPannerNode', K_PANNER, 1, 1, function (k, o, ctx) {
  k.pan = param(ctx, k.nid, 0, 0, o, 'pan', -1, 1); k.plist.push(k.pan);
});
paramProps(StereoPannerNode, ['pan']);
const PannerNode = defNode('PannerNode', K_PANNER3D, 1, 1, function (k, o, ctx) {
  for (const [n, d, idx] of [['positionX', 0, 0], ['positionY', 0, 1], ['positionZ', 0, 2], ['orientationX', 1, 3], ['orientationY', 0, 4], ['orientationZ', 0, 5]]) {
    k[n] = param(ctx, k.nid, idx, d, o, n);
    k.plist.push(k[n]);
  }
  k.panningModel = 'equalpower'; k.distanceModel = 'inverse';
  for (const [n, , d] of PANNER_NUMBERS) k[n] = d;
  k.after.push(() => { for (const n of ['panningModel', 'distanceModel', ...PANNER_NUMBERS.map(p => p[0])]) if (o[n] !== undefined) this[n] = o[n]; });
});
paramProps(PannerNode, ['positionX', 'positionY', 'positionZ', 'orientationX', 'orientationY', 'orientationZ']);
const DISTANCE_MODELS = { linear: 0, inverse: 1, exponential: 2 };
// Name, option index, default and the check a new value must pass.
const PANNER_NUMBERS = [
  ['refDistance', 1, 1, v => v < 0 && new RangeError(`${at("Failed to set the 'refDistance' property on 'PannerNode': ")}The refDistance provided (${v}) is less than the minimum bound (0).`)],
  ['maxDistance', 2, 10000, v => v <= 0 && new RangeError(`${at("Failed to set the 'maxDistance' property on 'PannerNode': ")}The maxDistance provided (${v}) is less than or equal to the minimum bound (0).`)],
  ['rolloffFactor', 3, 1, v => v < 0 && new RangeError(`${at("Failed to set the 'rolloffFactor' property on 'PannerNode': ")}The rolloffFactor provided (${v}) is less than the minimum bound (0).`)],
  ['coneInnerAngle', 4, 360], ['coneOuterAngle', 5, 360],
  ['coneOuterGain', 6, 0, v => (v < 0 || v > 1) && domErr('InvalidStateError', `${at("Failed to set the 'coneOuterGain' property on 'PannerNode': ")}The coneOuterGain provided (${v}) is outside the range [0, 1].`)],
];
for (const [n, option, , check] of PANNER_NUMBERS) Object.defineProperty(PannerNode.prototype, n, {
  get() { return this[KEY][n]; },
  set(v) {
    v = +v;
    const error = !isFinite(v) ? new TypeError(`Failed to set the '${n}' property on 'PannerNode': The provided double value is non-finite.`) : check && check(v);
    if (error) throw error;
    this[KEY][n] = v; nodeOption(this, option, v);
  },
  configurable: true, enumerable: true,
});
Object.defineProperty(PannerNode.prototype, 'distanceModel', {
  get() { return this[KEY].distanceModel; },
  set(v) { v = String(v); if (DISTANCE_MODELS[v] !== undefined) { this[KEY].distanceModel = v; nodeOption(this, 0, DISTANCE_MODELS[v]); } },
  configurable: true, enumerable: true,
});
// Without head-related impulse responses `HRTF` pans with equal power.
Object.defineProperty(PannerNode.prototype, 'panningModel', {
  get() { return this[KEY].panningModel; },
  set(v) { v = String(v); if (v === 'equalpower' || v === 'HRTF') this[KEY].panningModel = v; },
  configurable: true, enumerable: true,
});
defineProps(PannerNode.prototype, {
  setPosition(x, y, z) { const k = this[KEY]; k.positionX.value = x; k.positionY.value = y; k.positionZ.value = z; },
  setOrientation(x, y, z) { const k = this[KEY]; k.orientationX.value = x; k.orientationY.value = y; k.orientationZ.value = z; },
});
const ConvolverNode = defNode('ConvolverNode', K_CONVOLVER, 1, 1, function (k, o, ctx) {
  k.buffer = o.buffer ?? null; k.normalize = !o.disableNormalization;
  if (k.buffer) convolverBuffer(ctx, k.buffer);
  k.after.push((e, nid) => {
    if (!k.normalize) A.setOption(e, nid, 0, 0);
    if (k.buffer) uploadBuffer(ctx, nid, k.buffer);
  });
});
const convolverBuffer = (ctx, b) => {
  const what = at("Failed to set the 'buffer' property on 'ConvolverNode': ");
  if (b.sampleRate !== ctx.sampleRate) throw domErr('NotSupportedError', what + `The buffer sample rate of ${b.sampleRate} does not match the context rate of ${ctx.sampleRate} Hz.`);
  if (![1, 2, 4].includes(b.numberOfChannels)) throw domErr('NotSupportedError', what + `The buffer must have 1, 2, or 4 channels, not ${b.numberOfChannels}`);
};
Object.defineProperty(ConvolverNode.prototype, 'buffer', {
  get() { return this[KEY].buffer; },
  set(v) {
    if (v !== null && !(v instanceof AudioBuffer)) throw new TypeError("Failed to set the 'buffer' property on 'ConvolverNode': The provided value is not of type 'AudioBuffer'.");
    const k = this[KEY], e = engineOf(k.ctx);
    if (v) convolverBuffer(k.ctx, v);
    k.buffer = v;
    if (v) uploadBuffer(k.ctx, k.nid, v);
    else if (e) A.setBuffer(e, k.nid, null, 0);
  },
  configurable: true,
});
Object.defineProperty(ConvolverNode.prototype, 'normalize', {
  get() { return this[KEY].normalize; },
  set(v) { this[KEY].normalize = !!v; nodeOption(this, 0, v ? 1 : 0); },
  configurable: true,
});
const WaveShaperNode = defNode('WaveShaperNode', K_SHAPER, 1, 1, function (k, o) {
  k.curve = null;
  k.oversample = 'none';
  const oversample = choice(o, 'oversample', 'none', ['none', '2x', '4x'], 'OverSampleType');
  if (o.curve != null) this.curve = Float32Array.from(o.curve);
  k.after.push(() => {
    if (k.curve) this.curve = k.curve;
    this.oversample = oversample;
  });
});
Object.defineProperty(WaveShaperNode.prototype, 'curve', {
  get() { return this[KEY].curve; },
  set(v) {
    const k = this[KEY];
    if (v !== null && v !== undefined && !(v instanceof Float32Array)) throw new TypeError("Failed to set the 'curve' property on 'WaveShaperNode': Failed to convert value to 'Float32Array'.");
    if (v && v.length < 2) throw domErr('InvalidAccessError', `${at("Failed to set the 'curve' property on 'WaveShaperNode': ")}The curve length provided (${v.length}) is less than the minimum bound (2).`);
    k.curve = v ? Float32Array.from(v) : null;
    const e = engineOf(k.ctx);
    if (e) A.setCurve(e, k.nid, k.curve);
  },
  configurable: true,
});
Object.defineProperty(WaveShaperNode.prototype, 'oversample', {
  get() { return this[KEY].oversample; },
  set(v) { v = String(v); if (['none', '2x', '4x'].includes(v)) { this[KEY].oversample = v; nodeOption(this, 0, { none: 0, '2x': 1, '4x': 2 }[v]); } },
  configurable: true,
});
const portCount = (v, what) => {
  v = (v ?? 6) >>> 0;
  if (v < 1 || v > 32) throw domErr('IndexSizeError', `${within}The number of ${what} provided (${v}) is outside the range [1, 32].`);
  return v;
};
const ChannelSplitterNode = defNode('ChannelSplitterNode', K_SPLIT, 1, 6, function (k, o) {
  k.outs = k.channelCount = portCount(o.numberOfOutputs, 'outputs'); k.interp = 'discrete';
});
const ChannelMergerNode = defNode('ChannelMergerNode', K_MERGE, 6, 1, function (k, o) {
  k.ins = portCount(o.numberOfInputs, 'inputs'); k.channelCount = 1;
});
const MediaElementAudioSourceNode = defNode('MediaElementAudioSourceNode', K_MEDIA, 0, 1, function (k, o) {
  k.mediaElement = required(o, 'mediaElement');
  if (!(k.mediaElement instanceof I.ours.HTMLMediaElement)) throw member('mediaElement', "Failed to convert value to 'HTMLMediaElement'.");
  k.tapRetries = 0;
}, AudioNode, 2);
paramProps(MediaElementAudioSourceNode, ['mediaElement']);
// Sources play as long as their context does, not only while script holds
// them.
const liveSources = new WeakMap();
const checkStream = (what, s) => {
  I.loadChunk('mstream');
  if (!I.mstream.is(s)) return false;
  if (!s.getAudioTracks().length) throw domErr('InvalidStateError', what + 'MediaStream has no audio track');
  return true;
};
const MediaStreamAudioSourceNode = defNode('MediaStreamAudioSourceNode', K_STREAM_SRC, 0, 1, function (k, o, ctx) {
  if (!checkStream(within, required(o, 'mediaStream'))) throw member('mediaStream', "Failed to convert value to 'MediaStream'.");
  k.mediaStream = o.mediaStream;
  const track = o.mediaStream.getAudioTracks().reduce((a, b) => b.id < a.id ? b : a);
  k.after.push((e, id) => {
    A.setStreamSource(e, id, I.mstream.handle(track));
    let live = liveSources.get(ctx);
    if (!live) liveSources.set(ctx, (live = new Map()));
    for (const [n, t] of live) if (t.readyState === 'ended') live.delete(n);
    live.set(this, track);
  });
}, AudioNode, 2);
paramProps(MediaStreamAudioSourceNode, ['mediaStream']);
const MediaStreamAudioDestinationNode = defNode('MediaStreamAudioDestinationNode', K_STREAM_DST, 1, 0, function (k) {
  I.loadChunk('mstream');
  k.mode = 'explicit';
  const settings = { channelCount: 2, deviceId: 'WebAudio-' + G.crypto.randomUUID(), latency: 0.01, sampleRate: 48000, sampleSize: 16 };
  const caps = { autoGainControl: [false], deviceId: settings.deviceId, echoCancellation: [false], noiseSuppression: [false], sampleSize: { max: 16, min: 16 }, voiceIsolation: [false] };
  const make = h => { k.stream = I.mstream.newStream([I.mstream.wrapTrack(h, { kind: 'audio', label: 'MediaStreamAudioDestinationNode', settings, caps, node: this })]); };
  if (engineOf(k.ctx)) k.after.push((e, id) => make(A.streamDestination(e, id)));
  else make(0);
});
paramProps(MediaStreamAudioDestinationNode, ['stream']);
// ScriptProcessorNode: the render graph hands every full input block to
// `A.events()` (delivered by `I.audioDeliver` on the event loop) and plays
// the output block the `audioprocess` handlers filled, one buffer later.
// A processor with an `audioprocess` listener lives as long as its context.
const scriptNodes = new Map();
const scriptEntry = node => ({ node, weak: new WeakRef(node) });
const listens = node => getHandler(node, 'audioprocess') || ((node[I.LS] && node[I.LS].get('audioprocess')) || []).some(l => l.cb && !l.removed);
const ScriptProcessorNode = defNode('ScriptProcessorNode', K_SCRIPT, 1, 1, function (k, o) {
  k.bufferSize = o.bufferSize; k.inCh = o.inCh; k.outCh = o.outCh;
  k.channelCount = Math.max(1, k.inCh);
  k.after.push((e, nid) => { if (A.createScript(e, nid, k.bufferSize, k.inCh, k.outCh)) scriptNodes.set(e + ':' + nid, scriptEntry(this)); });
});
paramProps(ScriptProcessorNode, ['bufferSize']);
handlers(ScriptProcessorNode, 'audioprocess');
const OfflineAudioCompletionEvent = I.evClass(Event, 'OfflineAudioCompletionEvent', { renderedBuffer: null });
const AudioProcessingEvent = I.evClass(Event, 'AudioProcessingEvent', { playbackTime: 0, inputBuffer: null, outputBuffer: null });
const runScript = r => {
  const key = r[1] + ':' + r[2], entry = scriptNodes.get(key), node = entry && entry.weak.deref();
  if (!node) { scriptNodes.delete(key); return; }
  entry.node = listens(node) ? node : null;
  const k = node[KEY], rate = k.ctx.sampleRate, length = k.bufferSize;
  const inputBuffer = new AudioBuffer({ length, numberOfChannels: Math.max(1, k.inCh), sampleRate: rate });
  for (let c = 0; c < k.inCh; c++) inputBuffer.getChannelData(c).set(new Float32Array(r[5 + c]));
  const outputBuffer = new AudioBuffer({ length, numberOfChannels: Math.max(1, k.outCh), sampleRate: rate });
  const ev = new AudioProcessingEvent('audioprocess', { [KEY]: 1, playbackTime: r[4], inputBuffer, outputBuffer });
  I.evs(ev).trusted = true;
  try { dispatch(node, ev); } finally {
    const out = [];
    for (let c = 0; c < outputBuffer.numberOfChannels; c++) out.push(outputBuffer.getChannelData(c));
    A.scriptReply(r[1], r[2], r[3], out);
  }
};
// AudioWorklet: modules run in the context's worklet thread; registered
// processor names and parameter descriptors come back with each module.
// Nodes stay here until their processor is over.
const workletNodes = new Map();
const moduleJobs = new Map();
const moduleDone = r => {
  const job = moduleJobs.get(r[1] + ':' + r[2]);
  if (!job) return;
  moduleJobs.delete(r[1] + ':' + r[2]);
  if (!r[3]) { job.reject(domErr('AbortError', "Unable to load a worklet's module.")); return; }
  for (const p of JSON.parse(r[4])) job.ctx[KEY].processors.set(p.name, p.params);
  job.resolve();
};
const processorError = r => {
  const node = workletNodes.get(r[1] + ':' + r[2]);
  if (!node) return;
  workletNodes.delete(r[1] + ':' + r[2]);
  const ev = new I.ours.ErrorEvent('processorerror', { message: r[3] });
  I.evs(ev).trusted = true;
  dispatch(node, ev);
};
I.audioDeliver = () => {
  for (const r of A.events()) {
    if (r[0] === 'p') runScript(r);
    else if (r[0] === 'm') moduleDone(r);
    else if (r[0] === 'e') processorError(r);
    else if (r[0] === 'x') workletNodes.delete(r[1] + ':' + r[2]);
  }
};
class Worklet {
  constructor() { illegal(); }
  addModule(url) {
    const ctx = this[KEY], k = ctx[KEY];
    if (!LIVE || !k.engine) return Promise.resolve();
    return new Promise((resolve, reject) => {
      const job = A.workletAddModule(k.engine, String(url));
      if (!job) { reject(domErr('SyntaxError', `Failed to execute 'addModule' on 'Worklet': The URL '${url}' is invalid.`)); return; }
      moduleJobs.set(k.engine + ':' + job, { ctx, resolve, reject });
    });
  }
}
class AudioWorklet extends Worklet {}
class AudioParamMap {
  constructor() { illegal(); }
  get size() { return this[KEY].size; }
  get(name) { return this[KEY].get(name); }
  has(name) { return this[KEY].has(name); }
  keys() { return this[KEY].keys(); }
  values() { return this[KEY].values(); }
  entries() { return this[KEY].entries(); }
  forEach(cb, thisArg) { this[KEY].forEach((v, name) => cb.call(thisArg, v, name, this)); }
  [Symbol.iterator]() { return this[KEY].entries(); }
}
const workletErr = msg => `Failed to construct 'AudioWorkletNode': ${msg}`;
class AudioWorkletNode extends AudioNode {
  constructor(ctx, name, options) {
    if (arguments.length < 2) throw new TypeError(workletErr(`2 arguments required, but only ${arguments.length} present.`));
    if (!(ctx instanceof BaseAudioContext)) throw new TypeError(workletErr("parameter 1 is not of type 'BaseAudioContext'."));
    name = String(name);
    const o = options || {};
    const ins = o.numberOfInputs === undefined ? 1 : o.numberOfInputs >>> 0;
    const outs = o.numberOfOutputs === undefined ? 1 : o.numberOfOutputs >>> 0;
    if (!ins && !outs) throw domErr('NotSupportedError', workletErr('AudioWorkletNode cannot be created: Number of inputs and outputs cannot be both zero.'));
    const counts = o.outputChannelCount === undefined ? [] : Array.from(o.outputChannelCount, c => c >>> 0);
    if (o.outputChannelCount !== undefined && counts.length !== outs) throw domErr('IndexSizeError', workletErr('AudioWorkletNode cannot be created: Length of specified \'outputChannelCount\' (' + counts.length + ') does not match the given number of outputs (' + outs + ').'));
    for (const c of counts) if (c < 1 || c > 32) throw domErr('NotSupportedError', workletErr(`AudioWorkletNode cannot be created: The channel count provided (${c}) is outside the range [1, 32].`));
    const ck = ctx[KEY];
    const live = LIVE && ck.engine;
    const descs = ck.processors.get(name);
    if (live && !descs) throw domErr('InvalidStateError', workletErr(`AudioWorkletNode cannot be created: The node name '${name}' is not defined in AudioWorkletGlobalScope.`));
    super(NODE, ctx, ins, outs);
    const k = this[KEY];
    const channel = new I.ours.MessageChannel();
    k.port = channel.port1;
    const params = new Map();
    const data = o.parameterData || {};
    (descs || []).forEach((d, idx) => {
      params.set(d.name, param(ctx, k.nid, idx, d.defaultValue, data, d.name, d.minValue, d.maxValue, d.automationRate));
    });
    k.parameters = Object.create(AudioParamMap.prototype);
    k.parameters[KEY] = params;
    for (const p of params.values()) p[KEY].ref = k.ref;
    k.after = null;
    if (!live) { channelOptions(this, o); return; }
    const e = ck.engine;
    const wire = I.serialize({ numberOfInputs: ins, numberOfOutputs: outs, outputChannelCount: o.outputChannelCount === undefined ? undefined : counts, parameterData: o.parameterData, processorOptions: o.processorOptions });
    // (The native below moves the port to the worklet.)
    channel.port2[KEY].neutered = true;
    const port = channel.port2[KEY].id;
    const pv = [];
    for (const d of descs) pv.push(d.defaultValue, d.minValue, d.maxValue, d.automationRate === 'k-rate' ? 1 : 0);
    A.createNode(e, k.nid, K_WORKLET, 1);
    if (A.workletNode(e, name, [k.nid, ins, outs, ...counts], pv, wire, port)) workletNodes.set(e + ':' + k.nid, this);
    for (const p of params.values()) A.paramInit(e, k.nid, p[KEY].idx, p[KEY].value);
    channelOptions(this, o);
  }
}
paramProps(AudioWorkletNode, ['port', 'parameters']);
handlers(AudioWorkletNode, 'processorerror');
class AudioDestinationNode extends AudioNode {
  constructor() { illegal(); }
  get maxChannelCount() { const k = this[KEY]; return k.ctx[KEY].offline ? k.channelCount : A.deviceChannels(); }
}
// Node id of the listener's parameters in the graph (`graph::LISTENER`).
const LISTENER = 0x7fffff;
class AudioListener {
  constructor() { illegal(); }
  setPosition(x, y, z) { const k = this[KEY]; k.positionX.value = x; k.positionY.value = y; k.positionZ.value = z; }
  setOrientation(x, y, z, ux, uy, uz) { const k = this[KEY]; k.forwardX.value = x; k.forwardY.value = y; k.forwardZ.value = z; k.upX.value = ux; k.upY.value = uy; k.upZ.value = uz; }
}
// (By their index in the engine.)
const LISTENER_PARAMS = [['positionX', 0], ['positionY', 0], ['positionZ', 0], ['forwardX', 0], ['forwardY', 0], ['forwardZ', -1], ['upX', 0], ['upY', 1], ['upZ', 0]];
paramProps(AudioListener, LISTENER_PARAMS.map(p => p[0]));
class PeriodicWave {
  constructor(ctx, opts) {
    const what = at("Failed to construct 'PeriodicWave': ");
    if (!(ctx instanceof BaseAudioContext)) throw new TypeError(what + "parameter 1 is not of type 'BaseAudioContext'.");
    const o = opts || {};
    const real = o.real && Float32Array.from(o.real), imag = o.imag && Float32Array.from(o.imag);
    if (real && imag && real.length !== imag.length) throw domErr('IndexSizeError', what + `length of real array (${real.length}) and length of imaginary array (${imag.length}) must match.`);
    const n = (real || imag || [0, 0]).length;
    if (n < 2) throw domErr('IndexSizeError', what + `The length of the real array provided (${n}) is less than the minimum bound (2).`);
    this[KEY] = { real: real || new Float32Array(n), imag: imag || (real ? new Float32Array(n) : new Float32Array([0, 1])), normalize: !o.disableNormalization };
  }
}
// ---------------------------------------------------------------------------
// AudioBuffer
// ---------------------------------------------------------------------------
class AudioBuffer {
  constructor(opts) {
    const what = at("Failed to construct 'AudioBuffer': ");
    const [length, channels, rate] = during(what, () => {
      const o = options(opts, 'AudioBufferOptions');
      const rate = +required(o, 'sampleRate');
      if (!isFinite(rate)) throw member('sampleRate', 'The provided float value is non-finite.');
      return [required(o, 'length') >>> 0, (o.numberOfChannels ?? 1) >>> 0, Math.fround(rate)];
    });
    if (channels < 1 || channels > 32) throw domErr('NotSupportedError', `${what}The number of channels provided (${channels}) is outside the range [1, 32].`);
    if (!length) throw domErr('NotSupportedError', what + 'The number of frames provided (0) is less than or equal to the minimum bound (0).');
    if (!(rate >= 3000 && rate <= 768000)) throw domErr('NotSupportedError', `${what}The sample rate provided (${rate}) is outside the range [3000, 768000].`);
    this[KEY] = { length, rate, data: new Array(channels).fill(null) };
  }
  get sampleRate() { return this[KEY].rate; }
  get length() { return this[KEY].length; }
  get duration() { return this[KEY].length / this[KEY].rate; }
  get numberOfChannels() { return this[KEY].data.length; }
  getChannelData(c) {
    const k = this[KEY];
    c = c >>> 0;
    if (!(c >= 0 && c < k.data.length)) throw domErr('IndexSizeError', `Failed to execute 'getChannelData' on 'AudioBuffer': channel index (${c}) exceeds number of channels (${k.data.length})`);
    return k.data[c] || (k.data[c] = new Float32Array(k.length));
  }
  copyFromChannel(dest, c, start = 0) {
    const from = copied(this, 'copyFromChannel', arguments, start = start >>> 0);
    dest.set(from.subarray(start, start + dest.length));
  }
  copyToChannel(src, c, start = 0) {
    const to = copied(this, 'copyToChannel', arguments, start = start >>> 0);
    if (start < to.length) to.set(src.subarray(0, to.length - start), start);
  }
}
// The channel `copy…Channel` works on, its arguments checked.
const copied = (buffer, method, args) => {
  const what = `Failed to execute '${method}' on 'AudioBuffer': `, n = buffer.numberOfChannels;
  need(2, args, what);
  if (!(args[0] instanceof Float32Array)) throw new TypeError(what + "parameter 1 is not of type 'Float32Array'.");
  if (args[1] >>> 0 >= n) throw domErr('IndexSizeError', `${what}The channelNumber provided (${args[1] >>> 0}) is outside the range [0, ${n - 1}].`);
  return buffer.getChannelData(args[1]);
};
const uploadBuffer = (ctx, node, buffer) => {
  const e = engineOf(ctx);
  if (!e || !buffer) return;
  const k = buffer[KEY];
  const channels = new Array(k.data.length);
  for (let c = 0; c < channels.length; c++) channels[c] = buffer.getChannelData(c);
  A.setBuffer(e, node, channels, k.rate);
};
// WAV headers give the real length when no engine decodes (tests, non-Windows).
function decodedBuffer(bytes, rate) {
  const shape = A.wavShape ? A.wavShape(bytes, rate) : null;
  if (shape) return new AudioBuffer({ length: Math.max(1, shape[0]), numberOfChannels: Math.min(shape[1], 32), sampleRate: rate });
  return new AudioBuffer({ length: rate, numberOfChannels: 2, sampleRate: rate });
}
const bufferFromNative = (arr, base = 0) => {
  // Native success payload: [status, sampleRate, ch0 ArrayBuffer, ...]
  const channels = arr.length - base - 1;
  if (channels < 1) throw domErr('EncodingError', 'Unable to decode audio data');
  const b = new AudioBuffer({ length: arr[base + 1].byteLength / 4, numberOfChannels: channels, sampleRate: arr[base] });
  for (let c = 0; c < channels; c++) b.getChannelData(c).set(new Float32Array(arr[base + 1 + c]));
  return b;
};
// ---------------------------------------------------------------------------
// Contexts
// ---------------------------------------------------------------------------
const ACTIVATE_POLL = 500;
// One timer per realm resumes every context that was created (or resumed)
// before the document had sticky activation, like browsers' autoplay policy.
const pendingActivation = new Set();
let activationTimer = 0;
const resumePending = () => {
  activationTimer = 0;
  const activated = A.activated();
  for (const ctx of pendingActivation) {
    const state = stateOf(ctx);
    if (state === 'closed' || state === 'running') { pendingActivation.delete(ctx); continue; }
    if (activated) { pendingActivation.delete(ctx); setState(ctx, 'running'); }
  }
  if (pendingActivation.size && !activationTimer) activationTimer = setTimeout(resumePending, ACTIVATE_POLL);
};
const watchActivation = ctx => {
  if (!LIVE) return;
  pendingActivation.add(ctx);
  if (!activationTimer) activationTimer = setTimeout(resumePending, ACTIVATE_POLL);
};
class BaseAudioContext extends EventTarget {
  constructor(token, opts) {
    if (token !== NODE) illegal();
    super();
    const k = this[KEY] = {
      rate: opts.rate,
      offline: !!opts.offline,
      state: opts.offline ? 'suspended' : 'running',
      engine: 0,
      nextNode: 1,
      // Started sources that have not ended, by node id.
      sources: new Map(),
      nextEnd: Infinity,
      endTimer: 0,
      processors: new Map(),
      activationTimer: 0,
      baseTime: 0,
      since: N.now(),
    };
    if (LIVE) {
      k.engine = A.create(!!opts.offline, opts.rate || 0, opts.length || 0, opts.channels || 2, !!opts.running);
      if (k.engine) k.rate = A.rate(k.engine);
    }
    if (k.engine) k.state = A.state(k.engine) === 1 ? 'running' : 'suspended';
    else k.state = opts.offline ? 'suspended' : 'running';
    const dest = Object.create(AudioDestinationNode.prototype);
    dest[KEY] = { ctx: this, ins: 1, outs: 0, nid: 0, kind: -1, channelCount: opts.offline ? opts.channels : 2, mode: 'explicit', interp: 'speakers', wires: [] };
    k.destination = dest;
    const l = Object.create(AudioListener.prototype);
    const params = {};
    LISTENER_PARAMS.forEach(([n, d], idx) => { params[n] = param(this, LISTENER, idx, d, params, n); });
    Object.defineProperty(l, KEY, { value: params, configurable: true });
    k.listener = l;
    const w = Object.create(AudioWorklet.prototype);
    w[KEY] = this;
    k.audioWorklet = w;
  }
  get sampleRate() { return this[KEY].engine ? A.rate(this[KEY].engine) : this[KEY].rate; }
  get currentTime() {
    const k = this[KEY];
    if (k.engine) return A.time(k.engine);
    return k.state === 'running' ? k.baseTime + (N.now() - k.since) / 1000 : k.baseTime;
  }
  get destination() { return this[KEY].destination; }
  get listener() { return this[KEY].listener; }
  get renderQuantumSize() { return 128; }
  get state() { return stateOf(this); }
  get audioWorklet() { return this[KEY].audioWorklet; }
  decodeAudioData(data, ok, fail) {
    if (!arguments.length) return Promise.reject(new TypeError("Failed to execute 'decodeAudioData' on 'BaseAudioContext': 1 argument required, but only 0 present."));
    return new Promise((resolve, reject) => {
      const done = b => { if (typeof ok === 'function') ok(b); resolve(b); };
      const error = e => { if (typeof fail === 'function') fail(e); reject(e); };
      if (!(data instanceof ArrayBuffer)) {
        const e = new TypeError("Failed to execute 'decodeAudioData' on 'BaseAudioContext': parameter 1 is not of type 'ArrayBuffer'.");
        setTimeout(() => error(e), 0);
        return;
      }
      if (data.detached) { setTimeout(() => error(domErr('DataCloneError', 'Cannot decode detached ArrayBuffer')), 0); return; }
      if (data.byteLength === 0) {
        setTimeout(() => error(domErr('EncodingError', 'Unable to decode audio data')), 0);
        return;
      }
      const rate = this.sampleRate;
      // (The context takes the buffer.)
      const bytes = new Uint8Array(data.transfer());
      if (!LIVE) {
        setTimeout(() => { try { done(decodedBuffer(bytes, rate)); } catch (e) { error(e); } }, 0);
        return;
      }
      const job = A.decodeStart(bytes, rate);
      if (!job) { setTimeout(() => error(domErr('EncodingError', 'Unable to decode audio data')), 0); return; }
      const poll = () => {
        const r = A.decodePoll(job);
        if (r[0] === 0) { setTimeout(poll, 5); return; }
        if (r[0] === 2) { error(domErr('EncodingError', 'Unable to decode audio data')); return; }
        try { done(bufferFromNative(r, 1)); } catch (e) { error(e); }
      };
      setTimeout(poll, 0);
    });
  }
  createBuffer(channels, length, rate) {
    return make('createBuffer', () => {
      return new AudioBuffer({ numberOfChannels: channels >>> 0, length: length >>> 0, sampleRate: number(rate, within, 'float') });
    });
  }
  createPeriodicWave(real, imag, opts) { return make('createPeriodicWave', () => { return new PeriodicWave(this, { real, imag, ...(opts || {}) }); }); }
  createGain() { return new GainNode(this); }
  createOscillator() { return new OscillatorNode(this); }
  createBufferSource() { return new AudioBufferSourceNode(this); }
  createConstantSource() { return new ConstantSourceNode(this); }
  createAnalyser() { return new AnalyserNode(this); }
  createBiquadFilter() { return new BiquadFilterNode(this); }
  createIIRFilter(ff, fb) { return make('createIIRFilter', () => { return new IIRFilterNode(this, { feedforward: ff, feedback: fb }); }); }
  createDelay(max = 1) { return make('createDelay', () => new DelayNode(this, { maxDelayTime: number(max, within) })); }
  createDynamicsCompressor() { return new DynamicsCompressorNode(this); }
  createStereoPanner() { return new StereoPannerNode(this); }
  createPanner() { return new PannerNode(this); }
  createConvolver() { return new ConvolverNode(this); }
  createWaveShaper() { return new WaveShaperNode(this); }
  createChannelSplitter(n = 6) { return make('createChannelSplitter', () => new ChannelSplitterNode(this, { numberOfOutputs: n >>> 0 })); }
  createChannelMerger(n = 6) { return make('createChannelMerger', () => new ChannelMergerNode(this, { numberOfInputs: n >>> 0 })); }
  createScriptProcessor(size = 0, inCh = 2, outCh = 2) {
    size = size >>> 0; inCh = inCh >>> 0; outCh = outCh >>> 0;
    const what = "Failed to execute 'createScriptProcessor' on 'BaseAudioContext': ";
    if (size && (size < 256 || size > 16384 || (size & (size - 1)))) throw domErr('IndexSizeError', what + `buffer size (${size}) must be 0 or a power of two between 256 and 16384.`);
    if (inCh > 32) throw domErr('IndexSizeError', what + `number of input channels (${inCh}) exceeds maximum (32).`);
    if (outCh > 32) throw domErr('IndexSizeError', what + `number of output channels (${outCh}) exceeds maximum (32).`);
    if (!inCh && !outCh) throw domErr('IndexSizeError', what + 'number of input channels and output channels cannot both be zero.');
    // 0: Chrome's choice for a 10 ms device period (4 × 480 frames, rounded
    // up to a power of two).
    return new ScriptProcessorNode(this, { bufferSize: size || 2048, inCh, outCh });
  }
}
handlers(BaseAudioContext, 'statechange');
const setState = (ctx, state) => {
  const k = ctx[KEY];
  const before = stateOf(ctx);
  if (before === state) return;
  if (k.engine) A.setState(k.engine, state === 'running' ? 1 : state === 'closed' ? 2 : 0);
  if (!k.engine || k.offline) {
    if (before === 'running') k.baseTime = ctx.currentTime;
    k.since = N.now();
    k.state = state;
  }
  if (state === 'closed') {
    // Nothing plays or listens any more.
    k.sources.clear();
    for (const nodes of [scriptNodes, workletNodes]) for (const key of [...nodes.keys()]) if (key.startsWith(k.engine + ':')) nodes.delete(key);
  }
  watchEnds(ctx);
  if (state !== 'suspended' && k.resumes) {
    for (const [done, no] of k.resumes) if (state === 'running') done(); else no(domErr('InvalidStateError', 'AudioContext is going away'));
    k.resumes = null;
  }
  // (Promises come first.)
  setTimeout(() => dispatch(ctx, new Event('statechange')), 0);
};
const checkClosed = (ctx, what) => {
  if (stateOf(ctx) === 'closed') throw domErr('InvalidStateError', `Cannot ${what} a closed AudioContext.`);
};
class AudioSinkInfo {
  constructor() { illegal(); }
  get type() { return this[KEY]; }
}
// A device id or an `AudioSinkInfo`.
const sinkOption = (v, what) => {
  if (v === null || typeof v !== 'object') return String(v);
  if (String(v.type) !== 'none') throw new TypeError(what + (v.type === undefined ? "Failed to read the 'type' property from 'AudioSinkOptions': Required member is undefined." : `Failed to read the 'type' property from 'AudioSinkOptions': The provided value '${v.type}' is not a valid enum value of type AudioSinkType.`));
  const info = Object.create(AudioSinkInfo.prototype);
  Object.defineProperty(info, KEY, { value: 'none' });
  return info;
};
const setSink = (ctx, sink) => {
  const k = ctx[KEY];
  k.sink = sink;
  if (k.engine) A.setSink(k.engine, typeof sink === 'string' ? sink : null);
};
// Whether the context may play to device `id`.
const findSink = async id => {
  I.loadChunk('perm');
  const [allowed, known] = I.speakers();
  if (!allowed) throw domErr('NotAllowedError', 'Permissions-Policy disallows speaker selection.');
  if (!known || !await I.findSpeaker(id)) throw domErr('NotFoundError', `AudioContext.setSinkId(): failed: the device ${id} is not found.`);
};
class AudioContext extends BaseAudioContext {
  constructor(opts) {
    const [requested, sink] = during("Failed to construct 'AudioContext': ", () => {
      const o = options(opts, 'AudioContextOptions');
      if (o.latencyHint !== undefined && typeof o.latencyHint !== 'number') choice(o, 'latencyHint', '', ['balanced', 'interactive', 'playback'], 'AudioContextLatencyCategory');
      const rate = o.sampleRate === undefined ? 0 : +o.sampleRate;
      if (!isFinite(rate)) throw member('sampleRate', 'The provided float value is non-finite.');
      let sink = '';
      if (o.sinkId !== undefined) sink = sinkOption(o.sinkId, `${within}Failed to read the 'sinkId' property from 'AudioContextOptions': `);
      return [rate, sink];
    });
    const o = opts || {};
    if (o.sampleRate !== undefined && !(requested >= 3000 && requested <= 768000)) throw domErr('NotSupportedError', `Failed to construct 'AudioContext': The hardware sample rate provided (${o.sampleRate}) is outside the range [3000, 768000].`);
    const active = LIVE ? A.activated() : true;
    super(NODE, { rate: requested || RATE, offline: false, running: active });
    this[KEY].sink = '';
    if (typeof sink !== 'string') setSink(this, sink);
    else if (sink !== '') findSink(sink).then(() => setSink(this, sink), () => dispatch(this, new Event('error')));
    if (stateOf(this) === 'suspended') watchActivation(this);
    // (It starts, although it says already that it runs.)
    else setTimeout(() => { if (stateOf(this) === 'running') dispatch(this, new Event('statechange')); }, 0);
  }
  get baseLatency() { return LIVE ? A.baseLatency() : 0.01; }
  get outputLatency() { const k = this[KEY]; return k.engine ? A.outputLatency(k.engine) : 0; }
  get sinkId() { return this[KEY].sink; }
  getOutputTimestamp() { return { contextTime: this.currentTime, performanceTime: N.now() }; }
  resume() {
    try { checkClosed(this, 'resume'); } catch (e) { return Promise.reject(e); }
    const k = this[KEY];
    // Until the user does something with the page the promise waits.
    if (LIVE && k.engine && !A.activated()) { watchActivation(this); return new Promise((done, no) => { (k.resumes ||= []).push([done, no]); }); }
    setState(this, 'running');
    return Promise.resolve();
  }
  suspend() {
    try { checkClosed(this, 'suspend'); } catch (e) { return Promise.reject(e); }
    setState(this, 'suspended');
    return Promise.resolve();
  }
  close() {
    try { checkClosed(this, 'close'); } catch (e) { return Promise.reject(e); }
    setState(this, 'closed');
    return Promise.resolve();
  }
  async setSinkId(id) {
    const k = this[KEY];
    id = sinkOption(id, "Failed to execute 'setSinkId' on 'AudioContext': ");
    if (stateOf(this) === 'closed') throw domErr('InvalidStateError', 'Cannot proceed setSinkId on a closed AudioContext.');
    if (id === k.sink || typeof id !== 'string' && typeof k.sink !== 'string') return undefined;
    if (typeof id === 'string' && id) await findSink(id);
    // (`sinkId` is the new one when the promise resolves; the event is after.)
    return new Promise(resolve => setTimeout(() => {
      setSink(this, id); resolve();
      setTimeout(() => dispatch(this, new Event('sinkchange')), 0);
    }, 0));
  }
  createMediaElementSource(el) {
    if (!(el instanceof I.ours.HTMLMediaElement)) throw new TypeError("Failed to execute 'createMediaElementSource' on 'AudioContext': parameter 1 is not of type 'HTMLMediaElement'.");
    if (el[NODE]) throw domErr('InvalidStateError', "Failed to execute 'createMediaElementSource' on 'AudioContext': HTMLMediaElement already connected previously to a different MediaElementSourceNode.");
    const node = new MediaElementAudioSourceNode(this, { mediaElement: el });
    // The element keeps its node.
    if (el) Object.defineProperty(el, NODE, { value: node });
    attachMediaElement(node, el);
    return node;
  }
  createMediaStreamSource(s) {
    const what = "Failed to execute 'createMediaStreamSource' on 'AudioContext': ";
    if (!arguments.length) throw new TypeError(what + '1 argument required, but only 0 present.');
    if (!checkStream(what, s)) throw new TypeError(what + "parameter 1 is not of type 'MediaStream'.");
    return new MediaStreamAudioSourceNode(this, { mediaStream: s });
  }
  createMediaStreamDestination() { return new MediaStreamAudioDestinationNode(this); }
}
handlers(AudioContext, 'error', 'sinkchange');
const attachMediaElement = (node, el) => {
  const k = node[KEY], e = engineOf(k.ctx);
  if (!e) return;
  I.loadChunk('media');
  const pid = I.mediaPlayer ? I.mediaPlayer(el) : 0;
  if (pid && A.setElementSource(e, k.nid, pid)) { k.mediaPlayer = pid; return; }
  if ((k.tapRetries = (k.tapRetries || 0) + 1) <= 50) setTimeout(() => attachMediaElement(node, el), 100);
};
class OfflineAudioContext extends BaseAudioContext {
  constructor(a, b, c) {
    const what = "Failed to construct 'OfflineAudioContext': ", n = arguments.length;
    if (n === 2) throw new TypeError(what + 'Overload resolution failed.');
    const [channels, length, rate] = during(what, () => {
      if (n > 2) return [a >>> 0, b >>> 0, number(c, what, 'float')];
      const o = options(a, 'OfflineAudioContextOptions'), length = required(o, 'length') >>> 0, rate = +required(o, 'sampleRate');
      if (!isFinite(rate)) throw member('sampleRate', 'The provided float value is non-finite.');
      return [(o.numberOfChannels ?? 1) >>> 0, length, rate];
    });
    const no = message => domErr('NotSupportedError', what + message);
    if (channels < 1 || channels > 32) throw no(`The number of channels provided (${channels}) is outside the range [1, 32].`);
    if (length < 1) throw no(`The number of frames provided (${length}) is less than the minimum bound (1).`);
    if (rate < 3000 || rate > 768000) throw no(`The sampleRate provided (${rate}) is outside the range [3000, 768000].`);
    super(NODE, { rate, offline: true, length, channels });
    const k = this[KEY];
    k.length = length;
    k.channels = channels;
    k.started = false;
    // Suspends the render has not reached: frame → resolve.
    k.suspends = new Map();
    // Continues a suspended render.
    k.go = null;
  }
  get length() { return this[KEY].length; }
  startRendering() {
    const k = this[KEY], what = "Failed to execute 'startRendering' on 'OfflineAudioContext': ";
    const state = stateOf(this);
    const problem = state === 'closed' ? 'cannot call startRendering on an OfflineAudioContext in a stopped state.'
      : state !== 'suspended' ? `cannot startRendering when an OfflineAudioContext is ${state}`
      : k.started ? 'cannot call startRendering more than once' : '';
    if (problem) return Promise.reject(domErr('InvalidStateError', what + problem));
    k.started = true;
    setState(this, 'running');
    return new Promise((resolve, reject) => {
      const finish = buffer => {
        setState(this, 'closed');
        const ev = new OfflineAudioCompletionEvent('complete', { renderedBuffer: buffer });
        dispatch(this, ev);
        resolve(buffer);
      };
      const pause = (frame, go) => {
        setState(this, 'suspended');
        k.go = go;
        const reached = k.suspends.get(frame);
        k.suspends.delete(frame);
        if (reached) reached();
      };
      if (LIVE && k.engine) {
        const job = A.offlineStart(k.engine);
        if (!job) { reject(domErr('InvalidStateError', what + 'cannot render this context')); return; }
        const poll = () => {
          const r = A.offlinePoll(job);
          deliverEnded(this);
          if (r[0] === 0) {
            const frame = A.offlineSuspended(k.engine);
            if (frame >= 0) pause(frame, () => { A.offlineResume(k.engine); setTimeout(poll, 0); });
            else setTimeout(poll, 0);
            return;
          }
          if (r[0] === 2) { reject(domErr('InvalidStateError', what + 'the render failed')); return; }
          try { finish(bufferFromNative(r, 1)); } catch (e) { reject(e); }
        };
        setTimeout(poll, 0);
        return;
      }
      const next = () => {
        const frame = Math.min(...k.suspends.keys());
        if (frame < k.length) pause(frame, () => setTimeout(next, 0));
        else finish(new AudioBuffer({ length: k.length, numberOfChannels: k.channels, sampleRate: k.rate }));
      };
      setTimeout(next, 0);
    });
  }
  resume() {
    const k = this[KEY], what = "Failed to execute 'resume' on 'OfflineAudioContext': ";
    const state = stateOf(this);
    if (state === 'closed') return Promise.reject(domErr('InvalidStateError', what + 'cannot resume a closed offline context'));
    if (!k.started) return Promise.reject(domErr('InvalidStateError', what + 'cannot resume an offline context that has not started'));
    const go = k.go;
    if (go) { k.go = null; setState(this, 'running'); go(); }
    return Promise.resolve();
  }
  // Renders up to the next quantum boundary at `when`, then waits for
  // `resume()`; the page may change the graph meanwhile.
  suspend(when) {
    const k = this[KEY], what = "Failed to execute 'suspend' on 'OfflineAudioContext': ";
    const no = msg => Promise.reject(domErr('InvalidStateError', what + msg));
    if (!arguments.length) return Promise.reject(new TypeError(what + '1 argument required, but only 0 present.'));
    when = +when;
    if (!isFinite(when)) return Promise.reject(new TypeError(what + 'The provided double value is non-finite.'));
    if (stateOf(this) === 'closed') return no('the rendering is already finished');
    if (when < 0) return no(`negative suspend time (${when}) is not allowed`);
    const total = k.length / this.sampleRate;
    if (total <= when) return no(`cannot schedule a suspend at ${when} seconds because it is greater than or equal to the total render duration of ${k.length} frames (${total} seconds)`);
    const frame = Math.ceil(Math.floor(when * this.sampleRate) / 128) * 128;
    if (k.suspends.has(frame)) return no(`cannot schedule more than one suspend at frame ${frame} (${when} seconds)`);
    if (LIVE && k.engine && !A.offlineSuspend(k.engine, frame)) return no(`suspend(${when}) failed to suspend at frame ${frame} because it is earlier than the current frame of ${Math.round(this.currentTime * this.sampleRate)} (${this.currentTime} seconds)`);
    return new Promise(resolve => k.suspends.set(frame, resolve));
  }
}
handlers(OfflineAudioContext, 'complete');
for (const [C, tag] of [[AudioParam, 'AudioParam'], [AudioNode, 'AudioNode'], [AudioScheduledSourceNode, 'AudioScheduledSourceNode'], [AudioDestinationNode, 'AudioDestinationNode'], [AudioListener, 'AudioListener'], [PeriodicWave, 'PeriodicWave'], [AudioBuffer, 'AudioBuffer'], [BaseAudioContext, 'BaseAudioContext'], [AudioContext, 'AudioContext'], [AudioSinkInfo, 'AudioSinkInfo'], [OfflineAudioContext, 'OfflineAudioContext'], [Worklet, 'Worklet'], [AudioWorklet, 'AudioWorklet'], [AudioParamMap, 'AudioParamMap'], [AudioWorkletNode, 'AudioWorkletNode']]) {
  Object.defineProperty(C.prototype, Symbol.toStringTag, { value: tag, configurable: true });
}
({ AudioParam, AudioNode, AudioScheduledSourceNode, AudioDestinationNode, AudioListener, PeriodicWave, AudioBuffer, BaseAudioContext, AudioContext, AudioSinkInfo, OfflineAudioContext,
  GainNode, OscillatorNode, AudioBufferSourceNode, ConstantSourceNode, AnalyserNode, BiquadFilterNode, IIRFilterNode, DelayNode, DynamicsCompressorNode, StereoPannerNode, PannerNode, ConvolverNode, WaveShaperNode, ChannelSplitterNode, ChannelMergerNode, MediaElementAudioSourceNode, MediaStreamAudioSourceNode, MediaStreamAudioDestinationNode, ScriptProcessorNode, AudioWorkletNode,
  AudioProcessingEvent, OfflineAudioCompletionEvent, Worklet, AudioWorklet, AudioParamMap });
}
//# chunk audioworklet
'use strict';
{
// AudioWorkletGlobalScope, loaded by worker.js in a worklet realm
// (`worklet.rs`): processors registered by modules run once per 128-frame
// render quantum (`workletProcess`, driven by the worklet thread).
const { I, N: W } = this;
const G = globalThis;
const { KEY, domErr, report, illegal } = I;
const SAMPLE_RATE = W.workletInfo;
const MAX_F32 = 3.4028234663852886e38;
const QUANTUM = 128;
const processors = new Map();
const instances = new Map();
let frame = 0;
let constructing = null;
const regErr = msg => `Failed to execute 'registerProcessor' on 'AudioWorkletGlobalScope': ${msg}`;
class WorkletGlobalScope {
  constructor() { illegal(); }
}
class AudioWorkletGlobalScope extends WorkletGlobalScope {
  get sampleRate() { return SAMPLE_RATE; }
  get currentFrame() { return frame; }
  get currentTime() { return frame / SAMPLE_RATE; }
}
class AudioWorkletProcessor {
  constructor() {
    if (!constructing) throw new TypeError("Failed to construct 'AudioWorkletProcessor': Illegal invocation");
    this[KEY] = { port: constructing.port };
  }
  get port() { return this[KEY].port; }
}
function registerProcessor(name, ctor) {
  if (arguments.length < 2) throw new TypeError(regErr(`2 arguments required, but only ${arguments.length} present.`));
  name = String(name);
  if (!name) throw domErr('NotSupportedError', regErr('The processor name cannot be empty.'));
  if (processors.has(name)) throw domErr('NotSupportedError', regErr(`A class with name:'${name}' is already registered.`));
  if (typeof ctor !== 'function' || typeof ctor.prototype !== 'object') throw new TypeError(regErr("The provided callback is not a constructor."));
  const raw = ctor.parameterDescriptors;
  const params = [];
  if (raw !== undefined) {
    if (raw === null || typeof raw[Symbol.iterator] !== 'function') throw new TypeError(regErr("The given 'parameterDescriptors' property is not iterable."));
    for (const d of raw) {
      const p = {
        name: String(d.name),
        defaultValue: d.defaultValue === undefined ? 0 : +d.defaultValue,
        minValue: d.minValue === undefined ? -MAX_F32 : +d.minValue,
        maxValue: d.maxValue === undefined ? MAX_F32 : +d.maxValue,
        automationRate: d.automationRate === 'k-rate' ? 'k-rate' : 'a-rate',
      };
      if (params.some(q => q.name === p.name)) throw domErr('NotSupportedError', regErr(`Found a duplicate name '${p.name}' in parameterDescriptors() from the AudioWorkletProcessor definition of '${name}'.`));
      if (!(p.defaultValue >= p.minValue && p.defaultValue <= p.maxValue)) throw domErr('InvalidStateError', regErr(`The default value of '${p.name}' is outside the range [minValue, maxValue].`));
      params.push(p);
    }
  }
  processors.set(name, { ctor, params });
}
const errorText = e => W.errorInfo(e)[0] ?? String(e);
const EMPTY = new ArrayBuffer(0);
// One processor call: `buf` holds the input channel counts, the count of
// outputs without `outputChannelCount`, the inputs' samples and each
// parameter's values after their number (see `WorkletQuantum`); the result is
// every output's channels, 128 frames each.
const workletProcess = (node, f, buf) => {
  frame = f;
  const st = instances.get(node);
  if (!st || st.dead) return EMPTY;
  const data = new Float32Array(buf);
  let off = st.ins + 1, connected = false;
  for (let i = 0; i < st.ins; i++) {
    const ch = data[i] | 0;
    let chans = st.inputs[i];
    if (chans.length !== ch) {
      chans = st.inputs[i] = [];
      for (let c = 0; c < ch; c++) chans.push(new Float32Array(QUANTUM));
    }
    for (let c = 0; c < ch; c++, off += QUANTUM) chans[c].set(data.subarray(off, off + QUANTUM));
    if (ch) connected = true;
  }
  // `process` returned false and no input is connected: the processor is
  // over for good.
  if (!st.active && !connected) { st.dead = true; W.workletEnded(node); return EMPTY; }
  for (let p = 0; p < st.names.length; p++) {
    // A constant parameter is a one-element array, as in Chrome.
    const n = data[off++] | 0, values = n === 1 ? st.one[p] : st.full[p];
    values.set(data.subarray(off, off + n));
    st.params[st.names[p]] = values;
    off += n;
  }
  const dyn = st.ins === 1 && st.outs === 1 ? data[1] | 0 : 1;
  const counts = [];
  for (let o = 0; o < st.outs; o++) counts.push(st.counts[o] || dyn);
  const shape = counts.join();
  if (shape !== st.shape) {
    st.shape = shape;
    st.out = new Float32Array(counts.reduce((a, b) => a + b, 0) * QUANTUM);
    let at = 0;
    st.outputs = counts.map(n => { const chans = []; for (let c = 0; c < n; c++, at += QUANTUM) chans.push(st.out.subarray(at, at + QUANTUM)); return chans; });
  } else st.out.fill(0);
  try {
    st.active = !!st.proc.process(st.inputs, st.outputs, st.params);
  } catch (e) {
    st.dead = true;
    report(e);
    W.workletError(node, errorText(e));
    return EMPTY;
  }
  return st.out.buffer;
};
const workletCreate = (node, name, wire, port, ins, outs, counts) => {
  const def = processors.get(name);
  const p = I.boundPort(port);
  if (!def) { W.workletError(node, `The node name '${name}' is not defined in AudioWorkletGlobalScope.`); return false; }
  let options;
  try { options = I.deserialize(wire); } catch (_) { options = {}; }
  constructing = { port: p };
  let proc;
  try {
    proc = Reflect.construct(def.ctor, [options]);
  } catch (e) {
    report(e);
    W.workletError(node, errorText(e));
    return false;
  } finally {
    constructing = null;
  }
  const n = def.params.length;
  instances.set(node, {
    proc, ins, outs, counts, names: def.params.map(d => d.name), params: {},
    one: Array.from({ length: n }, () => new Float32Array(1)), full: Array.from({ length: n }, () => new Float32Array(QUANTUM)),
    inputs: Array.from({ length: ins }, () => []), outputs: [], out: null, shape: '', active: true, dead: false,
  });
  return true;
};
const workletModule = (job, promise) => {
  promise.then(
    () => W.workletDone(job, true, JSON.stringify([...processors].map(([name, d]) => ({ name, params: d.params })))),
    e => { report(e); W.workletDone(job, false, errorText(e)); },
  );
};
I.initWorklet = internals => {
  Object.assign(internals, { workletProcess, workletCreate, workletModule });
  // Worker-only surface a worklet scope does not have (internal chunk code
  // keeps its own references).
  for (const n of ['self', 'postMessage', 'close', 'importScripts', 'setTimeout', 'clearTimeout', 'setInterval', 'clearInterval',
    'requestAnimationFrame', 'cancelAnimationFrame', 'fetch', 'XMLHttpRequest', 'EventSource', 'WebSocket', 'Worker', 'location', 'navigator',
    'performance', 'crypto', 'indexedDB', 'isSecureContext', 'crossOriginIsolated', 'WorkerGlobalScope', 'DedicatedWorkerGlobalScope',
    'SharedWorkerGlobalScope', 'WorkerNavigator', 'Location', 'BroadcastChannel', 'MessageChannel']) delete G[n];
  try { Object.setPrototypeOf(G, AudioWorkletGlobalScope.prototype); } catch (_) {}
  Object.defineProperty(G, Symbol.toStringTag, { value: 'AudioWorkletGlobalScope', configurable: true });
};
({ WorkletGlobalScope, AudioWorkletGlobalScope, AudioWorkletProcessor, registerProcessor });
}
//# chunk util
'use strict';
{
const { I, N } = this;
// Chrome's `length` of platform functions with optional arguments
// ("name:length …" for the own methods of `o`).
I.fixLengths = (o, spec) => {
  for (const e of spec.split(' ')) {
    const i = e.indexOf(':'), d = Object.getOwnPropertyDescriptor(o, e.slice(0, i));
    if (d && typeof d.value === 'function') Object.defineProperty(d.value, 'length', { value: +e.slice(i + 1) });
  }
};
// Accessors of `o` named `get x`/`set x` as in Chrome (unnamed ones only).
I.nameAccessors = o => {
  for (const k of Object.getOwnPropertyNames(o)) {
    const d = Object.getOwnPropertyDescriptor(o, k);
    for (const [f, p] of [[d.get, 'get '], [d.set, 'set ']]) if (f && (f.name === '' || f.name === p.trim())) Object.defineProperty(f, 'name', { value: p + k });
  }
};
// Chrome's `length` of platform functions that Lumen's signatures do not give
// ("path:length", the path from an export of a chunk). The engine refuses
// script's calls with fewer arguments (`JS_FixInterface`).
const SHAPES = ` AbortController.prototype.abort:0 AbortSignal.abort:0 AnalyserNode:1 Animation.prototype.updatePlaybackRate:1 Animation:0
AnimationEffect.prototype.updateTiming:0 Audio:0 AudioBufferSourceNode:1 AudioContext.prototype.setSinkId:1 AudioContext:0
AudioNode.prototype.disconnect:0 AudioNode:0 AudioParam:0 AudioParamMap.prototype.forEach:1 AudioProcessingEvent:2 AudioWorkletNode:2
BaseAudioContext.prototype.createPeriodicWave:2 BaseAudioContext.prototype.decodeAudioData:1 BaseAudioContext:0 BeforeUnloadEvent:0
BiquadFilterNode:1 CSS.supports:1 CSSImageValue:0 CSSMathValue:0 CSSMatrixComponent:1 CSSNumericArray.prototype.forEach:1 CSSNumericArray:0
CSSNumericValue:0 CSSRotate:1 CSSScale:2 CSSStyleDeclaration.prototype.setProperty:2 CSSStyleSheet.prototype.addRule:0
CSSStyleSheet.prototype.insertRule:1 CSSStyleSheet.prototype.removeRule:0 CSSStyleSheet:0 CSSStyleValue:0 CSSTransformComponent:0
CSSTransformValue.prototype.forEach:1 CSSTranslate:2 CSSUnparsedValue.prototype.forEach:1 Cache.prototype.delete:1 Cache.prototype.keys:0
Cache.prototype.match:1 Cache.prototype.matchAll:0 CacheStorage.prototype.match:1 ChannelMergerNode:1 ChannelSplitterNode:1
Clipboard.prototype.write:1 ClipboardItem:1 CloseWatcher:0 CompositionEvent.prototype.initCompositionEvent:1 ConstantSourceNode:1
ConvolverNode:1 CookieChangeEvent:1 CookieStore.prototype.get:0 CookieStore.prototype.getAll:0 CookieStore.prototype.set:1
CredentialsContainer.prototype.store:1 CustomElementRegistry.prototype.define:2 CustomStateSet.prototype.forEach:1
DOMImplementation.prototype.createDocument:2 DOMImplementation.prototype.createHTMLDocument:0 DOMMatrix.fromMatrix:0
DOMMatrix.prototype.preMultiplySelf:0 DOMMatrixReadOnly.fromMatrix:0 DOMMatrixReadOnly.prototype.multiply:0
DOMMatrixReadOnly.prototype.scaleNonUniform:0 DOMMatrixReadOnly.prototype.transformPoint:0 DOMMatrixReadOnly:0 DOMPointReadOnly.fromPoint:0
DOMPointReadOnly.prototype.matrixTransform:0 DOMQuad.fromQuad:0 DOMQuad.fromRect:0 DOMQuad:0 DOMRectReadOnly.fromRect:0
DOMTokenList.prototype.forEach:1 DOMTokenList.prototype.toggle:1 DataTransfer.prototype.clearData:0 DataTransfer.prototype.setDragImage:3
DataTransferItemList.prototype.add:1 DelayNode:1 DeviceMotionEvent:1 DeviceOrientationEvent:1 DynamicsCompressorNode:1
ElementInternals.prototype.setFormValue:1 ElementInternals.prototype.setValidity:1 EventCounts.prototype.forEach:1 EventSource:1 FontFace:2
FontFaceSet.prototype.check:1 FontFaceSet.prototype.forEach:1 FontFaceSet.prototype.load:1 FormData.prototype.append:2
FormData.prototype.forEach:1 FormData.prototype.set:2 FormData:0 FormDataEvent:2 GainNode:1 GamepadEvent:1
GamepadHapticActuator.prototype.playEffect:2 Geolocation.prototype.getCurrentPosition:1 Geolocation.prototype.watchPosition:1
HTMLAllCollection.prototype.item:0 HTMLDialogElement.prototype.close:0 HTMLDialogElement.prototype.requestClose:0
HTMLFormElement.prototype.requestSubmit:0 HTMLInputElement.prototype.setRangeText:1 HTMLInputElement.prototype.setSelectionRange:2
HTMLOptionsCollection.prototype.add:1 HTMLSelectElement.prototype.add:1 HTMLSelectElement.prototype.remove:0
HTMLSlotElement.prototype.assignedElements:0 HTMLSlotElement.prototype.assignedNodes:0 HTMLTextAreaElement.prototype.setRangeText:1
HTMLTextAreaElement.prototype.setSelectionRange:2 Headers.prototype.forEach:1 Headers:0 Highlight.prototype.forEach:1
HighlightRegistry.prototype.forEach:1 History.prototype.go:0 History.prototype.pushState:2 History.prototype.replaceState:2
IDBCursor.prototype.continue:0 IDBFactory.prototype.open:1 IDBIndex.prototype.count:0 IDBIndex.prototype.getAll:0
IDBIndex.prototype.getAllKeys:0 IDBIndex.prototype.openCursor:0 IDBIndex.prototype.openKeyCursor:0 IDBKeyRange.bound:2
IDBKeyRange.lowerBound:1 IDBKeyRange.upperBound:1 IDBObjectStore.prototype.add:1 IDBObjectStore.prototype.count:0
IDBObjectStore.prototype.getAll:0 IDBObjectStore.prototype.getAllKeys:0 IDBObjectStore.prototype.getAllRecords:0 IDBIndex.prototype.getAllRecords:0 IDBObjectStore.prototype.openCursor:0
IDBObjectStore.prototype.openKeyCursor:0 IDBObjectStore.prototype.put:1 Image:0 ImageData:2 InputDeviceCapabilities:0 KeyframeEffect:1
LockManager.prototype.request:2 MediaList:0 MediaMetadata:0 MediaSession.prototype.setCameraActive:1
MediaSession.prototype.setMicrophoneActive:1 MediaSource.prototype.endOfStream:0 MediaStream:0 MediaStreamAudioDestinationNode:1
MediaStreamAudioSourceNode:2 MediaStreamTrack:0 MessageEvent.prototype.initMessageEvent:1 MimeTypeArray.prototype.item:1
MimeTypeArray.prototype.namedItem:1 NavigationPrecommitController.prototype.redirect:1 Notification.requestPermission:0 Notification:1
Observable.prototype.every:1 Observable.prototype.find:1 Observable.prototype.first:0 Observable.prototype.forEach:1
Observable.prototype.last:0 Observable.prototype.some:1 Observable.prototype.toArray:0 OfflineAudioCompletionEvent:2
OfflineAudioContext.prototype.suspend:1 OfflineAudioContext:1 OffscreenCanvas.prototype.convertToBlob:0
OffscreenCanvas.prototype.getContext:1 Option:0 OscillatorNode:1 PannerNode:1 Path2D.prototype.addPath:1 Path2D.prototype.arc:5
Path2D.prototype.ellipse:7 Path2D.prototype.roundRect:4 Path2D:0 Performance.prototype.clearMarks:0 Performance.prototype.clearMeasures:0
Performance.prototype.getEntriesByName:1 Performance.prototype.mark:1 Performance.prototype.measure:1 PerformanceEntry:0 PerformanceMark:1
PerformanceNavigationTiming:0 PerformanceObserver.prototype.observe:0 PerformanceObserverEntryList.prototype.getEntriesByName:1
PerformanceObserverEntryList:0 PerformancePaintTiming:0 PerformanceResourceTiming:0 PeriodicWave:1 PluginArray.prototype.item:1
PluginArray.prototype.namedItem:1 PromiseRejectionEvent:2 RTCIceCandidate:0 RTCSessionDescription:0 RTCStatsReport.prototype.forEach:1
ReadableByteStreamController.prototype.error:0 ReadableByteStreamController:0 ReadableStream.prototype.cancel:0
ReadableStream.prototype.getReader:0 ReadableStreamBYOBReader.prototype.cancel:0 ReadableStreamBYOBRequest:0
ReadableStreamDefaultController.prototype.enqueue:0 ReadableStreamDefaultController.prototype.error:0 ReadableStreamDefaultController:0
ReadableStreamDefaultReader.prototype.cancel:0 ReportingObserver:1 SVGGeometryElement.prototype.isPointInFill:0
SVGGeometryElement.prototype.isPointInStroke:0 SVGLength.prototype.convertToSpecifiedUnits:1 SVGLength.prototype.newValueSpecifiedUnits:2
SVGMatrix.prototype.scale:1 SVGSVGElement.prototype.checkEnclosure:2 SVGSVGElement.prototype.checkIntersection:2
SVGSVGElement.prototype.setCurrentTime:1 SVGSVGElement.prototype.suspendRedraw:1 SVGSVGElement.prototype.unsuspendRedraw:1
SVGTextContentElement.prototype.getCharNumAtPosition:0 SVGTextContentElement.prototype.getEndPositionOfChar:1
SVGTextContentElement.prototype.getExtentOfChar:1 SVGTextContentElement.prototype.getRotationOfChar:1
SVGTextContentElement.prototype.getStartPositionOfChar:1 SVGTextContentElement.prototype.getSubStringLength:2
SVGTextContentElement.prototype.selectSubString:2 Scheduler.prototype.postTask:1 ScreenOrientation.prototype.lock:1 ScriptProcessorNode:0
Selection.prototype.modify:0 ServiceWorkerContainer.prototype.getRegistration:0 ServiceWorkerContainer.prototype.register:1 SharedWorker:1
SourceBuffer:0 SpeechSynthesisErrorEvent:2 SpeechSynthesisEvent:2 SpeechSynthesisUtterance:0 StereoPannerNode:1
StorageEvent.prototype.initStorageEvent:1 StylePropertyMap:0 StylePropertyMapReadOnly.prototype.forEach:1 StylePropertyMapReadOnly:0
SubtleCrypto.prototype.deriveBits:2 TaskController:0 TaskPriorityChangeEvent:2 TextDecoder.prototype.decode:0
TextEvent.prototype.initTextEvent:1 TextEvent:0 TextTrack:0 TextTrackList:0 TransformStreamDefaultController.prototype.enqueue:0
TransformStreamDefaultController.prototype.error:0 TransformStreamDefaultController:0 URL.canParse:1 URL.parse:1
URLSearchParams.prototype.delete:1 URLSearchParams.prototype.forEach:1 URLSearchParams.prototype.has:1
ViewTransitionTypeSet.prototype.forEach:1 WaveShaperNode:1 WebGL2RenderingContext.prototype.bufferData:3
WebGL2RenderingContext.prototype.bufferSubData:3 WebGL2RenderingContext.prototype.clearBufferfv:3
WebGL2RenderingContext.prototype.clearBufferiv:3 WebGL2RenderingContext.prototype.clearBufferuiv:3
WebGL2RenderingContext.prototype.clientWaitSync:3 WebGL2RenderingContext.prototype.compressedTexImage2D:7
WebGL2RenderingContext.prototype.compressedTexImage3D:8 WebGL2RenderingContext.prototype.compressedTexSubImage2D:8
WebGL2RenderingContext.prototype.compressedTexSubImage3D:10 WebGL2RenderingContext.prototype.getBufferSubData:3
WebGL2RenderingContext.prototype.invalidateFramebuffer:2 WebGL2RenderingContext.prototype.invalidateSubFramebuffer:6
WebGL2RenderingContext.prototype.readPixels:7 WebGL2RenderingContext.prototype.texImage2D:6 WebGL2RenderingContext.prototype.texImage3D:10
WebGL2RenderingContext.prototype.texSubImage2D:7 WebGL2RenderingContext.prototype.texSubImage3D:11
WebGL2RenderingContext.prototype.uniform1fv:2 WebGL2RenderingContext.prototype.uniform1iv:2 WebGL2RenderingContext.prototype.uniform1uiv:2
WebGL2RenderingContext.prototype.uniform2fv:2 WebGL2RenderingContext.prototype.uniform2iv:2 WebGL2RenderingContext.prototype.uniform2uiv:2
WebGL2RenderingContext.prototype.uniform3fv:2 WebGL2RenderingContext.prototype.uniform3iv:2 WebGL2RenderingContext.prototype.uniform3uiv:2
WebGL2RenderingContext.prototype.uniform4fv:2 WebGL2RenderingContext.prototype.uniform4iv:2 WebGL2RenderingContext.prototype.uniform4uiv:2
WebGL2RenderingContext.prototype.uniformMatrix2fv:3 WebGL2RenderingContext.prototype.uniformMatrix2x3fv:3
WebGL2RenderingContext.prototype.uniformMatrix2x4fv:3 WebGL2RenderingContext.prototype.uniformMatrix3fv:3
WebGL2RenderingContext.prototype.uniformMatrix3x2fv:3 WebGL2RenderingContext.prototype.uniformMatrix3x4fv:3
WebGL2RenderingContext.prototype.uniformMatrix4fv:3 WebGL2RenderingContext.prototype.uniformMatrix4x2fv:3
WebGL2RenderingContext.prototype.uniformMatrix4x3fv:3 WebGL2RenderingContext.prototype.waitSync:3
WebGLRenderingContext.prototype.bufferData:3 WebGLRenderingContext.prototype.bufferSubData:3
WebGLRenderingContext.prototype.compressedTexImage2D:7 WebGLRenderingContext.prototype.compressedTexSubImage2D:8
WebGLRenderingContext.prototype.readPixels:7 WebGLRenderingContext.prototype.texImage2D:6 WebGLRenderingContext.prototype.texSubImage2D:7
WebGLRenderingContext.prototype.uniform1fv:2 WebGLRenderingContext.prototype.uniform1iv:2 WebGLRenderingContext.prototype.uniform2fv:2
WebGLRenderingContext.prototype.uniform2iv:2 WebGLRenderingContext.prototype.uniform3fv:2 WebGLRenderingContext.prototype.uniform3iv:2
WebGLRenderingContext.prototype.uniform4fv:2 WebGLRenderingContext.prototype.uniform4iv:2 WebGLRenderingContext.prototype.uniformMatrix2fv:3
WebGLRenderingContext.prototype.uniformMatrix3fv:3 WebGLRenderingContext.prototype.uniformMatrix4fv:3 WebKitCSSMatrix.fromMatrix:0
WebKitCSSMatrix.prototype.preMultiplySelf:0 WebSocket.prototype.close:0 WebSocket:1 Worker:1 WritableStream.prototype.abort:0
WritableStreamDefaultController.prototype.error:0 WritableStreamDefaultController:0 WritableStreamDefaultWriter.prototype.abort:0
WritableStreamDefaultWriter.prototype.write:0 createImageBitmap:1 `.replaceAll('\n', ' ');
// Operations and attributes that give a promise: the errors of their calls
// reject it (async functions need no entry).
const PROMISES = ` Image=decode WritableStreamDefaultWriter=closed,ready,abort,close,write WritableStream=abort,close WebGLRenderingContext=makeXRCompatible
WebGL2RenderingContext=makeXRCompatible ViewTransition=finished,ready,updateCallbackDone ScreenOrientation=lock Scheduler=postTask,yield
Response=arrayBuffer,blob,formData,json,text,bytes Request=arrayBuffer,blob,formData,json,text,bytes ReadableStreamDefaultReader=closed,cancel,read
ReadableStreamBYOBReader=closed,cancel,read ReadableStream=cancel,pipeTo RTCRtpSender=getStats,replaceTrack RTCRtpReceiver=getStats
RTCPeerConnection=addIceCandidate,createAnswer,createOffer,getStats,setLocalDescription,setRemoteDescription,.generateCertificate Permissions=query
OffscreenCanvas=convertToBlob VideoDecoder=flush,.isConfigSupported VideoEncoder=flush,.isConfigSupported AudioDecoder=flush,.isConfigSupported
AudioEncoder=flush,.isConfigSupported ImageDecoder=completed,decode,.isTypeSupported ImageTrackList=ready OfflineAudioContext=resume,startRendering,suspend Observable=every,find,first,forEach,last,reduce,some,toArray
Navigator=share,getBattery NavigationTransition=committed,finished MediaStreamTrack=applyConstraints MediaCapabilities=decodingInfo
HTMLMediaElement=play HTMLImageElement=decode GamepadHapticActuator=playEffect,reset FontFaceSet=ready FontFace=loaded,load Element=requestFullscreen,requestPointerLock
Document=exitFullscreen,hasStorageAccess,requestStorageAccess,hasUnpartitionedCookieAccess CustomElementRegistry=whenDefined CSSStyleSheet=replace Blob=arrayBuffer,text,bytes BaseAudioContext=decodeAudioData
AudioContext=close,resume,suspend,setSinkId Animation=finished,ready Cache=add,addAll,delete,keys,match,matchAll,put CookieStore=delete,get,getAll,set
CredentialsContainer=create,get,preventSilentAccess,store LockManager=query,request MediaDevices=getUserMedia,getDisplayMedia
ServiceWorkerRegistration=getNotifications,showNotification,unregister,update StorageManager=estimate,persisted,getDirectory,persist
SubtleCrypto=decrypt,deriveBits,deriveKey,digest,encrypt,exportKey,generateKey,importKey,sign,unwrapKey,verify,wrapKey Worklet=addModule
Clipboard=read,readText,write,writeText ClipboardItem=getType ServiceWorkerContainer=ready,getRegistration,getRegistrations,register WakeLock=request
MediaSession=setCameraActive,setMicrophoneActive createImageBitmap= fetch= `.replaceAll('\n', ' ');
// (Not in workers, which load this chunk too.)
if (I.window) {
const G = globalThis;
// What `with (element)` around event handler attributes does not cover.
for (const [C, names] of [[I.Element, 'after append before prepend remove replaceChildren replaceWith slot'], [I.Document, 'append fullscreen prepend replaceChildren'],
  [I.DocumentFragment, 'append prepend replaceChildren'], [I.CharacterData, 'after before remove replaceWith'], [I.DocumentType, 'after before remove replaceWith']]) {
  const value = { __proto__: null };
  for (const k of names.split(' ')) value[k] = true;
  Object.defineProperty(C.prototype, Symbol.unscopables, { value, configurable: true });
}
const { REPLACED, HANDLER_EVENTS, isPending, windowHandler, goneMembers } = I.window;
I.lateMember = k => {
  const get = REPLACED[k];
  if (get) {
    delete REPLACED[k];
    if (!Object.hasOwn(G, k)) I.getters(G, { [k]: [get, function (v) { Object.defineProperty(G, k, { value: v, writable: true, configurable: true, enumerable: true }); }] });
    return true;
  }
  const type = windowHandler(k);
  if (type === null) return false;
  goneMembers[k] = true;
  if (Object.hasOwn(G, k)) return true;
  I.loadChunk('win');
  const d = I.onDesc(type, true);
  // ([LegacyLenientThis]: these two ignore other receivers.)
  if (type !== 'mouseenter' && type !== 'mouseleave') for (const f of [d.get, d.set]) N.member(f, Object.getPrototypeOf(G), false);
  Object.defineProperty(G, k, d);
  return true;
};
// Every global of the window, those of unloaded chunks too.
I.defineAll = () => {
  const list = N.lazyChunks();
  for (let i = 0, j; i < list.length; i = j + 1) { j = list.indexOf(' ', i); if (j < 0) j = list.length; I.loadChunk(list.slice(i, j)); }
  for (const name of Object.getOwnPropertyNames(G)) if (isPending(name)) G[name];
  for (const name of Object.keys(REPLACED)) I.lateMember(name);
  for (const type of HANDLER_EVENTS.split(' ')) if (type) I.lateMember('on' + type);
};
}
I.fixShape = (name, value) => {
  const at = PROMISES.indexOf(` ${name}=`);
  if (at >= 0) for (const k of PROMISES.slice(at + name.length + 2, PROMISES.indexOf(' ', at + 1)).split(',')) {
    const own = Object.getOwnPropertyDescriptor(k[0] === '.' ? value : value.prototype || value, k[0] === '.' ? k.slice(1) : k);
    for (const f of k ? own ? [own.get || own.value] : [] : [value]) N.member(f, null, true);
  }
  for (let i = -1; (i = SHAPES.indexOf(' ' + name, i + 1)) >= 0;) {
    const next = SHAPES[i + 1 + name.length];
    if (next !== '.' && next !== ':') continue;
    const e = SHAPES.slice(i + 1, SHAPES.indexOf(' ', i + 1)), at = e.lastIndexOf(':');
    let o = value;
    for (const k of e.slice(name.length + 1, at).split('.')) if (k) { const d = Object.getOwnPropertyDescriptor(o, k); o = d && d.value; if (!o) break; }
    if (typeof o === 'function') Object.defineProperty(o, 'length', { value: +e.slice(at + 1) });
  }
};
({});
}
//# chunk editing
'use strict';
{
const { I, N } = this;
I.loadChunk('dom');
I.loadChunk('range');
I.loadChunk('win');
const G = globalThis;
const { EV, ID } = I;
// Editing in `contenteditable` hosts: the page's key presses and text
// arrive as commands (`I.editCommand`), also used by `execCommand`. Each
// fires a cancelable `beforeinput` (with target ranges) at the host, applies
// the change through the DOM (so MutationObservers see it) and fires
// `input`; the selection follows (the page paints the caret from it).
const own = I.selectionOf(null);
const sel = () => own;
const range = () => { const s = sel(); return s.rangeCount ? s.getRangeAt(0).cloneRange() : null; };
function hostOf(node) {
  let h = null;
  for (let n = node; n; n = n.parentNode) {
    if (n.nodeType !== 1) continue;
    const v = N.getAttr(n[ID], 'contenteditable');
    if (v === null) continue;
    if (v.toLowerCase() === 'false') break;
    h = n;
  }
  return h;
}
// Detached nodes (extracted fragments) have no style: their tag decides.
const BLOCK_TAGS = /^(ADDRESS|ARTICLE|ASIDE|BLOCKQUOTE|DD|DETAILS|DIV|DL|DT|FIELDSET|FIGCAPTION|FIGURE|FOOTER|FORM|H[1-6]|HEADER|HR|LI|MAIN|NAV|OL|P|PRE|SECTION|TABLE|TD|TH|TR|UL)$/;
const isBlock = n => n.nodeType === 1 && (n.isConnected
  ? !/^(inline|inline-block|inline-flex|inline-grid|contents|none)$/.test(I.styleOf(n).display)
  : BLOCK_TAGS.test(n.nodeName));
const blockOf = (n, host) => { for (let e = n; e && e !== host; e = e.parentNode) if (isBlock(e)) return e; return host; };
function caret(node, offset) { sel().collapse(node, offset); }
let scripted = false;
function fire(host, type, inputType, data, ranges) {
  if (scripted && type === 'beforeinput') return true;
  // IME composition updates cannot be canceled (Chrome).
  const composing = inputType === 'insertCompositionText';
  // What comes from a clipboard or a drag is in `dataTransfer`, not `data`.
  let dataTransfer = null;
  if (/^insertFrom(Paste|Drop)$/.test(inputType)) { dataTransfer = new I.ours.DataTransfer(); dataTransfer.setData('text/plain', data ?? ''); data = null; }
  const ev = new I.ours.InputEvent(type, { bubbles: true, cancelable: type === 'beforeinput' && !composing, composed: true, inputType, data: data ?? null, isComposing: composing, dataTransfer });
  ev[EV].trusted = true;
  if (ranges) {
    const statics = ranges.map(r => new I.ours.StaticRange({ startContainer: r.startContainer, startOffset: r.startOffset, endContainer: r.endContainer, endOffset: r.endOffset }));
    I.evs(ev).ranges = statics;
  }
  return I.dispatch(host, ev) && (type !== 'beforeinput' || !data || composing || I.textInput(host, data));
}
// Text nodes of `host` in tree order.
function texts(host) {
  const out = [];
  const walk = n => { for (let c = n.firstChild; c; c = c.nextSibling) { if (c.nodeType === 3) out.push(c); else if (c.nodeType === 1) walk(c); } };
  walk(host);
  return out;
}
// A block left empty keeps a line: Chrome's placeholder `<br>`.
function keepLine(block) {
  if (!block || block.textContent.length || block.querySelector('br,img,input,video,iframe')) return;
  block.appendChild(I.make('br'));
}
// The text position at a caret: in a text node, or the nearest text
// position in `list` around an element boundary.
function textPos(node, off, list, forward) {
  if (node.nodeType === 3) return { node, off };
  const p = document.createRange();
  p.setStart(node, off);
  const before = list.filter(t => p.comparePoint(t, 0) < 0);
  if (!forward && before.length) { const t = before[before.length - 1]; return { node: t, off: t.length }; }
  const after = list.find(t => p.comparePoint(t, 0) >= 0);
  if (after) return { node: after, off: 0 };
  if (before.length) { const t = before[before.length - 1]; return { node: t, off: t.length }; }
  return null;
}
// The range one character (or word: Windows stops) before/after the
// collapsed caret `r`, crossing text nodes inside its block; `null` at the
// block's edge (joins handle that).
function stepRange(r, host, forward, word) {
  const block = blockOf(r.startContainer, host);
  const list = texts(block).filter(t => t.length);
  const start = textPos(r.startContainer, r.startOffset, list, forward);
  if (!start) return null;
  let p = { node: start.node, off: start.off };
  const step = () => {
    if (forward) {
      while (p.off >= p.node.length) { const k = list.indexOf(p.node); if (k < 0 || k + 1 >= list.length) return null; p = { node: list[k + 1], off: 0 }; }
      const d = p.node.data, len = /[\uD800-\uDBFF]/.test(d[p.off]) && p.off + 1 < d.length ? 2 : 1;
      const ch = d.slice(p.off, p.off + len);
      p = { node: p.node, off: p.off + len };
      return ch;
    }
    while (p.off <= 0) { const k = list.indexOf(p.node); if (k <= 0) return null; p = { node: list[k - 1], off: list[k - 1].length }; }
    const d = p.node.data, len = p.off > 1 && /[\uDC00-\uDFFF]/.test(d[p.off - 1]) && /[\uD800-\uDBFF]/.test(d[p.off - 2]) ? 2 : 1;
    const ch = d.slice(p.off - len, p.off);
    p = { node: p.node, off: p.off - len };
    return ch;
  };
  const isWord = c => /[\p{L}\p{N}_]/u.test(c);
  const isSpace = c => /\s/.test(c);
  if (!word) { if (step() === null) return null; }
  else {
    // Peek-based walk: back over spaces then the word (or punctuation run);
    // forward over the word (or punctuation) then its spaces.
    const peekClass = () => { const save = p; const c = step(); p = save; return c === null ? null : isSpace(c) ? 0 : isWord(c) ? 2 : 1; };
    if (forward) {
      const first = peekClass();
      if (first === null) return null;
      if (first !== 0) while (peekClass() === first) step();
      while (peekClass() === 0) step();
    } else {
      if (peekClass() === null) return null;
      while (peekClass() === 0) step();
      const cls = peekClass();
      if (cls !== null) while (peekClass() === cls) step();
    }
  }
  const out = document.createRange();
  if (forward) { out.setStart(start.node, start.off); out.setEnd(p.node, p.off); }
  else { out.setStart(p.node, p.off); out.setEnd(start.node, start.off); }
  return out.collapsed ? null : out;
}
// Delete `r` (not collapsed); joins the blocks it spans and removes inline
// elements it emptied. Returns the caret.
function deleteRange(r, host) {
  const startBlock = blockOf(r.startContainer, host), endBlock = blockOf(r.endContainer, host);
  let n = r.startContainer, o = r.startOffset;
  r.deleteContents();
  // (A place in its text stays where it is when more text is joined.)
  const near = n.nodeType === 1 && n.childNodes[o - 1];
  if (near && near.nodeType === 3) [n, o] = [near, near.length];
  // What is left of the last line joins the first.
  if (startBlock !== endBlock && endBlock.parentNode && !FIXED.test(startBlock.nodeName) && !FIXED.test(endBlock.nodeName)) {
    const child = (of, inside) => { let e = inside; while (e.parentNode !== of) e = e.parentNode; return e; };
    if (startBlock.contains(endBlock)) moveLine(endBlock, null, startBlock, child(startBlock, endBlock), host);
    else moveLine(endBlock, endBlock.contains(startBlock) ? child(endBlock, startBlock) : null, startBlock, null, host);
  }
  // Out of emptied inline wrappers (`<b></b>` after deleting its text),
  // and no other emptied inline element stays in the block.
  const empty = e => (e.nodeType === 3 && !e.length) || (e.nodeType === 1 && !e.textContent.length && !e.querySelector('br,img,input,video,iframe') && !/^(BR|IMG|INPUT|VIDEO|IFRAME)$/.test(e.nodeName));
  // What is typed next still looks as what was here.
  const styles = new Map();
  while (n !== host && n.parentNode && !isBlock(n) && empty(n)) {
    const parent = n.parentNode;
    if (n.nodeType === 1) for (const name of Object.values(COMMAND_OF)) if (!styles.has(name) && has(name, n) && !has(name, parent)) styles.set(name, true);
    o = [...parent.childNodes].indexOf(n);
    n.remove();
    n = parent;
  }
  for (const e of [...startBlock.querySelectorAll('*')].reverse()) {
    if (e !== n && !isBlock(e) && empty(e) && !e.contains(n)) {
      if (e.parentNode === n && [...n.childNodes].indexOf(e) < o) o--;
      e.remove();
    }
  }
  keepLine(startBlock);
  if (!n.isConnected) return [host, 0];
  // Texts that are neighbours now are one.
  const [left, right] = n.nodeType === 1 ? [n.childNodes[o - 1], n.childNodes[o]] : [];
  if (left && right && left.nodeType === 3 && right.nodeType === 3) {
    [n, o] = [left, left.length];
    left.appendData(right.data);
    right.remove();
  }
  evenSpaces(n, o);
  if (styles.size) typing = { node: n, offset: Math.min(o, n.nodeType === 3 ? n.length : n.childNodes.length), styles };
  return [n, Math.min(o, n.nodeType === 3 ? n.length : n.childNodes.length)];
}
// The `<br>` keeping an empty line goes once the line has text: the BR
// right after `node` when nothing follows it up to its block.
function dropPlaceholder(node, host) {
  const next = n => { let s = n.nextSibling; while (s && s.nodeType === 3 && !s.length) s = s.nextSibling; return s; };
  const br = next(node);
  if (!br || br.nodeName !== 'BR' || next(br)) return;
  for (let p = br.parentNode; p && p !== host && !isBlock(p); p = p.parentNode) if (next(p)) return;
  br.remove();
}
// Empty text nodes (left by range extraction) go.
function dropEmptyTexts(root) { for (const t of texts(root)) if (!t.length) t.remove(); }
// The caret `r` is at the start (`end`: end) of `block`'s content.
function atBlockEdge(r, block, end) {
  const p = document.createRange();
  if (end) { p.setStart(r.startContainer, r.startOffset); p.setEnd(block, block.childNodes.length); }
  else { p.setStart(block, 0); p.setEnd(r.startContainer, r.startOffset); }
  return !p.toString().length && !p.cloneContents().querySelector('img,input,video,iframe') && !(end && p.cloneContents().querySelector('br:not(:last-child)'));
}
// Joining lines keeps how the moved text looks, as in Chrome: what the
// author's styles gave it and the new line does not have goes along, on a
// `<span>` around text or on the inline element itself. What a tag alone does
// (the size of a heading) stays behind.
const LOOKS = ['color', 'font-family', 'font-size', 'font-style', 'font-weight', 'letter-spacing', 'text-align', 'text-indent', 'text-transform', 'white-space', 'word-spacing'];
const TAG_LOOKS = { ADDRESS: 'font-style', CENTER: 'text-align', TH: 'font-weight text-align', PRE: 'white-space font-family font-size', LISTING: 'white-space font-family font-size', H1: 'font-size font-weight', H2: 'font-size font-weight', H3: 'font-size font-weight', H4: 'font-weight', H5: 'font-size font-weight', H6: 'font-size font-weight' };
const lookOf = (e, k) => I.styleOf(e).getPropertyValue(k);
const byTag = (e, k) => (TAG_LOOKS[e.nodeName] || '').split(' ').includes(k) && !e.style.getPropertyValue(k);
function looksOf(from, to, host) {
  const out = [];
  for (let e = to; e && e !== host; e = e.parentNode) if (e.nodeName === 'LI') return out;
  const inner = [];
  for (let e = from; e && e !== host && !e.contains(to); e = e.parentNode) inner.push(e);
  const put = (k, e, v) => { const said = e.style.getPropertyValue(k); out.push([k, said && !/em|%|ex|ch|lh|var|inherit|unset|revert|er$/.test(said) ? said : v]); };
  for (const [k, none] of [['background-color', 'rgba(0, 0, 0, 0)'], ['text-decoration-line', 'none']]) {
    const e = inner.find(e => lookOf(e, k) !== none);
    if (e) put(k, e, lookOf(e, k));
  }
  for (const k of LOOKS) {
    const v = lookOf(from, k);
    if (v === lookOf(to, k)) continue;
    const e = inner.find(e => lookOf(e.parentNode, k) !== v);
    if (e && !byTag(e, k)) put(k, e, v);
    else if (k === 'white-space' && v === 'normal') {
      // (A `<pre>` takes the line as it is.)
      let e = to;
      while (e !== host && lookOf(e.parentNode, k) === lookOf(to, k)) e = e.parentNode;
      if (!byTag(e, k)) out.push([k, v]);
    }
  }
  return out;
}
// (Space between blocks is nothing.)
const idle = n => n.nodeType === 8 || (n.nodeType === 3 && !/[^ \t\n\r\f]/.test(n.data) && (!n.length || /^(normal|nowrap)$/.test(lookOf(n.parentNode, 'white-space'))));
const besides = (n, way) => { let x = n[way]; while (x && idle(x)) x = x[way]; return x; };
const firstOf = e => { const c = e.firstChild; return c && idle(c) ? besides(c, 'nextSibling') : c; };
const lastOf = e => { const c = e.lastChild; return c && idle(c) ? besides(c, 'previousSibling') : c; };
const FIXED = /^(HR|TABLE|TBODY|THEAD|TFOOT|TR|TD|TH|CAPTION)$/;
const bare = e => !e.textContent.length && !e.querySelector('br,hr,img,input,video,iframe,table');
// Move the first line of `src` after its child `after` (null: its start) to
// the end of the line `to`, before `before`. Emptied blocks go.
function moveLine(src, after, to, before, host) {
  while (!after) { const c = firstOf(src); if (!c || !isBlock(c) || FIXED.test(c.nodeName)) break; src = c; }
  const start = after ? [...src.childNodes].indexOf(after) + 1 : 0;
  const line = document.createRange();
  line.setStart(src, start);
  line.setEnd(src, src.childNodes.length);
  const lines = /^(pre|pre-wrap|pre-line|break-spaces)$/.test(lookOf(src, 'white-space'));
  let end = null;
  const find = e => {
    for (let c = e === src ? src.childNodes[start] : e.firstChild; c; c = c.nextSibling) {
      if (c.nodeType === 3 && lines && c.data.includes('\n')) { const at = c.data.indexOf('\n'); end = c.splitText(at); line.setEndBefore(end); end.deleteData(0, 1); return true; }
      if (c.nodeType !== 1) continue;
      if (c.nodeName === 'BR') { line.setEndBefore(c); end = c; return true; }
      if (isBlock(c)) { line.setEndBefore(c); return true; }
      if (find(c)) return true;
    }
    return false;
  };
  find(src);
  const looks = looksOf(src, to, host);
  // Which of them each inline element has from the line.
  const passed = looks.length ? [...src.childNodes].slice(start).map(c => c.nodeType !== 1 || c.nodeName === 'BR' ? null
    : looks.filter(([k]) => !c.style.getPropertyValue(k) && (k === 'background-color' ? lookOf(c, k) === 'rgba(0, 0, 0, 0)' : k === 'text-decoration-line' || lookOf(c, k) === lookOf(src, k)))) : [];
  const moved = line.extractContents();
  if (end && end.nodeName === 'BR') end.remove();
  [...moved.childNodes].forEach((c, k) => {
    if (c.nodeType === 1 && passed[k]) for (const [name, v] of passed[k]) c.style.setProperty(name, v);
    else if (c.nodeType === 3 && c.length && looks.length) { const span = I.make('span'); for (const [name, v] of looks) span.style.setProperty(name, v); c.replaceWith(span); span.append(c); }
  });
  // (Space at the start of a line does not show.)
  const head = !after && moved.firstChild && texts(moved)[0];
  if (head && /^(normal|nowrap|pre-line)$/.test(lookOf(src, 'white-space'))) head.data = head.data.replace(/^[ \t\n\r\f]+/, '');
  const last = before ? before.previousSibling : to.lastChild;
  if (last && last.nodeType === 3 && moved.firstChild && moved.firstChild.nodeType === 3) { last.appendData(moved.firstChild.data); moved.firstChild.remove(); }
  to.insertBefore(moved, before);
  for (let e = src; !after && e !== host && !e.contains(to) && !FIXED.test(e.nodeName) && bare(e);) { const up = e.parentNode; e.remove(); e = up; }
}
// Join `block` with the line before it (Backspace at its start). Returns the
// caret; null: there is none, or one nothing joins with.
function joinWithPrevious(block, host) {
  if (FIXED.test(block.nodeName)) return null;
  let at = block, prev;
  while (!(prev = besides(at, 'previousSibling'))) { at = at.parentNode; if (at === host || FIXED.test(at.nodeName)) return null; }
  if (prev.nodeName === 'HR') { prev.remove(); return [block, 0]; }
  let to = prev;
  if (isBlock(prev)) { for (let c; (c = lastOf(to)) && isBlock(c);) to = c; if (FIXED.test(to.nodeName)) return null; }
  else to = at.parentNode;
  while (at.previousSibling !== prev) at.previousSibling.remove();
  return joinLines(block, to, to === at.parentNode ? at : null, host);
}
function joinLines(src, to, before, host, after = null) {
  let last = before ? before.previousSibling : lastOf(to);
  while (last && last.nodeType === 1 && last.lastChild && !isBlock(last)) last = last.lastChild;
  if (last && last.nodeName === 'BR') last.remove();
  const list = texts(to).filter(t => !before || before.compareDocumentPosition(t) & 2), t = list[list.length - 1];
  const caret = t ? [t, t.length] : [to, before ? [...to.childNodes].indexOf(before) : to.childNodes.length];
  const rest = before && besides(before, 'nextSibling');
  moveLine(src, after, to, before, host);
  // Beside other inline content the line stays one.
  if (rest && rest.isConnected && !isBlock(rest) && rest.nodeName !== 'BR' && !(before.isConnected)) to.insertBefore(I.make('br'), rest);
  keepLine(to);
  return caret;
}
// Join the line after `block` to it (Delete at its end); false: there is none.
function joinWithNext(block, host) {
  if (FIXED.test(block.nodeName)) return false;
  let at = block, next;
  while (!(next = besides(at, 'nextSibling'))) { at = at.parentNode; if (at === host || FIXED.test(at.nodeName)) return false; }
  if (next.nodeName === 'HR') { next.remove(); return true; }
  if (FIXED.test(next.nodeName)) return false;
  while (at.nextSibling !== next) at.nextSibling.remove();
  if (isBlock(next)) joinLines(next, block, null, host); else joinLines(at.parentNode, block, null, host, at);
  return true;
}
// Spaces around an edit all render: of a run every other one is a no-break
// space, and so is one at the end of its text; a single one between words is
// a plain space. (`typed`: whatever is there is to show.)
function evenSpaces(node, off, typed = false) {
  if (node.nodeType !== 3) {
    // (The texts on both sides of a place between nodes.)
    const [before, after] = [node.childNodes[off - 1], node.childNodes[off]];
    if (before && before.nodeType === 3) evenSpaces(before, before.length);
    if (after && after.nodeType === 3) evenSpaces(after, 0);
    return;
  }
  if (!/^(normal|nowrap|pre-line)$/.test(lookOf(node.parentNode, 'white-space'))) return;
  const d = node.data, space = k => d[k] === ' ' || d[k] === '\u00a0';
  let a = off, b = off;
  while (a > 0 && space(a - 1)) a--;
  while (b < d.length && space(b)) b++;
  if (a === b) return;
  // Plain ones at the start or end of the line never showed.
  const edge = (from, to, way) => {
    if (from === to || d.slice(from, to).includes('\u00a0')) return from === to;
    for (let e = node; !isBlock(e); e = e.parentNode) if (besides(e, way)) return false;
    return true;
  };
  if (!typed && (a === off || a === 0 && edge(a, off, 'previousSibling')) && (b === off || b === d.length && edge(off, b, 'nextSibling'))) return;
  const text = n => n && n.nodeType === 3 && n.length > 0;
  const last = b === d.length && !text(node.nextSibling);
  const run = b - a === 1 && (a > 0 || text(node.previousSibling)) && !last ? ' ' : '\u00a0 '.repeat((b - a + 1) >> 1).slice(0, b - a - last) + (last ? '\u00a0' : '');
  if (d.slice(a, b) !== run) {
    const r = range();
    const at = r && r.startContainer === node ? r.startOffset : -1;
    node.replaceData(a, b - a, run);
    if (at >= 0 && r.collapsed) caret(node, at);
  }
}
// Undo: per host, snapshots of its markup and selection (child-index
// paths) taken before each edit; consecutive typing is one step.
const HISTORY = new WeakMap();
const pathOf = (n, host) => { const p = []; while (n !== host) { const parent = n.parentNode; if (!parent) return null; p.unshift([...parent.childNodes].indexOf(n)); n = parent; } return p; };
const nodeAt = (host, p) => p.reduce((n, k) => n && n.childNodes[k], host);
function snapshot(host) {
  const r = range();
  return { html: host.innerHTML, sel: r && [pathOf(r.startContainer, host), r.startOffset, pathOf(r.endContainer, host), r.endOffset] };
}
function restore(host, s) {
  I.replaceChildrenWith(host[I.ID], () => N.setInnerHTML(host[I.ID], s.html));
  const a = s.sel && s.sel[0] && nodeAt(host, s.sel[0]), b = s.sel && s.sel[2] && nodeAt(host, s.sel[2]);
  if (a && b) sel().setBaseAndExtent(a, s.sel[1], b, s.sel[3]); else caret(host, 0);
}
function record(host, command) {
  let h = HISTORY.get(host);
  if (!h) HISTORY.set(host, h = { undo: [], redo: [], last: null });
  // Consecutive typing, and the updates of one IME composition, are one step.
  if (!((command === 'insertText' || command === 'insertCompositionText') && h.last === command)) {
    h.undo.push(snapshot(host));
    if (h.undo.length > 100) h.undo.shift();
  }
  h.last = command;
  h.redo.length = 0;
}
function undoStep(host, undo) {
  const h = HISTORY.get(host);
  const from = h && (undo ? h.undo : h.redo);
  if (!from || !from.length) return false;
  (undo ? h.redo : h.undo).push(snapshot(host));
  restore(host, from.pop());
  h.last = null;
  return true;
}
function insertText(r, host, data) {
  const first = r.startContainer;
  if (!r.collapsed && first.nodeType !== 3) {
    // The text it starts with, for its format.
    const at = first.childNodes[r.startOffset];
    const t = at && (at.nodeType === 3 ? at : texts(at)[0]);
    if (at && t && !isBlock(at)) { const end = [r.endContainer, r.endOffset]; r = document.createRange(); r.setStart(t, 0); r.setEnd(...end); }
  }
  if (!r.collapsed && r.startContainer.nodeType === 3 && r.startOffset < r.startContainer.length && blockOf(r.startContainer, host) === blockOf(r.endContainer, host)) {
    // Its new text goes before what is deleted.
    const t = r.startContainer, o = r.startOffset;
    t.insertData(o, data);
    const rest = document.createRange();
    rest.setStart(t, o + data.length);
    rest.setEnd(r.endContainer, r.endOffset);
    deleteRange(rest, host);
    evenSpaces(t, o, true);
    evenSpaces(t, o + data.length, true);
    caret(t, o + data.length);
    return;
  }
  if (!r.collapsed) { const [n, o] = deleteRange(r, host); r = document.createRange(); r.setStart(n, o); r.collapse(true); }
  let node = r.startContainer, off = r.startOffset;
  if (node.nodeType !== 3) {
    const before = node.childNodes[off - 1], after = node.childNodes[off];
    if (before && before.nodeType === 3) { node = before; off = before.length; }
    else if (after && after.nodeType === 3) { node = after; off = 0; }
    else {
      const t = document.createTextNode('');
      node.insertBefore(t, after || null);
      // A placeholder `<br>` of an empty line goes once there is text.
      if (after && after.nodeName === 'BR' && !after.nextSibling) after.remove();
      node = t; off = 0;
    }
  }
  node.insertData(off, data);
  dropPlaceholder(node, host);
  evenSpaces(node, off, true);
  evenSpaces(node, off + data.length, true);
  caret(node, off + data.length);
}
function insertParagraph(r, host) {
  if (!r.collapsed) { const [n, o] = deleteRange(r, host); r = document.createRange(); r.setStart(n, o); r.collapse(true); }
  const block = blockOf(r.startContainer, host);
  const tail = document.createRange();
  tail.setStart(r.startContainer, r.startOffset);
  tail.setEnd(block, block.childNodes.length);
  const frag = tail.extractContents();
  const fresh = block === host || /^(H[1-6])$/.test(block.nodeName) && !frag.textContent.length ? I.make(separator) : block.cloneNode(false);
  if (fresh.hasAttribute && fresh.hasAttribute('id')) fresh.removeAttribute('id');
  fresh.appendChild(frag);
  dropEmptyTexts(fresh);
  dropEmptyTexts(block);
  // An empty new line keeps the inline formatting the caret was in
  // (`<div><b><br></b></div>`), the caret inside it.
  let inner = fresh;
  if (!fresh.textContent.length) {
    while (inner.lastElementChild && !isBlock(inner.lastElementChild) && inner.lastElementChild.nodeName !== 'BR') inner = inner.lastElementChild;
    if (!fresh.querySelector('br')) inner.appendChild(I.make('br'));
  }
  if (block === host) host.appendChild(fresh);
  else { block.parentNode.insertBefore(fresh, block.nextSibling); keepLine(block); }
  const first = texts(fresh)[0];
  if (first && first.length) caret(first, 0); else caret(inner, 0);
}
function insertLineBreak(r, host) {
  if (!r.collapsed) { const [n, o] = deleteRange(r, host); r = document.createRange(); r.setStart(n, o); r.collapse(true); }
  const br = I.make('br');
  r.insertNode(br);
  // At the end of a block a second `<br>` gives the new line its height.
  const block = blockOf(br, host);
  const after = document.createRange();
  after.setStartAfter(br);
  after.setEnd(block, block.childNodes.length);
  if (!after.toString().length && !(br.nextSibling && br.nextSibling.nodeName === 'BR')) br.parentNode.insertBefore(I.make('br'), br.nextSibling);
  caret(br.parentNode, [...br.parentNode.childNodes].indexOf(br) + 1);
}
// The markup `html` in place of the selection.
function insertHTML(r, host, html) {
  if (!r.collapsed) { const [n, o] = deleteRange(r, host); r = document.createRange(); r.setStart(n, o); r.collapse(true); }
  const frag = r.createContextualFragment(html), last = frag.lastChild;
  if (!last) return;
  // (A line that only had its placeholder.)
  const block = blockOf(r.startContainer, host);
  if (!block.textContent.length && block.childNodes.length === 1 && block.firstChild.nodeName === 'BR') { block.firstChild.remove(); r = document.createRange(); r.setStart(block, 0); r.collapse(true); }
  // Blocks do not go into a paragraph.
  if (block !== host && [...frag.childNodes].some(isBlock)) {
    const tail = document.createRange();
    tail.setStart(r.startContainer, r.startOffset);
    tail.setEnd(block, block.childNodes.length);
    const rest = block.cloneNode(false);
    rest.appendChild(tail.extractContents());
    block.after(frag);
    if (rest.textContent.length) last.after(rest);
    if (!block.textContent.length && !block.querySelector('img,input,video,iframe')) block.remove();
  } else r.insertNode(frag);
  dropEmptyTexts(host);
  if (last.nodeType === 3) caret(last, last.length);
  else if (isBlock(last)) { const t = texts(last).pop(); if (t) caret(t, t.length); else caret(last, last.childNodes.length); }
  else caret(last.parentNode, [...last.parentNode.childNodes].indexOf(last) + 1);
}
// The outermost blocks of `host` the range touches; loose inline content
// becomes a block first.
function lines(r, host) {
  const top = n => { while (n.parentNode && n.parentNode !== host) n = n.parentNode; return n; };
  const kids = [...host.childNodes];
  let from = kids.indexOf(r.startContainer === host ? kids[Math.min(r.startOffset, kids.length - 1)] : top(r.startContainer));
  let to = kids.indexOf(r.endContainer === host ? kids[Math.max(0, r.endOffset - 1)] : top(r.endContainer));
  if (from < 0) { const div = I.make('div'); div.appendChild(I.make('br')); host.appendChild(div); return [div]; }
  to = Math.max(from, to);
  while (from > 0 && !isBlock(kids[from]) && !isBlock(kids[from - 1]) && kids[from - 1].nodeName !== 'BR') from--;
  while (to + 1 < kids.length && !isBlock(kids[to]) && kids[to].nodeName !== 'BR' && !isBlock(kids[to + 1])) to++;
  const out = [];
  let open = null;
  for (const n of kids.slice(from, to + 1)) {
    if (isBlock(n)) { out.push(n); open = null; continue; }
    if (!open) { open = I.make(separator); n.before(open); out.push(open); }
    if (n.nodeName === 'BR' && open.hasChildNodes()) { n.remove(); open = null; } else open.appendChild(n);
  }
  return out;
}
// The innermost blocks the range touches; loose inline content of `host`
// becomes a block first.
function innerLines(r, host) {
  const out = new Set();
  for (const top of lines(r, host)) {
    const found = texts(top).filter(t => /[^ \t\n\r]/.test(t.data) && r.intersectsNode(t)).map(t => blockOf(t, host));
    if (!found.length) { let e = r.startContainer; e = blockOf(top.contains(e) ? e : top, host); found.push(e === host ? top : e); }
    for (const b of found) out.add(b === host ? top : b);
  }
  return [...out];
}
const rename = (e, tag) => { const to = I.make(tag); while (e.firstChild) to.appendChild(e.firstChild); e.replaceWith(to); return to; };
// Keep the selection over a change of the elements around its texts.
function keepSelection(r, change) {
  const at = [r.startContainer, r.startOffset, r.endContainer, r.endOffset];
  change();
  // (An element may have fewer children now.)
  const within = (n, o) => Math.min(o, n.nodeType === 1 ? n.childNodes.length : n.length);
  if (at[0].isConnected && at[2].isConnected) sel().setBaseAndExtent(at[0], within(at[0], at[1]), at[2], within(at[2], at[3]));
}
function toggleList(r, host, tag) {
  keepSelection(r, () => {
    const blocks = lines(r, host);
    if (blocks.every(b => b.localName === tag)) {
      for (const list of blocks) {
        const items = [...list.children];
        items.forEach((li, k) => { if (k || (list.previousSibling && !isBlock(list.previousSibling))) list.before(I.make('br')); list.before(...li.childNodes); });
        if (list.nextSibling && !isBlock(list.nextSibling)) list.before(I.make('br'));
        list.remove();
      }
      return;
    }
    const list = I.make(tag);
    blocks[0].before(list);
    for (const b of blocks) {
      if (/^(ul|ol)$/.test(b.localName)) { while (b.firstChild) list.appendChild(b.firstChild); b.remove(); } else list.appendChild(rename(b, 'li'));
    }
  });
}
const styleOf = n => G.getComputedStyle(n.nodeType === 1 ? n : n.parentNode);
// The texts of the range, those at its ends that have some of it.
const textsIn = (r, host) => (r.collapsed ? [] : texts(host).filter(t => t.length && r.intersectsNode(t) && !(t === r.startContainer && r.startOffset === t.length) && !(t === r.endContainer && r.endOffset === 0)));
// `f` of each of these texts, cut to what is selected; they stay selected.
function eachText(r, host, f) {
  const parts = textsIn(r, host);
  if (!parts.length) return false;
  const { startContainer, startOffset, endContainer, endOffset } = r;
  const done = parts.map(t => {
    const from = t === startContainer ? startOffset : 0, to = t === endContainer ? endOffset : t.length;
    if (to < t.length) t.splitText(to);
    return from > 0 ? t.splitText(from) : t;
  });
  for (const t of done) f(t);
  const end = done[done.length - 1];
  sel().setBaseAndExtent(done[0], 0, end, end.length);
  return true;
}
// Put `t` in `el`, or in the same element its neighbour just got.
function wrapText(t, el) {
  const last = t.previousSibling;
  if (last && last.nodeType === 1 && el.isEqualNode(last.cloneNode(false))) last.appendChild(t);
  else { t.replaceWith(el); el.appendChild(t); }
}
const wrapTexts = (r, host, make) => eachText(r, host, t => wrapText(t, make()));
// Split `el` so that of what it holds only the branch with `n` stays in it.
function isolate(n, el) {
  for (; n !== el; n = n.parentNode) {
    const p = n.parentNode;
    if (n.previousSibling) { const c = p.cloneNode(false); p.before(c); while (p.firstChild !== n) c.append(p.firstChild); }
    if (n.nextSibling) { const c = p.cloneNode(false); p.after(c); while (n.nextSibling) c.append(n.nextSibling); }
  }
}
// The text styles commands give: the elements that have them, the property,
// and what takes it away. `made`: the element for it (or, with
// `styleWithCSS`, a `<span>`).
const INLINE = {
  bold: { tags: 'b,strong', css: 'font-weight', on: 'bold', off: 'normal', tag: 'b' },
  italic: { tags: 'i,em', css: 'font-style', on: 'italic', off: 'normal', tag: 'i' },
  underline: { tags: 'u', css: 'text-decoration-line', on: 'underline', tag: 'u' },
  strikethrough: { tags: 's,strike,del', css: 'text-decoration-line', on: 'line-through', tag: 'strike' },
  subscript: { tags: 'sub', not: 'sup', css: 'vertical-align', on: 'sub', tag: 'sub' },
  superscript: { tags: 'sup', not: 'sub', css: 'vertical-align', on: 'super', tag: 'sup' },
  forecolor: { css: 'color', attr: 'color' },
  backcolor: { css: 'background-color' },
  fontname: { css: 'font-family', attr: 'face' },
  fontsize: { css: 'font-size', attr: 'size' },
};
INLINE.hilitecolor = INLINE.backcolor;
const COMMAND_OF = { formatBold: 'bold', formatItalic: 'italic', formatUnderline: 'underline', formatStrikeThrough: 'strikethrough' };
const SIZES = ['x-small', 'small', 'medium', 'large', 'x-large', 'xx-large', 'xxx-large'];
// How the next text typed at the caret is to look: [command, value] each.
let withCss = false, separator = 'div', typing = null;
const typingNow = () => { const r = typing && range(); return r && r.collapsed && r.startContainer === typing.node && r.startOffset === typing.offset ? typing.styles : (typing = null); };
function applyInline(r, host, name, value) {
  const how = INLINE[name], toggles = !!how.on;
  if (name === 'fontsize') {
    const m = /^\s*([+-]?)(\d+)/.exec(value);
    if (!m) return false;
    value = String(Math.max(1, Math.min(7, (m[1] === '+' ? 3 : m[1] === '-' ? 3 - 2 * +m[2] : 0) + +m[2])));
  } else if (!toggles && name !== 'fontname') {
    if (!G.CSS.supports('color', value)) return false;
  } else if (!toggles && !value) return false;
  if (r.collapsed) {
    const styles = new Map(typingNow() || []);
    if (toggles) value = !(styles.has(name) ? styles.get(name) : has(name, r.startContainer));
    styles.set(name, value);
    typing = { node: r.startContainer, offset: r.startOffset, styles };
    return true;
  }
  const on = toggles ? (typeof value === 'boolean' ? value : !textsIn(r, host).every(t => has(name, t))) : true;
  const make = () => {
    const css = withCss || (!how.tag && !how.attr), el = I.make(css ? 'span' : how.tag || 'font');
    if (css) el.style.setProperty(how.css, how.on || (name === 'fontsize' ? SIZES[value - 1] : value));
    else if (how.attr) I.setAttr(el[ID], how.attr, name === 'forecolor' ? hexColor(value) : value);
    return el;
  };
  return eachText(r, host, t => {
    // What gives it another one goes, around this text only.
    if (toggles && has(name, t) === on) return;
    const gives = e => (toggles ? e.matches(on ? how.not : how.tags) : how.attr && e.localName === 'font' && N.getAttr(e[ID], how.attr) !== null) || (e.style && e.style.getPropertyValue(how.css) !== '' && !isBlock(e));
    const rivals = toggles && on && !how.not ? [] : (() => { const out = []; for (let e = t.parentNode; e !== host && e; e = e.parentNode) if (e.nodeType === 1 && !isBlock(e) && gives(e)) out.push(e); return out; })();
    for (const e of rivals) {
      isolate(t, e);
      if (toggles && e.matches(on ? how.not : how.tags)) { const span = e.style.length > 0 && I.make('span'); if (span) { I.setAttr(span[ID], 'style', N.getAttr(e[ID], 'style')); span.append(...e.childNodes); e.replaceWith(span); } else e.replaceWith(...e.childNodes); continue; }
      if (how.attr && e.localName === 'font') I.removeAttr(e[ID], how.attr);
      e.style.removeProperty(how.css);
      if (!e.style.length) I.removeAttr(e[ID], 'style');
      if (!e.attributes.length && /^(span|font)$/.test(e.localName)) e.replaceWith(...e.childNodes);
    }
    const alone = t.parentNode, el = on && make();
    if (on && el.localName === 'span' && alone.localName === 'span' && alone !== host && alone.childNodes.length === 1) alone.style.setProperty(how.css, el.style.getPropertyValue(how.css));
    else if (on) wrapText(t, el);
    else if (how.off && has(name, t)) { const span = I.make('span'); span.style.setProperty(how.css, how.off); wrapText(t, span); }
  });
}
// Text put before the caret `r` gets the styles chosen for it.
function styleTyped(host, styles, node, from) {
  const at = range();
  const r = document.createRange();
  r.setStart(node, from); r.setEnd(at.startContainer, at.startOffset);
  sel().removeAllRanges(); sel().addRange(r);
  for (const [name, value] of styles) applyInline(sel().getRangeAt(0).cloneRange(), host, name, value);
  sel().collapseToEnd();
}
// Commands only `execCommand` has: `false` when there is nothing to do.
const ALIGNED = { justifyleft: 'left', justifycenter: 'center', justifyright: 'right', justifyfull: 'justify' };
const FORMAT_BLOCKS = /^(address|article|aside|blockquote|dd|div|dl|dt|footer|h[1-6]|header|hgroup|main|nav|p|pre|section)$/;
const FORMATTED = 'b,strong,i,em,u,s,strike,del,font,span,big,small,sub,sup,code,mark';
const RICH = {
  inserthtml: ['', (r, host, v) => { insertHTML(r, host, v); return true; }],
  insertimage: ['', (r, host, v) => { if (!v) return false; const img = I.make('img'); I.setAttr(img[ID], 'src', v); insertHTML(r, host, img.outerHTML); return true; }],
  inserthorizontalrule: ['', (r, host) => { insertHTML(r, host, '<hr>'); return true; }],
  createlink: ['insertLink', (r, host, v) => v !== '' && wrapTexts(r, host, () => { const a = I.make('a'); I.setAttr(a[ID], 'href', v); return a; })],
  unlink: ['', (r, host) => {
    const links = [...host.querySelectorAll('a[href]')].filter(a => r.intersectsNode(a));
    keepSelection(r, () => { for (const a of links) a.replaceWith(...a.childNodes); });
    return links.length > 0;
  }],
  formatblock: ['', (r, host, v) => {
    const tag = v.replace(/^<|>$/g, '').toLowerCase();
    if (!FORMAT_BLOCKS.test(tag)) return false;
    keepSelection(r, () => {
      let last = null;
      for (const b of innerLines(r, host)) {
        // (Lines next to each other become one block.)
        if (last && b.previousSibling === last && FORMAT_BLOCKS.test(b.localName)) { last.append(I.make('br'), ...b.childNodes); b.remove(); }
        else if (b.localName === tag) last = b;
        else if (FORMAT_BLOCKS.test(b.localName)) last = rename(b, tag);
        else { last = I.make(tag); last.append(...b.childNodes); b.append(last); }
      }
    });
    return true;
  }],
  insertunorderedlist: ['insertUnorderedList', (r, host) => { toggleList(r, host, 'ul'); return true; }],
  insertorderedlist: ['insertOrderedList', (r, host) => { toggleList(r, host, 'ol'); return true; }],
  indent: ['formatIndent', (r, host) => { keepSelection(r, () => { const all = lines(r, host), q = I.make('blockquote'); q.setAttribute('style', 'margin: 0 0 0 40px; border: none; padding: 0px;'); all[0].before(q); q.append(...all); }); return true; }],
  outdent: ['formatOutdent', (r, host) => { const all = lines(r, host).filter(b => b.localName === 'blockquote'); keepSelection(r, () => { for (const q of all) q.replaceWith(...q.childNodes); }); return all.length > 0; }],
  forecolor: ['formatFontColor', (r, host, v) => applyInline(r, host, 'forecolor', v)],
  backcolor: ['formatBackColor', (r, host, v) => applyInline(r, host, 'backcolor', v)],
  fontname: ['formatFontName', (r, host, v) => applyInline(r, host, 'fontname', v)],
  fontsize: ['', (r, host, v) => applyInline(r, host, 'fontsize', v)],
  subscript: ['formatSubscript', (r, host) => applyInline(r, host, 'subscript')],
  superscript: ['formatSuperscript', (r, host) => applyInline(r, host, 'superscript')],
  removeformat: ['formatRemove', (r, host) => { keepSelection(r, () => { for (const e of [...host.querySelectorAll(FORMATTED)].filter(e => r.intersectsNode(e))) e.replaceWith(...e.childNodes); }); return true; }],
};
RICH.hilitecolor = RICH.backcolor;
for (const [name, side] of Object.entries(ALIGNED)) RICH[name] = ['formatJustify' + { left: 'Left', center: 'Center', right: 'Right', justify: 'Full' }[side], (r, host) => { keepSelection(r, () => { for (const b of innerLines(r, host)) b.style.textAlign = side; }); return true; }];
const colorText = v => { const e = I.make('span'); e.style.color = v; document.documentElement.append(e); const c = G.getComputedStyle(e).color; e.remove(); return c; };
function hexColor(v) {
  const probe = I.make('canvas').getContext('2d');
  probe.fillStyle = '#000000';
  probe.fillStyle = v;
  return probe.fillStyle;
}
// Run `command` (an `inputType`, plus `selectAll`) in the focused
// editing host; `false` when not applicable. `at`: where the caret goes
// in inserted composition text (UTF-16 units).
I.editCommand = (command, data, at) => {
  const r = range();
  if (!r) return false;
  // Drops: a word among words gets its spaces (Blink's smart replace); of
  // dropped markup only the images are taken, without any other attribute.
  const word = command === 'insertWordFromDrop';
  let images = null;
  if (command === 'insertImageFromDrop') {
    images = [...new I.ours.DOMParser().parseFromString(data, 'text/html').images].map(from => {
      const img = I.make('img');
      for (const a of ['src', 'alt', 'width', 'height']) if (N.getAttr(from[ID], a) !== null) I.setAttr(img[ID], a, a === 'src' ? from.src : N.getAttr(from[ID], a));
      return img;
    });
    data = '';
  }
  if (word || images) command = 'insertFromDrop';
  const host = hostOf(r.startContainer);
  if (!host || hostOf(r.endContainer) !== host) return false;
  if (command === 'selectAll') { sel().selectAllChildren(host); return true; }
  // Backspace at a block's start / Delete at its end joins the lines.
  if ((command === 'deleteContentBackward' || command === 'deleteWordBackward') && r.collapsed) {
    const block = blockOf(r.startContainer, host);
    if (block !== host && atBlockEdge(r, block, false)) {
      if (!fire(host, 'beforeinput', command, null, [r])) return true;
      record(host, command);
      const at = joinWithPrevious(block, host);
      if (!at) { HISTORY.get(host).undo.pop(); return true; }
      caret(at[0], at[1]);
      fire(host, 'input', command, null);
      return true;
    }
  }
  if ((command === 'deleteContentForward' || command === 'deleteWordForward') && r.collapsed) {
    const block = blockOf(r.startContainer, host);
    if (block !== host && atBlockEdge(r, block, true)) {
      if (!fire(host, 'beforeinput', command, null, [r])) return true;
      record(host, command);
      const keep = [r.startContainer, r.startOffset];
      if (!joinWithNext(block, host)) { HISTORY.get(host).undo.pop(); return true; }
      caret(keep[0].isConnected ? keep[0] : block, keep[0].isConnected ? keep[1] : 0);
      fire(host, 'input', command, null);
      return true;
    }
  }
  let target = r;
  if ((command === 'deleteContentBackward' || command === 'deleteContentForward' || command === 'deleteWordBackward' || command === 'deleteWordForward') && r.collapsed) {
    target = stepRange(r, host, command.endsWith('Forward'), command.startsWith('deleteWord'));
    if (!target) return true;
  }
  if (!fire(host, 'beforeinput', command, data, [target])) return true;
  if (!command.startsWith('history')) record(host, command);
  switch (command) {
    case 'insertText': case 'insertReplacementText': case 'insertFromPaste': case 'insertFromDrop': {
      let cur = range();
      if (images) {
        for (const img of images.reverse()) cur.insertNode(img);
        cur.collapse(false);
        caret(cur.startContainer, cur.startOffset);
        break;
      }
      let inserted = String(data ?? '');
      const near = cur.startContainer;
      if (word && near.nodeType === 3) {
        const joined = s => /^[\p{L}\p{N}]{2}$/u.test(s);
        if (joined(near.data.slice(0, cur.startOffset).slice(-1) + inserted.slice(0, 1))) inserted = ' ' + inserted;
        if (joined(inserted.slice(-1) + near.data.slice(cur.endOffset).slice(0, 1))) inserted += ' ';
      }
      const lines = inserted.replace(/\r\n?/g, '\n').split('\n');
      const styles = typingNow();
      lines.forEach((line, k) => {
        if (k) { insertParagraph(cur, host); cur = range(); }
        if (line) { insertText(cur, host, line); cur = range(); if (styles) { styleTyped(host, styles, cur.startContainer, Math.max(0, cur.startOffset - line.length)); cur = range(); } }
      });
      break;
    }
    case 'insertCompositionText': {
      // The composition (the selection) becomes `data`, kept in one text
      // node; an empty one just removes the old composition.
      if (data) {
        insertText(r, host, data);
        const end = range();
        if (at < data.length) caret(end.startContainer, end.startOffset - data.length + at);
      } else if (!r.collapsed) { const [n, o] = deleteRange(r, host); caret(n, o); }
      break;
    }
    case 'deleteContentBackward': case 'deleteContentForward': case 'deleteWordBackward': case 'deleteWordForward':
    case 'deleteByCut': case 'deleteContent': {
      if (target.collapsed) return true;
      const [n, o] = deleteRange(target, host);
      caret(n, o);
      break;
    }
    case 'insertParagraph': insertParagraph(r, host); break;
    case 'insertLineBreak': insertLineBreak(r, host); break;
    case 'historyUndo': case 'historyRedo': if (!undoStep(host, command === 'historyUndo')) return true; break;
    default:
      if (COMMAND_OF[command]) { const caretOnly = r.collapsed; if (!applyInline(r, host, COMMAND_OF[command]) || caretOnly) return true; break; }
      return false;
  }
  fire(host, 'input', command, /^insert(Text|FromPaste|FromDrop|ReplacementText|CompositionText)$/.test(command) ? data || null : null);
  return true;
};
const EXEC = { undo: 'historyUndo', redo: 'historyRedo', inserttext: 'insertText', delete: 'deleteContentBackward', forwarddelete: 'deleteContentForward', insertparagraph: 'insertParagraph', insertlinebreak: 'insertLineBreak', bold: 'formatBold', italic: 'formatItalic', underline: 'formatUnderline', strikethrough: 'formatStrikeThrough', selectall: 'selectAll', copy: 'copy', cut: 'cut' };
// The focused text control with a selection (else null), and the text selected.
function selectedText() {
  const f = document.activeElement;
  const control = f && (f.localName === 'textarea' || f.localName === 'input') && f.selectionStart != null ? f : null;
  return [control, control ? control.type === 'password' ? '' : control.value.slice(control.selectionStart, control.selectionEnd) : String(sel())];
}
// `copy` and `cut` by script, during a user's gesture: the page's own data
// from a canceled event, else the selected text.
function clipboardCommand(type) {
  if (!N.activation()[1]) return false;
  const [control, text] = selectedText(), r = range();
  const at = control || (r ? r.startContainer.nodeType === 1 ? r.startContainer : r.startContainer.parentNode : document.body);
  const ev = new I.ours.ClipboardEvent(type, { bubbles: true, cancelable: true, composed: true, clipboardData: I.clipboardData(type) });
  ev[EV].trusted = true;
  if (!I.dispatch(at || document, ev)) { I.clipboardCommit(ev); return true; }
  if (text === '' || !(I.F || (I.F = N.forms())).writeClipboard(text)) return false;
  if (type === 'copy') return true;
  if (!control) return I.editCommand('deleteByCut', null);
  if (control.readOnly || control.disabled) return false;
  control.setRangeText('', control.selectionStart, control.selectionEnd, 'end');
  const input = new I.ours.InputEvent('input', { bubbles: true, composed: true, inputType: 'deleteByCut' });
  input[EV].trusted = true;
  I.dispatch(control, input);
  return true;
}
// Commands with a text control focused go to it. They edit its text and
// nothing else: it has no lists, links or colors.
const focusedControl = () => { const f = document.activeElement; return f && (f.localName === 'textarea' || (f.localName === 'input' && /^(text|search|url|tel|email|password|number)$/.test(f.type))) ? f : null; };
const controlForms = () => I.F || (I.F = N.forms());
// The `inputType` of a command there; null: it is not enabled.
function controlCommand(f, name) {
  const [editable, undo, redo] = controlForms().edits(f[I.ID]);
  if (name === 'selectall') return 'selectAll';
  if (!editable) return null;
  switch (name) {
    case 'undo': return undo ? 'historyUndo' : null;
    case 'redo': return redo ? 'historyRedo' : null;
    case 'inserttext': case 'inserthtml': return 'insertText';
    case 'delete': case 'forwarddelete': return EXEC[name];
    case 'insertparagraph': case 'insertlinebreak': return f.localName === 'textarea' ? EXEC[name] : null;
    default: return null;
  }
}
function editControl(f, name, value) {
  const kind = controlCommand(f, name);
  if (!kind) return false;
  if (kind === 'selectAll') { f.select(); return true; }
  const text = name === 'inserthtml' ? new I.ours.DOMParser().parseFromString(value, 'text/html').body.textContent : /^insert(Paragraph|LineBreak)$/.test(kind) ? '\n' : value;
  if (controlForms().edit(f[I.ID], kind, text)) {
    const ev = new I.ours.InputEvent('input', { bubbles: true, composed: true, inputType: kind, data: kind === 'insertText' ? text : null });
    ev[EV].trusted = true;
    I.dispatch(f, ev);
  }
  return true;
}
I.execCommand = (cmd, value) => {
  const name = String(cmd).toLowerCase();
  if (name === 'copy' || name === 'cut') return clipboardCommand(name);
  const control = focusedControl();
  if (control && !SETTINGS.test(name)) return editControl(control, name, String(value ?? ''));
  // (Settings, whatever is selected.)
  if (name === 'defaultparagraphseparator') { const v = String(value ?? '').toLowerCase(); if (v === 'div' || v === 'p') separator = v; return true; }
  if (name === 'stylewithcss' || name === 'usecss') { withCss = (String(value ?? '').toLowerCase() !== 'false') === (name === 'stylewithcss'); return true; }
  if (Object.hasOwn(RICH, name)) {
    const r = range(), host = r && hostOf(r.startContainer);
    if (!host || hostOf(r.endContainer) !== host) return false;
    // (The range goes with the changes.)
    const before = snapshot(host), text = String(value ?? ''), caretOnly = r.collapsed;
    if (!RICH[name][1](r, host, text)) return false;
    if (caretOnly && Object.hasOwn(INLINE, name)) return true;
    record(host, name);
    HISTORY.get(host).undo.splice(-1, 1, before);
    fire(host, 'input', RICH[name][0], null);
    return true;
  }
  const c = Object.hasOwn(EXEC, name) ? EXEC[name] : null;
  if (!c) return false;
  if (c === 'selectAll' && !hostOf((range() || {}).startContainer)) { sel().selectAllChildren(document.body || document.documentElement); return true; }
  // (Not cancelable: no `beforeinput`.)
  scripted = true;
  try { return I.editCommand(c, c === 'insertText' ? String(value ?? '') : null); } finally { scripted = false; }
};
const SETTINGS = /^(defaultparagraphseparator|stylewithcss|usecss)$/;
I.queryCommandSupported = cmd => { const name = String(cmd).toLowerCase(); return Object.hasOwn(EXEC, name) || Object.hasOwn(RICH, name) || SETTINGS.test(name); };
// What `queryCommandEnabled` & co. say of `cmd`: states are those of all the
// text selected in an editing host, `mixed` when only some of it has one.
const lineOf = (n, line) => { for (let e = n; e && e.nodeType === 1; e = e.parentNode) if (I.styleOf(e).textDecorationLine.includes(line)) return true; return false; };
const STYLED = {
  bold: e => +I.styleOf(e).fontWeight >= 600,
  italic: e => I.styleOf(e).fontStyle !== 'normal',
  underline: e => lineOf(e, 'underline'),
  strikethrough: e => lineOf(e, 'line-through'),
  subscript: e => G.getComputedStyle(e).verticalAlign === 'sub',
  superscript: e => G.getComputedStyle(e).verticalAlign === 'super',
};
const has = (name, n) => STYLED[name](n.nodeType === 1 ? n : n.parentNode);
const alignment = e => {
  const { textAlign, direction } = G.getComputedStyle(e), to = textAlign.replace('-webkit-', '');
  return to === 'start' ? (direction === 'rtl' ? 'right' : 'left') : to === 'end' ? (direction === 'rtl' ? 'left' : 'right') : to;
};
// What a command would set, as it is at the start of the selection.
const VALUES = {
  forecolor: e => G.getComputedStyle(e).color,
  backcolor: e => { for (; e && e.nodeType === 1; e = e.parentNode) { const c = G.getComputedStyle(e).backgroundColor; if (c !== 'rgba(0, 0, 0, 0)') return c; } return 'rgba(0, 0, 0, 0)'; },
  fontname: e => G.getComputedStyle(e).fontFamily,
  fontsize: e => { const px = parseFloat(G.getComputedStyle(e).fontSize), at = [10, 13, 16, 18, 24, 32, 48]; let i = 0; while (i < 6 && px * 2 >= at[i] + at[i + 1]) i++; return String(i + 1); },
  formatblock: (e, r, host) => {
    const all = textsIn(r, host), last = all[all.length - 1] || r.endContainer;
    let b = all[0] || r.startContainer;
    while (b && b !== host && !(b.nodeType === 1 && FORMAT_BLOCKS.test(b.localName) && b.contains(last))) b = b.parentNode;
    return b && b !== host ? b.localName : '';
  },
};
I.queryCommand = (cmd, doc) => {
  const name = String(cmd).toLowerCase(), out = { enabled: false, state: false, mixed: false, value: '' };
  if (doc !== document || !I.queryCommandSupported(name)) return out;
  const control = SETTINGS.test(name) ? null : focusedControl();
  if (control && name !== 'copy' && name !== 'cut') { out.enabled = controlCommand(control, name) !== null; return out; }
  const r = range(), host = r && hostOf(r.startContainer), styled = STYLED[name];
  if (name === 'selectall') out.enabled = true;
  else if (name === 'copy' || name === 'cut') out.enabled = selectedText()[1] !== '' && (name === 'copy' || !!host || selectedText()[0] !== null);
  else if (name === 'undo' || name === 'redo') { const h = host && HISTORY.get(host); out.enabled = !!h && h[name].length > 0; }
  else out.enabled = !!host || SETTINGS.test(name);
  if (name === 'defaultparagraphseparator') out.value = separator;
  if (name === 'stylewithcss') { out.state = withCss; }
  if (!host) return out;
  const chosen = r.collapsed && typingNow(), at = textsIn(r, host)[0] || r.startContainer, start = at.nodeType === 1 ? at : at.parentNode;
  if (styled) {
    const nodes = textsIn(r, host);
    if (!nodes.length) nodes.push(r.startContainer);
    const having = nodes.filter(n => has(name, n)).length;
    out.state = chosen && chosen.has(name) ? chosen.get(name) : having === nodes.length;
    out.mixed = having > 0 && having < nodes.length;
    out.value = String(out.state);
  } else if (Object.hasOwn(ALIGNED, name)) {
    out.value = alignment(start);
    out.state = out.value === ALIGNED[name];
  } else if (/^insert(un)?orderedlist$/.test(name)) {
    const list = start.closest('ul,ol');
    out.state = !!list && list !== host && host.contains(list) && list.localName === (name === 'insertorderedlist' ? 'ol' : 'ul');
    out.value = String(out.state);
  } else if (Object.hasOwn(VALUES, name)) out.value = chosen && chosen.has(name) && name !== 'fontsize' ? name === 'fontname' ? chosen.get(name) : colorText(chosen.get(name)) : chosen && chosen.has(name) ? chosen.get(name) : VALUES[name](start, r, host);
  return out;
};
({});
}
