// APIs of modern Chrome, one chunk per feature (see `natives::chunk_source`):
// a page pays for one only when it names it.
//# chunk navigation
'use strict';
{
// The Navigation API (HTML 7.2.7). The entries are the shell's session
// history as the page's own origin may see it (`N.navEntries`). `navigate`
// events of what script starts are fired here (`I.navigateHook` & co., asked
// by `location`, `history` and forms), those of links and of the browser's
// back and forward by the page (`I.navigateEvent`).
const { I, N } = this;
const G = globalThis;
I.loadChunk('win');
I.loadChunk('dom');
I.loadChunk('net');
const { ID, KEY, EV, Event, EventTarget, dispatch, domErr, getters, defineProps, getHandler, setHandler, evClass, wrap } = I;
const illegal = name => { throw new TypeError(`Failed to construct '${name}': Illegal constructor`); };
const handlers = (C, ...types) => { for (const t of types) getters(C.prototype, { ['on' + t]: [function () { return getHandler(this, t); }, function (f) { setHandler(this, t, f); }] }); };
const trusted = ev => { ev[EV].trusted = true; return ev; };
const quiet = p => { p.catch(() => {}); return p; };
const abortError = message => domErr('AbortError', message);

// --- entries ----------------------------------------------------------------
class NavigationHistoryEntry extends EventTarget {
  constructor() { illegal('NavigationHistoryEntry'); }
  getState() { const k = this[KEY]; return k.gone || k.state === null ? undefined : JSON.parse(k.state); }
}
getters(NavigationHistoryEntry.prototype, {
  url() { return this[KEY].url; },
  key() { return this[KEY].key; },
  id() { return this[KEY].id; },
  index() { const k = this[KEY]; return k.gone ? -1 : k.index; },
  sameDocument() { const k = this[KEY]; return !k.gone && k.same; },
});
handlers(NavigationHistoryEntry, 'dispose');
// Objects by entry id: one per entry while it lives.
let known = new Map(), current = -1, list = [];
function sync() {
  const flat = N.navEntries(), next = new Map();
  current = flat[0];
  list = [];
  for (let i = 1; i < flat.length; i += 5) {
    const [key, id, url, same, state] = flat.slice(i, i + 5);
    let e = known.get(id);
    if (!e) { e = Object.create(NavigationHistoryEntry.prototype); }
    e[KEY] = { key, id, url, same, state, index: list.length, gone: false };
    next.set(id, e);
    list.push(e);
  }
  const gone = [...known.values()].filter(e => !next.has(e[KEY].id));
  known = next;
  return gone;
}
const dispose = gone => { for (const e of gone) { dispatch(e, trusted(new Event('dispose'))); e[KEY].gone = true; } };

// --- events and other objects -------------------------------------------------
class NavigationDestination { constructor() { illegal('NavigationDestination'); } getState() { const { state } = this[KEY]; return state == null ? undefined : JSON.parse(state); } }
getters(NavigationDestination.prototype, Object.fromEntries(['url', 'key', 'id', 'index', 'sameDocument'].map(k => [k, function () { return this[KEY][k]; }])));
class NavigationTransition { constructor() { illegal('NavigationTransition'); } }
getters(NavigationTransition.prototype, Object.fromEntries(['navigationType', 'from', 'to', 'committed', 'finished'].map(k => [k, function () { return this[KEY][k]; }])));
class NavigationActivation { constructor() { illegal('NavigationActivation'); } }
getters(NavigationActivation.prototype, Object.fromEntries(['navigationType', 'entry', 'from'].map(k => [k, function () { return this[KEY][k]; }])));
class NavigationCurrentEntryChangeEvent extends Event {
  constructor(type, init) {
    I.needArgs(arguments.length, 2, 'NavigationCurrentEntryChangeEvent');
    super(type, init);
    if (!init || init.from === undefined) throw new TypeError("Failed to construct 'NavigationCurrentEntryChangeEvent': Failed to read the 'from' property from 'NavigationCurrentEntryChangeEventInit': Required member is undefined.");
    this[KEY] = { navigationType: init.navigationType ?? null, from: init.from };
  }
}
getters(NavigationCurrentEntryChangeEvent.prototype, { navigationType() { return this[KEY].navigationType; }, from() { return this[KEY].from; } });
class NavigationPrecommitController {
  constructor() { illegal('NavigationPrecommitController'); }
  redirect(url, options) {
    const on = "Failed to execute 'redirect' on 'NavigationPrecommitController': ", { nav } = this[KEY];
    if (nav.committed || nav.over) throw domErr('InvalidStateError', on + 'The navigation has already been committed.');
    if (nav.type === 'traverse') throw domErr('InvalidStateError', on + 'Traversals cannot be redirected.');
    const to = N.resolve(String(url));
    if (to === null) throw domErr('SyntaxError', `${on}Invalid URL '${url}'.`);
    if (!rewritable(to)) throw domErr('SecurityError', on + 'The URL is not one this document can show.');
    nav.url = to;
    const o = options || {};
    if (o.state !== undefined) nav.state = I.serializeState(o.state, on);
    if (o.info !== undefined) nav.event[KEY].info = o.info;
    if (o.history === 'push' || o.history === 'replace') nav.type = o.history;
  }
  addHandler(handler) {
    const { nav } = this[KEY];
    if (typeof handler !== 'function') throw new TypeError("Failed to execute 'addHandler' on 'NavigationPrecommitController': parameter 1 is not of type 'Function'.");
    if (nav.committed || nav.over) throw domErr('InvalidStateError', "Failed to execute 'addHandler' on 'NavigationPrecommitController': The navigation has already been committed.");
    nav.handlers.push(handler);
  }
}
const FIELDS = { navigationType: 'push', destination: null, canIntercept: false, userInitiated: false, hashChange: false, signal: null, formData: null, downloadRequest: null, info: undefined, hasUAVisualTransition: false, sourceElement: null };
class NavigateEvent extends Event {
  constructor(type, init) {
    I.needArgs(arguments.length, 2, 'NavigateEvent');
    super(type, init);
    for (const k of ['destination', 'signal']) if (!init || init[k] === undefined) throw new TypeError(`Failed to construct 'NavigateEvent': Failed to read the '${k}' property from 'NavigateEventInit': Required member is undefined.`);
    this[KEY] = { nav: null };
    for (const k of Object.keys(FIELDS)) this[KEY][k] = init[k] === undefined ? FIELDS[k] : init[k];
  }
  intercept(options) {
    const on = "Failed to execute 'intercept' on 'NavigateEvent': ", k = this[KEY], { nav } = k;
    if (!nav || !this[EV].trusted) throw domErr('SecurityError', on + 'intercept() may only be called on a trusted event.');
    if (!k.canIntercept) throw domErr('SecurityError', on + "A navigation with URL '" + k.destination.url + "' cannot be intercepted by in a window with origin '" + N.origin() + "' and URL '" + N.docUrl() + "'.");
    if (!this[EV].dispatching) throw domErr('InvalidStateError', on + 'intercept() may only be called while the navigate event is being dispatched.');
    if (this.defaultPrevented) throw domErr('InvalidStateError', on + 'intercept() may not be called if the event has been canceled.');
    const o = options || {};
    const member = (name, words) => { const v = o[name]; if (v !== undefined && !words.includes(String(v))) throw new TypeError(`${on}Failed to read the '${name}' property from 'NavigationInterceptOptions': The provided value '${v}' is not a valid enum value of type ${name === 'scroll' ? 'NavigationScrollBehavior' : 'NavigationFocusReset'}.`); return v === undefined ? undefined : String(v); };
    if (o.handler !== undefined && typeof o.handler !== 'function') throw new TypeError(`${on}Failed to read the 'handler' property from 'NavigationInterceptOptions': The given value is not a function.`);
    if (o.precommitHandler !== undefined) {
      if (typeof o.precommitHandler !== 'function') throw new TypeError(`${on}Failed to read the 'precommitHandler' property from 'NavigationInterceptOptions': The given value is not a function.`);
      if (!this.cancelable) throw domErr('InvalidStateError', on + 'precommitHandler can only be used with a cancelable event.');
      nav.before.push(o.precommitHandler);
    }
    nav.intercepted = true;
    if (o.handler) nav.handlers.push(o.handler);
    const focus = member('focusReset', ['after-transition', 'manual']), scroll = member('scroll', ['after-transition', 'manual']);
    if (focus) nav.focusReset = focus;
    if (scroll) nav.scroll = scroll;
  }
  scroll() {
    const { nav } = this[KEY];
    if (!nav || !nav.intercepted || !nav.committed || nav.over) throw domErr('InvalidStateError', "Failed to execute 'scroll' on 'NavigateEvent': scroll() may only be called on an intercepted, committed navigation that has not finished.");
    if (nav.scrolled) throw domErr('InvalidStateError', "Failed to execute 'scroll' on 'NavigateEvent': scroll() already called.");
    scrollFor(nav);
  }
}
getters(NavigateEvent.prototype, Object.fromEntries(Object.keys(FIELDS).map(k => [k, function () { return this[KEY][k]; }])));

// --- one navigation -----------------------------------------------------------
// The one being carried out: `{ type, url, state, event, controller, api,
// intercepted, before, handlers, … }`; `api`: the promises of the method that
// started it.
let ongoing = null;
// A call of `navigate()`, `reload()`, `traverseTo()` waiting for its event.
let calling = null;
const promises = () => { const committed = Promise.withResolvers(), finished = Promise.withResolvers(); quiet(committed.promise); quiet(finished.promise); return { committed, finished, info: undefined, state: null, entry: null }; };
const result = api => ({ committed: api.committed.promise, finished: api.finished.promise });
const rejected = e => { const api = promises(); api.committed.reject(e); api.finished.reject(e); return result(api); };
const settle = (api, error) => { if (!api) return; api.committed.reject(error); api.finished.reject(error); };
const sameButFragment = (a, b) => a.split('#', 1)[0] === b.split('#', 1)[0];
// Whether `pushState` could go to `url`.
const rewritable = url => {
  const from = N.urlParse(N.docUrl(), null), to = N.urlParse(url, null);
  if (!from || !to || [2, 3, 4, 6, 7].some(i => from[i] !== to[i])) return false;
  if (to[2] === 'http:' || to[2] === 'https:') return true;
  return to[2] === 'file:' ? from[8] === to[8] : sameButFragment(N.docUrl(), url);
};
// Fires `navigate`. 'go': the caller carries it out; 'stop': canceled, or
// carried out here.
function navigate({ type, url, same, user = false, cancelable = true, source = null, download = null, formData = null, entry = null, json }) {
  const api = calling;
  calling = null;
  const here = N.docUrl();
  const from = list[current] || null;
  const destination = Object.create(NavigationDestination.prototype);
  const target = entry && entry[KEY];
  destination[KEY] = { url, sameDocument: same, key: target ? target.key : '', id: target ? target.id : '', index: target ? target.index : -1, state: target ? target.state : api ? api.state : type === 'reload' && from ? from[KEY].state : null };
  if (ongoing) abort(ongoing, abortError('Navigation was aborted'));
  const controller = new G.AbortController();
  const nav = { type, url, same, state: destination[KEY].state, json, controller, api, from, entry, event: null, intercepted: false, committed: false, over: false, scrolled: false, before: [], handlers: [], focusReset: null, scroll: null, transition: null };
  const canIntercept = rewritable(url) && (type !== 'traverse' || same) && list.length > 0;
  const event = trusted(new NavigateEvent('navigate', {
    cancelable, navigationType: type, destination, canIntercept, userInitiated: user,
    hashChange: same && type !== 'reload' && json === undefined && sameButFragment(here, url) && here !== url,
    signal: controller.signal, formData, downloadRequest: download, info: api ? api.info : undefined, sourceElement: source,
  }));
  event[KEY].nav = nav;
  nav.event = event;
  ongoing = nav;
  if (!dispatch(navigation, event)) {
    abort(nav, abortError('Navigation was aborted'));
    return 'stop';
  }
  if (nav.over) return 'stop';
  if (!nav.intercepted) {
    // Another document replaces this one: its promises never settle.
    if (!same) ongoing = null;
    return 'go';
  }
  start(nav);
  if (nav.before.length) { precommit(nav); return type === 'traverse' ? 'hold' : 'stop'; }
  if (type === 'traverse') return 'keep';
  commit(nav);
  return 'stop';
}
function start(nav) {
  const committed = Promise.withResolvers(), finished = Promise.withResolvers();
  quiet(committed.promise);
  quiet(finished.promise);
  const t = nav.transition = Object.create(NavigationTransition.prototype);
  t[KEY] = { navigationType: nav.type, from: nav.from, to: nav.event.destination, committed: committed.promise, finished: finished.promise, settle: { committed, finished } };
  transition = t;
}
async function precommit(nav) {
  const controller = Object.create(NavigationPrecommitController.prototype);
  controller[KEY] = { nav };
  try { await Promise.all(nav.before.map(f => f.call(undefined, controller))); } catch (e) { if (!nav.over) abort(nav, e); return; }
  if (nav.over) return;
  if (nav.type === 'traverse') { go(nav); return; }
  commit(nav);
}
// The document takes the URL of an intercepted navigation.
function commit(nav) {
  if (nav.type !== 'reload') {
    N.pushState(nav.json === undefined ? null : nav.json, nav.url, nav.type === 'replace');
    if (nav.state !== null) N.navState(nav.state, false);
  }
  navigated(nav.type);
}
let transition = null;
// The current entry changed; `ongoing` (when it is this navigation) goes on to
// its handlers.
function navigated(type) {
  const before = list[current] || null, nav = ongoing;
  if (nav && !nav.committed) type = nav.type;
  if (nav && nav.api && !nav.intercepted && nav.state !== null && type !== 'traverse' && type !== 'reload') N.navState(nav.state, false);
  const gone = sync();
  if (nav && nav.api) nav.api.entry = list[current];
  const ev = trusted(new NavigationCurrentEntryChangeEvent('currententrychange', { navigationType: type, from: before }));
  dispatch(navigation, ev);
  dispose(gone);
  if (!nav || nav.over || nav.committed) return;
  nav.committed = true;
  if (nav.api) nav.api.committed.resolve(nav.api.entry);
  if (nav.transition) nav.transition[KEY].settle.committed.resolve();
  run(nav);
}
async function run(nav) {
  const tasks = nav.handlers.map(f => { try { return Promise.resolve(f.call(undefined)); } catch (e) { return Promise.reject(e); } });
  if (!tasks.length) tasks.push(Promise.resolve());
  try { await Promise.all(tasks); } catch (e) { if (!nav.over) { resetFocus(nav); abort(nav, e, true); } return; }
  if (nav.over) return;
  nav.over = true;
  if (ongoing === nav) ongoing = null;
  if (nav.intercepted) {
    resetFocus(nav);
    if (nav.scroll !== 'manual' && !nav.scrolled && nav.type !== 'reload') scrollFor(nav);
  }
  dispatch(navigation, trusted(new Event('navigatesuccess')));
  if (nav.api) nav.api.finished.resolve(nav.api.entry);
  if (nav.transition) { nav.transition[KEY].settle.finished.resolve(); if (transition === nav.transition) transition = null; }
}
function abort(nav, error) {
  if (nav.over) return;
  nav.over = true;
  if (ongoing === nav) ongoing = null;
  if (nav.event[EV].dispatching) nav.event.preventDefault();
  nav.controller.abort(error);
  const message = error instanceof G.DOMException ? '' : error instanceof Error ? `${error.name}: ${error.message}` : String(error);
  dispatch(navigation, trusted(new I.ErrorEvent('navigateerror', { error, message: `Uncaught ${message}`, filename: N.docUrl() })));
  settle(nav.api, error);
  if (nav.transition) { const { committed, finished } = nav.transition[KEY].settle; committed.reject(error); finished.reject(error); if (transition === nav.transition) transition = null; }
}
function resetFocus(nav) {
  if (nav.focusReset === 'manual' || !nav.intercepted) return;
  const auto = G.document.querySelector('[autofocus]'), focused = G.document.activeElement;
  if (auto) auto.focus(); else if (focused && focused !== G.document.body && focused.blur) focused.blur();
}
function scrollFor(nav) {
  nav.scrolled = true;
  const p = nav.type === 'traverse' || nav.type === 'reload' ? N.navScroll() : N.fragmentPoint();
  if (p.length) I.scrollToPoint(p[0], p[1]);
  else if (nav.type === 'push' || nav.type === 'replace') { if (!N.docUrl().includes('#')) I.scrollToPoint(0, 0); }
}

// --- who starts them ----------------------------------------------------------
// `location`, `history.pushState`/`replaceState` (`json`: their state).
I.navigateHook = (href, replace, json) => {
  const url = N.resolve(href);
  if (url === null) return true;
  const here = N.docUrl(), same = json !== undefined || (url.includes('#') && sameButFragment(here, url));
  // (A script's navigation before the end of the load replaces the entry.)
  replace = replace || (json === undefined && url === here) || (!same && !N.activation()[1] && G.document.readyState !== 'complete');
  return navigate({ type: replace ? 'replace' : 'push', url, same, json }) === 'go';
};
I.submitHook = (form, submitter) => {
  const read = (own, name) => (submitter && submitter.getAttribute(own)) ?? form.getAttribute(name) ?? '';
  if (/^\s*dialog\s*$/i.test(read('formmethod', 'method')) || !/^\s*(?:_self|_top|_parent)?\s*$/i.test(read('formtarget', 'target'))) return true;
  const post = /^\s*post\s*$/i.test(read('formmethod', 'method'));
  let url = N.resolve(read('formaction', 'action') || N.docUrl());
  if (url === null || /^(?:javascript|mailto):/.test(url)) return true;
  const data = I.formDataOf(form, submitter ? submitter[ID] : null);
  if (!post) url = N.urlSet(url.split('#', 1)[0], 'search', new G.URLSearchParams([...data].map(([k, v]) => [k, typeof v === 'string' ? v : v.name])).toString());
  return navigate({ type: 'push', url, same: false, user: N.activation()[0], source: submitter || form, formData: post ? data : null }) === 'go';
};
I.reloadHook = () => navigate({ type: 'reload', url: N.docUrl(), same: false }) === 'go';
// Traversals script starts: the event comes in a task of its own; the shell
// then moves (`going`: the entry whose event was fired already).
let going = null;
const go = nav => { going = { id: nav.entry[KEY].id, keep: nav.intercepted }; N.historyGo(nav.entry[KEY].index - current); };
const traverse = (to, api) => {
  I.addTimer(() => {
    if (!list.includes(to)) { settle(api, domErr('InvalidStateError', 'Invalid key')); return; }
    calling = api;
    const { url, same } = to[KEY], answer = navigate({ type: 'traverse', url, same, entry: to, user: false });
    if (answer === 'go' || answer === 'keep') { going = { id: to[KEY].id, keep: answer === 'keep' }; N.historyGo(to[KEY].index - current); }
  }, 0, [], false);
};
// `true`: the traversal is on its way.
I.traverseHook = delta => {
  if (delta === 0) return !I.reloadHook();
  const to = list[current + delta];
  if (to) traverse(to, null);
  return !!to;
};
I.navigateEvent = (type, url, same, user, cancelable, source, [download, id]) => {
  const entry = id == null ? null : known.get(id) || null;
  if (type === 'traverse' && going && going.id === id) { const { keep } = going; going = null; return keep ? 2 : 0; }
  going = null;
  if (type === 'traverse' && !entry) return 0;
  const answer = navigate({ type: type === 'push' && url === N.docUrl() ? 'replace' : type, url, same, user, cancelable, source: source == null ? null : wrap(source), download: download ?? null, entry });
  return answer === 'go' ? 0 : answer === 'keep' ? 2 : 1;
};
I.navigated = navigated;

class Navigation extends EventTarget {
  constructor() { illegal('Navigation'); }
  entries() { return list.slice(); }
  updateCurrentEntry(options) {
    const on = "Failed to execute 'updateCurrentEntry' on 'Navigation': ";
    I.needArgs(arguments.length, 1, 'updateCurrentEntry', 'Navigation');
    if (!options || typeof options !== 'object' || options.state === undefined) throw new TypeError(`${on}Failed to read the 'state' property from 'NavigationUpdateCurrentEntryOptions': Required member is undefined.`);
    const from = list[current];
    if (!from) throw domErr('InvalidStateError', on + 'Navigation.currentEntry is null.');
    N.navState(I.serializeState(options.state, on), false);
    sync();
    dispatch(navigation, trusted(new NavigationCurrentEntryChangeEvent('currententrychange', { navigationType: null, from })));
  }
  navigate(url, options) {
    I.needArgs(arguments.length, 1, 'navigate', 'Navigation');
    const o = options || {}, to = N.resolve(String(url));
    if (o.history !== undefined && !['auto', 'push', 'replace'].includes(o.history)) throw new TypeError(`Failed to execute 'navigate' on 'Navigation': Failed to read the 'history' property from 'NavigationNavigateOptions': The provided value '${o.history}' is not a valid enum value of type NavigationHistoryBehavior.`);
    if (to === null) return rejected(domErr('SyntaxError', `Invalid URL '${url}'.`));
    if (o.history === 'push' && /^javascript:/i.test(to)) return rejected(domErr('NotSupportedError', "A \"push\" navigation was explicitly requested, but only a \"replace\" navigation is possible when navigating to a javascript: URL."));
    const api = promises();
    try { if (o.state !== undefined) api.state = I.serializeState(o.state, "Failed to execute 'navigate' on 'Navigation': "); } catch (e) { return rejected(e); }
    api.info = o.info;
    calling = api;
    const here = N.docUrl(), same = to.includes('#') && sameButFragment(here, to);
    const replace = o.history === 'replace' || (o.history !== 'push' && (to === here || (!same && G.document.readyState !== 'complete')));
    if (navigate({ type: replace ? 'replace' : 'push', url: to, same }) !== 'go') return result(api);
    if (!same && api.state !== null) N.navState(api.state, true);
    if (N.navigate(to, replace, false)) I.fragmentNavigated(replace);
    return result(api);
  }
  reload(options) {
    const o = options || {}, api = promises(), at = list[current];
    try { api.state = o.state !== undefined ? I.serializeState(o.state, "Failed to execute 'reload' on 'Navigation': ") : at ? at[KEY].state : null; } catch (e) { return rejected(e); }
    api.info = o.info;
    calling = api;
    const { state } = api;
    if (navigate({ type: 'reload', url: N.docUrl(), same: false }) === 'go') { if (o.state !== undefined) N.navState(state, false); N.historyGo(0); }
    else if (o.state !== undefined && api.entry) { N.navState(state, false); sync(); }
    return result(api);
  }
  traverseTo(key, options) {
    I.needArgs(arguments.length, 1, 'traverseTo', 'Navigation');
    const to = list.find(e => e[KEY].key === String(key));
    if (!to) return rejected(domErr('InvalidStateError', 'Invalid key'));
    if (to === list[current]) { const api = promises(); api.committed.resolve(to); api.finished.resolve(to); return result(api); }
    const api = promises();
    api.info = options ? options.info : undefined;
    traverse(to, api);
    return result(api);
  }
  back(options) { return this.canGoBack ? this.traverseTo(list[current - 1][KEY].key, options) : rejected(domErr('InvalidStateError', 'Cannot go back')); }
  forward(options) { return this.canGoForward ? this.traverseTo(list[current + 1][KEY].key, options) : rejected(domErr('InvalidStateError', 'Cannot go forward')); }
}
getters(Navigation.prototype, {
  currentEntry() { return list[current] || null; },
  transition() { return transition; },
  activation() {
    if (!activation) {
      const type = I.performance.getEntriesByType('navigation')[0].type, entry = first;
      activation = Object.create(NavigationActivation.prototype);
      const navigationType = type === 'reload' ? 'reload' : type === 'back_forward' ? 'traverse' : entry && entry[KEY].index ? 'push' : 'replace';
      activation[KEY] = { entry, navigationType, from: navigationType === 'push' ? list[entry.index - 1] || null : navigationType === 'reload' ? entry : null };
    }
    return activation;
  },
  canGoBack() { return current > 0; },
  canGoForward() { return current >= 0 && current + 1 < list.length; },
});
handlers(Navigation, 'navigate', 'navigatesuccess', 'navigateerror', 'currententrychange');
let activation = null;
for (const C of [Navigation, NavigateEvent, NavigationActivation, NavigationCurrentEntryChangeEvent, NavigationDestination, NavigationHistoryEntry, NavigationPrecommitController, NavigationTransition]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
I.fixLengths(Navigation.prototype, 'navigate:1 reload:0 traverseTo:1 back:0 forward:0 updateCurrentEntry:1');
I.fixLengths(NavigateEvent.prototype, 'intercept:0');
const navigation = Object.create(Navigation.prototype);
N.navUse();
sync();
const first = list[current] || null;
({ navigation, Navigation, NavigateEvent, NavigationActivation, NavigationCurrentEntryChangeEvent, NavigationDestination, NavigationHistoryEntry, NavigationPrecommitController, NavigationTransition });
}
//# chunk vitals
'use strict';
{
const { I, N } = this;
I.loadChunk('win');
// What `PerformanceObserver` reports beyond the timeline: event timing (the
// `win` chunk records it), the largest paint, layout shifts and long tasks
// (`page/src/vitals.rs`).
const { KEY, getters, wrap, illegal } = I;
const { PE, PerformanceEntry } = I.perfBase;
const make = (C, name, type, start, duration, more) => {
  const e = Object.create(C.prototype);
  e[KEY] = Object.assign({ name, type, start, duration, detail: null }, more);
  return e;
};
const define = (C, fields, json) => {
  getters(C.prototype, Object.fromEntries(fields.map(k => [k, function () { return this[KEY][k]; }])));
  Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
  if (json) I.defineProps(C.prototype, { toJSON() { const o = super_(this); for (const k of json) o[k] = this[k]; return o; } });
};
const super_ = e => PerformanceEntry.prototype.toJSON.call(e);
class PerformanceEventTiming extends PerformanceEntry { constructor() { illegal('PerformanceEventTiming'); } }
class LargestContentfulPaint extends PerformanceEntry { constructor() { illegal('LargestContentfulPaint'); } }
class LayoutShift extends PerformanceEntry { constructor() { illegal('LayoutShift'); } }
class LayoutShiftAttribution { constructor() { illegal('LayoutShiftAttribution'); } }
class PerformanceLongTaskTiming extends PerformanceEntry { constructor() { illegal('PerformanceLongTaskTiming'); } }
class TaskAttributionTiming extends PerformanceEntry { constructor() { illegal('TaskAttributionTiming'); } }
class VisibilityStateEntry extends PerformanceEntry { constructor() { illegal('VisibilityStateEntry'); } }
// (An element removed from the document is not told.)
const shown = id => { const n = wrap(id); return n && n.isConnected ? n : null; };
define(PerformanceEventTiming, ['processingStart', 'processingEnd', 'cancelable', 'interactionId'], ['processingStart', 'processingEnd', 'cancelable']);
getters(PerformanceEventTiming.prototype, { target() { const t = this[KEY].target; return t && t.isConnected ? t : null; } });
define(LargestContentfulPaint, ['renderTime', 'loadTime', 'size', 'id', 'url', 'paintTime', 'presentationTime'], ['paintTime', 'presentationTime', 'size', 'renderTime', 'loadTime', 'id', 'url']);
getters(LargestContentfulPaint.prototype, { element() { return shown(this[KEY].node); } });
define(LayoutShift, ['value', 'hadRecentInput', 'lastInputTime', 'sources'], ['value', 'hadRecentInput', 'lastInputTime', 'sources']);
define(LayoutShiftAttribution, ['previousRect', 'currentRect']);
getters(LayoutShiftAttribution.prototype, { node() { return shown(this[KEY].node); } });
define(PerformanceLongTaskTiming, ['attribution'], ['attribution']);
define(TaskAttributionTiming, ['containerType', 'containerSrc', 'containerId', 'containerName'], ['containerType', 'containerSrc', 'containerId', 'containerName']);
define(VisibilityStateEntry, []);

const round = t => Math.round(t * 10) / 10;
const entryOf = row => {
  const [, kind, at] = row;
  if (kind === 1) {
    const [node, size, image] = row.slice(3), el = wrap(node);
    const url = image && el ? String(el.currentSrc || el.src || '') : '';
    let loadTime = 0;
    if (url) { const r = I.performance.getEntriesByName(url, 'resource')[0]; if (r) loadTime = r.responseEnd; }
    return make(LargestContentfulPaint, '', 'largest-contentful-paint', at, 0, { renderTime: at, paintTime: at, presentationTime: at, loadTime, size, id: el ? el.id : '', url, node });
  }
  if (kind === 2) {
    const [value, hadRecentInput, moved] = row.slice(3);
    const sources = moved.map(m => {
      const s = Object.create(LayoutShiftAttribution.prototype);
      s[KEY] = { node: m[0], previousRect: new I.geometry.DOMRectReadOnly(m[1], m[2], m[3], m[4]), currentRect: new I.geometry.DOMRectReadOnly(m[5], m[6], m[7], m[8]) };
      return s;
    });
    return make(LayoutShift, '', 'layout-shift', at, 0, { value, hadRecentInput, lastInputTime: I.eventTiming.lastInput, sources: Object.freeze(sources) });
  }
  const container = { containerType: 'window', containerSrc: '', containerId: '', containerName: '' };
  const attribution = Object.freeze([make(TaskAttributionTiming, 'unknown', 'taskattribution', 0, 0, container)]);
  return make(PerformanceLongTaskTiming, 'self', 'longtask', round(row[3]), Math.round(row[4]), { attribution });
};
let last = 0;
const kept = { 'largest-contentful-paint': [], 'layout-shift': [], longtask: [] };
const poll = notify => {
  for (const row of N.vitals(last)) {
    last = row[0];
    const e = entryOf(row), list = kept[e.entryType];
    if (list.length < 200) list.push(e);
    if (notify) I.perfNotify(e);
  }
};
I.vitalsReady = () => poll(true);
const timing = r => make(PerformanceEventTiming, r.name, r.type, r.start, r.duration,
  { processingStart: r.begin, processingEnd: r.end, cancelable: r.cancelable, target: r.target, interactionId: r.interactionId });
const T = I.eventTiming;
T.entry = r => r.entry || (r.entry = timing(r));
// The entries `observe({ type, buffered: true })` starts with, and from now
// on notifications of `type`.
const KINDS = { 'largest-contentful-paint': 1, 'layout-shift': 2, longtask: 4 };
I.observeVitals = types => {
  let kinds = 0;
  for (const t of types) kinds |= KINDS[t] || 0;
  if (kinds) { poll(true); N.vitalsWant(kinds); }
  if (types.includes('event') || types.includes('first-input')) T.notify = I.perfNotify;
};
I.vitalEntries = type => {
  if (type === 'event') return T.slow.map(T.entry);
  if (type === 'first-input') return T.first ? [T.entry(T.first)] : [];
  if (type === 'visibility-state') return visibility.slice();
  if (KINDS[type]) { poll(false); return kept[type].slice(); }
  return [];
};
// `document.visibilityState` over time: the first state, then changes.
const visibility = [make(VisibilityStateEntry, document.visibilityState, 'visibility-state', 0, 0)];
I.visibilityEntries = () => visibility.slice();
document.addEventListener('visibilitychange', () => {
  const e = make(VisibilityStateEntry, document.visibilityState, 'visibility-state', N.now(), 0);
  if (visibility.length < 50) visibility.push(e);
  if (I.perfNotify) I.perfNotify(e);
});
({ PerformanceEventTiming, LargestContentfulPaint, LayoutShift, LayoutShiftAttribution, PerformanceLongTaskTiming, TaskAttributionTiming, VisibilityStateEntry });
}
//# chunk highlight
'use strict';
{
const { I, N } = this;
I.loadChunk('range');
// Custom highlights: named sets of ranges painted with `::highlight(name)`.
const { KEY, ID, getters, defineProps, illegal } = I;
const G = globalThis;
let scheduled = false;
// The engine gets the registered highlights once per task, lowest priority
// first, then in registration order.
const changed = () => {
  if (scheduled) return;
  scheduled = true;
  I.addTimer(() => {
    scheduled = false;
    const all = [...registry[KEY]].sort((a, b) => a[1].priority - b[1].priority);
    const flat = set => [...set[KEY].set].map(r => [r.startContainer[ID], r.startOffset, r.endContainer[ID], r.endOffset]).flat();
    N.setHighlights(all.map(([name]) => name), all.map(([, h]) => flat(h)));
  }, 0, [], false);
};
const using = h => { for (const other of registry[KEY].values()) if (other === h) { changed(); return; } };
I.rangeMoved = () => { if (registry[KEY].size) changed(); };
const TYPES = ['highlight', 'spelling-error', 'grammar-error'];
const rangeArg = (r, on) => { if (!(r instanceof G.AbstractRange)) throw new TypeError(`${on}parameter 1 is not of type 'AbstractRange'.`); return r; };
class Highlight {
  constructor(...ranges) { for (const r of ranges) rangeArg(r, "Failed to construct 'Highlight': "); this[KEY] = { set: new Set(ranges), priority: 0, type: 'highlight' }; }
  add(range) { if (!arguments.length) I.needArgs(0, 1, 'add', 'Highlight'); this[KEY].set.add(rangeArg(range, "Failed to execute 'add' on 'Highlight': ")); using(this); return this; }
  clear() { this[KEY].set.clear(); using(this); }
  delete(range) { const had = this[KEY].set.delete(rangeArg(range, "Failed to execute 'delete' on 'Highlight': ")); if (had) using(this); return had; }
  has(range) { return this[KEY].set.has(rangeArg(range, "Failed to execute 'has' on 'Highlight': ")); }
  forEach(f, self) { this[KEY].set.forEach((v, k) => f.call(self, v, k, this)); }
  entries() { return this[KEY].set.entries(); }
  keys() { return this[KEY].set.keys(); }
  values() { return this[KEY].set.values(); }
}
getters(Highlight.prototype, {
  size() { return this[KEY].set.size; },
  priority: [function () { return this[KEY].priority; }, function (v) { this[KEY].priority = v | 0; using(this); }],
  type: [function () { return this[KEY].type; }, function (v) { v = String(v); if (TYPES.includes(v)) this[KEY].type = v; }],
});
class HighlightRegistry {
  constructor() { illegal('HighlightRegistry'); }
  set(name, highlight) {
    I.needArgs(arguments.length, 2, 'set', 'HighlightRegistry');
    if (!(highlight instanceof Highlight)) throw new TypeError("Failed to execute 'set' on 'HighlightRegistry': parameter 2 is not of type 'Highlight'.");
    this[KEY].set(String(name), highlight);
    changed();
    return this;
  }
  get(name) { return this[KEY].get(String(name)); }
  has(name) { return this[KEY].has(String(name)); }
  delete(name) { const had = this[KEY].delete(String(name)); if (had) changed(); return had; }
  clear() { this[KEY].clear(); changed(); }
  forEach(f, self) { this[KEY].forEach((v, k) => f.call(self, v, k, this)); }
  entries() { return this[KEY].entries(); }
  keys() { return this[KEY].keys(); }
  values() { return this[KEY].values(); }
}
getters(HighlightRegistry.prototype, { size() { return this[KEY].size; } });
for (const [C, iterate] of [[Highlight, 'values'], [HighlightRegistry, 'entries']]) {
  const own = Object.getOwnPropertyDescriptors(C.prototype);
  for (const [k, d] of Object.entries(own)) if (k !== 'constructor') Object.defineProperty(C.prototype, k, { ...d, enumerable: true });
  Object.defineProperty(C.prototype, Symbol.iterator, { value: C.prototype[iterate], writable: true, configurable: true });
  Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
}
const registry = I.highlights = Object.create(HighlightRegistry.prototype);
registry[KEY] = new Map();
({ Highlight, HighlightRegistry });
}
