// Lumen DOM / window prelude. Evaluated once per context as a strict
// script whose body is one block (no wrapper function: QuickJS keeps the
// source text of every function, so a wrapper would duplicate the whole
// file in the heap). The private native object `N` is passed in through a
// temporary global; the block's completion value is the internals object
// `I` used by the Rust side. Rarely used APIs live in lazy.js chunks.
'use strict';
{
const RAW_N = globalThis.__lumenNatives;
delete globalThis.__lumenNatives;
// The native functions are installed on first use (see `natives::fill`): an
// empty context pays only these two traps. Then `N` is that object itself:
// every call of a native function would go through them.
// (`N`, `I` and the trap object have no prototype and the traps call no
// builtin: page script may have replaced those and must not see `N`.)
let N = new Proxy(RAW_N, {
  __proto__: null,
  get(t, k) {
    if (!(k in t)) { t.__initN(t); N = t; }
    return t[k];
  },
  has(t, k) {
    if (!(k in t)) { t.__initN(t); N = t; }
    return k in t;
  },
});
const G = globalThis;
// (Absent without cross-origin isolation, as `crossOriginIsolated` says.)
delete G.SharedArrayBuffer;
// (QuickJS's own.)
delete G.InternalError;
const ID = Symbol.for('lumen.id', 'lumen.own');
/// This realm's document id (same-runtime same-origin frames have distinct ids).
const DOCID = N.docId();
/// The wrapper's owner document id (set on every wrapper; cross-document
/// adoption re-keys it).
const OWNER = Symbol.for('lumen.owner', 'lumen.own');
// Listeners, handlers and private state move with a node adopted into
// another realm of this runtime, and events dispatch across realms
// (numbered symbols are the same in all realms of a runtime).
// Script sees no property named by a symbol of `Symbol()`, nor by these, which
// it gets from nobody (`lumen.own`, the vendored QuickJS).
const LS = Symbol.for('lumen.listeners', 'lumen.own');
const HS = Symbol.for('lumen.handlers', 'lumen.own');
const EV = Symbol.for('lumen.event', 'lumen.own');
const ST = Symbol.for('lumen.state', 'lumen.own');
const LIVE = Symbol('live');
const CACHE = Symbol('cache');
// (`make` gets `o`, so that a getter that runs often needs no closure. It may
// throw: a prototype gets no cache that all its nodes would share.)
const memo = (o, k, make) => {
  let c = o[CACHE];
  if (c !== undefined && c[k]) return c[k];
  const v = make(o);
  c = o[CACHE];
  if (c === undefined) Object.defineProperty(o, CACHE, { value: (c = {}), configurable: true });
  return c[k] = v;
};
const KEY = Symbol('key');
const I = { __proto__: null };
// The interfaces a loading chunk may have changed.
let fresh = null;
// For the proxies in prototype chains (`N.markLink`), which work on whatever
// the page put in the place of these.
const { get: readFrom, set: writeTo, has: hasMember, getOwnPropertyDescriptor: describe } = Reflect;
const { hasOwn, getPrototypeOf: protoOf, setPrototypeOf: setProto } = Object;
// The realm's own, whatever script puts in their place (`N.evalPass` lets the
// next string through).
const evaluate = eval;
I.NativeFunction = Function;
// `window.event` (non-standard): the event whose listeners are running.
let winEvent;
// Operations are enumerable, also the window's; its interfaces and namespaces
// are not, and its singletons are accessors (Web IDL).
const SINGLETONS = ' navigator crypto cookieStore speechSynthesis caches indexedDB customElements trustedTypes ';
const REPLACEABLE = ' locationbar menubar personalbar scrollbars statusbar toolbar external screen visualViewport performance scheduler navigation ';
const defineProps = (o, props, enumerable = true) => {
  for (const k of Object.keys(props)) {
    const value = props[k];
    if (typeof value === 'function' && value.name === '') Object.defineProperty(value, 'name', { value: k, configurable: true });
    if (o !== G) Object.defineProperty(o, k, { value, writable: true, configurable: true, enumerable });
    else if (REPLACEABLE.includes(` ${k} `) || SINGLETONS.includes(` ${k} `)) {
      const at = { __proto__: null, get [k]() { return value; }, set [k](v) { Object.defineProperty(G, k, { value: v, writable: true, configurable: true, enumerable: true }); } };
      const d = Object.getOwnPropertyDescriptor(at, k);
      Object.defineProperty(G, k, { get: d.get, set: REPLACEABLE.includes(` ${k} `) ? d.set : undefined, configurable: true, enumerable: true });
    } else {
      const operation = typeof value === 'function' && !('prototype' in value);
      if (operation) N.member(value, Window.prototype, false);
      else if (typeof value === 'function') touched(value);
      Object.defineProperty(G, k, { value, writable: true, configurable: true, enumerable: operation });
    }
  }
};
// A chunk made or changed interface `C`.
const touched = C => { if (fresh && !fresh.includes(C)) fresh.push(C); };
// An interface written with class syntax (`lock`: its constants are complete).
const fixInterface = (C, lock = false) => { N.fixInterface(C, true, lock); N.fixInterface(C.prototype, false, lock); return C; };
const getters = (proto, map) => {
  for (const k of Object.keys(map)) {
    const d = map[k];
    // Browsers name accessor functions `get x` / `set x`; `Function.prototype.
    // toString` of a platform function derives its text from that name.
    const name = (f, prefix) => {
      if (typeof f !== 'function') return;
      try { Object.defineProperty(f, 'name', { value: prefix + k, configurable: true }); } catch (_) {}
      if (proto === G) N.member(f, Window.prototype, false);
    };
    if (typeof d === 'function') {
      name(d, 'get ');
      Object.defineProperty(proto, k, { get: d, configurable: true, enumerable: true });
    } else {
      name(d[0], 'get ');
      name(d[1], 'set ');
      Object.defineProperty(proto, k, { get: d[0], set: d[1], configurable: true, enumerable: true });
    }
  }
};
// (The engine knows by this name which constructors only the browser may use.)
const illegal = name => { throw new TypeError(`${name ? `Failed to construct '${name}': ` : N.illegal()}Illegal constructor`); };
// (Script may: with a definition for the custom element.)
const undefinedElement = () => illegal();
// (Exceptions of the browser say where script was; one that script makes does
// not.)
const captureStack = Error.captureStackTrace;
const withStack = e => { captureStack(e, domErr); return e; };
const domErr = (name, msg) => name === 'QuotaExceededError' ? (loadChunk('misc'), new I.QuotaExceededError(msg)) : withStack(new DOMException(msg || name, name));
const str = v => (v === null ? 'null' : String(v));
const nstr = v => (v == null ? '' : String(v));

// ---------------------------------------------------------------------------
// Wrapper table: one wrapper per NodeId. Connected → held, detached → not: the
// entry goes with the wrapper (the engine's, `node-table.h`).
// The wrappers of one detached tree live as long as any of them: they are a
// ring (`TREE`: the next one; none while only the root has a wrapper). What
// script put on a child (listeners, expandos) is there when the tree comes
// (back) in.
// ---------------------------------------------------------------------------
const TREE = Symbol('tree');
const T = N.nodeTable(ID, OWNER);
let sweepDirty = false, sweepAll = false;
// Detached nodes whose wrappers something holds until the next sweep.
let held = [];
let epoch = 0;
// How many of them changed attributes or text only, and how often a class
// changed.
let labels = 0, classed = 0;
// Nodes whose wrappers died.
T.bury(gone => {
  if (!gone.length) return;
  N.unwrapped(gone);
  for (let i = 0; i < gone.length; i++) {
    if (I.ceGone) I.ceGone(gone[i]);
    if (I.mediaGone) I.mediaGone(gone[i]);
  }
});
// One wrapper of each ring that lost nodes: `I.sweep` divides those.
const splitTrees = new Set();
function joinTrees(a, b) {
  const from = b[TREE];
  if (from === undefined) {
    if (a !== b) { b[TREE] = a[TREE] ?? a; a[TREE] = b; }
    return;
  }
  if (a[TREE] === undefined) { a[TREE] = from; b[TREE] = a; return; }
  // (This makes one ring of two, but two of one: the shorter way around tells.)
  for (let x = a, y = b; ;) {
    if (x === b || y === a) return;
    x = x[TREE]; y = y[TREE];
    if (x === a || y === b) break;
  }
  b[TREE] = a[TREE];
  a[TREE] = from;
}
// The wrappers of the ring around `w`, which is none any more.
function openRing(w) {
  const list = [];
  for (let n = w; n !== undefined;) { const next = n[TREE]; list.push(n); n[TREE] = undefined; n = next; }
  return list;
}
// Put each of `list` in the ring of its tree.
function plant(list) {
  if (!list.length) return;
  const roots = N.rootsOf(list.map(w => w[ID]));
  list.forEach((w, i) => { if (roots[i] !== w[ID]) joinTrees(wrap(roots[i]), w); });
}
// `w` leaves the document's detached trees.
function leaveTree(w) {
  if (w[TREE] === undefined) return;
  splitTrees.delete(w);
  const rest = openRing(w);
  rest.shift();
  for (let i = 1; i < rest.length; i++) joinTrees(rest[0], rest[i]);
  if (rest.length > 1) splitTrees.add(rest[0]);
}
function splitTree(id) {
  const w = T.loose() ? T.get(id) : undefined;
  if (w !== undefined && w[TREE] !== undefined) splitTrees.add(w);
}
function adopt(id, w, connected, root = id) {
  w[ID] = id;
  w[OWNER] = DOCID;
  T.put(id, w, connected);
  if (!connected && root !== id) joinTrees(wrap(root), w);
  return w;
}
function wrap(id) {
  if (id == null) return null;
  const known = T.get(id);
  if (known !== undefined) return known;
  const info = N.wrap(id); // [kind, connected, name, ns, root]; null: recycled slot
  if (!info) return null;
  const kind = info[0];
  let proto;
  if (kind === 1) proto = elementProto(info[2], info[3]);
  else if (kind === 3) proto = Text.prototype;
  else if (kind === 8) proto = Comment.prototype;
  else if (kind === 11) proto = info[2] === '#shadow-root' ? (loadChunk('wc'), I.ShadowRoot.prototype) : DocumentFragment.prototype;
  else if (kind === 10) proto = DocumentType.prototype;
  else if (kind === 9) return loadChunk('dom'), I.liteWrapper(id);
  else loadChunk('dom'), proto = (kind === 4 ? I.CDATASection : I.ProcessingInstruction).prototype;
  if (kind === 1 && info[2] === 'form' && info[3] === 0) return adopt(id, new Proxy(Object.create(proto), formHandler), info[1], info[4]);
  const w = T.make(proto, id, info[1]);
  if (!info[1] && info[4] !== id) joinTrees(wrap(info[4]), w);
  return w;
}
// Nodes of other same-origin realms: the `realms` chunk moves them here.
const foreign = n => n != null && n[OWNER] != null && n[OWNER] !== DOCID && loadChunk('realms') === undefined;
const adoptForeign = n => foreign(n) ? I.adoptOther(n) : n;
N.realmHook(OWNER, (fn, w) => { loadChunk('realms'); return I.twinOf(fn, w); });
// `<form>` wrappers expose their controls by index and by name/id, over
// their own members (LegacyOverrideBuiltIns): `form.q`, `form[0]`.
function formNamed(k) { loadChunk('forms'); return I.formNamed(this, k); }
const formHandler = {
  get(t, k, r) { if (typeof k === 'string') { const v = formNamed.call(t, k); if (v !== undefined) return v; } return readFrom(t, k, r); },
  has(t, k) { return (typeof k === 'string' && formNamed.call(t, k) !== undefined) || hasMember(t, k); },
  ownKeys(t) { return Array.from({ length: t.length }, (_, i) => String(i)).concat(Reflect.ownKeys(t)); },
  getOwnPropertyDescriptor(t, k) {
    const value = toIndex(k) >= 0 ? formNamed.call(t, k) : undefined;
    return value === undefined ? describe(t, k) : { value, enumerable: true, configurable: true, writable: false };
  },
};
// The traps of a list without names; `items(t)`: the array of what is in it.
I.listTraps = items => ({
  get(t, k, r) { const i = toIndex(k); return i >= 0 ? items(t)[i] : Reflect.get(t, k, r); },
  has(t, k) { const i = toIndex(k); return i >= 0 ? i < items(t).length : k in t; },
  ownKeys(t) { return Object.keys(items(t)).concat(Reflect.ownKeys(t)); },
  getOwnPropertyDescriptor(t, k) {
    const i = toIndex(k);
    if (i < 0) return describe(t, k);
    const list = items(t);
    return i < list.length ? { value: list[i], enumerable: true, configurable: true, writable: false } : undefined;
  },
});
const wrapAll = ids => ids.map(wrap);
function idOf(n, parameter = 1) {
  if (n === null || typeof n !== 'object' || !(ID in n)) throw new TypeError(`${N.failed()}parameter ${parameter} is not of type 'Node'.`);
  return n[ID];
}
// The ring around `w` came into the document, or some of it: hold those.
function promote(w) {
  const list = openRing(w), ids = list.map(n => n[ID]), kept = N.keptAmong(ids);
  for (const id of kept) T.hold(id);
  if (kept.length < ids.length) plant(list.filter(n => !kept.includes(n[ID])));
}
// Custom element wrappers keep their class and constructor fields across
// detachment (V8 keeps them alive; a weakly held wrapper would be recreated
// with a plain prototype).
function pin(id) { if (T.hold(id) !== undefined) held.push(id); }
// Whether leaving the page asks it first, as Rust knows it (`N.guard`).
let guarded = false;
const guards = (type = 'beforeunload') => {
  const h = G[HS] && G[HS].get(type), list = G[LS] && G[LS].get(type), on = 'on' + type;
  return !!(h && h.fn) || (!!list && list.some(l => !l.handler)) || (hasOwn(G, on) && typeof G[on] === 'function');
};
I.hears = guards;
I.sweep = () => {
  if (guards() !== guarded) N.guard(guarded = !guarded);
  if (!sweepDirty) return;
  sweepDirty = false;
  const loose = [];
  for (const w of splitTrees) if (w[TREE] !== undefined) loose.push(...openRing(w));
  splitTrees.clear();
  const gone = N.unkept(held, sweepAll).filter(id => T.held(id) !== undefined);
  held = [];
  sweepAll = false;
  for (const id of gone) {
    if (I.mediaRemoved) I.mediaRemoved(id);
    const w = T.held(id);
    if (w !== undefined) { loose.push(w); if (I.holdWatched) I.holdWatched(w); }
  }
  plant(loose);
  for (const id of gone) T.loosen(id);
};
I.late = (chunk, name, arg) => { loadChunk(chunk); I[name](arg); };
I.collect = () => { sweepDirty = sweepAll = true; I.sweep(); };

// ---------------------------------------------------------------------------
// Mutation observers (script-originated mutations).
// ---------------------------------------------------------------------------
const observers = I.observers = []; // {mo, target, opts}
// Observers of subtrees that nodes left, until their callbacks run.
const left = I.left = new Map(); // node -> [{mo, opts}]
// Those that want a kind of change, by target: a page of web components has
// an observer or more for each of them, and every change asks.
const kinds = new Map(); // type and attribute -> { at: Map(node -> [observer]), deep }
const wants = (o, type, attr) => o[type] && (type !== 'attributes' || !o.attributeFilter || o.attributeFilter.includes(attr));
function enroll(kind, r) {
  const { opts, target } = r;
  if (!wants(opts, kind.type, kind.attr)) return;
  const there = kind.at.get(target);
  if (there) there.push(r); else kind.at.set(target, [r]);
  if (opts.subtree) kind.deep = true;
}
// Add an observer, or drop some (whose options may have changed).
I.addObserver = r => { observers.push(r); for (const kind of kinds.values()) enroll(kind, r); };
I.dropObservers = drop => {
  for (let i = observers.length - 1; i >= 0; i--) if (drop(observers[i])) observers.splice(i, 1);
  kinds.clear();
};
function interested(type, id, attr) {
  const name = type === 'attributes' ? 'a ' + attr : type;
  let kind = kinds.get(name);
  if (!kind) {
    kind = { type, attr, at: new Map(), deep: false };
    for (const r of observers) enroll(kind, r);
    if (kinds.size >= 64) kinds.clear();
    kinds.set(name, kind);
  }
  let out = null;
  const here = kind.at.get(id);
  if (here) out = here.slice();
  if (kind.deep || left.size) {
    const above = N.ancestors(id);
    if (kind.deep) {
      for (const a of above) {
        const there = kind.at.get(a);
        if (there) for (const r of there) if (r.opts.subtree) (out || (out = [])).push(r);
      }
    }
    if (left.size) {
      above.push(id);
      for (const a of above) {
        const regs = left.get(a);
        if (regs) for (const r of regs) if (wants(r.opts, type, attr)) (out || (out = [])).push(r);
      }
    }
  }
  return out;
}
// The record that a removal and an insertion make together.
let merged = null;
function childListRecord(parentId, added, removed, prev, next) {
  if (merged && merged.id === parentId) { merged.added.push(...added); merged.removed.push(...removed); return; }
  const regs = interested('childList', parentId);
  if (!regs) return;
  I.notify(regs, { type: 'childList', target: wrap(parentId), added: added.map(wrap), removed: removed.map(wrap), previousSibling: wrap(prev), nextSibling: wrap(next) });
}
// The parser got further: nodes `from..to` came into view.
I.parsed = (from, to) => {
  epoch++;
  if (observers.length) {
    const runs = N.parsed(from, to);
    for (let i = 0; i < runs.length;) {
      const parent = runs[i], end = i + 2 + runs[i + 1], regs = interested('childList', parent);
      if (regs) {
        // (One for each node, at the end of its parent.)
        const target = wrap(parent);
        let previousSibling = wrap(N.prev(runs[i + 2]));
        for (let k = i + 2; k < end; k++) {
          const w = wrap(runs[k]);
          I.notify(regs, { type: 'childList', target, added: [w], previousSibling });
          previousSibling = w;
        }
      }
      i = end;
    }
  }
  if (I.ceParsed) I.ceParsed();
  for (const id of N.parsedFrames(from, to)) frameLoaded(id);
};
// Tree mutation helpers (all mutation goes through these).
// An `about:blank` frame the insertion started fires `load` (inside it).
const frameLoaded = id => { I.dispatchTrusted(id, 'load', false, false, 'plain'); };
// (Nobody hears of changes to the tree, and no lists follow it.)
const quiet = () => observers.length === 0 && I.ceIns === undefined && !I.ranges;
function insertNode(parent, node, ref) {
  if (node !== null && typeof node === 'object' && node[OWNER] === DOCID && node[TREE] === undefined && quiet()) {
    epoch++;
    sweepDirty = true;
    const id = node[ID], place = N.put(parent[ID], id, ref == null ? null : idOf(I.adoptForeign(ref), 2), report, frameLoaded);
    // (Of a fragment only the children go, whose wrappers would be in its ring.)
    if (place === 2) T.hold(id); else if (place === 1) joinTrees(parent, node);
    return node;
  }
  if (foreign(node) && node.nodeType === 11) return I.insertForeignFragment(parent, node, ref);
  node = I.adoptForeign(node);
  ref = I.adoptForeign(ref);
  const pid = idOf(parent), nid = idOf(node);
  const rid = ref == null ? null : idOf(ref, 2);
  const observed = observers.length > 0, fragment = N.kind(nid) === 11, oldParent = N.parent(nid);
  let prevSib = null, nextSib = null, moved = null;
  if (observed) {
    if (fragment) moved = N.childIds(nid);
    else if (oldParent != null) { prevSib = N.prev(nid); nextSib = N.next(nid); }
  }
  const movedCE = I.ceMoveList ? I.ceMoveList(nid) : null;
  // (A fragment leaves its children's tree, another node the one it was in.)
  const tree = node[TREE] !== undefined;
  if (tree && (fragment || oldParent != null)) splitTrees.add(node);
  // (Before the insertion: inline scripts it connects run inside it.)
  epoch++;
  sweepDirty = true;
  const from = I.ceDocument && I.ceDocument(nid);
  // (Ranges follow what they are in; `I.ranges` while there are any.)
  const ranges = I.ranges;
  if (ranges) { N.checkInsert(pid, nid, rid); ranges.left(nid, fragment); }
  const added = N.insert(pid, nid, rid, fragment, report, frameLoaded, observed || ranges ? added => {
    if (ranges) ranges.entered(pid, added);
    if (!observed) return;
    if (moved) childListRecord(nid, [], moved, null, null);
    else if (oldParent != null) { I.keepWatching(oldParent, [nid]); childListRecord(oldParent, [], [nid], prevSib, nextSib); }
    childListRecord(pid, added, [], N.prev(added[0]), N.next(added[added.length - 1]));
  } : null);
  if (T.loose()) {
    if (N.kept(pid)) { if (tree) promote(node); else if (!fragment) T.hold(nid); }
    else if (tree || !fragment) joinTrees(parent, node);
  }
  if (I.ceIns && added.length) I.ceIns(pid, added, movedCE, from);
  return node;
}
// What `f` does to the children of `id` is one record.
function together(id, prev, next, f) {
  if (!observers.length || merged) return f();
  const m = merged = { id, added: [], removed: [] };
  try { f(); } finally { merged = null; }
  if (m.added.length || m.removed.length) childListRecord(id, m.added, m.removed, prev, next);
}
function removeNode(node, p) {
  const id = node[ID];
  if (quiet() && I.owners === undefined && N.take(id)) {
    if (node[TREE] !== undefined) splitTrees.add(node);
    epoch++;
    sweepDirty = true;
    return;
  }
  p ??= N.parent(id);
  if (p == null) return;
  let prev = null, next = null;
  if (observers.length) { prev = N.prev(id); next = N.next(id); }
  const post = I.ceRem ? I.ceRem(p, [id]) : null, doc = I.owners && node.ownerDocument;
  if (observers.length) I.keepWatching(p, [id]);
  if (I.ranges) I.ranges.left(id);
  if (node[TREE] !== undefined) splitTrees.add(node);
  if (N.focused() != null) { loadChunk('dom'); I.blurRemoved(id, false); }
  N.remove(id);
  if (doc) I.own(doc, node);
  if (post) post();
  epoch++;
  sweepDirty = true;
  if (observers.length) childListRecord(p, [], [id], prev, next);
}
// Replace all children of `id` via native `op` (setText / setInnerHTML …).
function replaceChildrenWith(id, op) {
  let old = null;
  if (observers.length) { old = N.childIds(id); old.forEach(wrap); I.keepWatching(id, old); }
  const post = I.ceRem ? I.ceRem(id, N.childIds(id)) : null;
  if (N.focused() != null) { loadChunk('dom'); I.blurRemoved(id, true); }
  splitTree(id);
  if (I.ranges) I.ranges.left(id, true);
  op();
  if (post) post();
  epoch++;
  sweepDirty = true;
  if (I.ceUpgrade) I.ceUpgrade(id);
  if (I.ceIns) { const now = N.childIds(id); if (now.length) I.ceIns(id, now); }
  if (old) { const now = N.childIds(id); if (old.length || now.length) childListRecord(id, now, old, null, null); }
}
// Disconnected <img>s whose source changed (`new Image()` preloads) are
// held until the page dispatches the one `load`/`error` it answers each
// change with (their wrappers are only weak; the handlers live on them).
const loadingImgs = new Map();
function keepLoading(id) {
  const w = T.get(id);
  if (w !== undefined) loadingImgs.set(id, w);
}
// (`name` is lowercase.)
function written(name) {
  epoch++; labels++;
  if (name === 'class') classed++;
  else if (name[0] === 'o' && name[1] === 'n') heard++;
}
function setAttr(id, name, value, cssom = false, ns = '') {
  value = String(value);
  name = String(name);
  const lower = name.toLowerCase();
  if (observers.length) I.attributeRecord(id, name, ns);
  const ce = I.ceAttr && I.ceAttr(id, lower);
  const media = I.mediaAttr(id, lower);
  if (N.setAttr(id, name, value, cssom)) keepLoading(id);
  if (ce) ce(value, ns);
  if (media) media(value);
  written(lower);
}
// `setProperty(name, value)` on the `style` attribute; an empty value removes.
function setStyle(id, name, value, important) {
  if (observers.length === 0 && (I.ceAttr === undefined || !I.ceAttr(id, 'style'))) {
    if (N.stylePut(id, name, value, important)) { epoch++; labels++; }
    return;
  }
  const text = N.styleSet(id, name, value, important);
  if (text !== null) setAttr(id, 'style', text, true);
}
function removeAttr(id, name, ns = '') {
  name = String(name);
  if (N.getAttr(id, name) === null) return;
  const lower = name.toLowerCase();
  if (observers.length) I.attributeRecord(id, name, ns);
  const ce = I.ceAttr && I.ceAttr(id, lower);
  const media = I.mediaAttr(id, lower);
  if (N.removeAttr(id, name)) keepLoading(id);
  if (ce) ce(null, ns);
  if (media) media(null);
  written(lower);
}
function setData(id, value, at = 0, gone = Infinity, put = 0) {
  if (observers.length) {
    const regs = interested('characterData', id);
    if (regs) I.notify(regs, { type: 'characterData', target: wrap(id), oldValue: N.data(id) });
  }
  N.setData(id, String(value));
  if (I.ranges) I.ranges.data(id, at, gone, put);
  epoch++; labels++;
}

// ---------------------------------------------------------------------------
// Collections.
// ---------------------------------------------------------------------------
// (Nearly all names start with a letter: they need no regular expression.)
const toIndex = k => (typeof k === 'string' && k < ':' && /^(0|[1-9]\d*)$/.test(k) ? +k : -1);
function NodeList() { illegal(); }
function HTMLCollection() { illegal(); }
const liveHandler = {
  get(t, k, r) {
    const i = toIndex(k);
    if (i >= 0) { const ids = t[LIVE](); return i < ids.length ? wrap(ids[i]) : undefined; }
    if (typeof k === 'string' && t.namedItem && !(k in t)) { const n = r.namedItem(k); if (n) return n; }
    return readFrom(t, k, r);
  },
  has(t, k) { const i = toIndex(k); return i >= 0 ? i < t[LIVE]().length : k in t || (typeof k === 'string' && !!t.namedItem && I.listNames(t).includes(k)); },
  ownKeys(t) { return t[LIVE]().map((_, i) => String(i)).concat(t.namedItem ? I.listNames(t) : [], Reflect.ownKeys(t)); },
  getOwnPropertyDescriptor(t, k) {
    const i = toIndex(k);
    if (i >= 0) { const ids = t[LIVE](); return i < ids.length ? { value: wrap(ids[i]), enumerable: true, configurable: true, writable: false } : undefined; }
    const own = describe(t, k);
    if (own || typeof k !== 'string' || !t.namedItem || !I.listNames(t).includes(k)) return own;
    // (The names of a form's controls are enumerable.)
    return { value: new Proxy(t, liveHandler).namedItem(k), enumerable: protoOf(t) === I.formControls, configurable: true, writable: false };
  },
  set(t, k, v) { if (toIndex(k) < 0) t[k] = v; else if (I.setAt) I.setAt(t, k, v); else return false; return true; },
};
// `by`: the list depends on which nodes there are, not on attributes; `'class'`:
// on classes too.
function liveList(proto, query, by) {
  const st = { e: -1, ids: null };
  const t = Object.create(proto);
  t[LIVE] = () => { const e = by ? epoch - labels + (by === 'class' ? classed : 0) : epoch; if (st.e !== e) { st.ids = query(); st.e = e; } return st.ids; };
  return new Proxy(t, liveHandler);
}
const listMethods = {
  item(i) { return this[i >>> 0] ?? null; },
};
// The methods of iterable lists with indexes are the array's own (Web IDL).
const arrayMethods = C => {
  for (const k of ['entries', 'forEach', 'keys', 'values']) Object.defineProperty(C.prototype, k, { value: Array.prototype[k], writable: true, enumerable: true, configurable: true });
  Object.defineProperty(C.prototype, Symbol.iterator, { value: Array.prototype.values, writable: true, configurable: true });
};
defineProps(NodeList.prototype, listMethods);
arrayMethods(NodeList);
Object.defineProperty(NodeList.prototype, 'length', { get() { const f = this[LIVE]; return typeof f === 'function' ? f().length : f ?? 0; }, configurable: true });
defineProps(HTMLCollection.prototype, {
  item: listMethods.item,
  namedItem(name) {
    name = String(name);
    const n = this.length;
    for (let i = 0; i < n; i++) { const e = this[i]; if (e.id === name || N.getAttr(e[ID], 'name') === name) return e; }
    return null;
  },
});
HTMLCollection.prototype[Symbol.iterator] = Array.prototype.values;
Object.defineProperty(HTMLCollection.prototype, 'length', Object.getOwnPropertyDescriptor(NodeList.prototype, 'length'));
// A NodeList is an array-like, not an Array (`Array.isArray` is false in
// Chrome); sites branch on that (`OneTrust` calls querySelector with the
// list's selector otherwise).
function staticList(wrappers) {
  const list = {};
  for (let i = 0; i < wrappers.length; i++) list[i] = wrappers[i];
  Object.defineProperty(list, LIVE, { value: wrappers.length });
  return setProto(list, NodeList.prototype);
}
const liveNodes = (query, by) => liveList(NodeList.prototype, query, by);
const liveElements = (query, by) => liveList(HTMLCollection.prototype, query, by);

// ---------------------------------------------------------------------------
// Events.
// ---------------------------------------------------------------------------
function evs(e) {
  const s = e && e[EV];
  if (!s) throw new TypeError('Illegal invocation');
  return s;
}
const isTrusted = Object.getOwnPropertyDescriptor({ get isTrusted() { return evs(this).trusted; } }, 'isTrusted').get;
// The private state of a new event of an interface, copied for each event, and
// the members of its dictionary by the name of their field there.
const eventKind = (base, fields) => {
  const state = { ...base.state }, at = Object.assign({ __proto__: null }, base.at);
  for (const k of Object.keys(fields)) { at[k] = '$' + k; state['$' + k] = fields[k]; }
  return { state, at };
};
const EVENT_KIND = {
  state: { type: '', bubbles: false, cancelable: false, composed: false, target: null, current: null, phase: 0, stop: false, stopImm: false, canceled: false, passive: false, trusted: false, time: 0, dispatching: false, rawPath: null, attrs: false },
  at: { __proto__: null, bubbles: 'bubbles', cancelable: 'cancelable', composed: 'composed' },
};
const PLAIN = Object.prototype;
function readInit(s, at, init) {
  // (Platform events pass `[KEY]`: their members are exact, so a message
  // whose data is `undefined` keeps it.)
  const exact = init[KEY] !== undefined, proto = protoOf(init);
  // (What it has is less than what it could have. Another prototype may have
  // members that are not listed.)
  const plain = proto === PLAIN || proto === null;
  for (const k in plain ? init : at) {
    const to = at[k];
    if (to === undefined) continue;
    const v = init[k];
    if (v !== undefined || (exact && k in init)) s[to] = v;
  }
  s.bubbles = !!s.bubbles; s.cancelable = !!s.cancelable; s.composed = !!s.composed;
}
class Event {
  // (`kind`: from the interfaces below, which prove it with `KEY`.)
  constructor(type, init, key, kind) {
    let s;
    if (key !== KEY) {
      // (A copy is made at once; a literal grows by one member at a time.)
      s = { ...EVENT_KIND.state };
      s.type = String(type);
      if (init) { s.bubbles = !!init.bubbles; s.cancelable = !!init.cancelable; s.composed = !!init.composed; }
      s.time = N.now();
    } else {
      s = { ...kind.state };
      s.type = String(type);
      s.time = N.now();
      if (init !== null && (typeof init === 'object' || typeof init === 'function')) readInit(s, kind.at, init);
    }
    // (`isTrusted` is an own property of every event: `LegacyUnforgeable`.)
    T.event(this, EV, s, 'isTrusted', isTrusted);
  }
  get type() { return evs(this).type; }
  get target() { return evs(this).target; }
  get srcElement() { return evs(this).target; }
  get currentTarget() { return evs(this).current; }
  get eventPhase() { return evs(this).phase; }
  get bubbles() { return evs(this).bubbles; }
  get cancelable() { return evs(this).cancelable; }
  get composed() { return evs(this).composed; }
  get defaultPrevented() { return evs(this).canceled; }
  get timeStamp() { return evs(this).time; }
  get returnValue() { return !evs(this).canceled; }
  set returnValue(v) { if (!v) this.preventDefault(); }
  get cancelBubble() { return evs(this).stop; }
  set cancelBubble(v) { if (v) evs(this).stop = true; }
  composedPath() {
    const s = evs(this);
    if (!s.dispatching) return [];
    if (s.rawPath == null) return s.target == null ? [] : [s.target];
    const ids = s.rawPath;
    // Nodes inside a closed shadow tree are visible only to listeners in
    // (or on) that tree; the path is otherwise the full propagation path,
    // not just the nodes that have listeners.
    const cur = s.current == null || s.current === G || !(ID in s.current) ? ids.length : ids.indexOf(s.current[ID]);
    let hide = -1;
    for (let j = 0; j < ids.length; j++) {
      if (N.closedRoot(ids[j]) && (cur < 0 || cur > j)) hide = j;
    }
    const out = [];
    for (let i = hide + 1; i < ids.length; i++) out.push(wrap(ids[i]));
    if (ids[ids.length - 1] === 0) out.push(G);
    return out;
  }
  stopPropagation() { evs(this).stop = true; }
  stopImmediatePropagation() { const s = evs(this); s.stop = s.stopImm = true; }
  preventDefault() { const s = evs(this); if (s.cancelable && !s.passive) s.canceled = true; }
  initEvent(type, bubbles, cancelable) {
    const s = evs(this);
    if (s.dispatching) return;
    s.type = String(type); s.uninitialized = false; s.bubbles = !!bubbles; s.cancelable = !!cancelable; s.canceled = false; s.stop = s.stopImm = false;
  }
}
Object.defineProperty(Event, 'length', { value: 1 });
for (const [i, n] of ['NONE', 'CAPTURING_PHASE', 'AT_TARGET', 'BUBBLING_PHASE'].entries()) { Event[n] = i; Event.prototype[n] = i; }
// Event subclasses keep their fields in the event's private state, as `$name`,
// behind getters on the prototype (`'key' in KeyboardEvent.prototype`).
const eventGetters = (proto, keys) => { for (const k of keys) { const f = '$' + k; getters(proto, { [k]() { return evs(this)[f]; } }); } };
// Those of the classes below wait for the first event or the first use of
// a class by name.
let eventMembers = [];
function installEvents() { const l = eventMembers; eventMembers = null; for (let i = 0; i < l.length; i += 2) eventGetters(l[i], l[i + 1]); }
// (`checks`: `before(arguments.length, init)` and `after(event, init)` run in the
// constructor.)
const kindOf = new Map([[Event, () => EVENT_KIND]]);
const evClass = (Base, name, fields, extra, checks) => {
  const keys = Object.keys(fields), { before, after } = checks || {}, base = kindOf.get(Base);
  let own = null;
  const kindOfOwn = () => own ??= eventKind(base(), fields);
  const C = { [name]: class extends Base {
    constructor(type, init, key, kind) {
      if (before) before(arguments.length, init);
      super(type, init, KEY, key === KEY ? kind : kindOfOwn());
      if (eventMembers) installEvents();
      if (after) after(this, init || {});
    }
  } }[name];
  kindOf.set(C, kindOfOwn);
  if (eventMembers) eventMembers.push(C.prototype, keys); else eventGetters(C.prototype, keys);
  Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  Object.defineProperty(C, 'length', { value: 1 });
  if (extra) defineProps(C.prototype, extra);
  return C;
};
const modState = () => ({ getModifierState(key) {
  return { Shift: this.shiftKey, Control: this.ctrlKey, Alt: this.altKey, Meta: this.metaKey }[key] || false;
} });
const UIEvent = evClass(Event, 'UIEvent', { view: null, detail: 0, which: 0 });
const within = (kind, { target: t, clientX: x, clientY: y, pageX, pageY }) => {
  if (!t || !t.getBoundingClientRect || !t.isConnected) return [pageX, pageY];
  loadChunk('dom');
  return I[kind](t, x, y);
};
const MouseEvent = evClass(UIEvent, 'MouseEvent', { screenX: 0, screenY: 0, clientX: 0, clientY: 0, button: 0, buttons: 0, ctrlKey: false, shiftKey: false, altKey: false, metaKey: false, relatedTarget: null, movementX: 0, movementY: 0 }, modState(), { after(ev, init) { if (init.which === undefined) ev[EV].$which = ev[EV].$button + 1; } });
getters(MouseEvent.prototype, {
  pageX() { return this.clientX + scrollPos()[0]; },
  pageY() { return this.clientY + scrollPos()[1]; },
  x() { return this.clientX; },
  y() { return this.clientY; },
  offsetX() { return within('offsetIn', this)[0]; },
  offsetY() { return within('offsetIn', this)[1]; },
  layerX() { return Math.round(within('layerIn', this)[0]); },
  layerY() { return Math.round(within('layerIn', this)[1]); },
});
const PointerEvent = evClass(MouseEvent, 'PointerEvent', { pointerId: 0, width: 1, height: 1, pressure: 0, tangentialPressure: 0, tiltX: 0, tiltY: 0, twist: 0, pointerType: '', isPrimary: false });
const KeyboardEvent = evClass(UIEvent, 'KeyboardEvent', { key: '', code: '', location: 0, repeat: false, isComposing: false, ctrlKey: false, shiftKey: false, altKey: false, metaKey: false, keyCode: 0, charCode: 0 }, modState());
const CustomEvent = evClass(Event, 'CustomEvent', { detail: null }, {
  initCustomEvent(type, bubbles = false, cancelable = false, detail = null) { this.initEvent(type, bubbles, cancelable); evs(this).$detail = detail; },
});
for (const [i, k] of ['STANDARD', 'LEFT', 'RIGHT', 'NUMPAD'].entries()) for (const o of [KeyboardEvent, KeyboardEvent.prototype]) Object.defineProperty(o, 'DOM_KEY_LOCATION_' + k, { value: i, enumerable: true });
// The rarer event classes live in the `win` chunk (loaded before any use).

const CAPTURE = { __proto__: null, capture: true }, NO_OPTIONS = { __proto__: null };
const flatten = opts => (typeof opts === 'boolean' ? (opts ? CAPTURE : NO_OPTIONS) : opts || NO_OPTIONS);
// What the kinds of events need: `on`, the handler attribute's name if there
// is one; whether the window's is also the body's; the old name; what else a
// listener starts.
const eventTypes = new Map();
function about(type) {
  let h = eventTypes.get(type);
  if (h === undefined) {
    const named = type !== '' && !type.includes(' ') && (HANDLER_EVENTS.includes(` ${type} `) || ' begin end repeat '.includes(` ${type} `));
    h = {
      on: named ? 'on' + type : null, reflected: windowReflected(type), legacy: legacyEvent(type) || null,
      starts: /^(storage|animationiteration|webkitAnimationIteration|devicechange|(before)?unload)$/.test(type),
      blocks: /^(wheel|mousewheel|touchstart|touchmove)$/.test(type), captured: false,
    };
    if (eventTypes.size < 1000) eventTypes.set(type, h); else h.captured = true;
  }
  return h;
}
// A node with listeners came from another realm: any event may be captured.
let capturedElsewhere = false;
I.heardElsewhere = () => { capturedElsewhere = true; heard++; };
// How often a node got its first listener; how many lists of listeners are
// being gone through: such a list is replaced instead of changed.
let heard = 0, running = 0;
function startsListening(t, type) {
  if (type === 'storage') { if (t === G) N.storage(0, 7, '', ''); }
  else if (type === 'devicechange') { if (I.perm) I.perm.watchDevices(t); }
  else if (type === 'unload') { if (t === G) N.wantsUnload(); }
  else if (type === 'beforeunload') { if (t === G) N.guard(guarded = true); }
  else I.iterationEvents = true;
}
function forget(map, type, l) {
  let list = map.get(type);
  const i = list === undefined ? -1 : list.indexOf(l);
  l.removed = true;
  if (i < 0) return;
  if (running) map.set(type, list = list.slice());
  if (i === list.length - 1) list.pop(); else list.splice(i, 1);
}
class EventTarget {
  addEventListener(type, cb, opts) {
    if (cb == null) return;
    const o = flatten(opts);
    const t = this == null ? G : this;
    let map = t[LS];
    if (map === undefined) {
      map = new Map();
      Object.defineProperty(t, LS, { value: map, configurable: true });
      if (ID in t) { N.hears(t[ID]); heard++; }
    }
    type = String(type);
    const h = about(type), capture = !!o.capture;
    if (h.starts) startsListening(t, type);
    let list = map.get(type);
    if (list === undefined) map.set(type, (list = []));
    else {
      for (let i = 0; i < list.length; i++) if (list[i].cb === cb && list[i].capture === capture) return;
      if (running) map.set(type, list = list.slice());
    }
    if (capture) h.captured = true;
    // Scroll-blocking listeners on the window, document, <html> and <body>
    // default to passive (Chrome's intervention).
    const passive = o.passive, once = !!o.once, signal = o.signal;
    const l = { cb, capture, once, passive: passive === undefined ? h.blocks && isRootScroller(t) : !!passive, removed: false };
    list.push(l);
    if (signal) {
      if (signal.aborted) { forget(map, type, l); return; }
      listen.call(signal, 'abort', () => unlisten.call(t, type, cb, { capture }));
    }
  }
  removeEventListener(type, cb, opts) {
    const t = this == null ? G : this, map = t[LS];
    if (map === undefined) return;
    type = String(type);
    const list = map.get(type);
    if (list === undefined) return;
    const capture = !!flatten(opts).capture;
    for (let i = 0; i < list.length; i++) {
      const l = list[i];
      if (l.cb === cb && l.capture === capture && !l.handler) { forget(map, type, l); return; }
    }
  }
  when(type, options = {}) { loadChunk('observable'); return I.when(this == null ? G : this, type, options); }
  dispatchEvent(ev) {
    const s = evs(ev);
    if (s.dispatching || s.uninitialized) throw domErr('InvalidStateError', s.dispatching ? 'The event is already being dispatched.' : 'The event provided is uninitialized.');
    s.trusted = false;
    const t = this == null ? G : this;
    if (s.type === 'click' && ID in t && ev instanceof MouseEvent) { loadChunk('dom'); return I.dispatchClick(t, ev); }
    return dispatch(t, ev);
  }
}

// (Pages replace the methods.)
const { addEventListener: listen, removeEventListener: unlisten } = EventTarget.prototype;

// Event handler content/IDL attributes (`onclick`, `window.onload`, …).
// Space-delimited name lists (cheaper than Sets of strings).
const HANDLER_EVENTS = ' pointerlockchange pointerlockerror animationcancel beforematch contentvisibilityautostatechange contextlost contextrestored cuechange mousewheel pointerrawupdate scrollsnapchange scrollsnapchanging transitioncancel abort beforetoggle command emptied gotpointercapture lostpointercapture selectstart transitionrun transitionstart webkitanimationend webkitanimationiteration webkitanimationstart webkittransitionend afterprint animationend animationiteration animationstart auxclick beforeinput beforeprint beforeunload blur cancel canplay canplaythrough change click close contextmenu copy cut dblclick drag dragend dragenter dragleave dragover dragstart drop durationchange ended error focus focusin focusout formdata fullscreenchange fullscreenerror hashchange input invalid keydown keypress keyup languagechange load loadeddata loadedmetadata loadend loadstart message messageerror mousedown mouseenter mouseleave mousemove mouseout mouseover mouseup offline online open pagehide pagereveal pageshow pageswap paste pause play playing pointercancel pointerdown pointerenter pointerleave pointermove pointerout pointerover pointerup popstate progress ratechange readystatechange rejectionhandled reset resize scroll scrollend securitypolicyviolation seeked seeking select selectionchange slotchange stalled storage submit suspend timeout timeupdate toggle transitionend unhandledrejection unload visibilitychange volumechange waiting webkitfullscreenchange webkitfullscreenerror wheel devicemotion deviceorientation deviceorientationabsolute gamepadconnected gamepaddisconnected ';
const WINDOW_REFLECTED = ' afterprint beforeprint beforeunload blur error focus hashchange languagechange load message messageerror offline online pagehide pagereveal pageshow pageswap popstate rejectionhandled resize scroll storage unhandledrejection unload ';
const WINDOW_EVENTS = ' devicemotion deviceorientation deviceorientationabsolute gamepadconnected gamepaddisconnected ';
// Those that are no attributes of elements; `Document` and `Element` have a
// few of their own.
const NOT_OF_ELEMENTS = ' pointerlockchange pointerlockerror afterprint beforeprint beforeunload focusin focusout fullscreenchange fullscreenerror hashchange languagechange loadend message messageerror offline online open pagehide pagereveal pageshow pageswap popstate readystatechange rejectionhandled storage timeout unhandledrejection unload visibilitychange webkitfullscreenchange webkitfullscreenerror devicemotion deviceorientation deviceorientationabsolute gamepadconnected gamepaddisconnected ';
const FULLSCREEN_EVENTS = ' fullscreenchange fullscreenerror webkitfullscreenchange webkitfullscreenerror ';
const windowReflected = type => WINDOW_REFLECTED.includes(' ' + type + ' ');
// The old names a trusted event reaches listeners by that have none for the
// real one: `webkitAnimationEnd` & co.
const LEGACY_EVENTS = ['webkitAnimationEnd', 'webkitAnimationIteration', 'webkitAnimationStart', 'webkitTransitionEnd'];
const legacyEvent = type => (type.startsWith('animation') || type === 'transitionend') && LEGACY_EVENTS.find(e => e.slice(6).toLowerCase() === type);
function handlerEntry(t, type, create) {
  let hs = t[HS];
  if (!hs) {
    if (!create) return null;
    hs = new Map();
    Object.defineProperty(t, HS, { value: hs, configurable: true });
  }
  let h = hs.get(type);
  if (!h && create) {
    h = { fn: null, attr: undefined, fromAttr: false, l: null };
    const target = t;
    h.l = { cb(ev) { return callHandler(target, h, ev); }, capture: false, once: false, passive: false, removed: false, handler: true };
    hs.set(type, h);
    const event = type.startsWith('webkit') && LEGACY_EVENTS.find(e => e.toLowerCase() === type) || type;
    listen.call(t, event, h.l.cb);
    const list = t[LS].get(event);
    list[list.length - 1] = h.l;
  }
  return h;
}
function callHandler(target, h, ev) {
  const fn = h.fn;
  if (typeof fn !== 'function') return;
  let ret;
  if (ev.type === 'error' && target === G && I.ErrorEvent && ev instanceof I.ErrorEvent) {
    ret = fn.call(target, ev.message, ev.filename, ev.lineno, ev.colno, ev.error);
    if (ret === true) ev.preventDefault();
    return;
  }
  ret = fn.call(target, ev);
  if (ev.type === 'beforeunload') { if (ret != null) { ev.preventDefault(); if (ev.returnValue === '') ev.returnValue = ret; } return; }
  if (ret === false) ev.preventDefault();
}
// Sync the handler entry of `t` for `type` with its content attribute
// (`onclick="…"`, compiled lazily) or, for the window, with the plain data
// property `window.on<type>` (no proxies in the global object's chain, so
// undeclared globals still throw ReferenceError).
function syncAttrHandler(t, type) {
  let elId;
  const on = about(type).on;
  if (on === null) return;
  if (t === G) {
    // The window's own data property (`window.onmessage = f`). An accessor
    // a page copied onto the window from an element prototype calls
    // `getHandler(window)`, which lands here again (Fox News recursed
    // until the stack overflowed).
    const prop = T.own(G, on);
    if (typeof prop === 'function' || (prop !== null && typeof prop === 'object')) {
      const h = handlerEntry(G, type, true);
      h.fn = prop;
      h.fromAttr = false;
      h.attr = undefined;
      h.own = true;
      return;
    }
    const h = handlerEntry(G, type, false);
    if (h && h.own) { h.fn = null; h.own = false; }
    if (!about(type).reflected) return;
    elId = N.body();
    if (elId == null) return;
  } else if (isElement(t)) {
    if (about(type).reflected && t.localName === 'body') return;
    elId = t[ID];
  } else return;
  const src = N.getAttr(elId, on);
  let h = handlerEntry(t, type, false);
  if (src === null) {
    if (h && h.fromAttr) { h.fn = null; h.attr = null; }
    return;
  }
  if (h && h.attr === src) return;
  h = h || handlerEntry(t, type, true);
  h.attr = src;
  h.fromAttr = true;
  // Compiled by the `win` chunk.
  h.fn = (loadChunk('win'), I.compileHandler(t, elId, type, src));
}
// `on<type>` IDL attributes of event targets, served by one proxy (see
// handlerProxy) instead of an accessor pair per event type.
// (`t`: the handler proxy's target; a property it owns is not an attribute.
// `on` alone is no type: the list has no empty entry.)
const handlerType = (k, t) => (typeof k === 'string' && k.startsWith('on') && !k.includes(' ') && HANDLER_EVENTS.includes(' ' + k.slice(2) + ' ') && !hasOwn(t, k) ? k.slice(2) : null);
// (Not `instanceof`: an adopted node has another realm's prototypes.)
const isElement = t => t !== G && ID in t && N.kind(t[ID]) === 1;
// (Any realm's.)
const isA = (v, type) => v !== null && typeof v === 'object' && ID in v && (!type || v.nodeType === type);
// `select[0]`: no class of its own has it.
const optionOf = (r, k) => typeof k === 'string' && k >= '0' && k < ':' && isA(r, 1) && r.localName === 'select' && toIndex(k) >= 0;
function getHandler(t, type) {
  syncAttrHandler(t, type);
  const h = handlerEntry(t, type, false);
  return h ? h.fn : null;
}
function setHandler(t, type, v) {
  if (type === 'animationiteration') I.iterationEvents = true;
  if (type === 'storage' && t === G) N.storage(0, 7, '', '');
  const h = handlerEntry(t, type, true);
  if (isElement(t)) h.attr = N.getAttr(t[ID], 'on' + type);
  else if (t === G && windowReflected(type)) { const b = N.body(); h.attr = b == null ? null : N.getAttr(b, 'on' + type); }
  h.fromAttr = false;
  h.fn = typeof v === 'function' || (v !== null && typeof v === 'object') ? v : null;
}
// Spliced below the prototypes of event targets other than the window
// (nodes, XHR, media query lists, abort signals …), whose chains may hold a
// proxy. A property defined on the proxy (it has no defineProperty trap, so
// it lands on the target) replaces the handler attribute, as redefining
// Chrome's prototype accessor does.
function handlerOf(type) { return getHandler(this, type); }
function setHandlerOf(type, v) { setHandler(this, type, v); }
// What proxies run on nodes, for `twinOf`.
const NODE_TRAPS = { __proto__: null, formNamed, handlerOf, setHandlerOf };
// (Script sees `EventTarget.prototype` in its place: `N.markLink`.)
const handlerProxy = N.markLink(new Proxy(EventTarget.prototype, {
  get(t, k, r) { const y = handlerType(k, t); return y ? handlerOf.call(r, y) : optionOf(r, k) ? r.options[k] : readFrom(t, k, r); },
  set(t, k, v, r) { const y = handlerType(k, t); if (!y) { if (!optionOf(r, k)) return writeTo(t, k, v, r); r.options[k] = v; return true; } setHandlerOf.call(r, y, v); return true; },
  has(t, k) { return handlerType(k, t) !== null || hasMember(t, k); },
  // Accessor pairs as in Chrome (`win` chunk): code walks prototypes for the
  // own `onerror` and calls its getter.
  getOwnPropertyDescriptor(t, k) { const y = handlerType(k, t); return y ? (loadChunk('win'), I.onDesc(y)) : describe(t, k); },
}), 1);

// Call the listeners of `t` for one phase (`h`: `about(type)`).
function invoke(t, ev, s, h, phase, capture) {
  const type = s.type;
  // (On a node without the attribute, of which `N.path` tells, the handler
  // is among the listeners if there is one.)
  const sync = h.on !== null && (t === G || s.attrs);
  if (sync) syncAttrHandler(t, type);
  const map = t[LS];
  if (map === undefined) return;
  let list = map.get(type);
  if (list === undefined || !list.length) {
    if (h.legacy === null || !s.trusted || !(list = map.get(h.legacy)) || !list.length) return;
    s.type = h.legacy;
  }
  s.current = t;
  s.phase = phase;
  running++;
  for (let i = 0; i < list.length; i++) {
    const l = list[i];
    if (l.removed || l.capture !== capture) continue;
    if (l.once) forget(map, s.type, l);
    else if (l.handler && !sync) syncAttrHandler(t, type);
    s.passive = l.passive;
    const cb = l.cb;
    try {
      if (typeof cb === 'function') cb.call(t, ev);
      else if (cb && typeof cb.handleEvent === 'function') cb.handleEvent(ev);
    } catch (e) {
      if (!N.reportIn(cb, e)) report(e);
    }
    s.passive = false;
    if (s.stopImm) break;
  }
  running--;
  s.type = type;
}
I.installEvents = () => { if (eventMembers) installEvents(); };
I.listens = (t, type) => { syncAttrHandler(t, type); const list = t[LS] && t[LS].get(type); return !!list && list.length > 0; };
const NOWHERE = [];
// The places in an event's path that `N.path` and `N.hearers` put at the end of
// `found`, before their number, doubled, and one if there are attributes.
function heardAt(s, found) {
  const last = found.pop(), n = last >> 1;
  if (last & 1) s.attrs = true;
  return n ? found.splice(found.length - n) : NOWHERE;
}
// (`shown`: `event.target` of the window's `load` & co. is its document.)
function dispatch(target, ev, shown) {
  const s = ev[EV], type = s.type, h = about(type);
  s.dispatching = true;
  s.target = shown || target;
  s.stop = s.stopImm = false;
  const node = target !== G && ID in target;
  // The nodes above the target that have listeners or the attribute, by their
  // place in the path (`ids`).
  let ids = null, at = NOWHERE, had = heard;
  s.attrs = false;
  if (node) { ids = N.path(target[ID], s.composed, h.on); at = heardAt(s, ids); }
  s.rawPath = ids;
  const top = ids !== null && ids[ids.length - 1] === 0 && type !== 'load';
  // Shadow trees (`wc` chunk): each listener sees the target retargeted
  // against its current node; nodes where target and relatedTarget
  // retarget to the same node are skipped (focus moving inside a shadow
  // tree is invisible outside it).
  const rt = I.WC && target !== G ? I.WC.retargeter(target) : null;
  // `window.event` is the event being dispatched on a node of this window.
  const tracks = target === G || node;
  const outer = winEvent;
  if (tracks) winEvent = ev;
  try {
    if (rt) dispatchShown(target, ev, s, h, rt, ids, at, top);
    else {
      // (Listeners on the way may have made others or written an attribute:
      // then `heard` is another; the path stays.)
      if (h.captured || capturedElsewhere || h.legacy !== null) {
        if (top) invoke(G, ev, s, h, 1, true);
        for (let i = Infinity; !s.stop;) {
          if (had !== heard && node) { had = heard; at = heardAt(s, N.hearers(ids, h.on)); }
          let k = at.length - 1;
          while (k >= 0 && at[k] >= i) k--;
          if (k < 0) break;
          i = at[k];
          invoke(wrap(ids[i]), ev, s, h, 1, true);
        }
        if (!s.stop) invoke(target, ev, s, h, 2, true);
        // (For the handlers of the target.)
        if (had !== heard && node) { had = heard; at = heardAt(s, N.hearers(ids, h.on)); }
      }
      if (!s.stop) invoke(target, ev, s, h, 2, false);
      if (s.bubbles) {
        for (let i = 0; !s.stop;) {
          if (had !== heard && node) { had = heard; at = heardAt(s, N.hearers(ids, h.on)); }
          let k = 0;
          while (k < at.length && at[k] <= i) k++;
          if (k === at.length) break;
          i = at[k];
          invoke(wrap(ids[i]), ev, s, h, 3, false);
        }
        if (top && !s.stop) invoke(G, ev, s, h, 3, false);
      }
    }
  } finally {
    if (rt) s.target = rt(document);
    if (tracks) winEvent = outer;
    s.phase = 0;
    s.current = null;
    s.dispatching = false;
  }
  return !s.canceled;
}
function dispatchShown(target, ev, s, h, rt, ids, at, top) {
  let path = [target];
  for (const i of at) path.push(wrap(ids[i]));
  if (top) path.push(G);
  if (ev.relatedTarget) path = I.WC.trimRelated(target, path, ev.relatedTarget);
  s.attrs = true;
  const to = (t, phase, capture) => { s.target = rt(t); invoke(t, ev, s, h, phase, capture); };
  for (let i = path.length - 1; i > 0 && !s.stop; i--) to(path[i], 1, true);
  if (!s.stop && path[0] === target) to(target, 2, true);
  if (!s.stop && path[0] === target) to(target, 2, false);
  if (s.bubbles) for (let i = 1; i < path.length && !s.stop; i++) to(path[i], 3, false);
}

const isRootScroller = t => t === G || (ID in t && (t[ID] === 0 || N.parent(t[ID]) === 0 || N.name(t[ID]) === 'body'));
// Trusted events from the page. `d` carries the payload built by Rust.
// The page runs the default actions of trusted clicks (links, form
// controls, labels, <summary>), `I.dispatchClick` those of script's.
const POINTER_OF = { mousedown: 'pointerdown', mouseup: 'pointerup', mousemove: 'pointermove', mouseover: 'pointerover', mouseout: 'pointerout', mouseenter: 'pointerenter', mouseleave: 'pointerleave' };
function makeTrusted(C, type, bubbles, cancelable, init) {
  const ev = new C(type, Object.assign({ bubbles, cancelable, view: G }, init));
  ev[EV].trusted = true;
  return ev;
}
// Dispatch one of the events of leaving the page, if anyone listens; whether
// it was canceled.
I.leaving = (type, bubbles, cancelable) => {
  const page = type === 'visibilitychange';
  return (I.listens(G, type) || (page && I.listens(document, type))) && I.dispatchTrusted(page ? 0 : -1, type, bubbles, cancelable, 'plain', {});
};
// Elements whose `load` handlers run: what those write into the frame and
// close is no further load.
const inLoad = [];
I.dispatchTrusted = (targetId, type, bubbles, cancelable, kind, d) => {
  if (type === 'load' && targetId > 0) {
    if (inLoad.includes(targetId)) return false;
    inLoad.push(targetId);
    try { return sendTrusted(targetId, type, bubbles, cancelable, kind, d); } finally { inLoad.pop(); }
  }
  return sendTrusted(targetId, type, bubbles, cancelable, kind, d);
};
const sendTrusted = (targetId, type, bubbles, cancelable, kind, d) => {
  // (Most frames have nobody who hears of it: no need for its interface.)
  if ((type === 'pageshow' || type === 'pagehide') && targetId < 0 && !I.listens(G, type)) return false;
  // (No event of the page's: its color scheme changed.)
  if (type === 'media') { if (I.checkMediaLists) I.checkMediaLists(); return false; }
  const target = targetId < 0 ? G : wrap(targetId);
  if (!target) return false;
  let C = Event, init = {};
  if (kind === 'mouse') {
    const sp = scrollPos();
    init = { clientX: d.x - sp[0], clientY: d.y - sp[1], screenX: d.sx, screenY: d.sy, button: d.button, buttons: d.buttons, ctrlKey: d.ctrl, shiftKey: d.shift, altKey: d.alt, metaKey: d.meta, relatedTarget: wrap(d.related), detail: d.detail, which: d.button + 1, movementX: d.movementX, movementY: d.movementY };
    C = type === 'click' || type === 'auxclick' || type === 'contextmenu' || type.startsWith('pointer') ? PointerEvent : MouseEvent;
    // Keyboard activation: no pointer made this click.
    if (type === 'click' && !d.detail) init.pointerId = -1;
    else { init.pointerId = 1; init.pointerType = 'mouse'; init.isPrimary = true; }
    const ptype = POINTER_OF[type];
    if (type === 'mousedown' || type === 'mouseup') I.ptrButtons = d.buttons;
    if (ptype && targetId >= 0) {
      // Pointer capture (dom chunk) retargets both events.
      if (I.capture) return I.captured(target, type, ptype, bubbles, cancelable, init, makeTrusted);
      const pbubbles = ptype !== 'pointerenter' && ptype !== 'pointerleave';
      dispatch(target, makeTrusted(PointerEvent, ptype, pbubbles, pbubbles, Object.assign({}, init, { detail: 0, composed: true })));
    }
  } else if (kind === 'key') {
    C = KeyboardEvent;
    init = { key: d.key, code: d.code, keyCode: d.keyCode, charCode: d.charCode, which: d.keyCode || d.charCode, repeat: d.repeat, ctrlKey: d.ctrl, shiftKey: d.shift, altKey: d.alt, metaKey: d.meta, isComposing: d.composing };
  } else if (kind !== 'plain' || /^(toggle|popstate|hashchange|page(show|hide)|beforeunload|submit)$/.test(type)) {
    // Rarer event interfaces live in the win chunk.
    loadChunk('win');
    [C, init] = I.trustedInit(kind, type, d, targetId, scrollPos());
  }
  if ((kind !== 'plain' && kind !== 'submit') || type === 'input') init.composed = true;
  const ev = makeTrusted(C, type, bubbles, cancelable, init);
  let ok = dispatch(target, ev, target === G && /^(load|page(show|hide)|(before)?unload)$/.test(type) ? document : undefined);
  if (kind === 'drag') return I.dragDone(type, ev, !ok, targetId);
  if (type === 'beforeunload') return !ok || ev.returnValue !== '';
  // `<form method=dialog>` closes its dialog (dom chunk).
  if (ok && type === 'submit' && targetId >= 0) { loadChunk('dom'); I.dialogSubmit(target, d.submitter); loadChunk('forms'); ok = I.formDataStep(target, d.submitter); }
  if (ok && type === 'reset' && I.formReset) I.formReset(target);
  if ((type === 'load' || type === 'error') && targetId >= 0) loadingImgs.delete(targetId);
  // (The legacy event after `beforeinput`; React listens to it.)
  if (ok && type === 'beforeinput' && d.data && I.textInput) ok = I.textInput(target, d.data);
  if (type === 'resize' && I.checkMediaLists) I.checkMediaLists();
  if (type === 'scroll' && I.timelinesMoved) I.timelinesMoved();
  if (!ok && kind === 'clipboard' && type !== 'paste') I.clipboardCommit(ev);
  return !ok;
};

// Uncaught errors → window `error` event → console.
let reporting = false;
// What an uncaught `e` tells, as V8 does it: errors are read without running
// code of the page (a getter, `Error.prepareStackTrace`), other objects are
// converted to strings. `shown`: the text for the console.
function errorInfo(e) {
  const i = N.errorInfo(e);
  let text = i[0], file = i[1], shown = text;
  if (text === undefined) {
    try { text = `${e}`; } catch (_) { text = 'exception'; }
    try { shown = (loadChunk('console'), I.inspect(e, 1, true)); } catch (_) { shown = text; }
  }
  if (i[2] && /<anonymous>$/.test(file)) file = N.docUrl(); // code without a name
  return { text, shown, file, line: i[2], col: i[3], stack: stackTail(i[4]) };
}
function report(e, muted) {
  // Only the console gets the details of a muted error, and nothing here may
  // touch it: the page may have replaced any built-in.
  const hidden = N.mutedText(e, muted === true);
  const info = hidden === null ? errorInfo(e) : null;
  let handled = false;
  if (!reporting) {
    reporting = true;
    try {
      loadChunk('win');
      const ev = hidden !== null
        ? new I.ErrorEvent('error', { cancelable: true, message: 'Script error.', filename: '', lineno: 0, colno: 0, error: null })
        : new I.ErrorEvent('error', { cancelable: true, message: 'Uncaught ' + info.text, filename: info.file, lineno: info.line, colno: info.col, error: e });
      ev[EV].trusted = true;
      handled = !dispatch(G, ev);
    } catch (_) {
    } finally {
      reporting = false;
    }
  }
  if (handled) return;
  if (hidden !== null) N.consoleError('Uncaught ' + hidden, '', 0);
  else N.consoleError('Uncaught ' + info.shown + info.stack, info.file, info.line);
}
// The first of an error's frames, as the console shows them under the
// message (Chrome does too).
function stackTail(stack) {
  const frames = stack.split('\n').filter(l => /^\s*at /.test(l)).slice(0, 6);
  return frames.length ? '\n' + frames.join('\n') : '';
}
I.report = report;
I.reportRejection = (promise, reason) => {
  const hidden = N.mutedText(reason, false);
  if (hidden !== null) { N.consoleError('Uncaught (in promise) ' + hidden, '', 0); return; }
  loadChunk('win');
  const ev = new I.PromiseRejectionEvent('unhandledrejection', { cancelable: true, promise, reason });
  ev[EV].trusted = true;
  if (dispatch(G, ev)) {
    const info = errorInfo(reason);
    N.consoleError('Uncaught (in promise) ' + info.shown + info.stack, info.file, info.line);
  }
};

// ---------------------------------------------------------------------------
// Nodes.
// ---------------------------------------------------------------------------
class Node extends EventTarget {
  constructor() { super(); illegal(); }
}
Object.setPrototypeOf(Node.prototype, handlerProxy);
const NODE_TYPES = { ELEMENT_NODE: 1, ATTRIBUTE_NODE: 2, TEXT_NODE: 3, CDATA_SECTION_NODE: 4, ENTITY_REFERENCE_NODE: 5, ENTITY_NODE: 6, PROCESSING_INSTRUCTION_NODE: 7, COMMENT_NODE: 8, DOCUMENT_NODE: 9, DOCUMENT_TYPE_NODE: 10, DOCUMENT_FRAGMENT_NODE: 11, NOTATION_NODE: 12, DOCUMENT_POSITION_DISCONNECTED: 1, DOCUMENT_POSITION_PRECEDING: 2, DOCUMENT_POSITION_FOLLOWING: 4, DOCUMENT_POSITION_CONTAINS: 8, DOCUMENT_POSITION_CONTAINED_BY: 16, DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC: 32 };
Object.assign(Node, NODE_TYPES);
for (const k of Object.keys(NODE_TYPES)) Object.defineProperty(Node.prototype, k, { value: NODE_TYPES[k], enumerable: true });
const nid = n => {
  const id = n[ID];
  if (id === undefined) throw new TypeError('Illegal invocation');
  return id;
};
const childList = n => { const id = nid(n); return liveNodes(() => N.childIds(id), true); };
const elementList = n => { const id = nid(n); return liveElements(() => N.elementChildIds(id), true); };
// Convert `append(...nodes)` arguments into one node.
function convertNodes(nodes) {
  nodes = nodes.map(n => (typeof n === 'object' && n !== null && ID in n ? n : document.createTextNode(String(n))));
  if (nodes.length === 1) return nodes[0];
  const frag = document.createDocumentFragment();
  for (const n of nodes) insertNode(frag, n, null);
  return frag;
}
const isData = k => k === 3 || k === 4 || k === 7 || k === 8;
getters(Node.prototype, {
  nodeType() { return N.kind(nid(this)); },
  nodeName() {
    const id = nid(this);
    switch (N.kind(id)) {
      case 1: return this.tagName;
      case 3: return '#text';
      case 8: return '#comment';
      case 9: return '#document';
      case 11: return '#document-fragment';
      default: return N.name(id);
    }
  },
  nodeValue: [function () { return isData(N.kind(nid(this))) ? N.data(this[ID]) : null; }, function (v) { if (isData(N.kind(nid(this)))) setData(this[ID], nstr(v)); }],
  textContent: [
    function () { const id = nid(this); const k = N.kind(id); return k === 9 || k === 10 ? null : isData(k) ? N.data(id) : N.text(id); },
    function (v) {
      const id = nid(this);
      v = nstr(v);
      if (quiet()) {
        splitTree(id);
        if (N.putText(id, v)) { epoch++; sweepDirty = true; return; }
      }
      const k = N.kind(id);
      if (isData(k)) setData(id, v);
      else if (k === 1 || k === 11) replaceChildrenWith(id, () => N.setText(id, v));
    },
  ],
  // Script-created documents: `dom` chunk.
  ownerDocument() { const id = nid(this); return N.kind(id) === 9 ? null : I.owners || N.inTemplate(id) ? (loadChunk('dom'), I.ownerOf(this, id)) : document; },
  parentNode() {
    return wrap(N.parent(nid(this)));
  },
  parentElement() {
    const p = N.parent(nid(this));
    if (p == null || N.kind(p) !== 1) return null;
    return wrap(p);
  },
  childNodes() { return memo(this, 'cn', childList); },
  firstChild() { return wrap(N.first(nid(this))); },
  lastChild() { return wrap(N.last(nid(this))); },
  previousSibling() { return wrap(N.prev(nid(this))); },
  nextSibling() { return wrap(N.next(nid(this))); },
  isConnected() { return N.connected(nid(this)); },
  baseURI() { return I.owners ? I.baseOf(this) : N.baseUrl(); },
});
defineProps(Node.prototype, {
  hasChildNodes() { return N.first(nid(this)) != null; },
  getRootNode(o) {
    const id = nid(this);
    if (o && o.composed && I.WC) return wrap(I.WC.W.rootNode(id, true));
    return wrap(N.root(id));
  },
  appendChild(node) { nid(this); return insertNode(this, node, null); },
  insertBefore(node, ref) { nid(this); return insertNode(this, node, ref == null ? null : ref); },
  removeChild(child) {
    const p = N.parent(idOf(child));
    if (p !== nid(this)) throw domErr('NotFoundError', "The node to be removed is not a child of this node.");
    removeNode(child, p);
    return child;
  },
  replaceChild(node, child) {
    const id = nid(this), cid = idOf(child, 2);
    node = I.adoptForeign(node);
    N.checkInsert(id, idOf(node), cid, true);
    if (node !== child && N.parent(node[ID]) != null) removeNode(node);
    const next = wrap(N.next(cid));
    together(id, N.prev(cid), next && next[ID], () => { removeNode(child); insertNode(this, node, next); });
    return child;
  },
  cloneNode(deep) { const id = nid(this); if (N.kind(id) === 9) { loadChunk('dom'); return I.cloneDocument(this, !!deep); } const c = wrap(N.clone(id, !!deep)); I.mediaCloned(c[ID]); if (I.ceUpgrade) I.ceUpgrade(c[ID], id); if (I.owners) I.own(this.ownerDocument, c); return c; },
  // (A node of another document, e.g. a frame's, is never contained:
  // Airbnb asks its font-size probe frame's head about a parent node.)
  contains(other) { return other != null && idOf(other) !== undefined && other[OWNER] === DOCID && N.contains(nid(this), other[ID]); },
});
// ParentNode / ChildNode mixins.
const parentNodeMixin = {
  append(...nodes) { if (nodes.length) insertNode(this, convertNodes(nodes), null); },
  prepend(...nodes) { if (nodes.length) insertNode(this, convertNodes(nodes), this.firstChild); },
  replaceChildren(...nodes) {
    const node = nodes.length ? convertNodes(nodes) : null;
    const id = nid(this);
    if (node) N.checkInsert(id, node[ID], null);
    const from = node && N.parent(node[ID]);
    if (from != null && from !== id) removeNode(node);
    together(id, null, null, () => {
      replaceChildrenWith(id, () => N.setText(id, ''));
      if (node) insertNode(this, node, null);
    });
  },
  querySelector(sel) { const r = N.select(nid(this), String(sel), true); return r.length ? wrap(r[0]) : null; },
  querySelectorAll(sel) { return staticList(wrapAll(N.select(nid(this), String(sel), false))); },
  getElementsByTagName(name) { const id = nid(this); name = String(name); return liveElements(() => N.byTag(id, name), true); },
  getElementsByTagNameNS(ns, name) { const id = nid(this); ns = ns === '*' ? null : nstr(ns); name = String(name); return liveElements(() => N.byTagNS(id, ns, name), true); },
  getElementsByClassName(names) { const id = nid(this); names = String(names); return liveElements(() => N.byClass(id, names), 'class'); },
};
const parentNodeGetters = {
  children() { return memo(this, 'ch', elementList); },
  childElementCount() { return N.elementChildIds(nid(this)).length; },
  firstElementChild() { const c = N.elementChildIds(nid(this)); return c.length ? wrap(c[0]) : null; },
  lastElementChild() { const c = N.elementChildIds(nid(this)); return c.length ? wrap(c[c.length - 1]) : null; },
};
// The first sibling in a direction that does not move itself.
const besides = (n, k, nodes) => { do n = n[k]; while (n && nodes.includes(n)); return n; };
const childNodeMixin = {
  before(...nodes) {
    const p = this.parentNode;
    if (!p || !nodes.length) return;
    const at = besides(this, 'previousSibling', nodes), node = convertNodes(nodes);
    insertNode(p, node, at ? at.nextSibling : p.firstChild);
  },
  after(...nodes) {
    const p = this.parentNode;
    if (p && nodes.length) { const at = besides(this, 'nextSibling', nodes); insertNode(p, convertNodes(nodes), at); }
  },
  replaceWith(...nodes) {
    const p = this.parentNode;
    if (!p) return;
    if (!nodes.length) return removeNode(this);
    const next = besides(this, 'nextSibling', nodes), node = convertNodes(nodes);
    if (this.parentNode === p) p.replaceChild(node, this); else insertNode(p, node, next);
  },
  remove() { removeNode(this); },
};
const siblingGetters = {
  previousElementSibling() { let id = nid(this); while ((id = N.prev(id)) != null) if (N.kind(id) === 1) return wrap(id); return null; },
  nextElementSibling() { let id = nid(this); while ((id = N.next(id)) != null) if (N.kind(id) === 1) return wrap(id); return null; },
};

class CharacterData extends Node {}
getters(CharacterData.prototype, Object.assign({
  data: [function () { return N.data(nid(this)); }, function (v) { setData(nid(this), v === null ? '' : v); }],
  length() { return N.data(nid(this)).length; },
}, siblingGetters));
defineProps(CharacterData.prototype, Object.assign({
}, childNodeMixin));
class Text extends CharacterData {
  constructor(data = '') { return document.createTextNode(data); }
}
class Comment extends CharacterData {
  constructor(data = '') { return document.createComment(data); }
}
class DocumentType extends Node {}
getters(DocumentType.prototype, { name() { return N.name(nid(this)); }, publicId() { return N.xml().doctypeIds(nid(this))[0]; }, systemId() { return N.xml().doctypeIds(nid(this))[1]; } });
defineProps(DocumentType.prototype, childNodeMixin);
class DocumentFragment extends Node {
  constructor() { return document.createDocumentFragment(); }
}
defineProps(DocumentFragment.prototype, Object.assign({
  getElementById(v) { const r = N.byIdIn(nid(this), String(v)); return wrap(r); },
}, parentNodeMixin));
getters(DocumentFragment.prototype, parentNodeGetters);

// ---------------------------------------------------------------------------
// Elements.
// ---------------------------------------------------------------------------
const NS = ['http://www.w3.org/1999/xhtml', 'http://www.w3.org/2000/svg', 'http://www.w3.org/1998/Math/MathML'];
class Element extends Node {}
// Layout geometry.
let pendingScroll = null;
function scrollPos() {
  const vp = N.viewport();
  if (pendingScroll) {
    if (pendingScroll.vx === vp[2] && pendingScroll.vy === vp[3]) return [pendingScroll.x, pendingScroll.y];
    pendingScroll = null;
  }
  return [vp[2], vp[3]];
}
function scrollToPoint(x, y) {
  const vp = N.viewport();
  const size = N.docSize();
  x = Math.max(0, Math.min(+x || 0, size[0] - vp[0]));
  y = Math.max(0, Math.min(+y || 0, size[1] - vp[1]));
  N.scrollTo(x, y);
  const now = N.viewport();
  pendingScroll = { x, y, vx: now[2], vy: now[3] };
}

getters(Element.prototype, Object.assign({
  localName() { return N.name(nid(this)); },
  tagName() { return N.tagName(nid(this)); },
  namespaceURI() { return N.nsUri(nid(this)); },
  prefix() { return N.prefix(nid(this)); },
  id: [function () { return N.getAttr(nid(this), 'id') || ''; }, function (v) { setAttr(nid(this), 'id', v); }],
  className: [function () { return N.getAttr(nid(this), 'class') || ''; }, function (v) { setAttr(nid(this), 'class', v); }],
  innerHTML: [function () { return N.innerHTML(nid(this)); }, function (v) { const id = N.content(nid(this)); replaceChildrenWith(id, () => N.setInnerHTML(id, nstr(v))); }],
  outerHTML: [function () { return N.outerHTML(nid(this)); }, function (v) {
    const id = nid(this);
    const p = N.parent(id);
    if (p == null) return;
    if (N.kind(p) === 9) throw domErr('NoModificationAllowedError', 'Failed to set outerHTML: the element has no parent element.');
    const before = observers.length ? N.childIds(p) : null;
    splitTree(id);
    N.setOuterHTML(id, nstr(v));
    epoch++;
    sweepDirty = true;
    if (I.ceUpgrade) I.ceUpgrade(p);
    if (I.ceIns) { const now = N.childIds(p); if (now.length) I.ceIns(p, now); }
    if (before) childListRecord(p, N.childIds(p).filter(x => !before.includes(x)), [id], null, null);
  }],
}, parentNodeGetters, siblingGetters));
defineProps(Element.prototype, Object.assign({
  getAttribute(n) { return N.getAttr(nid(this), String(n)); },
  getAttributeNS(ns, n) { n = N.attrNS(nid(this), nstr(ns), String(n)); return n && N.getAttr(this[ID], n); },
  setAttribute(n, v) { setAttr(nid(this), n, v); },
  setAttributeNS(ns, n, v) {
    const id = nid(this);
    ns = nstr(ns);
    n = String(n);
    if (ns !== 'http://www.w3.org/1999/xlink' || n.slice(0, 6) !== 'xlink:') { loadChunk('xml'); I.checkAttrNS(ns, n); }
    const old = N.attrNS(id, ns, n.slice(n.indexOf(':') + 1));
    setAttr(id, old || n, v, false, ns);
    if (ns && !old) N.setAttrNS(id, n, ns);
  },
  removeAttribute(n) { removeAttr(nid(this), n); },
  removeAttributeNS(ns, n) { ns = nstr(ns); n = N.attrNS(nid(this), ns, String(n)); if (n) removeAttr(this[ID], n, ns); },
  hasAttribute(n) { return N.hasAttr(nid(this), String(n)); },
  hasAttributeNS(ns, n) { return N.attrNS(nid(this), nstr(ns), String(n)) !== null; },
  hasAttributes() { return N.attrNames(nid(this)).length > 0; },
  getAttributeNames() { return N.attrNames(nid(this)); },
  toggleAttribute(n, force) {
    N.checkAttrName(n = String(n));
    // (Not through the page's own `setAttribute`.)
    const id = nid(this), has = N.getAttr(id, n) !== null;
    if (has && force !== true) { removeAttr(id, n); return false; }
    if (!has && force !== false) { setAttr(id, n, ''); return true; }
    return has;
  },
  matches(sel) { return N.matches(nid(this), String(sel)); },
  webkitMatchesSelector(sel) { return this.matches(sel); },
  closest(sel) {
    const id = N.closest(nid(this), String(sel));
    return id == null ? null : wrap(id);
  },
}, parentNodeMixin, childNodeMixin));

class HTMLElement extends Element {
  // Custom element constructors (`wc` chunk) create or upgrade through `I.ceConstruct`.
  constructor() { if (!I.ceConstruct) undefinedElement(); return I.ceConstruct(new.target); }
}
class SVGElement extends Element {}
class MathMLElement extends Element {}

// Per-object private state of a few rare members (`window.name`,
// `dialog.returnValue`, `history.scrollRestoration`). Form controls keep
// none: their state is the page's (`ScriptHost` form methods).
function ownState(el) {
  let s = el[ST];
  if (!s) Object.defineProperty(el, ST, { value: (s = {}), configurable: true });
  return s;
}
// Element classes by tag, created on first use (wrapping an element with
// the tag, or reading the global); the `dom` chunk installs their members.
const HTML_CLASSES = {};
const htmlInits = {};
// Form-associated classes get their members from the `forms` chunk.
const FORM_CLASSES = ' HTMLInputElement HTMLTextAreaElement HTMLSelectElement HTMLOptionElement HTMLOptGroupElement HTMLButtonElement HTMLFormElement HTMLLabelElement HTMLFieldSetElement HTMLOutputElement HTMLObjectElement ';
function htmlClass(name) {
  let C = HTML_CLASSES[name];
  if (!C) {
    C = { [name]: class extends HTMLElement {} }[name];
    HTML_CLASSES[name] = C;
    Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
    // Media classes need the `media` chunk (which loads `dom` itself).
    if (name === 'HTMLVideoElement' || name === 'HTMLAudioElement' || name === 'HTMLMediaElement') loadChunk('media');
    const init = htmlInits[name];
    if (init) init(C.prototype);
    // (A layer of its own: `'sandbox' in iframe` must see what the chunk
    // adds to this prototype.)
    else if (FORM_CLASSES.includes(' ' + name + ' ')) { if (!('forms' in loaded)) { lazyLayer(C.prototype, 'forms'); lateOwn(C.prototype, 'forms'); } }
    else if (!('dom' in loaded)) { lazyLayer(C.prototype, 'dom'); lateOwn(C.prototype, 'dom'); }
    fixInterface(C, true);
  }
  return C;
}
const HTML_CLASS_ENTRIES = 'HTMLAnchorElement:a HTMLAreaElement:area HTMLImageElement:img HTMLScriptElement:script HTMLLinkElement:link ' +
  'HTMLStyleElement:style HTMLMetaElement:meta HTMLBaseElement:base HTMLTitleElement:title HTMLInputElement:input ' +
  'HTMLTextAreaElement:textarea HTMLSelectElement:select HTMLOptionElement:option HTMLButtonElement:button HTMLFormElement:form ' +
  'HTMLLabelElement:label HTMLFieldSetElement:fieldset HTMLIFrameElement:iframe HTMLCanvasElement:canvas HTMLVideoElement:video ' +
  'HTMLAudioElement:audio HTMLSourceElement:source HTMLTemplateElement:template HTMLDetailsElement:details HTMLDialogElement:dialog ' +
  'HTMLTableCellElement:td,th HTMLTableElement:table HTMLTableRowElement:tr HTMLTableSectionElement:thead,tbody,tfoot ' +
  'HTMLOListElement:ol HTMLLIElement:li HTMLProgressElement:progress HTMLOutputElement:output HTMLObjectElement:object ' +
  'HTMLEmbedElement:embed HTMLSlotElement:slot HTMLQuoteElement:blockquote,q HTMLModElement:ins,del HTMLTimeElement:time ' +
  'HTMLDataElement:data HTMLMeterElement:meter HTMLHtmlElement:html HTMLHeadElement:head HTMLBodyElement:body HTMLDivElement:div ' +
  'HTMLSpanElement:span HTMLParagraphElement:p HTMLHeadingElement:h1,h2,h3,h4,h5,h6 HTMLUListElement:ul HTMLDListElement:dl ' +
  'HTMLPreElement:pre,listing,xmp HTMLBRElement:br HTMLHRElement:hr HTMLTableCaptionElement:caption HTMLTableColElement:col,colgroup ' +
  'HTMLPictureElement:picture HTMLMapElement:map HTMLLegendElement:legend HTMLDataListElement:datalist HTMLOptGroupElement:optgroup ' +
  'HTMLMenuElement:menu HTMLTrackElement:track HTMLParamElement:param HTMLUnknownElement: HTMLMediaElement: HTMLMarqueeElement:marquee ' +
  'HTMLFrameSetElement:frameset HTMLFrameElement:frame HTMLDirectoryElement:dir HTMLFontElement:font';
for (const entry of HTML_CLASS_ENTRIES.split(' ')) {
  const name = entry.slice(0, entry.indexOf(':'));
  // (Script that names a class may read its prototype's own properties: they
  // are installed first.)
  Object.defineProperty(G, name, { get: function pending() {
    const C = htmlClass(name);
    loadChunk(FORM_CLASSES.includes(` ${name} `) ? 'forms' : 'dom');
    defineProps(G, { [name]: C });
    return C;
  }, configurable: true });
}
// Whether window property `name` is such an accessor still.
// (The page may have replaced the function: its own would ask the hook again.)
const ownOf = Object.getOwnPropertyDescriptor;
const isPending = name => {
  const d = ownOf(G, name);
  return !!d && d.get !== undefined && d.get.name === 'pending';
};
// Tag → class name, built on first element wrapper (an empty context keeps
// only the compact entry table).
let tagClasses;
function htmlClassForTag(tag) {
  if (!tagClasses) {
    tagClasses = Object.create(null);
    for (const entry of HTML_CLASS_ENTRIES.split(' ')) {
      const k = entry.indexOf(':');
      const tags = entry.slice(k + 1);
      if (tags) for (const t of tags.split(',')) tagClasses[t] = entry.slice(0, k);
    }
  }
  return tagClasses[tag];
}
// Known tags without an interface of their own.
const PLAIN_TAGS = ' abbr acronym address article aside b basefont bdi bdo big center cite code dd dfn dt em figcaption figure footer header hgroup i kbd main mark nav nobr noembed noframes noscript plaintext rb rp rt rtc ruby s samp search section small strike strong sub summary sup tt u var wbr ';
function elementProto(name, ns) {
  if (ns === 1) { loadChunk('svg'); return I.svgProto(name); }
  if (ns === 2) return MathMLElement.prototype;
  if (ns === 3) return Element.prototype;
  const n = htmlClassForTag(name);
  return n ? htmlClass(n).prototype : name.includes('-') || PLAIN_TAGS.includes(` ${name} `) ? HTMLElement.prototype : htmlClass('HTMLUnknownElement').prototype;
}
const URLI = { href: 0, origin: 1, protocol: 2, username: 3, password: 4, host: 5, hostname: 6, port: 7, pathname: 8, search: 9, hash: 10 };

// ---------------------------------------------------------------------------
// Document.
// ---------------------------------------------------------------------------
class Document extends Node {
  constructor() { loadChunk('dom'); return I.newDocument(); }
}
const docScope = d => nid(d);
// The prototypes of the elements made so far, by tag.
const tagProtos = new Map();
const findIn = (scope, tag) => { const r = N.byTag(scope, tag); return r.length ? wrap(r[0]) : null; };
getters(Document.prototype, Object.assign({
  documentElement() { const c = N.elementChildIds(docScope(this)); return c.length ? wrap(c[0]) : null; },
  head() { return wrap(N.docPart(docScope(this), true)); },
  body: [function () { return wrap(N.docPart(docScope(this), false)); }, function (v) {
    const html = this.documentElement;
    if (!html) throw domErr('HierarchyRequestError');
    const old = this.body;
    if (old) html.replaceChild(v, old); else html.appendChild(v);
  }],
  title: [function () {
    const t = findIn(docScope(this), 'title');
    return t ? t.textContent.replace(/[ \t\n\f\r]+/g, ' ').trim() : '';
  }, function (v) {
    let t = findIn(docScope(this), 'title');
    if (!t) { const head = this.head; if (!head) return; t = this.createElement('title'); head.appendChild(t); }
    t.textContent = v;
  }],
  URL() { return N.docUrl(); },
  documentURI() { return N.docUrl(); },
  cookie: [function () { return N.cookie(); }, function (v) { N.setCookie(String(v)); }],
  readyState() { return N.readyState(); },
  visibilityState() { return N.viewport()[5] ? 'visible' : 'hidden'; },
  hidden() { return !N.viewport()[5]; },
  activeElement() { const f = N.focused(); return f != null ? wrap((I.wcN || (I.wcN = N.wc())).retarget(f, 0)) : this.body; },
  currentScript() { return wrap(N.currentScript()); },
  defaultView() { return this === document && !frameGone() ? G : null; },
}, parentNodeGetters));
defineProps(Document.prototype, Object.assign({
  createElement(name) {
    name = String(name);
    const proto = tagProtos.get(name);
    if (proto !== undefined) return N.element(T, proto, name);
    const w = wrap(N.createElement(name, 0));
    // (The wrapper of a form is a proxy.)
    if (name !== 'form' && name === name.toLowerCase() && tagProtos.size < 200) tagProtos.set(name, elementProto(name, 0));
    return w;
  },
  createElementNS(ns, qname) {
    const k = NS.indexOf(ns);
    qname = String(qname);
    if (k < 0 || qname.includes(':') || (!k && qname !== qname.toLowerCase())) { loadChunk('xml'); return I.createNS(ns, qname); }
    return wrap(N.createElement(qname, k));
  },
  createTextNode(s) { return N.textNode(T, Text.prototype, String(s)); },
  createComment(s) { return wrap(N.createComment(String(s))); },
  createDocumentFragment() { return wrap(N.createFragment()); },
  getElementById(v) { return wrap(N.byIdIn(docScope(this), String(v))); },
  // A loaded document gets a script-created parser (`wc` chunk).
  write(...parts) {
    const s = parts.join(''), r = N.write(s);
    if (r === 4) { epoch++; sweepDirty = true; }
    else if (r > 1 && this === document) { loadChunk('wc'); I.docWrite(s, r === 3); } else if (!r) N.consoleWarn('document.write() after the document finished parsing is ignored.');
  },
  writeln(...parts) { this.write(parts.join('') + '\n'); },
  open() { if (this === document && N.docOpens()) { loadChunk('wc'); I.docOpen(); } return this; },
  close() { if (this === document && N.docOpens()) { loadChunk('wc'); I.docClose(); } },
}, parentNodeMixin));
class HTMLDocument extends Document { constructor() { illegal(); } }
defineProps(Document, { parseHTMLUnsafe(html) { loadChunk('dom'); return I.parseHTML(html); } });

// ---------------------------------------------------------------------------
// Window.
// ---------------------------------------------------------------------------
function Window() { illegal(); }
Object.setPrototypeOf(Window, EventTarget);
Object.setPrototypeOf(Window.prototype, EventTarget.prototype);
Object.setPrototypeOf(G, Window.prototype);
delete G[Symbol.toStringTag]; // (The interface has it.)
// `String(node)` / `Object.prototype.toString` — sites match class names.
for (const [C, tag] of [[EventTarget, 'EventTarget'], [Event, 'Event'], [Node, 'Node'], [CharacterData, 'CharacterData'], [Text, 'Text'], [Comment, 'Comment'], [DocumentType, 'DocumentType'], [DocumentFragment, 'DocumentFragment'], [Element, 'Element'], [HTMLElement, 'HTMLElement'], [SVGElement, 'SVGElement'], [MathMLElement, 'MathMLElement'], [Document, 'Document'], [HTMLDocument, 'HTMLDocument'], [Window, 'Window'], [NodeList, 'NodeList'], [HTMLCollection, 'HTMLCollection']]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: tag, configurable: true });
const document = adopt(0, Object.create(HTMLDocument.prototype), true);
// `document.location` is the document's own ([LegacyUnforgeable]).
getters(document, { location: [function () { return frameGone() ? null : G.location; }, function (v) { if (!frameGone()) G.location = v; }] });
Object.defineProperty(document, 'location', { configurable: false });

// Document named properties (HTML §3.1.6): `document.someFormName`
// resolves to the element when nothing else has the name. A proxy at the
// end of the lookup chain, so own and prototype properties win and only
// misses pay for the lookup.
const namedLookup = k => typeof k === 'string' && k !== '' && k !== 'then' && !/^(?:__|Symbol\()/.test(k);
// An element of `tags` (in that preference) whose `attr` is `k`; scans
// only those tags (few forms/frames/images per page).
function namedIn(tags, attr, k) {
  for (const tag of tags) for (const id of N.byTag(0, tag)) if (N.getAttr(id, attr) === k) return wrap(id);
  return null;
}
function docNamed(k) {
  return namedIn(['form', 'iframe', 'img', 'embed', 'object'], 'name', k) || namedIn(['embed', 'object'], 'id', k);
}
// `window.frames`: the child frames in the document tree (iframes inside
// shadow trees have windows but are not listed).
I.docFrames = () => N.frameList().filter(e => {
  const el = wrap(e.element);
  return el && el.getRootNode() === document;
});
// CSS animation/transition events: the style engine settles animations at
// once, but `animationstart`/`animationend` and `transitionrun`/`start`/
// `end` still come at their delay and duration (pages wait for them to
// remove closing dialogs and toasts). Rows: [node, name, transition,
// delay s, duration s, iterations].
// (The `dom` chunk dispatches them.)
I.trusted = makeTrusted;
I.motion = (rows, later) => { loadChunk('dom'); I.motionEvents(rows, { addTimer, clearTimer, makeTrusted, dispatch }, later); };
I.userSelection = (a, ao, f, fo) => { loadChunk('range'); I.setUserSelection(a, ao, f, fo); };
I.edit = (command, data, caret) => { loadChunk('editing'); return I.editCommand(command, data, caret); };
// Fonts of `@font-face` rules arrived (the `dom` chunk tells `document.fonts`).
I.fontsChanged = () => {};
I.print = () => { loadChunk('win'); I.printNow(); };
// Child frames are the window's indexed properties (`window[0]`; Chrome's
// `frames === window`), synced when scripts start and on `frames`/`length`.
let frameIdx = 0;
// Named by their browsing-context names (`window.name` inside the frame
// may differ from the element's `name`).
const frameWin = f => f ? (loadChunk('wc'), I.frameWindowById(f.element)) : undefined;
const syncFrames = () => {
  if (!frameIdx && !N.frameList().length) return 0;
  const list = I.docFrames(), n = list.length;
  for (let i = frameIdx; i < n; i++) Object.defineProperty(G, i, { get() { return frameWin(I.docFrames()[i]); }, enumerable: true, configurable: true });
  for (let i = n; i < frameIdx; i++) delete G[i];
  return frameIdx = n;
};
// Window named properties (HTML §7.2.2.3): the frame, the element or the
// elements called `k` now, found below `Window.prototype`.
const windowNamed = I.windowNamed = k => {
  // (A frame since the last sync.)
  if (typeof k === 'string' && `${k >>> 0}` === k) { syncFrames(); if (hasOwn(G, k)) return G[k]; }
  const found = typeof k === 'string' && k !== '' ? N.windowNamed(k) : null;
  if (found === null) return undefined;
  if (found[0]) return frameWin({ element: found[1] });
  if (found.length > 2) return liveElements(() => (N.windowNamed(k) || []).slice(1));
  const el = wrap(found[1]);
  // (A frame that is not listed yet.)
  return (el.localName === 'iframe' || el.localName === 'frame') && el.getAttribute('name') === k && el.contentWindow || el;
};
I.syncFrames = syncFrames;
Object.setPrototypeOf(document, N.markLink(new Proxy(HTMLDocument.prototype, {
  get(t, k, r) { if (namedLookup(k) && !(k in t)) { const el = docNamed(k); if (el) return el; } return readFrom(t, k, r); },
  has(t, k) { return hasMember(t, k) || (namedLookup(k) && !!docNamed(k)); },
}), 2));

// console, navigator and performance are built by chunks on first
// use (their implementations are large and an empty context never touches
// them); these Proxies forward to the real objects.
const lazyWin = () => { loadChunk('win'); return I; };
// The receiver matters when the proxy is a prototype (`Object.create(console)`
// then `obj.log = wrapper` must define on `obj`, not on the real console).
const lazyObject = make => {
  // A proxy may only call fixed what is fixed on its target too: the target
  // gets a copy of such properties, and of all once nothing may be added.
  const copy = (t, k) => {
    const d = Reflect.getOwnPropertyDescriptor(make(), k);
    if (d && (!d.configurable || !Reflect.isExtensible(t))) Reflect.defineProperty(t, k, d);
    return d;
  };
  const p = new Proxy({}, {
    get(t, k, r) { const o = make(); return readFrom(o, k, r === p ? o : r); },
    getPrototypeOf() { return protoOf(make()); },
    set(t, k, v, r) { const o = make(); return writeTo(o, k, v, r === p ? o : r); },
    has(t, k) { return k in make(); },
    defineProperty(t, k, d) {
      if (!Reflect.defineProperty(make(), k, d)) return false;
      copy(t, k);
      return true;
    },
    deleteProperty(t, k) { return Reflect.deleteProperty(make(), k) && Reflect.deleteProperty(t, k); },
    getOwnPropertyDescriptor(t, k) { return copy(t, k); },
    ownKeys() { return Reflect.ownKeys(make()); },
    preventExtensions(t) {
      const o = make();
      if (!Reflect.preventExtensions(o)) return false;
      for (const k of Reflect.ownKeys(o)) Reflect.defineProperty(t, k, Reflect.getOwnPropertyDescriptor(o, k));
      return Reflect.setPrototypeOf(t, protoOf(o)) && Reflect.preventExtensions(t);
    },
  });
  return p;
};
const console = lazyObject(() => { loadChunk('console'); return I.console; });
// timers
const timerCbs = new Map();
function addTimer(cb, ms, args, repeat) {
  if (typeof cb !== 'function') { const code = String(cb); cb = N.cspTimer(code) ? () => { N.evalPass(); evaluate(code); } : () => {}; }
  const id = N.timerAdd(+ms || 0, repeat);
  timerCbs.set(id, { cb, args, repeat });
  return id;
}
// A task of the browser's own: no timer clamp, no background throttling.
function addTask(cb) { timerCbs.set(N.taskAdd(), { cb, args: [], repeat: false }); }
function clearTimer(id) {
  id = +id;
  if (timerCbs.delete(id)) N.timerClear(id);
}
I.runTimer = id => {
  const t = timerCbs.get(id);
  if (!t) return;
  if (!t.repeat) timerCbs.delete(id);
  try { t.cb.apply(G, t.args); } catch (e) { if (!N.reportIn(t.cb, e)) throw e; }
};
const rafs = new Map();
let rafSeq = 0;
// Callbacks that callbacks drawing WebGL asked for, with the loop they are
// (`I.glLoop` paces it).
const drawing = new Map();
const undraw = id => {
  const loop = drawing.get(id);
  if (drawing.delete(id) && ![...drawing.values()].includes(loop)) I.glLoop.end(loop);
};
I.runFrame = ts => {
  const list = [...rafs].filter(([id]) => !drawing.has(id) || !(I.glLoop.wait(drawing.get(id)) > 0));
  for (const [id] of list) rafs.delete(id);
  N.rafWanted(false);
  for (const [id, cb] of list) {
    const before = rafSeq, loop = drawing.get(id) || 0, gl = I.glLoop;
    drawing.delete(id);
    if (gl) gl.start();
    try { cb(ts); } catch (e) { report(e); }
    const next = gl ? gl.finish(loop) : 0;
    if (!next) continue;
    let waits = false;
    for (let n = before + 1; n <= rafSeq; n++) if (rafs.has(n)) { drawing.set(n, next); waits = true; }
    if (!waits) gl.end(next);
  }
  // (Those have their own time.)
  if (drawing.size && drawing.size === rafs.size) N.rafWanted(false);
};

// location / history
function navigate(url, replace, anchor) { loadChunk('win'); I.navigateTo(url, replace, anchor); }
const viewportProp = i => () => N.viewport()[i];
// What the parent's realm knows of this frame, if both share a runtime
// (`undefined` otherwise).
I.frameKept = id => N.connected(id);
I.frameShown = id => N.connected(id) && !N.concealed(id) && N.rects(id).length > 0;
const windowAt = i => { loadChunk('win'); return I.windowPlace()[i]; };
const moveWindow = (how, a, b) => { loadChunk('win'); I.moveWindow(how, a, b); };
const frameGone = () => (N.frameIsFrame() && N.fromParent('frameKept') === false) || (N.contextClosed(N.context()) && N.contextLink(N.context(), 1) < 0);
// A frame without a box has no viewport.
// (Asked with every size of the window; a document stays a frame's or not.)
let framed;
const frameHidden = I.frameHidden = () => (framed ??= N.frameIsFrame()) && N.fromParent('frameShown') === false;
// Whether this document has the focus: a frame's has it with its element.
const hasFocus = I.hasFocus = () => (framed === false ? undefined : N.fromParent('frameHasFocus')) ?? !!N.viewport()[6];
I.frameHasFocus = id => N.focused() === id && hasFocus();
// The frame `id` or something in it takes the focus.
I.frameFocused = id => { loadChunk('dom'); I.enterFrame(id); return true; };
getters(G, {
  window() { return G; },
  // (A removed frame and a closed window have neither, and are closed.)
  top() { if (frameGone()) return null; if (!N.frameIsFrame()) return G; loadChunk('wc'); return I.topWindow(); },
  opener: [function () { loadChunk('win'); return I.openerGet(); }, function (v) { loadChunk('win'); I.openerSet(v); }],
  frameElement() { return frameGone() ? null : N.frameElement(); },
  name: [function () { return N.frameName(); }, function (v) { N.setFrameName(String(v)); }],
  closed() { return frameGone() || N.contextClosed(N.context()); },
  document() { return document; },
});
// [Replaceable] attributes: an accessor pair each from the first use on
// (`lateMember`), served by the lazy globals' proxy.
const REPLACED = {
  __proto__: null,
  self() { return G; },
  frames() { syncFrames(); return G; },
  parent() { if (frameGone()) return null; if (!N.frameIsFrame()) return G; loadChunk('wc'); return I.parentWindow(); },
  length() { return frameGone() ? 0 : syncFrames(); },
  origin() { return N.origin(); },
  clientInformation() { return G.navigator; },
  // Whole CSS px, truncated (Chrome's `long`; zoomed viewports are
  // fractional).
  innerWidth() { return framed !== false && frameHidden() ? 0 : Math.trunc(N.viewport()[0]); },
  innerHeight() { return framed !== false && frameHidden() ? 0 : Math.trunc(N.viewport()[1]); },
  // The browser window, in frames too, with the browser's own part above the
  // page.
  outerWidth() { return windowAt(2); },
  outerHeight() { return windowAt(3); },
  devicePixelRatio: viewportProp(4),
  scrollX() { return scrollPos()[0]; },
  scrollY() { return scrollPos()[1]; },
  pageXOffset() { return scrollPos()[0]; },
  pageYOffset() { return scrollPos()[1]; },
  screenX() { return windowAt(0); },
  screenY() { return windowAt(1); },
  screenLeft() { return windowAt(0); },
  screenTop() { return windowAt(1); },
};
getters(G, {
  // (Documents of one origin share a realm, those of a site do not.)
  originAgentCluster() { return G.isSecureContext && N.origin() !== 'null'; },
  crossOriginIsolated() { return I.isolated === true; },
  isSecureContext() { return /^(https:|file:|about:|data:)/.test(N.docUrl()) || /^http:\/\/(localhost|127\.0\.0\.1)[:/]/.test(N.docUrl()); },
  status: [function () { return ''; }, function () {}],
  event: [function () { return winEvent; }, function (v) { winEvent = v; }],
});
const navigator = lazyObject(() => lazyWin().navigator);
const performance = lazyObject(() => { loadChunk('perf'); return I.performance; });
I.navigatorProxy = navigator;

const argsErr = n => new TypeError(`Failed to execute '${n}' on 'Window': 1 argument required, but only 0 present.`);
const microtask = G.queueMicrotask;
const windowFns = {
  setTimeout(cb, ms, ...args) { return addTimer(cb, ms, args, false); },
  setInterval(cb, ms, ...args) { return addTimer(cb, ms, args, true); },
  clearTimeout(id) { clearTimer(id); },
  clearInterval(id) { clearTimer(id); },
  requestAnimationFrame(cb) { if (typeof cb !== 'function') throw new TypeError('callback is not a function'); const id = ++rafSeq; rafs.set(id, cb); N.rafWanted(true); return id; },
  cancelAnimationFrame(id) {
    rafs.delete(+id);
    undraw(+id);
    if (!rafs.size) N.rafWanted(false);
  },
  requestIdleCallback(cb, opts) { const start = N.now(); return addTimer(() => { loadChunk('win'); cb(I.idleDeadline(start)); }, 1, [], false); },
  cancelIdleCallback(id) { clearTimer(id); },
  queueMicrotask(callback) {
    if (typeof callback !== 'function') throw new TypeError("Failed to execute 'queueMicrotask' on 'Window': parameter 1 is not of type 'Function'.");
    microtask(callback);
  },
  alert(msg) { N.dialog(0, msg === undefined ? '' : String(msg), ''); },
  confirm(msg) { return N.dialog(1, msg === undefined ? '' : String(msg), ''); },
  prompt(msg, def) { return N.dialog(2, msg === undefined ? '' : String(msg), def === undefined ? '' : String(def)); },
  print() { I.print(); },
  stop() {},
  focus() { N.contextFocus(N.context()); loadChunk('dom'); I.focusWindow(); },
  blur() {},
  captureEvents() {},
  releaseEvents() {},
  close() { N.contextClose(N.context()); },
  moveTo(x, y) { moveWindow(0, x, y); },
  moveBy(x, y) { moveWindow(1, x, y); },
  resizeTo(x, y) { moveWindow(2, x, y); },
  resizeBy(x, y) { moveWindow(3, x, y); },
  open(url, target, features) { loadChunk('win'); return I.winOpen(url, target, features); },
  getComputedStyle(el, pseudo) { loadChunk('dom'); return I.computedStyle(el, pseudo); },
  scrollTo(...args) { loadChunk('dom'); return I.scrollWindow(args, false, 'scrollTo'); },
  scroll(...args) { loadChunk('dom'); return I.scrollWindow(args, false, 'scroll'); },
  scrollBy(...args) { loadChunk('dom'); return I.scrollWindow(args, true, 'scrollBy'); },
  atob(s) { if (!arguments.length) throw argsErr('atob'); return N.atob(String(s)); },
  btoa(s) { if (!arguments.length) throw argsErr('btoa'); return N.btoa(String(s)); },
  reportError(e) { report(e); },
};
I.requestFrame = windowFns.requestAnimationFrame;
I.later = windowFns.setTimeout;
I.styleOf = windowFns.getComputedStyle;
defineProps(G, windowFns);
// Chrome's `length` of platform functions with optional arguments (a
// top-level loop: nothing of it stays in the heap).
for (const [o, spec] of [
  [G, 'setTimeout:1 setInterval:1 clearTimeout:0 clearInterval:0 alert:0 confirm:0 prompt:0 open:0 getComputedStyle:1 requestIdleCallback:1 scroll:0 scrollTo:0 scrollBy:0 moveTo:2 moveBy:2 resizeTo:2 resizeBy:2'],
  [EventTarget.prototype, 'addEventListener:2 removeEventListener:2'], [Event.prototype, 'initEvent:1'],
  [Node.prototype, 'cloneNode:0 getRootNode:0'], [Element.prototype, 'toggleAttribute:1'],
]) {
  for (const e of spec.split(' ')) {
    const [k, n] = e.split(':');
    Object.defineProperty(o[k], 'length', { value: +n });
  }
}
Object.defineProperty(Event, 'length', { value: 1 });
// [LegacyUnforgeable] in Chrome: `window.window`, `window.document` cannot be
// redefined.
for (const k of ['window', 'document', 'top']) Object.defineProperty(G, k, { configurable: false });
Object.defineProperty(G, 'globalThis', { value: G, writable: true, configurable: true });
// `toString` of functions of scripts compiled without their source
// (`fnsource.rs`) reads the kept script text; a proxy, so the method itself
// still looks native. Functions defined by the platform's own scripts
// (prelude and lazy chunks) report `[native code]` like Chrome's DOM methods.
{
  const FP = Function.prototype;
  const at = k => Object.getOwnPropertyDescriptor(FP, k).get;
  const file = at('fileName'), line = at('lineNumber'), col = at('columnNumber');
  // QuickJS-only members: Chrome's Function.prototype has none.
  delete FP.fileName; delete FP.lineNumber; delete FP.columnNumber;
  // (Functions of the platform's own scripts, `lumen:` files, already
  // print as native code: patched QuickJS.)
  const source = (s, f) => {
    try {
      const path = file.call(f);
      return s.endsWith('[native code] }') && path && !path.startsWith('lumen:')
        ? N.fnSource(path, line.call(f), col.call(f)) ?? s
        : s;
    } catch (_) {
      return s;
    }
  };
  Object.defineProperty(FP, 'toString', {
    value: new Proxy(FP.toString, {
      apply(t, f, args) { return source(Reflect.apply(t, f, args), f); },
    }),
    writable: true, configurable: true,
  });
}
defineProps(G, {
  console, navigator, performance,
  EventTarget, Event,
  CharacterData, Text, Comment, DocumentType, DocumentFragment, SVGElement, MathMLElement,
  HTMLDocument, NodeList, HTMLCollection, Window,
});
// Naming one of these installs the `dom` chunk's members first (scripts copy
// and wrap their prototypes' own property descriptors).
for (const C of [Node, Element, HTMLElement, Document, UIEvent, MouseEvent, PointerEvent, KeyboardEvent, CustomEvent]) {
  const { name } = C;
  Object.defineProperty(G, name, { get: function pending() { if (!name.endsWith('Event')) loadChunk('dom'); else if (eventMembers) installEvents(); defineProps(G, { [name]: C }); return C; }, set(v) { defineProps(G, { [name]: v }); }, configurable: true });
}
// Chrome-UA pages (site interventions) have Chrome's `window.chrome`.
if (RAW_N.__chromeUa) G.chrome = lazyObject(() => lazyWin().chromeObj);
// (HTML*Element globals are defined lazily by htmlClass().)
// ---------------------------------------------------------------------------
// Lazily loaded APIs (lazy.js chunks).
// ---------------------------------------------------------------------------
// Names by chunk. (`natives::lazy_globals` cuts this statement out of the
// script and answers `N.lazyOf(name)` from it: the table is not in the heap.)
const LAZY = 'streams ReadableStream ReadableStreamDefaultReader ReadableStreamBYOBReader WritableStream WritableStreamDefaultWriter TransformStream ReadableStreamDefaultController ReadableByteStreamController ReadableStreamBYOBRequest WritableStreamDefaultController TransformStreamDefaultController ByteLengthQueuingStrategy CountQueuingStrategy TextEncoderStream TextDecoderStream CompressionStream DecompressionStream;'
  + 'drag DataTransfer;'
  + 'css CSS;'
  + 'crypto crypto Crypto CryptoKey SubtleCrypto;'
  + 'perf Performance PerformanceEntry PerformanceMark PerformanceMeasure PerformanceNavigationTiming PerformanceResourceTiming PerformancePaintTiming PerformanceServerTiming PerformanceElementTiming PerformanceTiming PerformanceNavigation;'
  + 'device DocumentPictureInPicture DocumentPictureInPictureEvent documentPictureInPicture SpeechSynthesisEvent SpeechSynthesisErrorEvent SpeechSynthesis SpeechSynthesisUtterance speechSynthesis External external BarProp locationbar menubar personalbar scrollbars statusbar toolbar Clipboard NetworkInformation MediaMetadata MediaSession Lock LockManager UserActivation BatteryManager CredentialsContainer MediaCapabilities WakeLock Scheduling CookieStore CookieChangeEvent cookieStore;'
  + 'geometry DOMPointReadOnly DOMPoint DOMQuad DOMMatrixReadOnly DOMMatrix WebKitCSSMatrix;'
  + 'fonts FontFace FontFaceSet FontFaceSetLoadEvent;'
  + 'walker TreeWalker NodeIterator NodeFilter;'
  + 'xhr XMLHttpRequest XMLHttpRequestEventTarget XMLHttpRequestUpload;'
  + 'sched TaskSignal TaskController Scheduler scheduler;'
  + 'cache Cache CacheStorage caches;'
  + 'audio AudioProcessingEvent OfflineAudioCompletionEvent Worklet AudioWorklet AudioParamMap AudioParam AudioNode AudioScheduledSourceNode AudioDestinationNode AudioListener PeriodicWave AudioBuffer BaseAudioContext AudioContext AudioSinkInfo OfflineAudioContext GainNode OscillatorNode AudioBufferSourceNode ConstantSourceNode AnalyserNode BiquadFilterNode IIRFilterNode DelayNode DynamicsCompressorNode StereoPannerNode PannerNode ConvolverNode WaveShaperNode ChannelSplitterNode ChannelMergerNode MediaElementAudioSourceNode MediaStreamAudioSourceNode MediaStreamAudioDestinationNode ScriptProcessorNode AudioWorkletNode;'
  + 'net fetch Headers Request Response FormData Blob File FileReader AbortController AbortSignal;'
  + 'url URL URLSearchParams TextEncoder TextDecoder;'
  + 'extra MutationObserver MutationRecord DOMParser XMLSerializer IntersectionObserver IntersectionObserverEntry PerformanceObserver PerformanceObserverEntryList ResizeObserver ResizeObserverEntry Gamepad GamepadButton GamepadHapticActuator GamepadPose GamepadEvent;'
  + 'wc customElements ShadowRoot CSSStyleSheet Animation CSSAnimation CSSTransition CustomElementRegistry StyleSheet StyleSheetList CSSRuleList CSSRule CSSStyleRule CSSGroupingRule CSSMediaRule CSSSupportsRule CSSImportRule CSSFontFaceRule CSSKeyframesRule CSSKeyframeRule CSSPageRule CSSNamespaceRule CSSLayerBlockRule CSSLayerStatementRule CSSContainerRule MediaList AnimationEffect KeyframeEffect AnimationTimeline DocumentTimeline ScrollTimeline ViewTimeline;'
  + 'intl Intl;'
  + 'xml XMLDocument XPathEvaluator XPathExpression XPathResult;'
  + 'urlpattern URLPattern;'
  + 'transition FragmentDirective ViewTransition ViewTransitionTypeSet PageSwapEvent PageRevealEvent;'
  + 'misc Touch TouchList TouchEvent DeviceMotionEvent DeviceMotionEventAcceleration DeviceMotionEventRotationRate DeviceOrientationEvent DataTransferItem DataTransferItemList CaretPosition CommandEvent CloseWatcher FeaturePolicy QuotaExceededError TaskPriorityChangeEvent WebGLContextEvent;'
  + 'win ErrorEvent FocusEvent InputEvent HashChangeEvent PopStateEvent PromiseRejectionEvent IdleDeadline DOMStringList webkitRequestAnimationFrame webkitCancelAnimationFrame;'
  + 'dom DOMRectList;'
  + 'named Image Option;'
  + 'namedaudio Audio;'
  + 'net FileList;'
  + 'url webkitURL;'
  + 'extra ResizeObserverSize WebKitMutationObserver;'
  + 'forms HTMLAllCollection HTMLFormControlsCollection HTMLOptionsCollection;'
  + 'media TextTrack TextTrackCue TextTrackCueList TextTrackList TrackEvent VTTCue;'
  + 'wc AnimationPlaybackEvent CSSConditionRule CSSPropertyRule CSSScopeRule CSSNestedDeclarations CSSStartingStyleRule CSSCounterStyleRule CSSFontPaletteValuesRule CSSViewTransitionRule CSSPositionTryRule CSSFunctionRule CSSFunctionDeclarations;'
  + 'svg SVGAnimatedEnumeration SVGAnimatedNumber SVGAnimatedTransformList SVGMetadataElement SVGPreserveAspectRatio SVGTransformList;'
  + 'svgmore SVGAngle SVGAnimatedBoolean SVGAnimatedInteger SVGAnimatedNumberList SVGNumber SVGNumberList SVGPointList SVGStringList SVGUnitTypes SVGComponentTransferFunctionElement SVGFEBlendElement SVGFEColorMatrixElement SVGFEComponentTransferElement SVGFECompositeElement SVGFEConvolveMatrixElement SVGFEDiffuseLightingElement SVGFEDisplacementMapElement SVGFEDistantLightElement SVGFEDropShadowElement SVGFEFloodElement SVGFEFuncAElement SVGFEFuncBElement SVGFEFuncGElement SVGFEFuncRElement SVGFEGaussianBlurElement SVGFEImageElement SVGFEMergeElement SVGFEMergeNodeElement SVGFEMorphologyElement SVGFEOffsetElement SVGFEPointLightElement SVGFESpecularLightingElement SVGFESpotLightElement SVGFETileElement SVGFETurbulenceElement;'
  + 'trusted trustedTypes TrustedHTML TrustedScript TrustedScriptURL TrustedTypePolicy TrustedTypePolicyFactory;'
  + 'canvas CanvasRenderingContext2D OffscreenCanvasRenderingContext2D ImageBitmapRenderingContext CanvasGradient CanvasPattern ImageData TextMetrics Path2D ImageBitmap OffscreenCanvas createImageBitmap;'
  + 'wasm WebAssembly;'
  + 'range Range StaticRange AbstractRange Selection;'
  + 'worker Worker SharedWorker MessageChannel MessagePort BroadcastChannel;'
  + 'style CSSStyleDeclaration;dom Attr NamedNodeMap DOMTokenList DOMStringMap DOMRect DOMRectReadOnly ToggleEvent DOMImplementation CDATASection ProcessingInstruction;'
  + 'eme MediaKeySystemAccess MediaKeys MediaKeySession MediaKeyStatusMap MediaKeyMessageEvent MediaEncryptedEvent;'
  + 'media MediaError MediaSource PictureInPictureEvent PictureInPictureWindow SourceBuffer SourceBufferList TimeRanges VideoPlaybackQuality;'
  + 'forms RadioNodeList ValidityState;'
  + 'perm PermissionStatus Permissions MediaDevices MediaDeviceInfo InputDeviceInfo Notification Geolocation GeolocationPosition GeolocationCoordinates GeolocationPositionError ClipboardItem;'
  + 'win SnapEvent CompositionEvent DragEvent BeforeUnloadEvent FormDataEvent MediaQueryListEvent SecurityPolicyViolationEvent VisualViewport visualViewport Navigator PluginArray MimeTypeArray Plugin MimeType NavigatorUAData Screen Storage MediaQueryList matchMedia localStorage sessionStorage screen structuredClone postMessage getSelection location history Location History WheelEvent PageTransitionEvent ProgressEvent MessageEvent SubmitEvent StorageEvent ClipboardEvent AnimationEvent TransitionEvent ScreenOrientation StorageManager;'
  + 'svg SVGSVGElement SVGGraphicsElement SVGGeometryElement SVGTextContentElement SVGAnimatedString SVGAnimatedLength SVGAnimatedRect SVGLength SVGRect SVGPoint SVGMatrix SVGTransform SVGPathElement SVGRectElement SVGCircleElement SVGEllipseElement SVGLineElement SVGPolylineElement SVGPolygonElement SVGGElement SVGUseElement SVGTextElement SVGTSpanElement SVGTextPathElement SVGImageElement SVGAElement SVGDefsElement SVGSymbolElement SVGMarkerElement SVGGradientElement SVGLinearGradientElement SVGRadialGradientElement SVGStopElement SVGPatternElement SVGClipPathElement SVGMaskElement SVGFilterElement SVGForeignObjectElement SVGTitleElement SVGDescElement SVGStyleElement SVGScriptElement SVGViewElement SVGSwitchElement SVGAnimateElement SVGAnimateTransformElement SVGAnimateMotionElement SVGSetElement SVGAnimationElement SVGMPathElement SVGTextPositioningElement;'
  + 'internals ElementInternals CustomStateSet;'
  + 'navigation navigation Navigation NavigateEvent NavigationActivation NavigationCurrentEntryChangeEvent NavigationDestination NavigationHistoryEntry NavigationPrecommitController NavigationTransition;'
  + 'vitals PerformanceEventTiming LargestContentfulPaint LayoutShift LayoutShiftAttribution PerformanceLongTaskTiming TaskAttributionTiming VisibilityStateEntry;'
  + 'highlight Highlight HighlightRegistry;'
  + 'typed CSSStyleValue CSSNumericValue CSSUnitValue CSSNumericArray CSSMathValue CSSMathSum CSSMathProduct CSSMathNegate CSSMathInvert CSSMathMin CSSMathMax CSSMathClamp CSSKeywordValue CSSVariableReferenceValue CSSUnparsedValue CSSImageValue CSSTransformComponent CSSTranslate CSSScale CSSRotate CSSSkew CSSSkewX CSSSkewY CSSPerspective CSSMatrixComponent CSSTransformValue StylePropertyMapReadOnly StylePropertyMap;'
  + 'observable Observable Subscriber;'
  + 'reporting ReportingObserver ReportBody CSPViolationReportBody;'
  + 'win EventCounts InputDeviceCapabilities TextEvent;'
  + 'svgparts SVGLengthList SVGAnimatedLengthList SVGAnimatedAngle SVGAnimatedPreserveAspectRatio;'
  + 'idb indexedDB IDBFactory IDBRequest IDBOpenDBRequest IDBDatabase IDBTransaction IDBObjectStore IDBIndex IDBCursor IDBCursorWithValue IDBKeyRange IDBRecord IDBVersionChangeEvent;'
  + 'ws WebSocket EventSource CloseEvent;'
  + 'rtc RTCPeerConnection webkitRTCPeerConnection RTCSessionDescription RTCIceCandidate RTCDataChannel RTCDataChannelEvent RTCPeerConnectionIceEvent RTCPeerConnectionIceErrorEvent RTCCertificate RTCStatsReport RTCSctpTransport RTCDtlsTransport RTCIceTransport RTCError RTCErrorEvent RTCRtpSender RTCRtpReceiver RTCRtpTransceiver RTCTrackEvent MediaStreamEvent;'
  + 'mstream MediaStream webkitMediaStream MediaStreamTrack MediaStreamTrackAudioStats MediaStreamTrackVideoStats MediaStreamTrackEvent OverconstrainedError CanvasCaptureMediaStreamTrack CaptureController;'
  + 'codecs VideoFrame VideoColorSpace AudioData EncodedVideoChunk EncodedAudioChunk VideoDecoder VideoEncoder AudioDecoder AudioEncoder ImageDecoder ImageTrack ImageTrackList;'
  + 'tracks MediaStreamTrackProcessor MediaStreamTrackGenerator;'
  + 'recorder MediaRecorder BlobEvent;' +
  'webgl WebGLRenderingContext WebGL2RenderingContext WebGLObject WebGLBuffer WebGLTexture WebGLShader WebGLProgram WebGLFramebuffer WebGLRenderbuffer WebGLUniformLocation WebGLActiveInfo WebGLShaderPrecisionFormat WebGLVertexArrayObject WebGLSampler WebGLQuery WebGLSync WebGLTransformFeedback;'
  + 'sw ServiceWorker ServiceWorkerContainer ServiceWorkerRegistration;'
  + 'swmore NavigationPreloadManager;';
// Element wrappers reach the `dom` chunk's members (style, classList,
// geometry, reflected attributes, form controls …) through a proxy spliced
// into the prototype chain below Element.prototype: the first lookup of a
// string property missing from Node.prototype's chain loads the chunk and
// removes the proxy again. Form-associated classes get such a layer for
// the `forms` chunk when they are created.
const layers = [];
// `only`: the names (between spaces) that load it, none of which is below.
function lazyLayer(upper, chunk, only) {
  const lower = protoOf(upper);
  const missing = k => typeof k === 'string' && !(chunk in loaded) && (only ? only.includes(` ${k} `) : !(k in lower));
  const layer = N.markLink(new Proxy(lower, {
    get(t, k, r) { if (missing(k)) { loadChunk(chunk); return r[k]; } return readFrom(t, k, r); },
    set(t, k, v, r) { if (missing(k)) { loadChunk(chunk); r[k] = v; return true; } return writeTo(t, k, v, r); },
    has(t, k) { if (missing(k)) { loadChunk(chunk); return k in upper; } return hasMember(t, k); },
  }), 2);
  layers.push([upper, lower, chunk, layer]);
  setProto(upper, layer);
}
// (No `Set`: the page may have replaced its methods.)
const loaded = { __proto__: null };
// Reflection on an object itself (`Object.getOwnPropertyDescriptor(
// HTMLScriptElement.prototype, 'src')`) passes the layers by: the engine
// tells before script inspects an object marked here.
// (A list without arrays: the page may have replaced their methods.)
let lateOwns = null, loading = 0;
function lateOwn(object, chunk, types) { lateOwns = { object, chunk, types, next: lateOwns }; N.markLateOwn(object, true); }
// `on<type>` attributes work through `handlerProxy`; script that inspects
// the interface they belong to finds them there (`types`: a function).
const lateHandlers = I.lateHandlers = (C, types) => lateOwn(C.prototype, null, types);
function defineHandlers(o, types, k) {
  const define = type => { if (!hasOwn(o, 'on' + type)) { loadChunk('win'); Object.defineProperty(o, 'on' + type, I.onDesc(type)); if (o !== G) N.fixInterface(o, false, false); } };
  loading++;
  try {
    if (k === undefined) { for (const type of HANDLER_EVENTS.split(' ')) if (type && types(type)) define(type); }
    else if (k.startsWith('on') && HANDLER_EVENTS.includes(` ${k.slice(2)} `) && types(k.slice(2))) define(k.slice(2));
  } finally { loading--; }
}
N.lateOwnHook((o, k) => {
  // (A page's replacement of a builtin that a chunk uses.)
  if (loading) return true;
  if (o === G) {
    const chunk = typeof k === 'string' && N.lazyOf(k);
    if (chunk) loadChunk(chunk);
    else if (typeof k === 'string') { if (isPending(k)) G[k]; else lateMember(k); }
    else if (k === undefined) {
      // The whole list: what still waits for its first use is on it.
      N.markLateOwn(G, false);
      loadChunk('util');
      I.defineAll();
    }
    return true;
  }
  let found = false;
  for (let e = lateOwns; e; e = e.next) if (e.object === o) { found = true; if (e.chunk) loadChunk(e.chunk); else defineHandlers(o, e.types, k || undefined); }
  return found;
});
function loadChunk(name) {
  if (name in loaded) return;
  loaded[name] = true;
  loading++;
  try { defineChunk(name); } finally { loading--; }
  // (A chunk may add members to interfaces of the prelude.)
  if (!loading) {
    if (!I.fixShape) { loaded.util = true; defineChunk('util'); }
    for (const C of fresh) { I.fixShape(C.name, C); fixInterface(C, true); }
    fresh = INTERFACES.slice();
  }
}
// The engine's own classes by name, whatever the page has put in their place
// or removed (Shopify's workers have no `URL`): what loads on first use comes
// through the proxy.
const ours = I.ours = Object.create(new Proxy({ __proto__: null }, {
  get(t, k) {
    if (typeof k !== 'string') return undefined;
    if (k.startsWith('HTML') && HTML_CLASS_ENTRIES.includes(k + ':')) {
      loadChunk(FORM_CLASSES.includes(` ${k} `) ? 'forms' : 'dom');
      return ours[k] = htmlClass(k);
    }
    const chunk = N.lazyOf(k);
    if (chunk) loadChunk(chunk);
    return hasOwn(ours, k) ? ours[k] : undefined;
  },
}));
const isClass = (k, v) => typeof v === 'function' && /^[A-Z]/.test(k);
function defineChunk(name) {
  const exports = N.chunk(name, I, N);
  // Chunks must never replace a global that already exists: the page may
  // have overridden a lazy API (keeping its own reference), or an earlier
  // chunk may have defined the same name. Platform code keeps its own
  // references, and the lazy getters return whatever the page holds.
  for (const k of Object.keys(exports)) {
    const v = exports[k], proto = isClass(k, v) ? v.prototype : null;
    if (proto) ours[k] = v;
    // An interface's instances are `[object Name]`.
    if (proto) touched(v);
    else if (name !== 'util' && typeof v === 'function') { loadChunk('util'); I.fixShape(k, v); }
    if (proto && !Object.prototype.hasOwnProperty.call(proto, Symbol.toStringTag)) Object.defineProperty(proto, Symbol.toStringTag, { value: v.name, configurable: true });
    if (!Object.prototype.hasOwnProperty.call(G, k)) defineProps(G, { [k]: v });
  }
  const all = lateOwns;
  lateOwns = null;
  for (let e = all; e; e = e.next) if (e.chunk === name) N.markLateOwn(e.object, false);
  for (let e = all; e; e = e.next) if (e.chunk !== name) lateOwn(e.object, e.chunk, e.types);
  for (const [upper, lower, chunk, layer] of layers) if (chunk === name && protoOf(upper) === layer) setProto(upper, lower);
}
// Attributes of the window that are defined at the first look at them: the
// `REPLACED` ones and the event handlers.
const ofWindow = type => WINDOW_REFLECTED.includes(` ${type} `) || !NOT_OF_ELEMENTS.includes(` ${type} `) || WINDOW_EVENTS.includes(` ${type} `);
const windowHandler = k => { const type = handlerType(k, Window.prototype); return type !== null && ofWindow(type) && !(k in goneMembers) ? type : null; };
// (Those the page may have deleted since.)
const goneMembers = { __proto__: null };
I.window = { REPLACED, HANDLER_EVENTS, isPending, windowHandler, goneMembers };
const lateMember = k => { loadChunk('util'); return I.lateMember(k); };
// The lazy globals resolve through one proxy spliced in below
// `Window.prototype` (a getter per name cost ≈280 bytes of heap each): a
// lookup that misses the window and its prototype and names a global of an
// unloaded chunk loads that chunk, which defines the name on the window
// itself. Assignments before that create the page's own property, which the
// chunk then keeps (Chrome's replaceable globals).
{
  const lower = EventTarget.prototype;
  // What script finds above `Window.prototype`: the elements and frames that
  // have names, nothing else (its traps are in the `above` chunk).
  const properties = new Proxy(Object.create(lower, { [Symbol.toStringTag]: { value: 'WindowProperties', configurable: true } }),
    new Proxy({ __proto__: null }, { get(t, k) { loadChunk('above'); return I.windowProperties[k]; } }));
  const lazyOf = N.lazyOf;
  // (null: neither the name of a lazy global nor maybe of an element.)
  // (A digit starts the number of a frame.)
  const lazy = k => typeof k !== 'string' ? null : k[0] >= '0' && k[0] <= '9' ? undefined : lazyOf(k);
  Object.setPrototypeOf(Window.prototype, N.markLink(new Proxy(properties, {
    // Also after the chunk loaded: other window-like objects (another
    // realm's stand-ins for this window, `e.source` of a frame's message)
    // inherit from `Window.prototype` and read the window's globals here.
    get(t, k, r) {
      const chunk = lazy(k);
      if (chunk) {
        loadChunk(chunk);
        // If the page deleted the global since (Discord removes
        // `sessionStorage`), it is gone like in Chrome.
        const d = Object.getOwnPropertyDescriptor(G, k);
        if (d) return d.get ? d.get.call(G) : d.value;
      } else if (typeof k === 'string') {
        if (REPLACED[k]) { if (r !== G) return REPLACED[k](); lateMember(k); return G[k]; }
        const type = r === G ? windowHandler(k) : null;
        if (type !== null) return getHandler(G, type);
      }
      return (chunk === null || hasMember(lower, k) ? undefined : windowNamed(k)) ?? readFrom(lower, k, r);
    },
    // Not replaceable: `location = url` navigates, also as the first use.
    set(t, k, v, r) {
      if (k === 'location') loadChunk('win');
      else if (r === G && typeof k === 'string') {
        if (REPLACED[k]) { lateMember(k); G[k] = v; return true; }
        const type = windowHandler(k);
        if (type !== null) { setHandler(G, type, v); return true; }
      }
      return writeTo(k === 'location' ? G : lower, k, v, r);
    },
    // `assign`: strict code assigns to the name; V8 then does not count the
    // elements (the engine's `js_is_assignable_global`).
    has(t, k, assign) {
      const chunk = lazy(k);
      return (chunk && (!(chunk in loaded) || hasOwn(G, k))) || (typeof k === 'string' && (!!REPLACED[k] || windowHandler(k) !== null)) || hasMember(lower, k)
        || (chunk !== null && assign !== true && windowNamed(k) !== undefined);
    },
  })));
  // The prototypes of a global object's chain stay as they are.
  for (const o of [G, Window.prototype, EventTarget.prototype]) N.markLink(o);
}
// Locale-sensitive built-ins go through the `intl` chunk's `Intl` (from the
// first call: a page formatting a date before touching the DOM got
// QuickJS's locale-less `03:04:05 PM` instead of Chrome's `3:04:05 PM`).
{
  const II = () => { if (!I.IntlInternals) I.loadChunk('intl'); return I.IntlInternals; };
  // Calls without locales/options share one default formatter per kind
  // (a page sorting with `localeCompare` makes millions of calls; building
  // a Collator each time kept CNN's gas-price charts busy for over 15 s).
  const cached = (kind, d) => {
    let f;
    return (l, o) => l === undefined && o === undefined ? f || (f = new (II()[kind])(l, o, d)) : new (II()[kind])(l, o, d);
  };
  const num = cached('NumberFormat'), dtAll = cached('DateTimeFormat', 'all'), dtDate = cached('DateTimeFormat', 'date'), dtTime = cached('DateTimeFormat', 'time');
  let ascii, cmp;
  defineProps(Number.prototype, { toLocaleString(l = undefined, o = undefined) { return num(l, o).format(Number.prototype.valueOf.call(this)); } }, false);
  defineProps(Date.prototype, {
    toLocaleString(l = undefined, o = undefined) { return Number.isNaN(+this) ? 'Invalid Date' : dtAll(l, o).format(this); },
    toLocaleDateString(l = undefined, o = undefined) { return Number.isNaN(+this) ? 'Invalid Date' : dtDate(l, o).format(this); },
    toLocaleTimeString(l = undefined, o = undefined) { return Number.isNaN(+this) ? 'Invalid Date' : dtTime(l, o).format(this); },
  }, false);
  defineProps(String.prototype, {
    localeCompare(that, l = undefined, o = undefined) {
      if (l === undefined && o === undefined) {
        // Printable-ASCII strings: compared in C (`intl.rs`, `asciiCompare`).
        const r = (ascii || (ascii = II().asciiCompare))(this, that);
        return r !== undefined ? r : (cmp || (cmp = new (II().Collator)().compare))(String(this), String(that));
      }
      return new (II().Collator)(l, o).compare(String(this), String(that));
    },
    toLocaleUpperCase(l = undefined) { return II().caseMap(l, true, String(this)); },
    toLocaleLowerCase(l = undefined) { return II().caseMap(l, false, String(this)); },
  }, false);
}
lazyLayer(HTMLElement.prototype, 'style', ' style ');
lazyLayer(Element.prototype, 'dom');
lazyLayer(Document.prototype, 'dom');
lazyLayer(Node.prototype, 'dom');
lazyLayer(SVGElement.prototype, 'svg');
for (const C of [Node, Element, HTMLElement, SVGElement, Document, DocumentFragment, CharacterData, Text]) lateOwn(C.prototype, 'dom');
lateOwn(SVGElement.prototype, 'svg');
{
  const ofElements = type => !NOT_OF_ELEMENTS.includes(` ${type} `);
  for (const C of [HTMLElement, SVGElement, MathMLElement]) lateHandlers(C, ofElements);
  lateHandlers(Element, type => FULLSCREEN_EVENTS.includes(` ${type} `));
  lateHandlers(Document, type => ofElements(type) || type.startsWith('pointerlock') || FULLSCREEN_EVENTS.includes(` ${type} `) || type === 'readystatechange' || type === 'visibilitychange');
}
N.markLateOwn(G, true);
const INTERFACES = [Event, UIEvent, MouseEvent, PointerEvent, KeyboardEvent, CustomEvent, EventTarget, Node, CharacterData, Text, Comment, DocumentType, DocumentFragment, Element, HTMLElement, SVGElement, MathMLElement, Document, HTMLDocument, NodeList, HTMLCollection, Window];
fresh = INTERFACES.slice();
ours.DOMException = DOMException;
for (const C of INTERFACES) { fixInterface(C, true); ours[C.name] = C; }
// An element of the engine's own (pages replace `document.createElement`).
I.make = name => wrap(N.createElement(name, 0));
Object.assign(I, {
  fixInterface, touched, arrayMethods,
  assign: Object.assign, addTimer, clearTimer, evaluate,
  wrap, idOf, ID, EV, KEY, ST, LS, dispatch, evs, report, domErr, staticList, document, navigate, defineProps, getters,
  listen, unlisten, isA,
  Event, EventTarget, Node, mark() { epoch++; }, getHandler, setHandler, evClass,
  memo, illegal, nstr, toIndex, setAttr, setStyle, removeAttr, nid, insertNode, removeNode, replaceChildrenWith, liveElements, pin,
  scrollPos, scrollToPoint, PointerEvent, ownState, HTMLElement, SVGElement, Element,
  DocumentFragment, Document, HTML_CLASSES, htmlClassOf: htmlClass, FORM_CLASSES, htmlInits, URLI, NS, childListRecord, observed: () => observers.length > 0, adopt,
  adoptForeign, foreign, leaveTree, DOCID, OWNER, CACHE, nodes: T,
  HTMLDocument, liveNodes, UIEvent, MouseEvent, KeyboardEvent, CustomEvent, docScope, DocumentType, CharacterData, Text, setData, NodeList, HTMLCollection, liveList, epoch: () => epoch,
  // Saved before page scripts run: `pattern_matches` must not use page code.
  RE: RegExp, reExec: RegExp.prototype.exec,
  dirty(id) { sweepDirty = true; if (id !== undefined) held.push(id); },
  handlerProxy, elementProto, NODE_TRAPS, Comment,
  loadChunk, lazyLayer, lateOwn, addTimer, addTask, interested,
  onAttr: type => { const k = 'on' + type; return Object.getOwnPropertyDescriptor({ get [k]() { return getHandler(this, type); }, set [k](f) { setHandler(this, type, f); } }, k); },
  listNames: list => (loadChunk('dom'), I.namesOf(list[LIVE]())),
  watch(p) { p.then(null, report); },
});
// Media element state lives in the `media` chunk: these stubs load it on the
// first attribute write, insertion notification, controls action or player
// event, then the chunk replaces them.
I.mediaAttr = (id, name) => {
  if (name !== 'src' && name !== 'type') return null;
  const n = N.name(id);
  if (n !== 'video' && n !== 'audio' && n !== 'source' && n !== 'track') return null;
  loadChunk('media');
  return (I.mediaReady && I.mediaAttr(id, name)) || null;
};
I.mediaCloned = id => { const n = N.name(id); if ((n === 'video' || n === 'audio') && N.getAttr(id, 'src') !== null) I.mediaAttr(id, 'src')(); };
I.mediaInserted = id => { loadChunk('media'); if (I.mediaReady) I.mediaInserted(id); };
I.mediaControl = (id, kind, value) => { loadChunk('media'); if (I.mediaReady) I.mediaControl(id, kind, value); };
I.mediaEvents = (id, events) => { loadChunk('media'); if (I.mediaReady) I.mediaEvents(id, events); };
I.cspViolation = (id, init) => { loadChunk('win'); I.violationEvent(id >= 0 && N.connected(id) ? wrap(id) : document, init); };
// `message` events from another realm (`ScriptContext::deliver_message`).
I.deliverMessage = (json, origin, from) => { loadChunk('win'); I.winDeliverMessage(json, origin, from); };
// (A value: calling a native would build the others.)
if (N.xmlDocument) { loadChunk('xml'); I.mainXml(); }
I;
}
