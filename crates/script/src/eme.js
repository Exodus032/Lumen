//# chunk eme
'use strict';
{
// Encrypted Media Extensions with the standard's own key system,
// `org.w3.clearkey` (natives: `eme.rs`; frames are decrypted in lumen-media).
const { I, N } = this;
I.loadChunk('media');
const G = globalThis;
const { KEY, Event, EventTarget, dispatch, domErr, illegal, needArgs, defineProps, getters, evClass, addTask: task } = I;
const E = I.M.eme();
const CLEAR_KEY = 'org.w3.clearkey';
const text = bytes => { let s = ''; for (const b of bytes) s += String.fromCharCode(b); return s; };
const encode = bytes => N.btoa(text(bytes)).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
// Base64url without padding; `null`: it is something else.
const decode = s => (typeof s !== 'string' || !/^[\w-]*$/.test(s) || s.length % 4 === 1 ? null
  : Uint8Array.from(N.atob(s.replace(/-/g, '+').replace(/_/g, '/')), c => c.charCodeAt(0)));
const isObject = v => typeof v === 'object' && v !== null || typeof v === 'function';
const source = (v, what, n) => {
  if (v instanceof ArrayBuffer) return new Uint8Array(v).slice();
  if (ArrayBuffer.isView(v)) return new Uint8Array(v.buffer, v.byteOffset, v.byteLength).slice();
  throw new TypeError(`${what}parameter ${n} is not of type 'ArrayBuffer'.`);
};
// --- Web IDL of the configurations -------------------------------------------
const REQUIREMENTS = ['required', 'optional', 'not-allowed'];
const sequence = (v, at, each) => {
  if (!isObject(v)) throw new TypeError(at + 'The provided value cannot be converted to a sequence.');
  if (typeof v[Symbol.iterator] !== 'function') throw new TypeError(at + 'The object must have a callable @@iterator property.');
  return Array.from(v, each);
};
const dictionary = (v, type, at) => {
  if (v != null && !isObject(v)) throw new TypeError(`${at}The provided value is not of type '${type}'.`);
  return v ?? {};
};
// The members of dictionary `d` in Web IDL's order.
const read = (d, type, at, members) => {
  const out = {};
  for (const [name, convert, missing] of members) {
    const v = d[name];
    out[name] = v === undefined ? missing : convert(v, `${at}Failed to read the '${name}' property from '${type}': `);
  }
  return out;
};
const strings = (v, at) => sequence(v, at, String);
const requirement = (v, at) => {
  v = String(v);
  if (!REQUIREMENTS.includes(v)) throw new TypeError(`${at}The provided value '${v}' is not a valid enum value of type MediaKeysRequirement.`);
  return v;
};
const scheme = v => (v === null ? null : String(v));
const capabilities = (v, at) => sequence(v, at, c => read(dictionary(c, 'MediaKeySystemMediaCapability', at), 'MediaKeySystemMediaCapability', at,
  [['contentType', String, ''], ['encryptionScheme', scheme, null], ['robustness', String, '']]));
const configuration = (v, at) => read(dictionary(v, 'MediaKeySystemConfiguration', at), 'MediaKeySystemConfiguration', at, [
  ['audioCapabilities', capabilities, []], ['distinctiveIdentifier', requirement, 'optional'], ['initDataTypes', strings, []], ['label', String, ''],
  ['persistentState', requirement, 'optional'], ['sessionTypes', strings, ['temporary']], ['videoCapabilities', capabilities, []]]);
// --- What Clear Key does -----------------------------------------------------
const CODECS = { video: /^(vp8|vp0?9(\.[\w.]+)?|av01\.[\w.]+|(hvc1|hev1|avc[13])\.[\w.]+)$/, audio: /^(opus|vorbis|flac|mp4a\.[\w.]+)$/ };
// A type with codecs that says nothing else.
const playable = (kind, contentType) => {
  const type = /^\s*(\w+)\/(mp4|webm)\s*;\s*codecs\s*=\s*(?:"([^"]+)"|([\w.]+))\s*$/i.exec(contentType);
  if (!type || type[1].toLowerCase() !== kind) return false;
  return (type[3] ?? type[4]).split(',').every(c => CODECS[kind].test(c.trim())) && I.M.isTypeSupported(contentType);
};
const supported = kind => c => c.robustness === '' && [null, 'cenc', 'cbcs', 'cbcs-1-9'].includes(c.encryptionScheme) && playable(kind, c.contentType);
const select = c => {
  const initDataTypes = c.initDataTypes.filter(t => ['cenc', 'keyids', 'webm'].includes(t));
  if (c.initDataTypes.length && !initDataTypes.length) return null;
  // (It identifies nobody and stores nothing.)
  if (c.distinctiveIdentifier === 'required' || c.persistentState === 'required') return null;
  if (!c.sessionTypes.every(t => t === 'temporary')) return null;
  const { audioCapabilities: audio, videoCapabilities: video } = c;
  if (!audio.length && !video.length) return null;
  const audioCapabilities = audio.filter(supported('audio')), videoCapabilities = video.filter(supported('video'));
  if (audio.length && !audioCapabilities.length || video.length && !videoCapabilities.length) return null;
  return { audioCapabilities, distinctiveIdentifier: 'not-allowed', initDataTypes, label: c.label, persistentState: 'not-allowed', sessionTypes: c.sessionTypes, videoCapabilities };
};
class MediaKeySystemAccess { constructor() { illegal(); } }
const access = (keySystem, configurations) => {
  if (keySystem !== CLEAR_KEY) return null;
  for (const c of configurations) {
    const config = select(c);
    if (!config) continue;
    const a = Object.create(MediaKeySystemAccess.prototype);
    a[KEY] = config;
    return a;
  }
  return null;
};
getters(MediaKeySystemAccess.prototype, { keySystem() { return this[KEY] && CLEAR_KEY; } });
defineProps(MediaKeySystemAccess.prototype, {
  async createMediaKeys() {
    const keys = Object.create(MediaKeys.prototype);
    // `el`: the element that uses them.
    keys[KEY] = { id: E.create(), types: this[KEY].sessionTypes, sessions: 0, el: null };
    released.register(keys, keys[KEY].id);
    return keys;
  },
  getConfiguration() {
    const c = this[KEY], copy = list => list.map(m => ({ ...m }));
    return { ...c, audioCapabilities: copy(c.audioCapabilities), initDataTypes: [...c.initDataTypes], sessionTypes: [...c.sessionTypes], videoCapabilities: copy(c.videoCapabilities) };
  },
});
const released = new FinalizationRegistry(id => E.drop(id));
async function request(args) {
  const what = "Failed to execute 'requestMediaKeySystemAccess' on 'Navigator': ";
  needArgs(args.length, 2, 'requestMediaKeySystemAccess', 'Navigator');
  const keySystem = String(args[0]), configurations = sequence(args[1], what, c => configuration(c, what));
  if (!E.allowed()) throw domErr('SecurityError', what + 'requestMediaKeySystemAccess is disabled by permissions policy.');
  if (!keySystem) throw new TypeError(what + 'The keySystem parameter is empty.');
  if (!configurations.length) throw new TypeError(what + 'The supportedConfigurations parameter is empty.');
  const found = access(keySystem, configurations);
  if (!found) throw domErr('NotSupportedError', 'Unsupported keySystem or supportedConfigurations.');
  return found;
}
// `keySystemConfiguration` of `mediaCapabilities.decodingInfo()`: the access
// for `config`, its type and parts (`null`: not supported).
function capability(v, config, what) {
  const [source, parts] = config, type = 'MediaCapabilitiesKeySystemConfiguration', at = `${what}Failed to read the 'keySystemConfiguration' property from 'MediaDecodingConfiguration': `;
  const track = (t, from) => read(dictionary(t, 'KeySystemTrackConfiguration', from), 'KeySystemTrackConfiguration', from, [['encryptionScheme', scheme, null], ['robustness', String, '']]);
  if (v === null) throw new TypeError(`${at}The provided value is not of type '${type}'.`);
  const c = read(dictionary(v, type, at), type, at, [['audio', track], ['distinctiveIdentifier', requirement, 'optional'], ['initDataType', String, ''],
    ['keySystem', String], ['persistentState', requirement, 'optional'], ['sessionTypes', strings, ['temporary']], ['video', track]]);
  if (c.keySystem === undefined) throw new TypeError(`${at}Failed to read the 'keySystem' property from '${type}': Required member is undefined.`);
  if (!c.keySystem) throw new TypeError(what + 'The key system String is not valid.');
  if (source === 'webrtc') throw new TypeError(what + 'The keySystemConfiguration object cannot be set for webrtc MediaDecodingType.');
  for (const kind of ['audio', 'video']) if (c[kind] && !parts.some(p => p.kind === kind)) throw new TypeError(`${what}The keySystemConfiguration object contains ${kind === 'audio' ? 'an' : 'a'} ${kind} property but the root configuration has no ${kind} configuration.`);
  if (!E.allowed()) throw domErr('SecurityError', what + 'decodingInfo(): Creating MediaKeySystemAccess is disabled by feature policy.');
  const own = kind => parts.filter(p => p.kind === kind).map(p => ({ contentType: p.contentType, encryptionScheme: null, robustness: '', ...c[kind] }));
  return access(c.keySystem, [{ audioCapabilities: own('audio'), distinctiveIdentifier: c.distinctiveIdentifier, initDataTypes: c.initDataType ? [c.initDataType] : [],
    label: '', persistentState: c.persistentState, sessionTypes: c.sessionTypes, videoCapabilities: own('video') }]);
}
// --- MediaKeys ---------------------------------------------------------------
class MediaKeys { constructor() { illegal(); } }
defineProps(MediaKeys.prototype, {
  createSession(sessionType = 'temporary') {
    const what = "Failed to execute 'createSession' on 'MediaKeys': ", k = this[KEY];
    sessionType = String(sessionType);
    if (sessionType !== 'temporary' && sessionType !== 'persistent-license') throw new TypeError(`${what}The provided value '${sessionType}' is not a valid enum value of type MediaKeySessionType.`);
    if (!k.types.includes(sessionType)) throw domErr('NotSupportedError', what + 'Unsupported session type.');
    const s = Object.create(MediaKeySession.prototype), statuses = Object.create(MediaKeyStatusMap.prototype);
    statuses[KEY] = [];
    let close;
    // `keys`: the sessions keep them alive.
    s[KEY] = { keys: this, number: ++k.sessions, id: '', statuses, closed: new Promise(r => { close = r; }), close, used: false, callable: false, over: false };
    return s;
  },
  async setServerCertificate(serverCertificate) {
    const what = "Failed to execute 'setServerCertificate' on 'MediaKeys': ";
    if (!source(serverCertificate, what, 1).length) throw new TypeError(what + 'The serverCertificate parameter is empty.');
    // (Clear Key has no use for one.)
    return false;
  },
  async getStatusForPolicy(policy = {}) {
    const what = "Failed to execute 'getStatusForPolicy' on 'MediaKeys': ";
    const { minHdcpVersion } = read(dictionary(policy, 'MediaKeysPolicy', what), 'MediaKeysPolicy', what, [['minHdcpVersion', String, '']]);
    if (minHdcpVersion && !/^(1\.[0-4]|2\.[0-3])$/.test(minHdcpVersion)) throw new TypeError(what + 'Invalid HDCP version');
    return 'usable';
  },
});
// --- MediaKeyStatusMap -------------------------------------------------------
// `[KEY]`: `[key id, its bytes as text, status]` in the order of the bytes.
class MediaKeyStatusMap { constructor() { illegal(); } }
const found = (map, args, name) => {
  needArgs(args.length, 1, name, 'MediaKeyStatusMap');
  const id = text(source(args[0], `Failed to execute '${name}' on 'MediaKeyStatusMap': `, 1));
  return map[KEY].find(e => e[1] === id);
};
const buffer = bytes => bytes.slice().buffer;
getters(MediaKeyStatusMap.prototype, { size() { return this[KEY].length; } });
defineProps(MediaKeyStatusMap.prototype, {
  get(keyId) { const e = found(this, arguments, 'get'); return e && e[2]; },
  has(keyId) { return found(this, arguments, 'has') !== undefined; },
  entries() { return this[KEY].map(e => [buffer(e[0]), e[2]])[Symbol.iterator](); },
  forEach(callback, thisArg = undefined) {
    needArgs(arguments.length, 1, 'forEach', 'MediaKeyStatusMap');
    if (typeof callback !== 'function') throw new TypeError("Failed to execute 'forEach' on 'MediaKeyStatusMap': parameter 1 is not of type 'Function'.");
    for (const e of [...this[KEY]]) callback.call(thisArg, e[2], buffer(e[0]), this);
  },
  keys() { return this[KEY].map(e => buffer(e[0]))[Symbol.iterator](); },
  values() { return this[KEY].map(e => e[2])[Symbol.iterator](); },
});
Object.defineProperty(MediaKeyStatusMap.prototype, Symbol.iterator, { value: MediaKeyStatusMap.prototype.entries, writable: true, configurable: true });
// --- MediaKeySession ---------------------------------------------------------
class MediaKeySession extends EventTarget { constructor() { illegal(); } }
const method = name => `Failed to execute '${name}' on 'MediaKeySession': `;
const callable = (k, name) => {
  if (k.over) throw domErr('InvalidStateError', method(name) + 'The session is already closed.');
  if (!k.callable) throw domErr('InvalidStateError', method(name) + 'The session is not callable.');
};
const begin = (k, name) => {
  if (k.over) throw domErr('InvalidStateError', method(name) + 'The session is already closed.');
  if (k.used) throw domErr('InvalidStateError', method(name) + 'The session is already initialized.');
};
// The key system answers in a task of its own; what `answer` gives back runs
// in the one after it (events come behind the promise).
const later = answer => new Promise((resolve, reject) => task(() => {
  let next;
  try { next = answer(); } catch (e) { reject(e); return; }
  resolve();
  if (next) task(next);
}));
const fire = (s, e) => { e[I.EV].trusted = true; dispatch(s, e); };
const changed = s => () => fire(s, new Event('keystatuseschange'));
const shortened = s => (s.length > 64 ? s.slice(0, 64) + '...' : s);
const quoted = bytes => shortened(Array.from(bytes, b => (b === 34 || b === 92 ? '\\' + String.fromCharCode(b) : b < 32 || b > 126 ? '\\u' + b.toString(16).toUpperCase().padStart(4, '0') : String.fromCharCode(b))).join(''));
// The key ids that initialization data names.
const PSSH = '\x10\x77\xef\xec\xc0\xb2\x4d\x02\xac\xe3\x3c\x1e\x52\xe2\xfb\x4b';
function keyIds(type, data, what) {
  const fail = message => { throw new TypeError(what + message); };
  if (type === 'webm') return data.length > 512 ? fail('Initialization data for WebM is too long.') : [data];
  if (type === 'keyids') {
    if (data.some(b => b > 127)) fail('Non ASCII: ' + quoted(data));
    let json;
    try { json = JSON.parse(text(data)); } catch (_) { fail('Not valid JSON: ' + quoted(data)); }
    if (!isObject(json) || Array.isArray(json)) fail('Not valid JSON: ' + quoted(data));
    if (!Array.isArray(json.kids)) fail("Missing 'kids' parameter or not a list");
    return json.kids.map((kid, i) => {
      if (typeof kid !== 'string') fail(`'kids'[${i}] is not string.`);
      const id = decode(kid);
      if (!id) fail(`'kids'[${i}] is not valid base64url encoded. Value: ${shortened(kid)}`);
      if (!id.length || id.length > 512) fail(`'kids'[${i}] is not valid key ID. Length: ${id.length}`);
      return id;
    });
  }
  // `pssh` boxes: the first one of the common key system.
  const view = new DataView(data.buffer);
  let ids = null;
  for (let at = 0; at < data.length;) {
    const size = at + 8 <= data.length ? view.getUint32(at) : 0, end = at + size;
    if (size < 28 || end > data.length || text(data.subarray(at + 4, at + 8)) !== 'pssh') fail('Initialization data for CENC is incorrect.');
    if (!ids && text(data.subarray(at + 12, at + 28)) === PSSH && data[at + 8] === 1 && size >= 32) {
      const count = view.getUint32(at + 28);
      if (count * 16 > size - 32) fail('Initialization data for CENC is incorrect.');
      if (count) ids = Array.from({ length: count }, (_, i) => data.slice(at + 32 + i * 16, at + 48 + i * 16));
    }
    at = end;
  }
  if (!ids) throw domErr('NotSupportedError', what + 'No supported PSSH box found.');
  return ids;
}
// The keys of a JSON Web Key set: `[id, key]`; `null`: it is none.
function licence(data) {
  let json;
  if (data.length > 65536 || data.some(b => b > 127)) return null;
  try { json = JSON.parse(text(data)); } catch (_) { return null; }
  if (!isObject(json) || !Array.isArray(json.keys) || !json.keys.length) return null;
  if (json.type !== undefined && json.type !== 'temporary' && json.type !== 'persistent-license') return null;
  const keys = json.keys.map(k => (isObject(k) && k.kty === 'oct' ? [decode(k.kid), decode(k.k)] : [null]));
  return keys.every(([id, key]) => id && id.length && key && key.length) ? keys : null;
}
getters(MediaKeySession.prototype, {
  sessionId() { return this[KEY].id; },
  expiration() { return this[KEY] && NaN; },
  closed() { return this[KEY].closed; },
  keyStatuses() { return this[KEY].statuses; },
  ...Object.fromEntries(['keystatuseschange', 'message'].map(type => ['on' + type, [function () { return I.getHandler(this, type); }, function (f) { I.setHandler(this, type, f); }]])),
});
defineProps(MediaKeySession.prototype, {
  async close() {
    const k = this[KEY];
    if (k.over) return;
    callable(k, 'close');
    k.over = true;
    return later(() => {
      E.close(k.keys[KEY].id, k.number);
      k.statuses[KEY] = [];
      k.close('closed-by-application');
      return changed(this);
    });
  },
  async generateRequest(initDataType, initData) {
    const what = method('generateRequest'), k = this[KEY];
    needArgs(arguments.length, 2, 'generateRequest', 'MediaKeySession');
    initDataType = String(initDataType);
    initData = source(initData, what, 2);
    begin(k, 'generateRequest');
    k.used = true;
    if (!initDataType) throw new TypeError(what + 'The initDataType parameter is empty.');
    if (!initData.length) throw new TypeError(what + 'The initData parameter is empty.');
    if (!['cenc', 'keyids', 'webm'].includes(initDataType)) throw domErr('NotSupportedError', `${what}The initialization data type '${initDataType}' is not supported.`);
    return later(() => {
      const kids = keyIds(initDataType, initData, what).map(encode);
      k.id = Array.from(new Uint8Array(N.random(8)), b => b.toString(16).toUpperCase().padStart(2, '0')).join('');
      k.callable = true;
      const message = Uint8Array.from(JSON.stringify({ kids, type: 'temporary' }), c => c.charCodeAt(0)).buffer;
      return () => fire(this, new MediaKeyMessageEvent('message', { messageType: 'license-request', message }));
    });
  },
  async load(sessionId) {
    needArgs(arguments.length, 1, 'load', 'MediaKeySession');
    begin(this[KEY], 'load');
    if (!String(sessionId)) throw new TypeError(method('load') + 'The sessionId parameter is empty.');
    throw new TypeError(method('load') + 'The session type is not persistent.');
  },
  async remove() {
    const k = this[KEY];
    callable(k, 'remove');
    return later(() => {
      E.close(k.keys[KEY].id, k.number);
      for (const e of k.statuses[KEY]) e[2] = 'released';
      return changed(this);
    });
  },
  async update(response) {
    const what = method('update'), k = this[KEY];
    needArgs(arguments.length, 1, 'update', 'MediaKeySession');
    response = source(response, what, 1);
    callable(k, 'update');
    if (!response.length) throw new TypeError(what + 'The response parameter is empty.');
    return later(() => {
      const keys = licence(response), list = k.statuses[KEY];
      if (!keys) throw new TypeError(what + 'Invalid response.');
      for (const [id, key] of keys) {
        if (key.length !== 16) throw new TypeError(what + 'Invalid key length.');
        E.insert(k.keys[KEY].id, k.number, id, key);
        const name = text(id), known = list.find(e => e[1] === name);
        if (known) known[2] = 'usable';
        else list.push([id, name, 'usable']);
      }
      list.sort((a, b) => (a[1] < b[1] ? -1 : 1));
      return changed(this);
    });
  },
});
// --- events ------------------------------------------------------------------
const MediaEncryptedEvent = evClass(Event, 'MediaEncryptedEvent', { initDataType: '', initData: null });
const MESSAGES = ['license-request', 'license-renewal', 'license-release', 'individualization-request'];
const MediaKeyMessageEvent = evClass(Event, 'MediaKeyMessageEvent', { messageType: '', message: null }, undefined, {
  before(count, init) {
    needArgs(count, 2, 'MediaKeyMessageEvent');
    const what = "Failed to construct 'MediaKeyMessageEvent': ", type = 'MediaKeyMessageEventInit';
    const { message, messageType } = dictionary(init, type, what), at = name => `${what}Failed to read the '${name}' property from '${type}': `;
    if (message === undefined) throw new TypeError(at('message') + 'Required member is undefined.');
    if (!(message instanceof ArrayBuffer)) throw new TypeError(at('message') + "Failed to convert value to 'ArrayBuffer'.");
    if (messageType === undefined) throw new TypeError(at('messageType') + 'Required member is undefined.');
    if (!MESSAGES.includes(String(messageType))) throw new TypeError(`${at('messageType')}The provided value '${messageType}' is not a valid enum value of type MediaKeyMessageType.`);
  },
});
Object.defineProperty(MediaKeyMessageEvent, 'length', { value: 2 });
// --- media elements ----------------------------------------------------------
// `s`: the element's state in the `media` chunk.
function setMediaKeys(el, s, keys) {
  const what = "Failed to execute 'setMediaKeys' on 'HTMLMediaElement': ";
  if (keys != null && !(keys instanceof MediaKeys)) throw new TypeError(what + "parameter 1 is not of type 'MediaKeys'.");
  keys ??= null;
  if (s.attaching) throw domErr('InvalidStateError', what + 'Another request is in progress.');
  if (keys === s.keys) return Promise.resolve();
  s.attaching = true;
  return later(() => {
    s.attaching = false;
    if (keys && keys[KEY].el && keys[KEY].el !== el) throw domErr('QuotaExceededError', 'The MediaKeys object is already in use by another media element.');
    // (A player keeps its first ones.)
    if (s.keys && s.player) throw domErr('InvalidStateError', what + 'The existing ContentDecryptionModule object cannot be removed at this time.');
    if (s.keys) s.keys[KEY].el = null;
    if (keys) keys[KEY].el = el;
    s.keys = keys;
    attach(s);
  });
}
// The player of `s` decrypts with its keys.
const attach = s => { if (s.player) E.attach(s.player, s.keys ? s.keys[KEY].id : 0); };
I.eme = {
  request, capability, setMediaKeys, attach,
  release: s => { if (s.keys) s.keys[KEY].el = null; },
  encrypted: (initDataType, initData) => new MediaEncryptedEvent('encrypted', { initDataType, initData }),
};
G.isSecureContext ? { MediaKeySystemAccess, MediaKeys, MediaKeySession, MediaKeyStatusMap, MediaKeyMessageEvent, MediaEncryptedEvent } : { MediaEncryptedEvent };
}
