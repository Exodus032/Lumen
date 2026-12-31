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
  const controller = new I.ours.AbortController();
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
    if (nav.state !== null) N.navState(nav.state, null);
  }
  navigated(nav.type);
}
let transition = null;
// The current entry changed; `ongoing` (when it is this navigation) goes on to
// its handlers.
function navigated(type) {
  const before = list[current] || null, nav = ongoing;
  if (nav && !nav.committed) type = nav.type;
  if (type === 'push' || type === 'replace') N.navReport();
  if (nav && nav.api && !nav.intercepted && nav.state !== null && type !== 'traverse' && type !== 'reload') N.navState(nav.state, null);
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
  const message = error instanceof I.ours.DOMException ? '' : N.errorInfo(error)[0] ?? String(error);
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
  if (!post) url = N.urlSet(url.split('#', 1)[0], 'search', new I.ours.URLSearchParams([...data].map(([k, v]) => [k, typeof v === 'string' ? v : v.name])).toString());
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
    N.navState(I.serializeState(options.state, on), null);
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
    if (!same && api.state !== null) N.navState(api.state, to);
    if (N.navigate(to, replace, false)) I.fragmentNavigated(replace);
    return result(api);
  }
  reload(options) {
    const o = options || {}, api = promises(), at = list[current];
    try { api.state = o.state !== undefined ? I.serializeState(o.state, "Failed to execute 'reload' on 'Navigation': ") : at ? at[KEY].state : null; } catch (e) { return rejected(e); }
    api.info = o.info;
    calling = api;
    const { state } = api;
    if (navigate({ type: 'reload', url: N.docUrl(), same: false }) === 'go') { if (o.state !== undefined) N.navState(state, null); N.historyGo(0); }
    else if (o.state !== undefined && api.entry) { N.navState(state, null); sync(); }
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
      I.loadChunk('perf');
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
// `PageSwapEvent.activation`: what comes after this document.
I.activationTo = ([navigationType, key, id, url, index, state]) => {
  sync();
  let entry = known.get(id);
  if (!entry) {
    entry = Object.create(NavigationHistoryEntry.prototype);
    entry[KEY] = { key, id, url, same: false, state: state || null, index: +index, gone: false };
  }
  const a = Object.create(NavigationActivation.prototype);
  a[KEY] = { navigationType, entry, from: list[current] || null };
  return a;
};
({ navigation, Navigation, NavigateEvent, NavigationActivation, NavigationCurrentEntryChangeEvent, NavigationDestination, NavigationHistoryEntry, NavigationPrecommitController, NavigationTransition });
}
//# chunk vitals
'use strict';
{
const { I, N } = this;
I.loadChunk('perf');
// (For `DOMRectReadOnly`.)
I.loadChunk('dom');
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
define(I.PerformanceElementTiming, ['renderTime', 'loadTime', 'intersectionRect', 'identifier', 'naturalWidth', 'naturalHeight', 'id', 'url', 'paintTime', 'presentationTime'],
  ['paintTime', 'presentationTime', 'renderTime', 'loadTime', 'intersectionRect', 'identifier', 'naturalWidth', 'naturalHeight', 'id', 'url']);
getters(I.PerformanceElementTiming.prototype, { element() { return shown(this[KEY].node); } });
define(LayoutShift, ['value', 'hadRecentInput', 'lastInputTime', 'sources'], ['value', 'hadRecentInput', 'lastInputTime', 'sources']);
define(LayoutShiftAttribution, ['previousRect', 'currentRect']);
I.defineProps(LayoutShiftAttribution.prototype, { toJSON() { return { previousRect: this.previousRect, currentRect: this.currentRect }; } });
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
  if (kind === 8) {
    const [node, identifier, id, x, y, width, height, naturalWidth, naturalHeight] = row.slice(3), image = naturalWidth !== undefined, el = wrap(node);
    const url = image && el ? String(el.currentSrc || el.src || '') : '', r = url && I.performance.getEntriesByName(url, 'resource')[0];
    return make(I.PerformanceElementTiming, image ? 'image-paint' : 'text-paint', 'element', at, 0, { renderTime: at, paintTime: at, presentationTime: at, loadTime: r ? r.responseEnd : image ? at : 0,
      intersectionRect: new I.geometry.DOMRectReadOnly(x, y, width, height), identifier, naturalWidth: naturalWidth ?? 0, naturalHeight: naturalHeight ?? 0, id, url, node });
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
const kept = { element: [], 'largest-contentful-paint': [], 'layout-shift': [], longtask: [] };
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
const KINDS = { 'largest-contentful-paint': 1, 'layout-shift': 2, longtask: 4, element: 8 };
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
I.listen.call(document, 'visibilitychange', () => {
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
const rangeArg = (r, on) => { if (!(r instanceof I.ours.AbstractRange)) throw new TypeError(`${on}parameter 1 is not of type 'AbstractRange'.`); return r; };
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
//# chunk typed
'use strict';
{
const { I, N } = this;
I.loadChunk('win');
I.loadChunk('dom');
// CSS Typed OM: values as objects over the same declarations and computed
// styles the string APIs use.
const { KEY, getters, domErr, cssBlock, cssName } = I;
const G = globalThis;
const illegal = name => { throw new TypeError(`Failed to construct '${name}': Illegal constructor`); };
const MAKE = Symbol('make');

// --- units ------------------------------------------------------------------
const UNITS = { percent: 'percent', number: '', fr: 'flex' };
for (const [kind, names] of Object.entries({
  length: 'em rem ex rex ch rch ic ric lh rlh cap rcap vw vh vi vb vmin vmax svw svh svi svb svmin svmax lvw lvh lvi lvb lvmin lvmax dvw dvh dvi dvb dvmin dvmax cqw cqh cqi cqb cqmin cqmax cm mm in pt pc px q',
  angle: 'deg grad rad turn', time: 's ms', frequency: 'hz khz', resolution: 'dpi dpcm dppx x',
})) for (const u of names.split(' ')) UNITS[u] = kind;
// Units convertible into each other: factor to the first one.
const CANON = [{ px: 1, in: 96, cm: 96 / 2.54, mm: 96 / 25.4, q: 96 / 101.6, pt: 96 / 72, pc: 16 }, { deg: 1, grad: 0.9, rad: 180 / Math.PI, turn: 360 }, { s: 1, ms: 0.001 }, { hz: 1, khz: 1000 }, { dppx: 1, x: 1, dpi: 1 / 96, dpcm: 2.54 / 96 }];
const groupOf = unit => CANON.find(g => unit in g);
const unitName = u => { u = String(u).toLowerCase(); return u === '%' ? 'percent' : u; };
// (Six significant digits, as `%g` prints them.)
const print = n => {
  if (!n) return '0';
  const e = Math.floor(Math.log10(Math.abs(Number(n.toPrecision(6)))));
  if (e >= -5 && e < 6) return String(Number(n.toPrecision(6)));
  const [m, x] = n.toExponential(5).split('e');
  return `${Number(m)}e${x[0]}${x.slice(1).padStart(2, '0')}`;
};

// --- values -----------------------------------------------------------------
class CSSStyleValue {
  constructor(token, text, property) { if (token !== MAKE) illegal('CSSStyleValue'); this[KEY] = { text, property }; }
  toString() { return this[KEY].text; }
  static parse(property, text) { return parseAll(property, text, 'parse', arguments.length)[0]; }
  static parseAll(property, text) { return parseAll(property, text, 'parseAll', arguments.length); }
}
const sameType = (a, b) => { const k = Object.keys(a), l = Object.keys(b); return k.length === l.length && k.every(x => a[x] === b[x]); };
// The type of a sum: equal ones, or a percentage of the other's.
const sumType = types => {
  let t = null;
  for (const x of types) {
    if (!x) return null;
    if (t === null || sameType(t, x)) { t = x; continue; }
    if (sameType(x, { percent: 1 }) && Object.keys(t).length === 1) continue;
    if (sameType(t, { percent: 1 }) && Object.keys(x).length === 1) { t = x; continue; }
    return null;
  }
  return t;
};
const numeric = v => { if (v instanceof CSSNumericValue) return v; v = Number(v); if (!Number.isFinite(v)) throw new TypeError('The provided double value is non-finite.'); return new CSSUnitValue(v, 'number'); };
const mismatch = on => { throw new TypeError(`${on}Incompatible types`); };
const inner = v => { const s = v[TEXT](); return v instanceof CSSUnitValue || !s.startsWith('calc(') ? s : s.slice(4); };
const TEXT = Symbol('text');
class CSSNumericValue extends CSSStyleValue {
  constructor(token) { if (token !== MAKE) illegal('CSSNumericValue'); super(MAKE); }
  add(...v) { return combine('add', this, v.map(numeric)); }
  sub(...v) { return combine('sub', this, v.map(numeric).map(negate)); }
  mul(...v) { return multiply('mul', [...flat(this, CSSMathProduct), ...v.map(numeric)]); }
  div(...v) {
    return multiply('div', [...flat(this, CSSMathProduct), ...v.map(numeric).map(x => {
      if (!(x instanceof CSSUnitValue) || x.unit !== 'number') return new CSSMathInvert(x);
      if (!x.value) throw new RangeError("Failed to execute 'div' on 'CSSNumericValue': Can't divide-by-zero");
      return new CSSUnitValue(1 / x.value, 'number');
    })]);
  }
  min(...v) { return extreme('min', CSSMathMin, this, v); }
  max(...v) { return extreme('max', CSSMathMax, this, v); }
  equals(...v) { return v.map(numeric).every(x => equal(this, x)); }
  to(unit) {
    const on = "Failed to execute 'to' on 'CSSNumericValue': ";
    unit = unitName(unit);
    if (!(unit in UNITS)) throw domErr('SyntaxError', `${on}Invalid unit for conversion`);
    const terms = canonical(this), g = groupOf(unit), base = g ? Object.keys(g)[0] : unit;
    if (!terms || terms.size !== 1 || !terms.has(base)) throw new TypeError(`${on}Cannot convert to ${unit}`);
    return new CSSUnitValue(terms.get(base) / (g ? g[unit] : 1), unit);
  }
  toSum(...units) {
    const on = "Failed to execute 'toSum' on 'CSSNumericValue': ";
    const terms = canonical(this);
    if (!terms) throw new TypeError(`${on}Invalid value for conversion`);
    if (!units.length) return new CSSMathSum(...[...terms].sort((a, b) => (a[0] < b[0] ? -1 : 1)).map(([u, n]) => new CSSUnitValue(n, u)));
    const out = units.map(u => {
      u = unitName(u);
      if (!(u in UNITS)) throw domErr('SyntaxError', `${on}Invalid unit for conversion`);
      const g = groupOf(u), base = g ? Object.keys(g)[0] : u, n = terms.get(base) || 0;
      terms.delete(base);
      return new CSSUnitValue(n / (g ? g[u] : 1), u);
    });
    if (terms.size) throw new TypeError(`${on}Incompatible units for conversion`);
    return new CSSMathSum(...out);
  }
  type() { return { ...typeOf(this) }; }
  static parse(text) {
    const v = parseNumeric(String(text));
    if (!v) throw domErr('SyntaxError', "Failed to execute 'parse' on 'CSSNumericValue': Invalid math expression");
    return v;
  }
  toString() { return this[TEXT](); }
}
class CSSUnitValue extends CSSNumericValue {
  constructor(value, unit) {
    const on = "Failed to construct 'CSSUnitValue': ";
    if (arguments.length < 2) throw new TypeError(`${on}2 arguments required, but only ${arguments.length} present.`);
    value = Number(value);
    if (!Number.isFinite(value)) throw new TypeError(`${on}The provided double value is non-finite.`);
    const u = unitName(unit);
    if (!(u in UNITS)) throw new TypeError(`${on}Invalid unit: ${unit}`);
    super(MAKE);
    this[KEY] = { value, unit: u };
  }
  get value() { return this[KEY].value; }
  set value(v) { v = Number(v); if (!Number.isFinite(v)) throw new TypeError("Failed to set the 'value' property on 'CSSUnitValue': The provided double value is non-finite."); this[KEY].value = v; }
  get unit() { return this[KEY].unit; }
  [TEXT]() { const { value, unit } = this[KEY]; return print(value) + (unit === 'number' ? '' : unit === 'percent' ? '%' : unit); }
}
// Values by index (`values`, the parts of a transform, of unparsed text).
const indexed = (o, items) => { items.forEach((v, i) => { o[i] = v; }); return o; };
const list = o => { const out = []; for (let i = 0; Object.hasOwn(o, i); i++) out.push(o[i]); return out; };
const iterable = C => {
  I.defineProps(C.prototype, {
    entries() { return list(this).entries(); }, keys() { return list(this).keys(); }, values() { return list(this).values(); },
    forEach(f, self) { list(this).forEach((v, i) => f.call(self, v, i, this)); },
  });
  Object.defineProperty(C.prototype, Symbol.iterator, { value: C.prototype.values, writable: true, configurable: true });
};
class CSSNumericArray { constructor(token, items) { if (token !== MAKE) illegal('CSSNumericArray'); Object.freeze(indexed(this, items)); } get length() { return list(this).length; } }
iterable(CSSNumericArray);
class CSSMathValue extends CSSNumericValue {
  constructor(token, operator) { if (token !== MAKE) illegal('CSSMathValue'); super(MAKE); this[KEY] = { operator }; }
  get operator() { return this[KEY].operator; }
}
const operands = (name, args) => {
  const on = `Failed to construct '${name}': `;
  if (!args.length) throw domErr('SyntaxError', `${on}Arguments can't be empty`);
  return args.map(numeric);
};
const many = (o, name, args, sum) => {
  const v = operands(name, args);
  if (sum && !sumType(v.map(typeOf))) mismatch(`Failed to construct '${name}': `);
  o[KEY].values = new CSSNumericArray(MAKE, v);
};
const valuesOf = o => list(o[KEY].values);
const valuesGetter = { values() { return this[KEY].values; } };
const oneGetter = { value() { return this[KEY].value; } };
class CSSMathSum extends CSSMathValue {
  constructor(...args) { super(MAKE, 'sum'); many(this, 'CSSMathSum', args, true); }
  [TEXT]() { return `calc(${valuesOf(this).map((v, i) => (v instanceof CSSMathNegate ? `${i ? ' - ' : '-'}${inner(v.value)}` : `${i ? ' + ' : ''}${inner(v)}`)).join('')})`; }
}
class CSSMathProduct extends CSSMathValue {
  constructor(...args) { super(MAKE, 'product'); many(this, 'CSSMathProduct', args); }
  [TEXT]() { return `calc(${valuesOf(this).map((v, i) => (v instanceof CSSMathInvert ? `${i ? ' / ' : '1 / '}${inner(v.value)}` : `${i ? ' * ' : ''}${inner(v)}`)).join('')})`; }
}
class CSSMathNegate extends CSSMathValue {
  constructor(v) { super(MAKE, 'negate'); this[KEY].value = operands('CSSMathNegate', [v])[0]; }
  [TEXT]() { return `calc(-${inner(this.value)})`; }
}
class CSSMathInvert extends CSSMathValue {
  constructor(v) { super(MAKE, 'invert'); this[KEY].value = operands('CSSMathInvert', [v])[0]; }
  [TEXT]() { return `calc(1 / ${inner(this.value)})`; }
}
class CSSMathMin extends CSSMathValue {
  constructor(...args) { super(MAKE, 'min'); many(this, 'CSSMathMin', args, true); }
  [TEXT]() { return `min(${valuesOf(this).map(inner).join(', ')})`; }
}
class CSSMathMax extends CSSMathValue {
  constructor(...args) { super(MAKE, 'max'); many(this, 'CSSMathMax', args, true); }
  [TEXT]() { return `max(${valuesOf(this).map(inner).join(', ')})`; }
}
class CSSMathClamp extends CSSMathValue {
  constructor(lower, value, upper) {
    super(MAKE, 'clamp');
    const v = operands('CSSMathClamp', [lower, value, upper]);
    if (!sumType(v.map(typeOf))) mismatch("Failed to construct 'CSSMathClamp': ");
    Object.assign(this[KEY], { lower: v[0], value: v[1], upper: v[2] });
  }
  [TEXT]() { return `clamp(${[this.lower, this.value, this.upper].map(inner).join(', ')})`; }
}
for (const C of [CSSMathSum, CSSMathProduct, CSSMathMin, CSSMathMax]) getters(C.prototype, valuesGetter);
for (const C of [CSSMathNegate, CSSMathInvert]) getters(C.prototype, oneGetter);
getters(CSSMathClamp.prototype, { lower() { return this[KEY].lower; }, value() { return this[KEY].value; }, upper() { return this[KEY].upper; } });

function typeOf(v) {
  if (v instanceof CSSUnitValue) { const k = UNITS[v.unit]; return k ? { [k]: 1 } : {}; }
  if (v instanceof CSSMathNegate || v instanceof CSSMathClamp) return typeOf(v.value);
  if (v instanceof CSSMathInvert) return Object.fromEntries(Object.entries(typeOf(v.value)).map(([k, n]) => [k, -n]));
  if (!(v instanceof CSSMathProduct)) return sumType(valuesOf(v).map(typeOf));
  const out = {};
  for (const x of valuesOf(v)) for (const [k, n] of Object.entries(typeOf(x))) { out[k] = (out[k] || 0) + n; if (!out[k]) delete out[k]; }
  return out;
}
const flat = (v, C) => (v instanceof C ? valuesOf(v) : [v]);
const negate = v => (v instanceof CSSUnitValue ? new CSSUnitValue(-v.value, v.unit) : v instanceof CSSMathNegate ? v.value : new CSSMathNegate(v));
const oneUnit = v => v.every(x => x instanceof CSSUnitValue && x.unit === v[0].unit);
const combine = (name, first, rest) => {
  const v = [...flat(first, CSSMathSum), ...rest];
  if (!sumType(v.map(typeOf))) mismatch(`Failed to execute '${name}' on 'CSSNumericValue': `);
  return oneUnit(v) ? new CSSUnitValue(v.reduce((a, x) => a + x.value, 0), v[0].unit) : new CSSMathSum(...v);
};
const multiply = (name, v) => {
  const scaled = v.every(x => x instanceof CSSUnitValue) ? v.filter(x => x.unit !== 'number') : null;
  return scaled && scaled.length < 2 ? new CSSUnitValue(v.reduce((a, x) => a * x.value, 1), scaled.length ? scaled[0].unit : 'number') : new CSSMathProduct(...v);
};
const extreme = (name, C, first, rest) => {
  const v = [...flat(first, C), ...rest.map(numeric)];
  if (!sumType(v.map(typeOf))) mismatch(`Failed to execute '${name}' on 'CSSNumericValue': `);
  return oneUnit(v) ? new CSSUnitValue(Math[name](...v.map(x => x.value)), v[0].unit) : new C(...v);
};
const equal = (a, b) => {
  if (a.constructor !== b.constructor) return false;
  if (a instanceof CSSUnitValue) return a.value === b.value && a.unit === b.unit;
  if (a instanceof CSSMathClamp) return equal(a.lower, b.lower) && equal(a.value, b.value) && equal(a.upper, b.upper);
  if (a[KEY].value) return equal(a.value, b.value);
  const x = valuesOf(a), y = valuesOf(b);
  return x.length === y.length && x.every((v, i) => equal(v, y[i]));
};
// A sum of plain units as canonical unit → number; null when it is none.
const canonical = v => {
  if (v instanceof CSSUnitValue) { const g = groupOf(v.unit); return new Map([[g ? Object.keys(g)[0] : v.unit, v.value * (g ? g[v.unit] : 1)]]); }
  if (v instanceof CSSMathNegate) { const m = canonical(v.value); if (m) for (const [k, n] of m) m.set(k, -n); return m; }
  if (v instanceof CSSMathInvert) { const m = canonical(v.value); return m && m.size === 1 && m.has('number') && m.get('number') ? new Map([['number', 1 / m.get('number')]]) : null; }
  if (v instanceof CSSMathSum) {
    const out = new Map();
    for (const x of valuesOf(v)) { const m = canonical(x); if (!m) return null; for (const [k, n] of m) out.set(k, (out.get(k) || 0) + n); }
    return out;
  }
  if (v instanceof CSSMathProduct) {
    let out = new Map([['number', 1]]);
    for (const x of valuesOf(v)) {
      const m = canonical(x);
      if (!m) return null;
      const [by, terms] = m.size === 1 && m.has('number') ? [m, out] : [out, m];
      if (by.size !== 1 || !by.has('number')) return null;
      const f = by.get('number');
      out = new Map([...terms].map(([k, n]) => [k, n * f]));
    }
    return out;
  }
  const all = v instanceof CSSMathClamp ? [v.lower, v.value, v.upper].map(canonical) : valuesOf(v).map(canonical);
  if (!all.every(m => m && m.size === 1 && [...m.keys()][0] === [...all[0].keys()][0])) return null;
  const n = all.map(m => [...m.values()][0]), k = [...all[0].keys()][0];
  return new Map([[k, v instanceof CSSMathMin ? Math.min(...n) : v instanceof CSSMathMax ? Math.max(...n) : Math.max(n[0], Math.min(n[1], n[2]))]]);
};

// --- parsing ----------------------------------------------------------------
const NUMBER = /^[-+]?(?:\d+(?:\.\d+)?|\.\d+)(?:e[-+]?\d+)?(%|[a-z]+)?$/i;
const unitValue = text => {
  const m = NUMBER.exec(text);
  if (!m) return null;
  const unit = m[1] ? unitName(m[1]) : 'number';
  return unit in UNITS ? new CSSUnitValue(parseFloat(text), unit) : null;
};
function parseNumeric(text) {
  text = text.trim();
  const plain = unitValue(text);
  if (plain) return plain;
  const tokens = text.match(/[-+]?(?:\d+(?:\.\d+)?|\.\d+)(?:e[-+]?\d+)?(?:%|[a-z]+)?|(?:calc|min|max|clamp)\(|[-+*\/(),]|\s+|[^]/gi) || [];
  let i = 0;
  const skip = () => { while (i < tokens.length && !tokens[i].trim()) i++; };
  const args = () => { const out = [sum()]; for (skip(); tokens[i] === ','; skip()) { i++; out.push(sum()); } if (tokens[i++] !== ')') throw 0; return out; };
  const atom = () => {
    skip();
    const k = (tokens[i++] || '').toLowerCase();
    if (k === '(' || k === 'calc(') { const v = sum(); skip(); if (tokens[i++] !== ')') throw 0; return v; }
    if (k === 'min(') return new CSSMathMin(...args());
    if (k === 'max(') return new CSSMathMax(...args());
    if (k === 'clamp(') { const a = args(); if (a.length !== 3) throw 0; return new CSSMathClamp(...a); }
    const v = unitValue(k);
    if (!v) throw 0;
    return v;
  };
  const product = () => {
    const v = [atom()];
    for (skip(); tokens[i] === '*' || tokens[i] === '/'; skip()) {
      const by = tokens[i++] === '/', x = atom();
      v.push(!by ? x : x instanceof CSSUnitValue && x.unit === 'number' && x.value ? new CSSUnitValue(1 / x.value, 'number') : new CSSMathInvert(x));
    }
    return v.length === 1 ? v[0] : multiply('', v);
  };
  const sum = () => {
    const v = [product()];
    for (skip(); /^[-+]/.test(tokens[i] || ''); skip()) {
      // `+`/`-` with blanks around it.
      if (tokens[i].length > 1 || tokens[i - 1].trim() || (tokens[i + 1] || 'x').trim()) throw 0;
      const minus = tokens[i++] === '-', x = product();
      const same = v.findIndex(y => y instanceof CSSUnitValue && x instanceof CSSUnitValue && y.unit === x.unit);
      if (same >= 0) v[same] = new CSSUnitValue(v[same].value + (minus ? -x.value : x.value), x.unit);
      else v.push(minus ? new CSSMathNegate(x) : x);
    }
    return v.length === 1 ? v[0] : new CSSMathSum(...v);
  };
  try {
    if (!/^(calc|min|max|clamp)\(/i.test(text)) return null;
    const v = atom();
    skip();
    if (i < tokens.length) return null;
    return v instanceof CSSUnitValue ? new CSSMathSum(v) : v;
  } catch (_) { return null; }
}
class CSSKeywordValue extends CSSStyleValue {
  constructor(value) { super(MAKE); value = String(value); if (!value) throw new TypeError("Failed to construct 'CSSKeywordValue': CSSKeywordValue does not support empty strings"); this[KEY].value = value; }
  get value() { return this[KEY].value; }
  set value(v) { v = String(v); if (!v) throw new TypeError("Failed to set the 'value' property on 'CSSKeywordValue': CSSKeywordValue does not support empty strings"); this[KEY].value = v; }
  toString() { return this[KEY].value; }
}
class CSSVariableReferenceValue {
  constructor(variable, fallback = null) {
    variable = String(variable);
    if (!/^--./.test(variable)) throw new TypeError("Failed to construct 'CSSVariableReferenceValue': Invalid custom property name");
    if (fallback !== null && !(fallback instanceof CSSUnparsedValue)) throw new TypeError("Failed to construct 'CSSVariableReferenceValue': parameter 2 is not of type 'CSSUnparsedValue'.");
    this[KEY] = { variable, fallback };
  }
  get variable() { return this[KEY].variable; }
  set variable(v) { v = String(v); if (!/^--./.test(v)) throw new TypeError("Failed to set the 'variable' property on 'CSSVariableReferenceValue': Invalid custom property name"); this[KEY].variable = v; }
  get fallback() { return this[KEY].fallback; }
}
class CSSUnparsedValue extends CSSStyleValue {
  constructor(members) { super(MAKE); indexed(this, [...members].map(m => (m instanceof CSSVariableReferenceValue ? m : String(m)))); }
  get length() { return list(this).length; }
  toString() { return list(this).map(m => (typeof m === 'string' ? m : `var(${m.variable}${m.fallback ? `,${m.fallback}` : ''})`)).join(''); }
}
iterable(CSSUnparsedValue);
const closing = (text, from) => { let depth = 1; for (let i = from; i < text.length; i++) { if (text[i] === '(') depth++; else if (text[i] === ')' && !--depth) return i; } return text.length; };
const unparsed = text => {
  const out = [];
  let rest = text;
  for (let m; (m = /\bvar\(\s*(--[^\s,)]+)\s*/i.exec(rest));) {
    const end = closing(rest, m.index + 4), after = m.index + m[0].length;
    if (m.index) out.push(rest.slice(0, m.index));
    out.push(new CSSVariableReferenceValue(m[1], rest[after] === ',' ? unparsed(rest.slice(after + 1, end)) : null));
    rest = rest.slice(end + 1);
  }
  if (rest) out.push(rest);
  return new CSSUnparsedValue(out);
};
class CSSImageValue extends CSSStyleValue { constructor(token, text, property) { if (token !== MAKE) illegal('CSSImageValue'); super(MAKE, text, property); } }

// --- transforms -------------------------------------------------------------
class CSSTransformComponent {
  constructor(token, is2D) { if (token !== MAKE) illegal('CSSTransformComponent'); this[KEY] = { is2D }; }
  get is2D() { return this[KEY].is2D; }
  set is2D(v) { this[KEY].is2D = !!v; }
  toMatrix() {
    const parts = Object.values(this[KEY]).filter(v => v instanceof CSSNumericValue);
    if (parts.some(v => v.type().percent || (v.type().length && !(v.toSum && [...(canonical(v) || new Map([['em', 1]])).keys()].every(k => k === 'px'))))) throw new TypeError("Failed to execute 'toMatrix' on 'CSSTransformComponent': Cannot create matrix if units are not compatible with px");
    return new I.ours.DOMMatrix(String(this));
  }
}
const component = (C, fields) => {
  for (const [k, check] of Object.entries(fields)) getters(C.prototype, { [k]: [function () { return this[KEY][k]; }, function (v) { this[KEY][k] = check(v, C.name); }] });
};
const typed = (kind, why) => (v, name) => {
  if (kind === '') v = numeric(v);
  const t = v instanceof CSSNumericValue ? Object.keys(typeOf(v) || { x: 1 }) : ['x'];
  if (kind === '' ? t.length : t.length !== 1 || (t[0] !== kind && !(kind === 'length' && t[0] === 'percent' && !why.includes('Z')))) throw new TypeError(`Failed to construct '${name}': ${why}`);
  return v;
};
const LENGTH = typed('length', 'Must pass length or percentage to X and Y of CSSTranslate'), LENGTH_Z = typed('length', 'Must pass length to Z of CSSTranslate');
const angle = name => typed('angle', `${name} must be an angle`);
const NUM = typed('', 'Must specify a number');
class CSSTranslate extends CSSTransformComponent {
  constructor(x, y, z) { super(MAKE, z === undefined); Object.assign(this[KEY], { x: LENGTH(x, 'CSSTranslate'), y: LENGTH(y, 'CSSTranslate'), z: z === undefined ? CSSpx(0) : LENGTH_Z(z, 'CSSTranslate') }); }
  toString() { return this.is2D ? `translate(${this.x}, ${this.y})` : `translate3d(${this.x}, ${this.y}, ${this.z})`; }
}
const CSSpx = n => new CSSUnitValue(n, 'px');
component(CSSTranslate, { x: LENGTH, y: LENGTH, z: LENGTH_Z });
class CSSScale extends CSSTransformComponent {
  constructor(x, y, z) { super(MAKE, z === undefined); Object.assign(this[KEY], { x: NUM(x, 'CSSScale'), y: NUM(y, 'CSSScale'), z: z === undefined ? numeric(1) : NUM(z, 'CSSScale') }); }
  toString() { return this.is2D ? `scale(${this.x}, ${this.y})` : `scale3d(${this.x}, ${this.y}, ${this.z})`; }
}
component(CSSScale, { x: NUM, y: NUM, z: NUM });
const ANGLE = angle('CSSRotate.angle');
class CSSRotate extends CSSTransformComponent {
  constructor(...a) {
    super(MAKE, a.length === 1);
    if (a.length !== 1 && a.length !== 4) throw new TypeError("Failed to construct 'CSSRotate': No matching constructor signature.");
    const [x, y, z, t] = a.length === 1 ? [0, 0, 1, a[0]] : a;
    Object.assign(this[KEY], { x: NUM(x, 'CSSRotate'), y: NUM(y, 'CSSRotate'), z: NUM(z, 'CSSRotate'), angle: ANGLE(t, 'CSSRotate') });
  }
  toString() { return this.is2D ? `rotate(${this.angle})` : `rotate3d(${this.x}, ${this.y}, ${this.z}, ${this.angle})`; }
}
component(CSSRotate, { x: NUM, y: NUM, z: NUM, angle: ANGLE });
const AX = angle('ax'), AY = angle('ay');
class CSSSkew extends CSSTransformComponent {
  constructor(ax, ay) { super(MAKE, true); Object.assign(this[KEY], { ax: AX(ax, 'CSSSkew'), ay: AY(ay, 'CSSSkew') }); }
  toString() { return String(this.ay) === '0deg' ? `skew(${this.ax})` : `skew(${this.ax}, ${this.ay})`; }
}
component(CSSSkew, { ax: AX, ay: AY });
class CSSSkewX extends CSSTransformComponent { constructor(ax) { super(MAKE, true); this[KEY].ax = AX(ax, 'CSSSkewX'); } toString() { return `skewX(${this.ax})`; } }
component(CSSSkewX, { ax: AX });
class CSSSkewY extends CSSTransformComponent { constructor(ay) { super(MAKE, true); this[KEY].ay = AY(ay, 'CSSSkewY'); } toString() { return `skewY(${this.ay})`; } }
component(CSSSkewY, { ay: AY });
const DISTANCE = (v, name) => (typeof v === 'string' || v instanceof CSSKeywordValue ? new CSSKeywordValue(String(v)) : typed('length', 'Must pass length to CSSPerspective Z')(v, name));
class CSSPerspective extends CSSTransformComponent { constructor(length) { super(MAKE, false); this[KEY].length = DISTANCE(length, 'CSSPerspective'); } toString() { return `perspective(${this.length})`; } }
component(CSSPerspective, { length: DISTANCE });
class CSSMatrixComponent extends CSSTransformComponent {
  constructor(matrix, options) { super(MAKE, options && options.is2D !== undefined ? !!options.is2D : matrix.is2D); this[KEY].matrix = I.ours.DOMMatrix.fromMatrix(matrix); }
  toString() { return String(this.matrix); }
  toMatrix() { return I.ours.DOMMatrix.fromMatrix(this.matrix); }
}
component(CSSMatrixComponent, { matrix: m => I.ours.DOMMatrix.fromMatrix(m) });
class CSSTransformValue extends CSSStyleValue {
  constructor(parts) {
    super(MAKE);
    parts = [...parts];
    if (!parts.length) throw new TypeError("Failed to construct 'CSSTransformValue': CSSTransformValue must have at least one component");
    if (!parts.every(p => p instanceof CSSTransformComponent)) throw new TypeError("Failed to construct 'CSSTransformValue': Failed to convert value to 'CSSTransformComponent'.");
    indexed(this, parts);
  }
  get length() { return list(this).length; }
  get is2D() { return list(this).every(p => p.is2D); }
  toMatrix() { return list(this).reduce((m, p) => m.multiply(p.toMatrix()), new I.ours.DOMMatrix()); }
  toString() { return list(this).join(' '); }
}
iterable(CSSTransformValue);
const zero = CSSpx(0), one = numeric(1);
const FUNCTIONS = {
  translate: (x, y = zero) => new CSSTranslate(x, y), translatex: x => new CSSTranslate(x, zero), translatey: y => new CSSTranslate(zero, y),
  translatez: z => new CSSTranslate(zero, zero, z), translate3d: (x, y, z) => new CSSTranslate(x, y, z),
  scale: (x, y = x) => new CSSScale(x, y), scalex: x => new CSSScale(x, one), scaley: y => new CSSScale(one, y), scalez: z => new CSSScale(one, one, z), scale3d: (x, y, z) => new CSSScale(x, y, z),
  rotate: a => new CSSRotate(a), rotatex: a => new CSSRotate(1, 0, 0, a), rotatey: a => new CSSRotate(0, 1, 0, a), rotatez: a => new CSSRotate(0, 0, 1, a), rotate3d: (x, y, z, a) => new CSSRotate(x, y, z, a),
  skew: (x, y = new CSSUnitValue(0, 'deg')) => new CSSSkew(x, y), skewx: a => new CSSSkewX(a), skewy: a => new CSSSkewY(a), perspective: d => new CSSPerspective(d),
};
// (null when a part is no plain number.)
const transform = text => {
  const parts = [];
  for (let rest = text.trim(); rest;) {
    const m = /^([a-z0-9]+)\(/i.exec(rest);
    if (!m) return null;
    const end = closing(rest, m[0].length), name = m[1].toLowerCase(), body = rest.slice(m[0].length, end);
    rest = rest.slice(end + 1).trim();
    if (name.startsWith('matrix')) { parts.push(new CSSMatrixComponent(new I.ours.DOMMatrix(`${name}(${body})`))); continue; }
    const args = commas(body).map(a => (a === 'none' ? new CSSKeywordValue('none') : parseNumeric(a)));
    // (A unitless zero is a length or an angle here.)
    const zeros = name.startsWith('translate') ? 'px' : /^(skew|rotate)/.test(name) ? 'deg' : null;
    if (!FUNCTIONS[name] || args.includes(null)) return null;
    try { parts.push(FUNCTIONS[name](...args.map((a, i) => (zeros && a instanceof CSSUnitValue && a.unit === 'number' && (name !== 'rotate3d' || i === 3) ? new CSSUnitValue(a.value, zeros) : a)))); } catch (_) { return null; }
  }
  return parts.length ? new CSSTransformValue(parts) : null;
};
const commas = text => {
  const out = [];
  let depth = 0, start = 0, quote = '';
  for (let i = 0; i <= text.length; i++) {
    const c = text[i];
    if (quote) { if (c === quote) quote = ''; else if (c === '\\') i++; continue; }
    if (c === '"' || c === "'") quote = c;
    else if (c === '(') depth++;
    else if (c === ')') depth--;
    else if (c === undefined || (c === ',' && !depth)) { out.push(text.slice(start, i).trim()); start = i + 1; }
  }
  return out;
};

// --- properties -------------------------------------------------------------
const LISTS = /^(?:transition|animation)-|^background-(?!color$)|^(?:-webkit-)?mask-|^(?:font-family|will-change)$/;
const isColor = name => /(?:^|-)color$|^(?:fill|stroke)$/.test(name);
const one_ = (name, text) => {
  if (name === 'transform' && text !== 'none') return transform(text) || new CSSStyleValue(MAKE, text, name);
  const number = parseNumeric(text);
  if (number) return number;
  if (/^-?[a-z][-\w]*$/i.test(text) && (!isColor(name) || /^(?:currentcolor|inherit|initial|unset|revert|revert-layer|none)$/i.test(text))) return new CSSKeywordValue(text);
  if (/^url\(/i.test(text) && /image|content|cursor/.test(name)) return new CSSImageValue(MAKE, text, name);
  return new CSSStyleValue(MAKE, text, name);
};
const reify = (name, text) => {
  if (name.startsWith('--') || /\bvar\(/i.test(text)) return [unparsed(text)];
  if (I.cssNamesOf(name).length > 1) return [new CSSStyleValue(MAKE, text, name)];
  return LISTS.test(name) ? commas(text).map(t => one_(name, t)) : [one_(name, text)];
};
const canonicalText = (name, text) => { const block = []; return cssBlock.set(block, name, text, false) ? cssBlock.get(block, name) || text : null; };
function parseAll(property, text, method, given) {
  const on = `Failed to execute '${method}' on 'CSSStyleValue': `;
  if (given < 2) throw new TypeError(`${on}2 arguments required, but only ${given} present.`);
  const name = cssName(property);
  if (!I.knownCss(name)) throw new TypeError(`${on}Invalid property name`);
  text = String(text);
  const value = name.startsWith('--') ? text : text.trim() ? canonicalText(name, text.trim()) : null;
  if (value === null) throw new TypeError(`${on}The value provided ('${text}') could not be parsed as a '${name}'.`);
  return reify(name, value);
}
const known = (property, method, C) => {
  const name = cssName(property);
  if (!I.knownCss(name)) throw new TypeError(`Failed to execute '${method}' on '${C}': Invalid propertyName: ${property}`);
  return name;
};
const need = (n, want, method, C) => { if (n < want) throw new TypeError(`Failed to execute '${method}' on '${C}': ${want} argument${want > 1 ? 's' : ''} required, but only ${n} present.`); };
const READ = 'StylePropertyMapReadOnly', WRITE = 'StylePropertyMap';
class StylePropertyMapReadOnly {
  constructor(token, source) { if (token !== MAKE) illegal(READ); this[KEY] = source; }
  get(property) { need(arguments.length, 1, 'get', READ); return this.getAll.call(this, known(property, 'get', READ))[0]; }
  getAll(property) { need(arguments.length, 1, 'getAll', READ); const name = known(property, 'getAll', READ), text = this[KEY].get(name); return text === '' ? [] : reify(name, text); }
  has(property) { need(arguments.length, 1, 'has', READ); return this[KEY].get(known(property, 'has', READ)) !== ''; }
  entries() { return this[KEY].names().map(n => [n, reify(n, this[KEY].get(n))])[Symbol.iterator](); }
  keys() { return this[KEY].names()[Symbol.iterator](); }
  values() { return this[KEY].names().map(n => reify(n, this[KEY].get(n)))[Symbol.iterator](); }
  forEach(f, self) { for (const [k, v] of this.entries()) f.call(self, v, k, this); }
  get size() { return this[KEY].names().length; }
}
class StylePropertyMap extends StylePropertyMapReadOnly {
  constructor(token, source) { if (token !== MAKE) illegal(WRITE); super(MAKE, source); }
  set(property, ...values) { need(arguments.length, 1, 'set', WRITE); const name = known(property, 'set', WRITE); write(this, name, values, 'set'); }
  append(property, ...values) {
    need(arguments.length, 1, 'append', WRITE);
    const name = known(property, 'append', WRITE);
    if (!LISTS.test(name)) throw new TypeError("Failed to execute 'append' on 'StylePropertyMap': Property does not support multiple values");
    write(this, name, [...this.getAll(name), ...values], 'append');
  }
  delete(property) { need(arguments.length, 1, 'delete', WRITE); this[KEY].style().removeProperty(known(property, 'delete', WRITE)); }
  clear() { this[KEY].style().cssText = ''; }
}
const write = (map, name, values, method) => {
  const fail = () => { throw new TypeError(`Failed to execute '${method}' on 'StylePropertyMap': Invalid type for property`); };
  if (!values.length || (values.length > 1 && !LISTS.test(name))) fail();
  const text = values.map(v => {
    if (!(v instanceof CSSStyleValue)) { if (v !== null && typeof v === 'object') fail(); return String(v); }
    if (name.startsWith('--') && !(v instanceof CSSUnparsedValue)) fail();
    if (v[KEY].property && v[KEY].property !== name) fail();
    return String(v);
  }).join(', ');
  let used = name.startsWith('--') ? text : canonicalText(name, text);
  // A number out of the property's range is clamped when used.
  if (used === null && values.length === 1 && values[0] instanceof CSSUnitValue) used = canonicalText(name, `calc(${text})`);
  if (used === null) fail();
  map[KEY].style().setProperty(name, used);
};
const declared = style => ({ style, names: () => [...Array(style().length).keys()].map(i => style().item(i)), get: name => style().getPropertyValue(name) });
I.styleMap = el => new StylePropertyMap(MAKE, declared(() => el.style));
I.ruleStyleMap = rule => new StylePropertyMap(MAKE, declared(() => rule.style));
I.computedStyleMap = el => new StylePropertyMapReadOnly(MAKE, {
  names: () => N.csAll(el[I.ID], null).map(d => d[0]).sort(),
  get: name => { const text = N.csComputed(el[I.ID], name); return name === 'transform' && text === 'none' ? N.cs(el[I.ID], null, name) : text; },
});
for (const C of [StylePropertyMapReadOnly, StylePropertyMap, CSSStyleValue, CSSNumericValue]) {
  for (const [k, d] of Object.entries(Object.getOwnPropertyDescriptors(C.prototype))) if (k !== 'constructor') Object.defineProperty(C.prototype, k, { ...d, enumerable: true });
}
Object.defineProperty(StylePropertyMapReadOnly.prototype, Symbol.iterator, { value: StylePropertyMapReadOnly.prototype.entries, writable: true, configurable: true });
// `CSS.px(1)` & co.
I.cssUnit = (name, args) => { I.needArgs(args.length, 1, name, 'CSS'); return new CSSUnitValue(args[0], name); };
const classes = { CSSStyleValue, CSSNumericValue, CSSUnitValue, CSSNumericArray, CSSMathValue, CSSMathSum, CSSMathProduct, CSSMathNegate, CSSMathInvert, CSSMathMin, CSSMathMax, CSSMathClamp, CSSKeywordValue, CSSVariableReferenceValue, CSSUnparsedValue, CSSImageValue, CSSTransformComponent, CSSTranslate, CSSScale, CSSRotate, CSSSkew, CSSSkewX, CSSSkewY, CSSPerspective, CSSMatrixComponent, CSSTransformValue, StylePropertyMapReadOnly, StylePropertyMap };
for (const [name, C] of Object.entries(classes)) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
I.assign(I, { CSSNumericValue, CSSUnitValue, parseNumeric });
({ ...classes });
}
//# chunk observable
'use strict';
{
const { I } = this;
I.loadChunk('win');
// Observables (WICG): one active subscriber per observable, shared by its
// observers.
const { KEY, report, defineProps } = I;
const G = globalThis;
const illegal = name => { throw new TypeError(`Failed to construct '${name}': Illegal constructor`); };
const call = (f, ...args) => { try { f(...args); } catch (e) { report(e); } };
const func = (f, where, n = 1) => { if (typeof f !== 'function') throw new TypeError(`Failed to execute '${where}' on 'Observable': parameter ${n} is not of type 'Function'.`); return f; };
const close = (s, reason) => {
  const k = s[KEY];
  if (!k.active) return;
  k.active = false;
  k.controller.abort(reason);
  for (const f of k.teardowns.splice(0).reverse()) call(f);
};
class Subscriber {
  constructor() { illegal('Subscriber'); }
  get active() { return this[KEY].active; }
  get signal() { return this[KEY].controller.signal; }
  next(value) { const k = this[KEY]; if (k.active) for (const o of [...k.observers]) o.next(value); }
  error(error) {
    const k = this[KEY];
    if (!k.active) { report(error); return; }
    const all = k.observers.splice(0);
    close(this, error);
    for (const o of all) o.error(error);
  }
  complete() {
    const k = this[KEY];
    if (!k.active) return;
    const all = k.observers.splice(0);
    close(this);
    for (const o of all) o.complete();
  }
  addTeardown(f) {
    if (typeof f !== 'function') throw new TypeError("Failed to execute 'addTeardown' on 'Subscriber': parameter 1 is not of type 'Function'.");
    if (this[KEY].active) this[KEY].teardowns.push(f); else call(f);
  }
}
const nothing = () => {};
// `o`: { next, error, complete }, all functions that do not throw.
const watch = (source, o, signal) => {
  const k = source[KEY];
  let s = k.subscriber, start = false;
  if (!s || !s[KEY].active) {
    s = k.subscriber = Object.create(Subscriber.prototype);
    s[KEY] = { active: true, observers: [], teardowns: [], controller: new I.ours.AbortController() };
    start = true;
  }
  const { observers } = s[KEY];
  observers.push(o);
  if (signal) {
    const leave = () => {
      const i = observers.indexOf(o);
      if (i < 0) return;
      observers.splice(i, 1);
      if (!observers.length) close(s, signal.reason);
    };
    if (signal.aborted) leave();
    else { I.listen.call(signal, 'abort', leave, { once: true }); s[KEY].teardowns.unshift(() => I.unlisten.call(signal, 'abort', leave)); }
  }
  if (start) try { k.callback(s); } catch (e) { s.error(e); }
};
// An observable whose observer forwards to `s` what `handlers` leaves out.
const pipe = (source, handlers) => new Observable(s => {
  const h = handlers(s);
  const guard = f => v => { try { f(v); } catch (e) { s.error(e); } };
  watch(source, { next: h.next ? guard(h.next) : v => s.next(v), error: h.error ? guard(h.error) : e => s.error(e), complete: h.complete ? guard(h.complete) : () => s.complete() }, s.signal);
});
// A promise for what `handlers(resolve, reject)` finds; settling ends the
// subscription.
const settle = (source, options, handlers) => new Promise((resolve, reject) => {
  const own = new I.ours.AbortController(), given = options && options.signal;
  const signal = given ? I.ours.AbortSignal.any([own.signal, given]) : own.signal;
  if (signal.aborted) { reject(signal.reason); return; }
  I.listen.call(signal, 'abort', () => reject(signal.reason));
  const done = f => v => { f(v); own.abort(); };
  const yes = done(resolve), no = done(reject), h = handlers(yes, no);
  watch(source, { next: v => { try { h.next(v); } catch (e) { no(e); } }, error: no, complete: () => { try { h.complete(); } catch (e) { no(e); } } }, signal);
});
const none = () => new RangeError('No values in Observable');
const count = n => { n = Math.trunc(Number(n)); return n > 0 ? n : 0; };
class Observable {
  constructor(callback) {
    if (!arguments.length) throw new TypeError("Failed to construct 'Observable': 1 argument required, but only 0 present.");
    if (typeof callback !== 'function') throw new TypeError("Failed to construct 'Observable': parameter 1 is not of type 'Function'.");
    this[KEY] = { callback, subscriber: null };
  }
  static from(value) {
    if (value instanceof Observable) return value;
    if (value !== null && (typeof value === 'object' || typeof value === 'function')) {
      if (value[Symbol.asyncIterator] != null) return new Observable(s => {
        const it = value[Symbol.asyncIterator]();
        let ended = false;
        s.addTeardown(() => { if (!ended && it.return) Promise.resolve(it.return()).catch(nothing); });
        const step = () => Promise.resolve(it.next()).then(r => {
          if (!s.active) return;
          if (r.done) { ended = true; s.complete(); } else { s.next(r.value); if (s.active) step(); }
        }).catch(e => { ended = true; s.error(e); });
        step();
      });
      if (value[Symbol.iterator] != null) return new Observable(s => {
        for (const v of value) { if (!s.active) return; s.next(v); if (!s.active) return; }
        s.complete();
      });
      if (value instanceof Promise) return new Observable(s => { value.then(v => { s.next(v); s.complete(); }, e => s.error(e)); });
    }
    throw new TypeError("Failed to execute 'from' on 'Observable': Cannot convert value to an Observable. Input value must be an Observable, async iterable, iterable, or Promise.");
  }
  subscribe(observer = {}, options) {
    if (typeof observer === 'function') observer = { next: observer };
    const f = k => { const v = observer && observer[k]; return typeof v === 'function' ? a => call(v.bind(observer), a) : null; };
    watch(this, { next: f('next') || nothing, error: f('error') || report, complete: f('complete') || nothing }, options && options.signal);
  }
  map(f) { func(f, 'map'); return pipe(this, s => { let i = 0; return { next: v => s.next(f(v, i++)) }; }); }
  filter(f) { func(f, 'filter'); return pipe(this, s => { let i = 0; return { next: v => { if (f(v, i++)) s.next(v); } }; }); }
  take(n) {
    n = count(n);
    return new Observable(s => {
      let left = n;
      if (!left) { s.complete(); return; }
      watch(this, { next: v => { s.next(v); if (!--left) s.complete(); }, error: e => s.error(e), complete: () => s.complete() }, s.signal);
    });
  }
  drop(n) { n = count(n); return pipe(this, s => { let left = n; return { next: v => { if (left) left--; else s.next(v); } }; }); }
  flatMap(f) {
    func(f, 'flatMap');
    return pipe(this, s => {
      let i = 0, busy = false, ended = false;
      const queue = [];
      const run = v => {
        busy = true;
        watch(Observable.from(f(v, i++)), { next: x => s.next(x), error: e => s.error(e), complete: () => {
          if (queue.length) { try { run(queue.shift()); } catch (e) { s.error(e); } } else { busy = false; if (ended) s.complete(); }
        } }, s.signal);
      };
      return { next: v => { if (busy) queue.push(v); else run(v); }, complete: () => { ended = true; if (!busy) s.complete(); } };
    });
  }
  switchMap(f) {
    func(f, 'switchMap');
    return pipe(this, s => {
      let i = 0, inner = null, ended = false;
      return {
        next: v => {
          if (inner) inner.abort();
          const mine = inner = new I.ours.AbortController();
          watch(Observable.from(f(v, i++)), { next: x => s.next(x), error: e => s.error(e), complete: () => { if (inner === mine) inner = null; if (ended && !inner) s.complete(); } }, I.ours.AbortSignal.any([mine.signal, s.signal]));
        },
        complete: () => { ended = true; if (!inner) s.complete(); },
      };
    });
  }
  takeUntil(other) {
    const until = Observable.from(other);
    return new Observable(s => {
      watch(until, { next: () => s.complete(), error: () => s.complete(), complete: nothing }, s.signal);
      if (s.active) watch(this, { next: v => s.next(v), error: e => s.error(e), complete: () => s.complete() }, s.signal);
    });
  }
  inspect(what = {}) {
    if (typeof what === 'function') what = { next: what };
    const { subscribe, next, error, complete, abort } = what;
    return new Observable(s => {
      let over = false;
      const tell = (f, v) => { if (typeof f !== 'function') return true; try { f(v); return true; } catch (e) { over = true; s.error(e); return false; } };
      if (typeof abort === 'function') I.listen.call(s.signal, 'abort', () => { if (!over) call(abort, s.signal.reason); });
      if (!tell(subscribe)) return;
      watch(this, {
        next: v => { if (tell(next, v)) s.next(v); },
        error: e => { over = true; if (tell(error, e)) s.error(e); },
        complete: () => { over = true; if (tell(complete)) s.complete(); },
      }, s.signal);
    });
  }
  catch(f) {
    func(f, 'catch');
    return new Observable(s => {
      watch(this, { next: v => s.next(v), error: e => {
        try { watch(Observable.from(f(e)), { next: v => s.next(v), error: x => s.error(x), complete: () => s.complete() }, s.signal); } catch (x) { s.error(x); }
      }, complete: () => s.complete() }, s.signal);
    });
  }
  finally(f) { func(f, 'finally'); return new Observable(s => { s.addTeardown(f); watch(this, { next: v => s.next(v), error: e => s.error(e), complete: () => s.complete() }, s.signal); }); }
  toArray(options) { return settle(this, options, yes => { const out = []; return { next: v => out.push(v), complete: () => yes(out) }; }); }
  forEach(f, options) { func(f, 'forEach'); return settle(this, options, yes => { let i = 0; return { next: v => { f(v, i++); }, complete: () => yes() }; }); }
  every(f, options) { func(f, 'every'); return settle(this, options, yes => { let i = 0; return { next: v => { if (!f(v, i++)) yes(false); }, complete: () => yes(true) }; }); }
  some(f, options) { func(f, 'some'); return settle(this, options, yes => { let i = 0; return { next: v => { if (f(v, i++)) yes(true); }, complete: () => yes(false) }; }); }
  find(f, options) { func(f, 'find'); return settle(this, options, yes => { let i = 0; return { next: v => { if (f(v, i++)) yes(v); }, complete: () => yes(undefined) }; }); }
  first(options) { return settle(this, options, (yes, no) => ({ next: yes, complete: () => no(none()) })); }
  last(options) { return settle(this, options, (yes, no) => { let any = false, last; return { next: v => { any = true; last = v; }, complete: () => (any ? yes(last) : no(none())) }; }); }
  reduce(f, ...rest) {
    func(f, 'reduce');
    return settle(this, rest[1], (yes, no) => {
      let any = rest.length > 0, acc = rest[0], i = 0;
      return { next: v => { if (any) acc = f(acc, v, i); else { any = true; acc = v; } i++; }, complete: () => (any ? yes(acc) : no(new TypeError('Reduce of empty array with no initial value'))) };
    });
  }
}
I.when = (target, type, options) => {
  const { capture = false, passive } = options || {};
  type = String(type);
  return new Observable(s => { target.addEventListener(type, e => s.next(e), { capture, signal: s.signal, ...(passive === undefined ? {} : { passive }) }); });
};
for (const C of [Subscriber, Observable]) {
  for (const [k, d] of Object.entries(Object.getOwnPropertyDescriptors(C.prototype))) if (k !== 'constructor') Object.defineProperty(C.prototype, k, { ...d, enumerable: true });
  Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
}
defineProps(Observable, { from: Observable.from });
({ Observable, Subscriber });
}
//# chunk reporting
'use strict';
{
const { I } = this;
I.loadChunk('win');
// Reports to script: what the content security policy stopped (the only
// kind this browser makes).
const { KEY, getters, report } = I;
const G = globalThis;
const illegal = name => { throw new TypeError(`Failed to construct '${name}': Illegal constructor`); };
class ReportBody { constructor() { illegal('ReportBody'); } toJSON() { return {}; } }
class CSPViolationReportBody extends ReportBody {
  constructor() { illegal('CSPViolationReportBody'); }
  toJSON() { const o = {}; for (const k of FIELDS) o[k] = this[k]; return o; }
}
const FIELDS = ['sourceFile', 'lineNumber', 'columnNumber', 'documentURL', 'referrer', 'blockedURL', 'effectiveDirective', 'originalPolicy', 'sample', 'disposition', 'statusCode'];
getters(CSPViolationReportBody.prototype, Object.fromEntries(FIELDS.map(k => [k, function () { return this[KEY][k]; }])));
class Report { constructor() { illegal('Report'); } toJSON() { return { type: this.type, url: this.url, body: this.body ? this.body.toJSON() : null }; } }
getters(Report.prototype, { type() { return this[KEY].type; }, url() { return this[KEY].url; }, body() { return this[KEY].body; } });
const make = init => {
  const body = Object.create(CSPViolationReportBody.prototype);
  body[KEY] = {
    documentURL: init.documentURI, referrer: init.referrer || '', blockedURL: init.blockedURI, effectiveDirective: init.effectiveDirective, originalPolicy: init.originalPolicy,
    // (A place without a line is none.)
    sourceFile: (init.lineNumber && init.sourceFile) || null, sample: init.sample, disposition: init.disposition, statusCode: init.statusCode, lineNumber: init.lineNumber || null, columnNumber: init.columnNumber || null,
  };
  const r = Object.create(Report.prototype);
  r[KEY] = { type: 'csp-violation', url: init.documentURI, body };
  return r;
};
const kept = (I.violations || []).splice(0).map(make), observers = new Set();
const queue = (o, reports) => {
  const k = o[KEY];
  reports = reports.filter(r => !k.types.length || k.types.includes(r.type));
  if (!reports.length) return;
  k.records.push(...reports);
  if (k.records.length > reports.length) return;
  I.addTimer(() => {
    const records = k.records.splice(0);
    if (records.length) try { k.callback.call(o, records, o); } catch (e) { report(e); }
  }, 0, [], false);
};
I.violated = init => {
  const r = make(init);
  if (kept.length >= 100) kept.shift();
  kept.push(r);
  for (const o of observers) queue(o, [r]);
};
class ReportingObserver {
  constructor(callback, options) {
    if (typeof callback !== 'function') throw new TypeError(arguments.length ? "Failed to construct 'ReportingObserver': parameter 1 is not of type 'Function'." : "Failed to construct 'ReportingObserver': 1 argument required, but only 0 present.");
    const { types, buffered } = options || {};
    this[KEY] = { callback, types: types === undefined ? [] : [...types].map(String), buffered: !!buffered, records: [] };
  }
  observe() {
    if (observers.has(this)) return;
    observers.add(this);
    if (this[KEY].buffered) { this[KEY].buffered = false; queue(this, kept); }
  }
  disconnect() { observers.delete(this); this[KEY].records = []; }
  takeRecords() { return this[KEY].records.splice(0); }
}
for (const C of [ReportBody, CSPViolationReportBody, Report, ReportingObserver]) {
  for (const [k, d] of Object.entries(Object.getOwnPropertyDescriptors(C.prototype))) if (k !== 'constructor') Object.defineProperty(C.prototype, k, { ...d, enumerable: true });
  Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
}
({ ReportingObserver, ReportBody, CSPViolationReportBody });
}
