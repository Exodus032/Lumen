//# chunk inspect
// What the developer tools ask of script (loaded once they look at the
// document). Values stay here, the tools get a number and a text for each;
// reading them runs no code of the page: accessors are named, not called.
'use strict';
{
const { I, N } = this;
const G = globalThis;
const { ID } = I;
I.loadChunk('console');
const MOST_KEPT = 4000, MOST_MEMBERS = 500, MOST_PER_SECOND = 200, MOST_TEXT = 20000;
const gopd = Object.getOwnPropertyDescriptor, gpo = Object.getPrototypeOf;
const kept = new Map();
let next = 0;
const send = message => N.toolsSend(JSON.stringify(message));
const cut = text => text.length > MOST_TEXT ? text.slice(0, MOST_TEXT) + '…' : text;
const isObject = v => v !== null && (typeof v === 'object' || typeof v === 'function');
const nodeOf = v => {
  if (N.isProxy(v)) return null;
  const d = gopd(v, ID);
  return d && typeof d.value === 'number' && N.wrap(d.value) ? d.value : null;
};
const remote = v => {
  const text = cut(I.inspect(v, 1, false));
  if (!isObject(v)) return { type: v === null ? 'null' : typeof v, text };
  kept.set(++next, v);
  kept.delete(next - MOST_KEPT);
  const node = nodeOf(v), type = node !== null ? 'node' : typeof v;
  const out = { type, text, objectId: next };
  if (node !== null) out.nodeId = node + 1;
  return out;
};
const nameOf = k => typeof k === 'symbol' ? `[${Symbol.prototype.toString.call(k)}]` : k;
function members(v) {
  const out = [];
  if (N.isProxy(v)) return out;
  let n = 0;
  if (v instanceof Map) for (const [k, x] of Map.prototype.entries.call(v)) { if (++n > MOST_MEMBERS) break; out.push({ name: `${cut(I.inspect(k, 0, false))} =>`, value: remote(x) }); }
  if (v instanceof Set) for (const x of Set.prototype.values.call(v)) { if (++n > MOST_MEMBERS) break; out.push({ name: String(n - 1), value: remote(x) }); }
  const keys = Reflect.ownKeys(v);
  for (const k of keys.slice(0, MOST_MEMBERS)) {
    const d = gopd(v, k);
    if (!d) continue;
    const value = 'value' in d ? remote(d.value)
      : { type: 'accessor', text: d.get ? d.set ? 'getter and setter' : 'getter' : 'setter' };
    out.push({ name: nameOf(k), value, quiet: !d.enumerable });
  }
  if (keys.length > MOST_MEMBERS) out.push({ name: '…', value: { type: 'accessor', text: `${keys.length - MOST_MEMBERS} more` }, quiet: true });
  const proto = gpo(v);
  if (proto !== null) out.push({ name: '[[Prototype]]', value: remote(proto), quiet: true });
  return out;
}
// The first frame of the page's own that led here: `address:line`.
function place() {
  for (const line of String(N.errorInfo(new Error())[4] || '').split('\n')) {
    const m = /(?:\(|\bat )((?!lumen:)[^\s()]+:\d+):\d+\)?$/.exec(line);
    if (m) return m[1];
  }
  return '';
}
const helpers = {
  $_: undefined,
  $0: null,
  $: selector => I.document.querySelector(selector),
  $$: selector => [...I.document.querySelectorAll(selector)],
};
let lent = [];
// `source` as it is to run: an object literal is no block.
I.toolsBefore = (node, source) => {
  helpers.$0 = node ? I.wrap(node - 1) : null;
  for (const k in helpers) if (!(k in G)) { Object.defineProperty(G, k, { value: helpers[k], writable: true, configurable: true }); lent.push(k); }
  if (/^\s*\{[^]*\}\s*$/.test(source)) {
    try { N.evalPass(); new I.NativeFunction(`return (${source}\n)`); return `(${source}\n)`; } catch (_) {}
  }
  return source;
};
const answer = (id, value, threw) => {
  if (!threw) helpers.$_ = value;
  send({ id, result: threw ? { thrown: remote(value), text: 'Uncaught ' + cut(I.inspect(value, 1, true)) } : { value: remote(value) } });
};
I.toolsAfter = (id, value, threw, later) => {
  for (const k of lent) delete G[k];
  lent = [];
  if (threw || !later) answer(id, value, threw);
  else Promise.prototype.then.call(value, r => answer(id, r.value, false), e => answer(id, e, true));
};
I.toolsAsk = (id, method, what) => {
  let result = {};
  if (method === 'Runtime.getProperties') {
    if (!kept.has(what)) { send({ id, error: { code: -32000, message: 'The value is gone' } }); return; }
    result = { members: members(kept.get(what)) };
  } else if (method === 'Runtime.release') {
    kept.clear();
  } else if (method === 'CSS.getComputedStyleForNode') {
    const style = I.styleOf(I.wrap(what - 1)), list = [];
    for (let i = 0; i < style.length; i++) list.push([style[i], style.getPropertyValue(style[i])]);
    result = { computedStyle: list };
  } else {
    send({ id, error: { code: -32601, message: `'${method}' wasn't found` } });
    return;
  }
  send({ id, result });
};
let second = 0, said = 0;
I.toolsStart = () => {
  I.toolsPlace = kind => `${kind} ${place()}`;
  // (After the message itself: the values in it, and where it was written.)
  I.toolsSaw = (text, args) => {
    const now = Math.floor(N.now() / 1000);
    if (now !== second) { second = now; said = 0; }
    if (++said > MOST_PER_SECOND) return;
    // (With a format the text is not simply its parts.)
    const plain = !(typeof args[0] === 'string' && args[0].includes('%'));
    const some = args.some(isObject) ? (plain ? args : args.filter(isObject)).slice(0, 20) : [];
    send({ method: 'Runtime.consoleAPICalled', params: { text: cut(text), plain, values: some.map(v => typeof v === 'string' && plain ? { text: cut(v) } : remote(v)), place: place() } });
  };
  I.toolsCleared = () => send({ method: 'Runtime.consoleCleared', params: {} });
};
I.toolsStop = () => { I.toolsPlace = I.toolsSaw = I.toolsCleared = null; kept.clear(); helpers.$_ = undefined; helpers.$0 = null; };
}
//# chunk toolspage
// The page of the developer tools itself.
'use strict';
{
const { I, N } = this;
const tools = { send(message) { N.toolsDo(JSON.stringify(message)); }, got: null };
Object.defineProperty(globalThis, 'lumenTools', { value: tools });
I.toolsTell = list => {
  for (const message of list) {
    try { if (tools.got) tools.got(JSON.parse(message)); } catch (e) { I.report(e); }
  }
};
}
