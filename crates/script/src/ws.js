//# chunk ws
'use strict';
{
const { I, N } = this;
I.loadChunk('net');
I.loadChunk('url');
const { KEY, Event, EventTarget, MessageEvent, domErr, defineProps, evClass, dispatch } = I;
const G = globalThis;
const S = N.ws();
const wsById = new Map();
const esById = new Map();
const CONNECTING = 0, OPEN = 1, CLOSING = 2, CLOSED = 3;
const ES_CLOSED = 2;
const CloseEvent = evClass(Event, 'CloseEvent', { code: 0, reason: '', wasClean: false });
const urlClass = () => { if (!I.ours.URL) I.loadChunk('url'); return I.ours.URL; };
function utf8Len(s) {
  let n = 0;
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i);
    if (c < 0x80) n += 1;
    else if (c < 0x800) n += 2;
    else if (c >= 0xD800 && c <= 0xDBFF && i + 1 < s.length) { n += 4; i++; }
    else n += 3;
  }
  return n;
}
function socketURL(input) {
  let u;
  try { u = new (urlClass())(String(input), (G.document ? G.document.baseURI : G.location.href)); } catch (_) { throw domErr('SyntaxError', "Failed to construct 'WebSocket': The URL '" + input + "' is invalid."); }
  if (u.protocol === 'http:') u.protocol = 'ws:';
  else if (u.protocol === 'https:') u.protocol = 'wss:';
  else if (u.protocol !== 'ws:' && u.protocol !== 'wss:') throw domErr('SyntaxError', "Failed to construct 'WebSocket': The URL's scheme must be either 'http', 'https', 'ws', or 'wss'.");
  if (u.hash) throw domErr('SyntaxError', "Failed to construct 'WebSocket': The URL contains a fragment identifier ('" + u.hash + "'). Fragment identifiers are not allowed in WebSocket URLs.");
  return u;
}
function protocolList(protocols) {
  let list;
  if (protocols === undefined) return [];
  if (typeof protocols === 'string') list = [protocols];
  else {
    if (protocols === null || typeof protocols[Symbol.iterator] !== 'function') throw new TypeError("Failed to construct 'WebSocket': The provided value cannot be converted to a sequence.");
    list = [...protocols].map(String);
  }
  const seen = new Set();
  for (const p of list) {
    if (!/^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/.test(p)) throw domErr('SyntaxError', "Failed to construct 'WebSocket': The subprotocol '" + p + "' is invalid.");
    if (seen.has(p)) throw domErr('SyntaxError', "Failed to construct 'WebSocket': The subprotocol '" + p + "' is duplicated.");
    seen.add(p);
  }
  return list;
}
function dataBytes(data) {
  if (data instanceof Blob) return data[KEY].bytes;
  if (data instanceof ArrayBuffer) return new Uint8Array(data.slice(0));
  return new Uint8Array(data.buffer.slice(data.byteOffset, data.byteOffset + data.byteLength));
}
function forgetWS(k) {
  if (!k.id) return;
  S.forget(k.id);
  wsById.delete(k.id);
  k.id = 0;
}
function closeNow(ws, k, code, reason, clean) {
  k.state = CLOSED;
  forgetWS(k);
  dispatch(ws, new CloseEvent('close', { code, reason, wasClean: clean }));
}
class WebSocket extends EventTarget {
  constructor(url, protocols) {
    I.needArgs(arguments.length, 1, 'WebSocket');
    super();
    const k = { id: 0, state: CONNECTING, url: '', origin: '', protocol: '', extensions: '', binaryType: 'blob', queue: [], buffered: 0 };
    this[KEY] = k;
    const u = new (urlClass())(S.upgraded(socketURL(url).href));
    if (G.location.protocol === 'https:' && u.protocol === 'ws:' && !/^(localhost|.+\.localhost|127\.[\d.]+|\[::1\])\.?$/.test(u.hostname)) throw domErr('SecurityError', "Failed to construct 'WebSocket': An insecure WebSocket connection may not be initiated from a page loaded over HTTPS.");
    const list = protocolList(protocols);
    k.url = u.href;
    k.origin = u.protocol + '//' + u.host;
    let id;
    try { id = S.open(u.href, list.join(',')); }
    catch (_) {
      k.state = CLOSED;
      setTimeout(() => { dispatch(this, new Event('error')); dispatch(this, new CloseEvent('close', { code: 1006, reason: '', wasClean: false })); }, 0);
      return;
    }
    if (!id) { // refused by a policy
      k.state = CLOSED;
      setTimeout(() => dispatch(this, new Event('error')), 0);
      return;
    }
    k.id = id;
    wsById.set(id, this);
  }
  get url() { return this[KEY].url; }
  get readyState() { return this[KEY].state; }
  get bufferedAmount() { return this[KEY].buffered; }
  get extensions() { return this[KEY].extensions; }
  get protocol() { return this[KEY].protocol; }
  get binaryType() { return this[KEY].binaryType; }
  set binaryType(v) {
    v = String(v);
    if (v !== 'blob' && v !== 'arraybuffer') throw domErr('SyntaxError', "Failed to set the 'binaryType' property on 'WebSocket': The provided value '" + v + "' is not a valid enum value of type BinaryType.");
    this[KEY].binaryType = v;
  }
  send(data) {
    const k = this[KEY];
    if (!arguments.length) throw new TypeError("Failed to execute 'send' on 'WebSocket': 1 argument required, but only 0 present.");
    // Anything but a Blob or buffer is sent as its string (WebIDL's
    // USVString branch; Adobe's sends threw).
    if (!(data instanceof Blob || data instanceof ArrayBuffer || ArrayBuffer.isView(data))) data = String(data);
    if (k.state === CONNECTING) {
      if (typeof data === 'string') { k.queue.push({ binary: false, data }); k.buffered += utf8Len(data); return; }
      const bytes = dataBytes(data);
      k.queue.push({ binary: true, data: bytes });
      k.buffered += bytes.length;
      return;
    }
    if (k.state !== OPEN) throw domErr('InvalidStateError', "Failed to execute 'send' on 'WebSocket': WebSocket is already in CLOSING or CLOSED state.");
    if (typeof data === 'string') S.sendText(k.id, data);
    else S.sendBinary(k.id, dataBytes(data));
  }
  close(code, reason) {
    const k = this[KEY];
    if (k.state === CLOSED) return;
    if (code !== undefined) {
      code = Number(code);
      if (!Number.isInteger(code) || !(code === 1000 || (code >= 3000 && code <= 4999))) throw domErr('InvalidAccessError', "Failed to execute 'close' on 'WebSocket': The close code must be either 1000, or between 3000 and 4999. " + code + " is neither.");
    } else code = 1000;
    reason = reason === undefined ? '' : String(reason);
    if (utf8Len(reason) > 123) throw domErr('SyntaxError', "Failed to execute 'close' on 'WebSocket': The close reason must not be greater than 123 UTF-8 bytes.");
    if (k.state === CONNECTING) {
      k.state = CLOSING;
      S.close(k.id, code, reason);
      const ws = this;
      setTimeout(() => { if (k.state !== CLOSED) { dispatch(ws, new Event('error')); closeNow(ws, k, 1006, '', false); } }, 0);
      return;
    }
    if (k.state === OPEN) { k.state = CLOSING; S.close(k.id, code, reason); }
  }
}
Object.setPrototypeOf(WebSocket.prototype, I.handlerProxy);
Object.defineProperty(WebSocket.prototype, Symbol.toStringTag, { value: 'WebSocket', configurable: true });
defineProps(WebSocket, { CONNECTING, OPEN, CLOSING, CLOSED });
defineProps(WebSocket.prototype, { CONNECTING, OPEN, CLOSING, CLOSED });
I.wsOpen = (id, protocol, extensions) => {
  const ws = wsById.get(id); if (!ws) return;
  const k = ws[KEY];
  if (k.state !== CONNECTING) return;
  k.state = OPEN;
  k.protocol = protocol || '';
  k.extensions = extensions || '';
  dispatch(ws, new Event('open'));
  if (k.state !== OPEN) return;
  const queue = k.queue;
  k.queue = [];
  k.buffered = 0;
  for (const item of queue) {
    if (k.state !== OPEN) break;
    if (item.binary) S.sendBinary(k.id, item.data); else S.sendText(k.id, item.data);
  }
};
I.wsText = (id, text) => {
  const ws = wsById.get(id); if (!ws) return;
  const k = ws[KEY];
  if (k.state !== OPEN) return;
  const ev = new MessageEvent('message', { data: text, origin: k.origin, lastEventId: '' });
  I.evs(ev).trusted = true;
  dispatch(ws, ev);
};
I.wsBinary = (id, buffer) => {
  const ws = wsById.get(id); if (!ws) return;
  const k = ws[KEY];
  if (k.state !== OPEN) return;
  const data = k.binaryType === 'blob' ? new Blob([buffer]) : buffer;
  const ev = new MessageEvent('message', { data, origin: k.origin, lastEventId: '' });
  I.evs(ev).trusted = true;
  dispatch(ws, ev);
};
I.wsError = id => {
  const ws = wsById.get(id); if (!ws) return;
  if (ws[KEY].state === CLOSED) return;
  dispatch(ws, new Event('error'));
};
I.wsClose = (id, code, reason, wasClean) => {
  const ws = wsById.get(id); if (!ws) return;
  const k = ws[KEY];
  wsById.delete(id);
  k.id = 0;
  if (k.state === CLOSED) return;
  k.state = CLOSED;
  dispatch(ws, new CloseEvent('close', { code, reason, wasClean }));
};
class EventSource extends EventTarget {
  constructor(url, init) {
    super();
    const k = { id: 0, state: CONNECTING, url: '', origin: '', withCredentials: false };
    this[KEY] = k;
    let u;
    try { u = new (urlClass())(String(url), (G.document ? G.document.baseURI : G.location.href)); u = new (urlClass())(S.upgraded(u.href)); } catch (_) { throw domErr('SyntaxError', "Failed to construct 'EventSource': The URL '" + url + "' is invalid."); }
    if (u.protocol !== 'http:' && u.protocol !== 'https:') throw domErr('SyntaxError', "Failed to construct 'EventSource': The URL's scheme must be either 'http' or 'https'.");
    k.url = u.href;
    k.origin = u.origin;
    k.withCredentials = !!(init && init.withCredentials);
    if (G.location.protocol === 'https:' && u.protocol === 'http:') {
      k.state = ES_CLOSED;
      setTimeout(() => dispatch(this, new Event('error')), 0);
      return;
    }
    let id;
    try { id = S.sourceOpen(u.href, k.withCredentials); }
    catch (_) {
      k.state = ES_CLOSED;
      setTimeout(() => dispatch(this, new Event('error')), 0);
      return;
    }
    k.id = id;
    esById.set(id, this);
  }
  get url() { return this[KEY].url; }
  get readyState() { return this[KEY].state; }
  get withCredentials() { return this[KEY].withCredentials; }
  close() {
    const k = this[KEY];
    if (k.state === ES_CLOSED) return;
    k.state = ES_CLOSED;
    const id = k.id;
    k.id = 0;
    esById.delete(id);
    S.sourceClose(id);
  }
}
Object.setPrototypeOf(EventSource.prototype, I.handlerProxy);
Object.defineProperty(EventSource.prototype, Symbol.toStringTag, { value: 'EventSource', configurable: true });
defineProps(EventSource, { CONNECTING, OPEN, CLOSED: 2 });
defineProps(EventSource.prototype, { CONNECTING, OPEN, CLOSED: 2 });
I.esOpen = id => {
  const es = esById.get(id); if (!es) return;
  const k = es[KEY];
  if (k.state !== CONNECTING) return;
  k.state = OPEN;
  dispatch(es, new Event('open'));
};
I.esMessage = (id, event, data, lastEventId) => {
  const es = esById.get(id); if (!es) return;
  const k = es[KEY];
  if (k.state !== OPEN) return;
  dispatch(es, new MessageEvent(event || 'message', { data, origin: k.origin, lastEventId: lastEventId || '' }));
};
I.esError = id => {
  const es = esById.get(id); if (!es) return;
  const k = es[KEY];
  if (k.state === ES_CLOSED) return;
  k.state = CONNECTING;
  dispatch(es, new Event('error'));
};
I.esFatal = id => {
  const es = esById.get(id); if (!es) return;
  const k = es[KEY];
  esById.delete(id);
  k.id = 0;
  if (k.state === ES_CLOSED) return;
  k.state = ES_CLOSED;
  dispatch(es, new Event('error'));
};
I.lateHandlers(WebSocket, type => ' open message error close '.includes(` ${type} `));
I.lateHandlers(EventSource, type => ' open message error '.includes(` ${type} `));
({ WebSocket, EventSource, CloseEvent });
}
