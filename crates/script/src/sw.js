//# chunk sw
'use strict';
{
const { I, N } = this;
const { KEY, EventTarget, Event, MessageEvent, dispatch, domErr, defineProps, getters, getHandler, setHandler, illegal } = I;
const G = globalThis;
const SWN = N.sw();
// Registering the client endpoint is what lets the worker deliver messages
// and `controllerchange` to this document.
SWN.client();

const trusted = ev => { I.evs(ev).trusted = true; return ev; };
const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
const handlers = (C, types) => getters(C.prototype, Object.fromEntries(types.map(type => ['on' + type, [
  function () { return getHandler(this, type); }, function (v) { setHandler(this, type, v); },
]])));

// --- ServiceWorker -----------------------------------------------------------
class ServiceWorker extends EventTarget {
  constructor() { illegal(); }
  get scriptURL() { return this[KEY].scriptURL; }
  get state() { return this[KEY].state; }
  postMessage(message, ...[transfer]) {
    const where = "'postMessage' on 'ServiceWorker'";
    if (!arguments.length) throw new TypeError(`Failed to execute ${where}: 1 argument required, but only 0 present.`);
    // The messaging chunk is large and most pages that touch
    // `navigator.serviceWorker` never post a message.
    I.loadChunk('worker');
    SWN.post(this[KEY].id, I.packMessage(message, transfer, where, null));
  }
}
handlers(ServiceWorker, ['error', 'statechange']);
tag(ServiceWorker, 'ServiceWorker');

// --- ServiceWorkerRegistration ----------------------------------------------
class ServiceWorkerRegistration extends EventTarget {
  constructor() { illegal(); }
  get scope() { return this[KEY].scope; }
  get updateViaCache() { return 'imports'; }
  get installing() { return this[KEY].installing; }
  get waiting() { return this[KEY].waiting; }
  get active() { return this[KEY].active; }
  get navigationPreload() {
    if (!this[KEY].preload) this[KEY].preload = {
      enable() { return Promise.resolve(); },
      disable() { return Promise.resolve(); },
      setHeaderValue() { return Promise.resolve(); },
      getState() { return Promise.resolve({ headerValue: '', headerEnabled: false }); },
    };
    return this[KEY].preload;
  }
  update() { return request(job => SWN.update(job, this[KEY].id)); }
  unregister() { return Promise.resolve(SWN.unregister(this[KEY].id)); }
  getNotifications(filter = undefined) { I.loadChunk('perm'); return I.registrationNotes.list(this, filter); }
  showNotification(title, options = undefined) { I.loadChunk('perm'); return I.registrationNotes.show(this, arguments); }
}
handlers(ServiceWorkerRegistration, ['updatefound']);
tag(ServiceWorkerRegistration, 'ServiceWorkerRegistration');

// Registrations and workers mirror the manager's, from the events it queues
// for this document: a script sees each state in turn, whatever the worker's
// thread has reached meanwhile. A row's registration info is `[registration,
// scriptURL, scope, version, state]`.
const STATES = ['installing', 'installed', 'activating', 'activated', 'redundant'];
const SLOTS = ['installing', 'waiting', 'active', 'active'];
const registrations = new Map();
const workers = new Map();
function setState(reg, sw, state) {
  const r = reg[KEY], old = r.active;
  sw[KEY].state = state;
  for (const slot of SLOTS) if (r[slot] === sw) r[slot] = null;
  const slot = SLOTS[STATES.indexOf(state)];
  if (!slot) return;
  r[slot] = sw;
  if (slot === 'active' && old && old !== sw) advance(reg, old, 'redundant');
}
function advance(reg, sw, state) {
  if (STATES.indexOf(state) <= STATES.indexOf(sw[KEY].state)) return;
  setState(reg, sw, state);
  dispatch(sw, trusted(new Event('statechange')));
}
// The objects of `info`, made on first sight.
function objects(info) {
  const [id, scriptURL, scope, version, state] = info;
  let reg = registrations.get(id);
  if (!reg) {
    reg = Object.create(ServiceWorkerRegistration.prototype);
    reg[KEY] = { id: Number(id), scope, installing: null, waiting: null, active: null, preload: null };
    registrations.set(id, reg);
  }
  const key = `${id}:${version}`;
  let sw = workers.get(key), made = false;
  if (!sw) {
    made = true;
    sw = Object.create(ServiceWorker.prototype);
    sw[KEY] = { id: Number(id), scriptURL, state };
    workers.set(key, sw);
    setState(reg, sw, state);
  }
  return { reg, sw, made };
}
const updateFound = (reg, sw) => { if (sw[KEY].state === 'installing') dispatch(reg, trusted(new Event('updatefound'))); };

// `register()`/`update()` promises by job.
const jobs = new Map();
let nextJob = 1;
const request = start => new Promise((resolve, reject) => {
  const job = nextJob++;
  start(job);
  jobs.set(job, { resolve, reject });
});

// --- ServiceWorkerContainer --------------------------------------------------
let readyResolve;
const ready = new Promise(resolve => { readyResolve = resolve; });
class ServiceWorkerContainer extends EventTarget {
  constructor() { illegal(); }
  get ready() { return ready; }
  get controller() {
    const info = SWN.controller();
    return info ? objects(info).reg.active : null;
  }
  getRegistration(clientURL) {
    return new Promise(resolve => {
      const info = SWN.registration(clientURL === undefined ? null : String(clientURL));
      resolve(info ? objects(info).reg : undefined);
    });
  }
  getRegistrations() {
    return Promise.resolve(SWN.registrations().map(info => objects(info).reg));
  }
  register(scriptURL, options) {
    const o = options || {};
    return request(job => {
      if (I.sink) scriptURL = I.sink.url(scriptURL, 'ServiceWorkerContainer', 'register');
      const script = new URL(String(scriptURL), document.baseURI);
      const scope = o.scope === undefined ? new URL('./', script) : new URL(String(o.scope), document.baseURI);
      SWN.register(job, script.href, scope.href, String(o.type) === 'module');
    });
  }
  startMessages() {}
}
handlers(ServiceWorkerContainer, ['controllerchange', 'message', 'messageerror']);
tag(ServiceWorkerContainer, 'ServiceWorkerContainer');
const container = Object.create(ServiceWorkerContainer.prototype);
// An existing registration is known at first access (a reload is controlled
// from the start); `ready` then resolves without waiting.
{
  const info = SWN.current();
  const { reg } = info ? objects(info) : {};
  if (reg && reg.active) readyResolve(reg);
}

// --- Delivery from the manager (tab loop) -----------------------------------
const EVENTS = {
  message([packed, ...info]) {
    I.loadChunk('worker');
    I.deliverMessageTo(container, packed, { origin: location.origin, source: objects(info).sw });
  },
  state(info) {
    const known = registrations.has(info[0]);
    const { reg, sw, made } = known ? objects(info) : {};
    if (!known) return;
    if (made) updateFound(reg, sw);
    else advance(reg, sw, info[4]);
  },
  controller(info) {
    const { reg } = objects(info);
    readyResolve(reg);
    dispatch(container, trusted(new Event('controllerchange')));
  },
  done([job, ...info]) {
    const { reg, sw, made } = objects(info);
    jobs.get(Number(job)).resolve(reg);
    jobs.delete(Number(job));
    // Announced by the next `found`, after the page's `then` added a listener.
    if (made) reg[KEY].found = sw;
  },
  found(info) {
    const { reg, sw } = objects(info);
    if (reg[KEY].found !== sw) return;
    reg[KEY].found = null;
    updateFound(reg, sw);
  },
  rejected([job, name, message]) {
    jobs.get(Number(job)).reject(name === 'TypeError' ? new TypeError(message) : domErr(name, message));
    jobs.delete(Number(job));
  },
};
I.swDeliver = ([kind, ...row]) => EVENTS[kind](row);

I.serviceWorker = container;
({ ServiceWorker, ServiceWorkerContainer, ServiceWorkerRegistration });
}

//# chunk swglobal
'use strict';
{
const { I, N } = this;
const G = globalThis;
const { KEY, Event, EventTarget, MessageEvent, dispatch, domErr, defineProps, getters, getHandler, setHandler, illegal } = I;
const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
const K = Symbol('swevent');
const info = N.swInfo();

class ExtendableEvent extends Event {
  constructor(type, init) {
    super(type, init);
    this[K] = { waits: [], responded: false, response: null, type };
  }
  waitUntil(p) {
    if (!arguments.length) throw new TypeError("Failed to execute 'waitUntil' on 'ExtendableEvent': 1 argument required, but only 0 present.");
    this[K].waits.push(Promise.resolve(p));
  }
}
class ExtendableMessageEvent extends ExtendableEvent {
  constructor(type, init) {
    super(type, init);
    init = init || {};
    Object.assign(this[K], { data: 'data' in init ? init.data : null, origin: init.origin || '', lastEventId: '', source: init.source || null, ports: Object.freeze([...(init.ports || [])]) });
  }
}
getters(ExtendableMessageEvent.prototype, Object.fromEntries(['data', 'origin', 'lastEventId', 'source', 'ports'].map(k => [k, function () { return this[K][k]; }])));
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
  postMessage(message, ...[transfer]) {
    const where = "'postMessage' on 'Client'";
    if (!arguments.length) throw new TypeError(`Failed to execute ${where}: 1 argument required, but only 0 present.`);
    N.swClientPost(this[KEY].id, I.packMessage(message, transfer, where, null));
  }
}
class WindowClient extends Client {}

class Clients {
  constructor() { illegal(); }
  matchAll(options) {
    const list = N.swClients(!!(options && options.includeUncontrolled));
    return Promise.resolve(list.map(r => new WindowClient(Number(r[0]), r[1], r[2])));
  }
  get(id) {
    const list = N.swClients(true);
    const row = list.find(r => r[0] === String(id));
    return Promise.resolve(row ? new WindowClient(Number(row[0]), row[1], row[2]) : undefined);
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
let state = info[3] ? 'activated' : 'installing';
class ServiceWorker extends EventTarget {
  constructor() { illegal(); }
  get scriptURL() { return info[0]; }
  get state() { return state; }
  postMessage(message, ...[transfer]) {
    const where = "'postMessage' on 'ServiceWorker'";
    if (!arguments.length) throw new TypeError(`Failed to execute ${where}: 1 argument required, but only 0 present.`);
    N.swSelfPost(I.packMessage(message, transfer, where, null));
  }
}
tag(ServiceWorker, 'ServiceWorker');
const serviceWorker = Object.create(ServiceWorker.prototype);

class ServiceWorkerRegistration extends EventTarget {
  constructor() { illegal(); }
  get scope() { return info[1]; }
  get updateViaCache() { return 'imports'; }
  get installing() { return state === 'installing' ? serviceWorker : null; }
  get waiting() { return state === 'installed' ? serviceWorker : null; }
  get active() { return state === 'activating' || state === 'activated' ? serviceWorker : null; }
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
}
Object.defineProperty(ServiceWorkerRegistration.prototype, Symbol.toStringTag, { value: 'ServiceWorkerRegistration', configurable: true });
const registration = Object.create(ServiceWorkerRegistration.prototype);

for (const C of [ExtendableEvent, ExtendableMessageEvent, FetchEvent, Client, WindowClient]) tag(C, C.name);
I.setScope('ServiceWorkerGlobalScope', {
  skipWaiting() { N.swSkipWaiting(); return Promise.resolve(); },
}, ['install', 'activate', 'fetch', 'message', 'messageerror']);
getters(G, { registration() { return registration; }, clients() { return clients; }, serviceWorker() { return serviceWorker; } });
defineProps(G, { ServiceWorkerRegistration, ServiceWorker, ExtendableEvent, ExtendableMessageEvent, FetchEvent, Client, Clients, WindowClient });

// --- Lifecycle and events driven by the Rust loop ---------------------------
function startServiceWorker(resume) {
  if (resume) { N.swStarted(); return; }
  const run = type => {
    const ev = new ExtendableEvent(type, { cancelable: false });
    I.evs(ev).trusted = true;
    dispatch(G, ev);
    return Promise.all(ev[K].waits);
  };
  N.swStarted();
  run('install').then(() => {
    state = 'installed';
    N.swInstalled();
    state = 'activating';
    N.swActivating();
    // Activation completes even when a handler's promise rejects.
    return run('activate').catch(I.report);
  }).then(() => { state = 'activated'; N.swActivated(); }, e => { state = 'redundant'; N.swFailed(); I.report(e); });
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
function message(packed, source) {
  let msg, type = 'message';
  try { msg = I.unpackMessage(packed); } catch (_) { type = 'messageerror'; msg = {}; }
  const ev = new ExtendableMessageEvent(type, { data: msg.data, ports: msg.ports, origin: info[2], source });
  I.evs(ev).trusted = true;
  dispatch(G, ev);
}
function clientMessage(client, packed) {
  const row = N.swClients(true).find(r => r[0] === String(client));
  message(packed, new WindowClient(Number(client), row ? row[1] : '', 'window'));
}

I.initServiceWorker = internals => {
  internals.startServiceWorker = startServiceWorker;
  internals.fetchEvent = fetchEvent;
  internals.clientMessage = clientMessage;
  internals.message = packed => message(packed, serviceWorker);
};
}
