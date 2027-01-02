//# chunk sw
'use strict';
{
const { I, N } = this;
if (!I.MessageEvent) I.loadChunk('win');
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
  get navigationPreload() { I.loadChunk('swmore'); return this[KEY].preload ||= I.preloadOf(this[KEY].id); }
  update() { return request(job => SWN.update(job, this[KEY].id)); }
  unregister() { return Promise.resolve(SWN.unregister(this[KEY].id)); }
  getNotifications(filter = undefined) { I.loadChunk('perm'); I.loadChunk('worker'); return I.listNotes(I.Notification, this[KEY].id, filter); }
  showNotification(title, options = undefined) { I.loadChunk('perm'); I.loadChunk('worker'); return I.showNote(this, this[KEY].id, arguments); }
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
  navigate([url]) { G.location.assign(url); },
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
    if (!I.evs(this).trusted) throw domErr('InvalidStateError', "Failed to execute 'waitUntil' on 'ExtendableEvent': Can not call waitUntil on a script constructed ExtendableEvent.");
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
    Object.assign(this[K], { request: init.request, clientId: init.clientId || '', resultingClientId: init.resultingClientId || '', preload: init.preloadResponse || Promise.resolve(undefined) });
  }
  get request() { return this[K].request; }
  get clientId() { return this[K].clientId; }
  get resultingClientId() { return this[K].resultingClientId; }
  get preloadResponse() { return this[K].preload; }
  respondWith(response) {
    const k = this[K];
    if (k.responded) throw domErr('InvalidStateError', "Failed to execute 'respondWith' on 'FetchEvent': The event has already been responded to.");
    k.responded = true;
    k.response = Promise.resolve(response);
  }
}

// Promises of windows, by number: `I.clientAnswer` settles them.
const asked = new Map();
let nextAsk = 1;
const ask = start => new Promise((resolve, reject) => {
  const job = nextAsk++;
  asked.set(job, resolve);
  const failed = start(job);
  if (failed) { asked.delete(job); reject(failed); }
});
// A click on a notification lets its handler open or focus one window.
let interaction = 0;
const mayInteract = () => { const ok = Date.now() < interaction; interaction = 0; return ok; };
// `null`: no address.
const windowUrl = u => { try { u = new I.ours.URL(String(u), G.location.href); return u.protocol === 'about:' ? null : u; } catch (_) { return null; } };
const noUrl = u => new TypeError(`'${u}' is not a valid URL.`);

class Client {
  constructor() { illegal(); }
  get id() { return this[KEY].uuid; }
  get url() { return this[KEY].url; }
  get type() { return 'window'; }
  get frameType() { return this[KEY].frameType; }
  postMessage(message, ...[transfer]) {
    const where = "'postMessage' on 'Client'";
    if (!arguments.length) throw new TypeError(`Failed to execute ${where}: 1 argument required, but only 0 present.`);
    N.swClientPost(this[KEY].id, I.packMessage(message, transfer, where, null));
  }
}
class WindowClient extends Client {
  constructor() { illegal(); }
  get visibilityState() { return this[KEY].visible ? 'visible' : 'hidden'; }
  get focused() { return this[KEY].focused; }
  async focus() {
    if (!mayInteract()) throw domErr('InvalidAccessError', 'Not allowed to focus a window.');
    return ask(job => (N.swFocus(job, this[KEY].id) ? null : domErr('NotFoundError', 'The client was not found.')));
  }
  async navigate(url) {
    if (!arguments.length) throw new TypeError("Failed to execute 'navigate' on 'WindowClient': 1 argument required, but only 0 present.");
    const to = windowUrl(url);
    if (!to) throw noUrl(url);
    return ask(job => (N.swNavigate(job, this[KEY].id, to.href) ? null : new TypeError("This service worker is not the client's active service worker.")));
  }
}
// The client of a native row (none: `null`).
const clientOf = ([id, uuid, url, frameType, visible, focused]) => {
  if (id === undefined) return null;
  const c = Object.create(WindowClient.prototype);
  c[KEY] = { id: Number(id), uuid, url, frameType, visible: visible === '1', focused: focused === '1' };
  return c;
};

class Clients {
  constructor() { illegal(); }
  matchAll(options = undefined) {
    const type = options == null || options.type === undefined ? 'window' : String(options.type);
    if (!['window', 'worker', 'sharedworker', 'all'].includes(type)) return Promise.reject(new TypeError(`Failed to execute 'matchAll' on 'Clients': Failed to read the 'type' property from 'ClientQueryOptions': The provided value '${type}' is not a valid enum value of type ClientType.`));
    // (Workers are not clients here.)
    if (type.endsWith('worker')) return Promise.resolve([]);
    return Promise.resolve(N.swClients(!!(options && options.includeUncontrolled)).map(clientOf));
  }
  get(id) {
    const row = N.swClients(true).find(r => r[1] === String(id));
    return Promise.resolve(row ? clientOf(row) : undefined);
  }
  claim() {
    N.swClaim();
    return Promise.resolve();
  }
  async openWindow(url) {
    if (!arguments.length) throw new TypeError("Failed to execute 'openWindow' on 'Clients': 1 argument required, but only 0 present.");
    const to = windowUrl(url);
    if (!to) throw noUrl(url);
    if (to.protocol !== 'https:' && to.protocol !== 'http:') throw new TypeError(`'${to.href}' cannot be opened.`);
    if (!mayInteract()) throw domErr('InvalidAccessError', 'Not allowed to open a window.');
    return ask(job => { N.swOpen(job, to.href); });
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

let preload = null;
// (Few workers show notifications.)
const notification = () => {
  if (!I.Notification) {
    I.loadChunk('swmore');
    I.Notification = class Notification extends EventTarget {
      constructor(title, options = undefined) { throw new TypeError("Failed to construct 'Notification': Illegal constructor."); }
      static get permission() { return N.outside.permission(info[4]); }
      static get maxActions() { return 2; }
    };
    I.noteMembers(I.Notification);
  }
  return I.Notification;
};
class NotificationEvent extends ExtendableEvent {
  constructor(type, init) {
    const what = "Failed to construct 'NotificationEvent': ";
    if (arguments.length < 2) throw new TypeError(`${what}2 arguments required, but only ${arguments.length} present.`);
    super(type, init);
    const of = init == null ? undefined : init.notification, read = `${what}Failed to read the 'notification' property from 'NotificationEventInit': `;
    if (of === undefined) throw new TypeError(read + 'Required member is undefined.');
    if (!(of instanceof notification())) throw new TypeError(read + "Failed to convert value to 'Notification'.");
    Object.assign(this[K], { notification: of, action: init.action === undefined ? '' : String(init.action), reply: init.reply === undefined ? '' : String(init.reply) });
  }
}
getters(NotificationEvent.prototype, { notification() { return this[K].notification; }, action() { return this[K].action; }, reply() { return this[K].reply; } });

class ServiceWorkerRegistration extends EventTarget {
  constructor() { illegal(); }
  get scope() { return info[1]; }
  get updateViaCache() { return 'imports'; }
  get installing() { return state === 'installing' ? serviceWorker : null; }
  get waiting() { return state === 'installed' ? serviceWorker : null; }
  get active() { return state === 'activating' || state === 'activated' ? serviceWorker : null; }
  get navigationPreload() { I.loadChunk('swmore'); return preload ||= I.preloadOf(info[4], () => state === 'activating' || state === 'activated'); }
  update() { N.swUpdate(); return Promise.resolve(this); }
  unregister() { return Promise.resolve(N.swUnregister()); }
  getNotifications(filter = undefined) { return I.listNotes(notification(), info[4], filter); }
  showNotification(title, options = undefined) { notification(); return I.showNote(this, info[4], arguments); }
}
Object.defineProperty(ServiceWorkerRegistration.prototype, Symbol.toStringTag, { value: 'ServiceWorkerRegistration', configurable: true });
const registration = Object.create(ServiceWorkerRegistration.prototype);

for (const C of [ExtendableEvent, ExtendableMessageEvent, FetchEvent, NotificationEvent, Client, WindowClient]) tag(C, C.name);
I.setScope('ServiceWorkerGlobalScope', {
  skipWaiting() { N.swSkipWaiting(); return Promise.resolve(); },
}, ['install', 'activate', 'fetch', 'message', 'messageerror', 'notificationclick', 'notificationclose']);
getters(G, { registration() { return registration; }, clients() { return clients; }, serviceWorker() { return serviceWorker; } });
defineProps(G, { ServiceWorkerRegistration, ServiceWorker, ExtendableEvent, ExtendableMessageEvent, FetchEvent, NotificationEvent, Client, Clients, WindowClient });
for (const [k, get] of [['Notification', notification], ['NavigationPreloadManager', () => { I.loadChunk('swmore'); return I.NavigationPreloadManager; }]]) {
  const value = v => Object.defineProperty(G, k, { value: v, writable: true, configurable: true });
  Object.defineProperty(G, k, { get() { const C = get(); value(C); return C; }, set: value, configurable: true });
}

// --- Lifecycle and events driven by the Rust loop ---------------------------
const fire = ev => {
  I.evs(ev).trusted = true;
  dispatch(G, ev);
  return Promise.all(ev[K].waits);
};
function startServiceWorker(resume) {
  if (resume) { N.swStarted(); return; }
  const run = type => fire(new ExtendableEvent(type, { cancelable: false }));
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
  const preloadResponse = desc.preload ? new Promise((resolve, reject) => preloads.set(id, { url: desc.url, resolve, reject })) : undefined;
  if (preloadResponse) preloadResponse.catch(() => {});
  const ev = new FetchEvent('fetch', { request, clientId: desc.clientId, resultingClientId: desc.resultingClientId, preloadResponse });
  I.evs(ev).trusted = true;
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
    if (!(res instanceof I.ours.Response)) {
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
// Navigation preloads by fetch event.
const preloads = new Map();
function preloaded(id, row) {
  const p = preloads.get(id);
  preloads.delete(id);
  if (row.status === undefined) { p.reject(domErr('NetworkError', 'The service worker navigation preload request failed with a network error.')); return; }
  // (The page follows a redirect itself: the worker sees only that it is one.)
  row.url = p.url;
  p.resolve(I.preloadedResponse(row));
}
function notificationEvent([type, action, ...row]) {
  const C = notification();
  if (type === 'notificationclick') interaction = Date.now() + 10000;
  fire(new NotificationEvent(type, { notification: I.noteFrom(C, info[4], row), action })).catch(I.report);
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
  message(packed, clientOf(row || [client, '', '', 'top-level']));
}

I.initServiceWorker = internals => {
  internals.startServiceWorker = startServiceWorker;
  internals.fetchEvent = fetchEvent;
  internals.clientMessage = clientMessage;
  internals.preload = preloaded;
  internals.notificationEvent = notificationEvent;
  internals.clientAnswer = ([job, ...row]) => { asked.get(Number(job))(clientOf(row)); asked.delete(Number(job)); };
  internals.message = packed => message(packed, serviceWorker);
};
}

//# chunk swmore
// Notifications of a registration and navigation preload, for documents and
// service workers alike.
'use strict';
{
const { I, N } = this;
const G = globalThis;
const { KEY, EventTarget, domErr, getters, getHandler, setHandler, illegal } = I;
const O = N.outside || N.sw().outside;

// --- navigation preload ------------------------------------------------------
class NavigationPreloadManager {
  constructor() { illegal(); }
  async enable() { this[KEY].set(true); }
  async disable() { this[KEY].set(false); }
  async setHeaderValue(value) {
    const what = "Failed to execute 'setHeaderValue' on 'NavigationPreloadManager': ";
    if (!arguments.length) throw new TypeError(what + '1 argument required, but only 0 present.');
    value = String(value);
    for (let i = 0; i < value.length; i++) if (value.charCodeAt(i) > 255) throw new TypeError(`${what}String contains non ISO-8859-1 code point.`);
    if (/[\0\r\n]/.test(value)) throw new TypeError(`${what}The string provided to setHeaderValue ('${value}') is not a valid HTTP header field value.`);
    O.setPreloadHeader(this[KEY].reg, value);
  }
  async getState() {
    const [enabled, headerValue] = O.preload(this[KEY].reg);
    return { enabled: enabled === '1', headerValue };
  }
}
Object.defineProperty(NavigationPreloadManager.prototype, Symbol.toStringTag, { value: 'NavigationPreloadManager', configurable: true });
I.NavigationPreloadManager = NavigationPreloadManager;
// (A worker knows that it is active before the browser does: `active`.)
I.preloadOf = (reg, active = () => false) => {
  const m = Object.create(NavigationPreloadManager.prototype);
  m[KEY] = { reg, set(on) { if (!O.setPreload(reg, on, active())) throw domErr('InvalidStateError', 'Failed to enable or disable navigation preload: The registration does not have an active worker.'); } };
  return m;
};

// --- notifications -----------------------------------------------------------
const SHOW = "Failed to execute 'showNotification' on 'ServiceWorkerRegistration': ";
const absUrl = u => { if (u === undefined || u === null || u === '') return ''; try { return new I.ours.URL(String(u), G.document ? G.document.baseURI : G.location.href).href; } catch (_) { return ''; } };
const enumOf = (o, k, values, dict, type, what) => {
  const v = o[k] === undefined ? values[0] : String(o[k]);
  if (!values.includes(v)) throw new TypeError(`${what}Failed to read the '${k}' property from '${dict}': The provided value '${v}' is not a valid enum value of type ${type}.`);
  return v;
};
const actionOf = (a, what) => {
  what += "Failed to read the 'actions' property from 'NotificationOptions': ";
  if (a === null || typeof a !== 'object') throw new TypeError(what + "The provided value is not of type 'NotificationAction'.");
  const need = k => { if (a[k] === undefined) throw new TypeError(`${what}Failed to read the '${k}' property from 'NotificationAction': Required member is undefined.`); return String(a[k]); };
  return { action: need('action'), icon: absUrl(a.icon), placeholder: a.placeholder == null ? null : String(a.placeholder), title: need('title'), type: enumOf(a, 'type', ['button', 'text'], 'NotificationAction', 'NotificationActionType', what) };
};
// Milliseconds on and off; what ends in a pause ends before it.
const pattern = v => {
  if (v === undefined) return [];
  const list = (v !== null && typeof v === 'object' ? [...v] : [v]).slice(0, 99).map(n => Math.min(Number(n) >>> 0, 10000));
  if (list.length % 2 === 0) list.pop();
  return list;
};
// What a notification says, from the arguments of its maker.
I.noteFields = (title, options, what, persistent) => {
  const o = options == null ? {} : options;
  title = String(title);
  const k = {
    title, actions: o.actions === undefined ? [] : [...o.actions].map(a => actionOf(a, what)), badge: absUrl(o.badge), body: String(o.body ?? ''), data: o.data ?? null,
    dir: enumOf(o, 'dir', ['auto', 'ltr', 'rtl'], 'NotificationOptions', 'NotificationDirection', what), icon: absUrl(o.icon), image: absUrl(o.image), lang: String(o.lang ?? ''),
    renotify: !!o.renotify, requireInteraction: !!o.requireInteraction, silent: !!o.silent, tag: String(o.tag ?? ''), timestamp: o.timestamp === undefined ? Date.now() : Number(o.timestamp), vibrate: pattern(o.vibrate),
  };
  const bad = m => new TypeError(what + m);
  if (k.actions.length && !persistent) throw bad('Actions are only supported for persistent notifications shown using ServiceWorkerRegistration.showNotification().');
  if (k.silent && o.vibrate !== undefined) throw bad('Silent notifications must not specify vibration patterns.');
  if (k.renotify && !k.tag) throw bad('Notifications which set the renotify flag must specify a non-empty tag.');
  // (As many as `maxActions`.)
  k.actions.length = Math.min(k.actions.length, 2);
  return k;
};
const TEXTS = ['title', 'body', 'icon', 'tag', 'dir', 'lang', 'image', 'badge', 'timestamp'];
const FLAGS = ['silent', 'requireInteraction', 'renotify'];
const ACTION = ['action', 'title', 'icon', 'type', 'placeholder'];
const flagsOf = k => FLAGS.reduce((bits, f, i) => bits | (k[f] ? 1 << i : 0), 0);
// All but its data as strings, and back.
const parts = k => [...TEXTS.map(t => String(k[t])), String(flagsOf(k)), k.vibrate.join(), ...k.actions.flatMap(a => ACTION.map(f => a[f] ?? ''))];
I.noteFrom = (C, reg, [id, data, ...row]) => {
  const n = Reflect.construct(EventTarget, [], C), k = n[KEY] = { reg, id: Number(id), data: I.unpackMessage(data).data, actions: [] };
  TEXTS.forEach((t, i) => { k[t] = row[i]; });
  k.timestamp = Number(k.timestamp);
  row = row.slice(TEXTS.length);
  FLAGS.forEach((f, i) => { k[f] = !!(row[0] & 1 << i); });
  k.vibrate = row[1] ? row[1].split(',').map(Number) : [];
  for (let i = 2; i < row.length; i += ACTION.length) {
    const [action, title, icon, type, placeholder] = row.slice(i, i + ACTION.length);
    k.actions.push({ action, icon, placeholder: type === 'text' ? placeholder : null, title, type });
  }
  return n;
};
I.showNote = async (reg, id, args) => {
  if (!args.length) throw new TypeError(SHOW + '1 argument required, but only 0 present.');
  const k = I.noteFields(args[0], args[1], SHOW, true);
  const data = I.packMessage(k.data, undefined, "'showNotification' on 'ServiceWorkerRegistration'", null);
  if (!reg.active) throw new TypeError(SHOW + 'No active registration available on the ServiceWorkerRegistration.');
  if (!O.show(id, TEXTS.slice(0, 4).map(t => k[t]), flagsOf(k), k.actions.flatMap(a => [a.action, a.title]), parts(k), data)) throw new TypeError(SHOW + 'No notification permission has been granted for this origin.');
};
I.listNotes = async (C, reg, filter) => O.notes(reg, filter == null || filter.tag === undefined ? '' : String(filter.tag)).map(row => I.noteFrom(C, reg, row));
// The members of a realm's `Notification`; `close` those of the document's own.
I.noteMembers = (C, close = null) => {
  getters(C.prototype, Object.fromEntries([...TEXTS, ...FLAGS, 'data'].map(t => [t, function () { return this[KEY][t]; }])));
  for (const list of ['vibrate', 'actions']) getters(C.prototype, { [list]() { return Object.freeze(this[KEY][list]); } });
  getters(C.prototype, Object.fromEntries(['click', 'show', 'error', 'close'].map(type => ['on' + type, [function () { return getHandler(this, type); }, function (v) { setHandler(this, type, v); }]])));
  I.defineProps(C.prototype, { close() { const k = this[KEY]; if (k.reg === undefined) close(this); else O.close(k.reg, k.id); } });
  Object.defineProperty(C.prototype, Symbol.toStringTag, { value: 'Notification', configurable: true });
};
({ NavigationPreloadManager });
}
