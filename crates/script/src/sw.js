//# chunk sw
'use strict';
{
const [I, N] = globalThis.__lumenChunk;
delete globalThis.__lumenChunk;
const { KEY, EventTarget, Event, MessageEvent, dispatch, domErr, defineProps, getters, illegal } = I;
const G = globalThis;
// The worker chunk (structured clone over the message wire) is large and
// most pages that touch `navigator.serviceWorker` never post a message:
// load it on first use instead of when this chunk loads. Loading it while
// page scripts are booting also redefines worker globals mid-boot.
const serialize = (...args) => { I.loadChunk('worker'); return I.serialize(...args); };
const deserialize = wire => { I.loadChunk('worker'); return I.deserialize(wire); };
const SWN = N.sw();
// Registering the client endpoint is what lets the worker deliver messages
// and `controllerchange` to this document.
SWN.client();

// --- ServiceWorker -----------------------------------------------------------
class ServiceWorker extends EventTarget {
  constructor() { illegal(); }
  get scriptURL() { return this[KEY].scriptURL; }
  get state() { return this[KEY].state; }
  postMessage(data, ...[transfer]) {
    if (!arguments.length) throw new TypeError("Failed to execute 'postMessage' on 'ServiceWorker': 1 argument required, but only 0 present.");
    const wire = serialize(data, transfer);
    if (!SWN.post(this[KEY].id, wire)) throw domErr('InvalidStateError', 'The service worker is not running.');
  }
}
Object.setPrototypeOf(ServiceWorker.prototype, I.handlerProxy);
Object.defineProperty(ServiceWorker.prototype, Symbol.toStringTag, { value: 'ServiceWorker', configurable: true });

const workers = new Map();
function swObject(id, scriptURL, state) {
  let sw = workers.get(id);
  if (!sw) {
    sw = Object.create(ServiceWorker.prototype);
    sw[KEY] = { id, scriptURL, state };
    workers.set(id, sw);
  }
  sw[KEY].scriptURL = scriptURL;
  if (state) sw[KEY].state = state;
  return sw;
}
// The controller/active object's state follows the registration's.
function stateOf(info) {
  if (info[4] === '1') return 'activated';
  if (info[3] === '1') return 'installing';
  return 'redundant';
}

// --- ServiceWorkerRegistration ----------------------------------------------
class ServiceWorkerRegistration extends EventTarget {
  constructor() { illegal(); }
  get scope() { return this[KEY].scope; }
  get updateViaCache() { return 'imports'; }
  get installing() {
    const info = SWN.state(this[KEY].id);
    return info && info[3] === '1' ? swObject(this[KEY].id, info[1], 'installing') : null;
  }
  get waiting() { return null; }
  get active() {
    const info = SWN.state(this[KEY].id);
    return info && info[4] === '1' ? swObject(this[KEY].id, info[1], 'activated') : null;
  }
  get navigationPreload() {
    if (!this[KEY].preload) this[KEY].preload = {
      enable() { return Promise.resolve(); },
      disable() { return Promise.resolve(); },
      setHeaderValue() { return Promise.resolve(); },
      getState() { return Promise.resolve({ headerValue: '', headerEnabled: false }); },
    };
    return this[KEY].preload;
  }
  update() {
    return new Promise((resolve, reject) => {
      try { SWN.update(this[KEY].id); resolve(this); } catch (e) { reject(e); }
    });
  }
  unregister() { return Promise.resolve(SWN.unregister(this[KEY].id)); }
}
Object.setPrototypeOf(ServiceWorkerRegistration.prototype, I.handlerProxy);
Object.defineProperty(ServiceWorkerRegistration.prototype, Symbol.toStringTag, { value: 'ServiceWorkerRegistration', configurable: true });

const registrations = new Map();
function registrationObject(info) {
  const id = Number(info[0]);
  let reg = registrations.get(id);
  if (!reg) {
    reg = Object.create(ServiceWorkerRegistration.prototype);
    reg[KEY] = { id, scope: info[2], scriptURL: info[1], preload: null };
    registrations.set(id, reg);
  }
  reg[KEY].scope = info[2];
  reg[KEY].scriptURL = info[1];
  return reg;
}

// --- ServiceWorkerContainer --------------------------------------------------
let readyResolve;
const ready = new Promise(resolve => { readyResolve = resolve; });
function resolveReady(reg) {
  if (!readyResolve || !reg) return;
  const r = readyResolve;
  readyResolve = null;
  r(reg);
}
class ServiceWorkerContainer extends EventTarget {
  constructor() { illegal(); }
  get ready() { return ready; }
  get controller() {
    const info = SWN.controller();
    return info ? swObject(Number(info[0]), info[1], stateOf(info)) : null;
  }
  getRegistration(clientURL) {
    const info = SWN.registration(clientURL === undefined ? null : String(clientURL));
    return Promise.resolve(info ? registrationObject(info) : undefined);
  }
  getRegistrations() {
    return Promise.resolve(SWN.registrations().map(registrationObject));
  }
  register(scriptURL, options) {
    const o = options || {};
    return new Promise((resolve, reject) => {
      let url;
      try { url = new URL(String(scriptURL), location.href); } catch (e) { reject(new TypeError(`Failed to register a ServiceWorker: The provided scriptURL ('${scriptURL}') is invalid.`)); return; }
      if (url.origin !== location.origin) {
        reject(domErr('SecurityError', `Failed to register a ServiceWorker: The origin of the provided scriptURL ('${url.origin}') does not match the current origin ('${location.origin}').`));
        return;
      }
      let scope = new URL('./', url);
      if (o.scope !== undefined) {
        try { scope = new URL(String(o.scope), location.href); } catch (e) { reject(new TypeError('Failed to register a ServiceWorker: The provided scope is invalid.')); return; }
      }
      try {
        const info = SWN.register(url.href, scope.href, String(o.type) === 'module');
        const reg = registrationObject(info);
        if (info[4] === '1') resolveReady(reg);
        resolve(reg);
      } catch (e) {
        reject(e);
      }
    });
  }
  startMessages() {}
}
Object.setPrototypeOf(ServiceWorkerContainer.prototype, I.handlerProxy);
Object.defineProperty(ServiceWorkerContainer.prototype, Symbol.toStringTag, { value: 'ServiceWorkerContainer', configurable: true });
const container = Object.create(ServiceWorkerContainer.prototype);
// An existing controller is known at first access (a reload is controlled
// from the start); `ready` then resolves without waiting.
{
  const info = SWN.controller();
  if (info) {
    swObject(Number(info[0]), info[1], stateOf(info));
    resolveReady(registrationObject([info[0], info[1], info[2], '0', '1']));
  } else {
    const current = SWN.current();
    if (current && current[4] === '1') resolveReady(registrationObject(current));
  }
}

// --- Delivery from the manager (tab loop) -----------------------------------
I.swDeliver = rows => {
  for (const row of rows) {
    if (row[0] === 'message') {
      const sw = swObject(Number(row[4]), row[2], 'activated');
      let data = null;
      try { data = deserialize(row[1]); } catch (_) {}
      const ev = new MessageEvent('message', { [I.KEY]: 1, data, origin: '', source: sw });
      I.evs(ev).trusted = true;
      dispatch(container, ev);
    } else if (row[0] === 'controller') {
      const sw = swObject(Number(row[4]), row[1], 'activated');
      const reg = registrationObject([row[4], row[1], row[2], '0', '1']);
      resolveReady(reg);
      dispatch(container, new Event('controllerchange'));
      for (const [id, w] of workers) {
        if (id !== Number(row[4])) w[KEY].state = 'redundant';
      }
      sw[KEY].state = 'activated';
    }
  }
};

defineProps(G, { ServiceWorker, ServiceWorkerContainer, ServiceWorkerRegistration });
Object.assign(I, { serviceWorker: container });
}

//# chunk swglobal
'use strict';
{
const [I, N] = globalThis.__lumenChunk;
delete globalThis.__lumenChunk;
const G = globalThis;
const { KEY, Event, EventTarget, MessageEvent, dispatch, domErr, defineProps, getters, illegal } = I;
const K = Symbol('swevent');
const info = N.swInfo();

class ExtendableEvent extends Event {
  constructor(type, init) {
    super(type, init);
    this[K] = { waits: [], responded: false, response: null, type };
  }
  waitUntil(p) {
    if (!p || typeof p.then !== 'function') throw new TypeError("Failed to execute 'waitUntil' on 'ExtendableEvent': parameter 1 is not a Promise.");
    this[K].waits.push(p);
  }
}
class FetchEvent extends ExtendableEvent {
  constructor(type, init) {
    super(type, init);
    init = init || {};
    this[K].request = init.request;
    this[K].clientId = init.clientId || '';
  }
  get request() { return this[K].request; }
  get clientId() { return this[K].clientId; }
  get resultingClientId() { return ''; }
  get preloadResponse() { return Promise.resolve(undefined); }
  respondWith(response) {
    const k = this[K];
    if (k.responded) throw domErr('InvalidStateError', "Failed to execute 'respondWith' on 'FetchEvent': The event has already been responded to.");
    k.responded = true;
    k.response = Promise.resolve(response);
  }
}

class Client {
  constructor(id, url, type) {
    this[KEY] = { id, url, type: type || 'window', frameType: 'top-level' };
  }
  get id() { return String(this[KEY].id); }
  get url() { return this[KEY].url; }
  get type() { return this[KEY].type; }
  get frameType() { return this[KEY].frameType; }
  postMessage(data, ...[transfer]) {
    if (!arguments.length) throw new TypeError("Failed to execute 'postMessage' on 'Client': 1 argument required, but only 0 present.");
    N.swClientPost(this[KEY].id, serialize(data, transfer));
  }
}
Object.setPrototypeOf(Client.prototype, I.handlerProxy);
Object.defineProperty(Client.prototype, Symbol.toStringTag, { value: 'Client', configurable: true });

class Clients {
  constructor() { illegal(); }
  matchAll(options) {
    const list = N.swClients(!!(options && options.includeUncontrolled));
    return Promise.resolve(list.map(r => new Client(Number(r[0]), r[1], r[2])));
  }
  get(id) {
    const list = N.swClients(true);
    const row = list.find(r => r[0] === String(id));
    return Promise.resolve(row ? new Client(Number(row[0]), row[1], row[2]) : undefined);
  }
  claim() {
    N.swClaim();
    return Promise.resolve();
  }
  openWindow() {
    return Promise.reject(new TypeError("Failed to execute 'openWindow' on 'Clients': This service worker does not support window clients."));
  }
}
Object.defineProperty(Clients.prototype, Symbol.toStringTag, { value: 'Clients', configurable: true });
const clients = Object.create(Clients.prototype);

// The worker's own `ServiceWorker` (`self.serviceWorker`, registration slots).
class ServiceWorker extends EventTarget { constructor() { illegal(); } }
Object.defineProperty(ServiceWorker.prototype, Symbol.toStringTag, { value: 'ServiceWorker', configurable: true });
function swSelf(state) {
  const sw = Object.create(ServiceWorker.prototype);
  Object.defineProperties(sw, {
    scriptURL: { value: info[0], enumerable: true },
    state: { value: state, enumerable: true },
    postMessage: { value: postMessage, configurable: true, writable: true },
    onstatechange: { value: null, writable: true, configurable: true },
    onerror: { value: null, writable: true, configurable: true },
  });
  return sw;
}

class ServiceWorkerRegistration {
  constructor() { illegal(); }
  get scope() { return info[1]; }
  get updateViaCache() { return 'imports'; }
  get installing() { return null; }
  get waiting() { return null; }
  get active() { return swSelf('activated'); }
  get navigationPreload() {
    return {
      enable() { return Promise.resolve(); },
      disable() { return Promise.resolve(); },
      setHeaderValue() { return Promise.resolve(); },
      getState() { return Promise.resolve({ headerValue: '', headerEnabled: false }); },
    };
  }
  update() { return Promise.resolve(this); }
  unregister() { return Promise.resolve(false); }
  addEventListener(type, cb, opts) { EventTarget.prototype.addEventListener.call(this, type, cb, opts); }
  removeEventListener(type, cb, opts) { EventTarget.prototype.removeEventListener.call(this, type, cb, opts); }
  dispatchEvent(ev) { return dispatch(this, ev); }
}
Object.defineProperty(ServiceWorkerRegistration.prototype, Symbol.toStringTag, { value: 'ServiceWorkerRegistration', configurable: true });
const registration = Object.create(ServiceWorkerRegistration.prototype);
Object.defineProperty(registration, Symbol.toStringTag, { value: 'ServiceWorkerRegistration' });

class ServiceWorkerGlobalScope extends EventTarget {}
for (const [C, tag] of [
  [ExtendableEvent, 'ExtendableEvent'],
  [FetchEvent, 'FetchEvent'],
  [ServiceWorkerGlobalScope, 'ServiceWorkerGlobalScope'],
]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: tag, configurable: true });
for (const C of [ExtendableEvent, FetchEvent, Client, Clients, ServiceWorkerGlobalScope]) Object.setPrototypeOf(C.prototype, I.handlerProxy);

// The engine tags every global `Window`.
Object.defineProperty(G, Symbol.toStringTag, { value: 'ServiceWorkerGlobalScope', configurable: true });
let protoSet = false;
try {
  Object.setPrototypeOf(G, ServiceWorkerGlobalScope.prototype);
  protoSet = Object.getPrototypeOf(G) === ServiceWorkerGlobalScope.prototype;
} catch (_) {
  protoSet = false;
}
if (!protoSet) {
  for (const type of ['install', 'activate', 'fetch', 'message', 'messageerror', 'error']) {
    Object.defineProperty(G, 'on' + type, {
      get() { return I.getHandler(G, type); },
      set(v) { I.setHandler(G, type, v); },
      configurable: true, enumerable: true,
    });
  }
}

getters(ServiceWorkerGlobalScope.prototype, {
  registration() { return registration; },
  clients() { return clients; },
  serviceWorker() { return swSelf('activated'); },
});
defineProps(G, {
  ServiceWorkerGlobalScope, ServiceWorkerRegistration, ServiceWorker, ExtendableEvent, FetchEvent,
  Client, Clients, WindowClient: Client, registration, clients,
  skipWaiting() { N.swSkipWaiting(); return Promise.resolve(); },
});
Object.defineProperty(G, 'registration', { value: registration, writable: false, configurable: true, enumerable: true });
Object.defineProperty(G, 'clients', { value: clients, writable: false, configurable: true, enumerable: true });

// --- Lifecycle and events driven by the Rust loop ---------------------------
function startServiceWorker(resume) {
  if (resume) { N.swStarted(); return; }
  const run = type => {
    const ev = new ExtendableEvent(type, { cancelable: false });
    try { dispatch(G, ev); } catch (e) { I.report(e); }
    return Promise.allSettled(ev[K].waits);
  };
  const install = run('install');
  N.swStarted();
  install
    .then(() => run('activate'))
    .then(() => N.swActivated(), e => { N.swFailed(String(e)); I.report(e); });
}
function fetchEvent(id, desc) {
  let request;
  try {
    request = I.requestFrom(desc);
  } catch (e) {
    N.fetchReply(id, -2, [], null);
    I.report(e);
    return;
  }
  const ev = new FetchEvent('fetch', { request, clientId: '' });
  try {
    dispatch(G, ev);
  } catch (e) {
    N.fetchReply(id, -1, [], null);
    I.report(e);
    return;
  }
  const k = ev[K];
  if (!k.responded) { N.fetchReply(id, -1, [], null); return; }
  k.response.then(res => {
    if (!(res instanceof G.Response)) {
      N.fetchReply(id, -2, [], null);
      I.report(new TypeError("Failed to execute 'respondWith' on 'FetchEvent': The parameter is not a Response."));
      return undefined;
    }
    if (res.status < 200) { N.fetchReply(id, -1, [], null); return undefined; }
    return I.responseInfo(res).then(row => N.fetchReply(id, row[0], row[2], row[3]));
  }, err => {
    N.fetchReply(id, -2, [], null);
    I.report(err);
  });
}
function clientMessage(client, wire) {
  let data = null;
  try { data = deserialize(wire); } catch (_) {}
  let url = '';
  try {
    const row = N.swClients(true).find(r => r[0] === String(client));
    if (row) url = row[1];
  } catch (_) {}
  const ev = new MessageEvent('message', { [I.KEY]: 1, data, origin: info[2], source: new Client(Number(client), url, 'window'), ports: [] });
  I.evs(ev).trusted = true;
  dispatch(G, ev);
}

I.initServiceWorker = internals => {
  internals.startServiceWorker = startServiceWorker;
  internals.fetchEvent = fetchEvent;
  internals.clientMessage = clientMessage;
};
}
