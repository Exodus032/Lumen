// Semantics that the interpreter's fast paths (third_party/rquickjs-sys/README-patch.md,
// "Interpreter speed") must keep. engine_semantics.txt holds V8's output:
//   (cat engine_semantics.js; echo 'console.log(report())') | node -
// Each case: [name, function returning a string]
const cases = {
literals_share_shapes_safely() {
  const make = (a, b) => ({ x: a, y: b, z: null });
  const o = make(1, 2), p = make(3, 4), q = make(5, 6);
  delete o.y; o.w = 9;
  Object.freeze(p);
  let frozen = ''; try { (() => { 'use strict'; p.x = 0; })(); } catch (e) { frozen = e.name; }
  try { (() => { 'use strict'; p.n = 0; })(); } catch (e) { frozen += e.name; }
  Object.defineProperty(q, 'y', { get() { return 'got'; }, configurable: true });
  const r = make(7, 8);
  return JSON.stringify([o, p, q, r, Object.keys(o), frozen, Object.isFrozen(r), Object.getOwnPropertyDescriptor(r, 'y')]);
},
literal_keys_and_accessors() {
  const o = { a: 1, get a() { return 'g'; }, 2: 'two', 1: 'one', a: 3, __proto__: { inherited: 1 }, ['__proto__']: 5 };
  const s = { set v(x) { this.got = x; } }; s.v = 4;
  return JSON.stringify([Object.keys(o), o.a, o.inherited, Object.getOwnPropertyDescriptor(o, '__proto__').value, s.got, typeof s.v]);
},
literal_ignores_prototype_setters() {
  Object.defineProperty(Object.prototype, 'trap', { set() { throw 1; }, get() { return 'proto'; }, configurable: true });
  try {
    const o = { trap: 2 }; let put = 'no';
    try { const e = {}; e.trap = 1; } catch (x) { put = 'setter ' + x; }
    return [o.trap, Object.hasOwn(o, 'trap'), put, {}.trap].join();
  } finally { delete Object.prototype.trap; }
},
same_key_different_flags() {
  const mk = f => { const o = {}; Object.defineProperty(o, 'k', { value: 1, writable: f, enumerable: !f, configurable: true }); return o; };
  const out = [];
  for (let i = 0; i < 4; i++) { const d = Object.getOwnPropertyDescriptor(mk(i % 2 === 0), 'k'); out.push(d.writable, d.enumerable); }
  const plain = {}; plain.k = 1; out.push(JSON.stringify(Object.getOwnPropertyDescriptor(plain, 'k')));
  return out.join();
},
prototype_mutation_after_caching() {
  class A { m() { return 'A'; } } class B { m() { return 'B'; } }
  const mk = () => { const o = new A(); o.p = 1; o.q = 2; return o; };
  const a = mk(), b = mk(); const call = o => o.m();
  const out = [call(a), call(b)];
  Object.setPrototypeOf(b, B.prototype); out.push(call(a), call(b));
  A.prototype.m = () => 'A2'; out.push(call(a), call(mk()));
  delete A.prototype.m; let r; try { call(a); } catch (e) { r = e.name; } out.push(r);
  Object.prototype.m = () => 'O'; out.push(call(a)); delete Object.prototype.m;
  Object.defineProperty(a, 'm', { get() { return () => 'own' + this.p; } }); out.push(call(a));
  return out.join();
},
class_fields_on_exotic_receivers() {
  const log = [];
  const px = new Proxy({}, { defineProperty(t, k, d) { log.push(k + ':' + d.value + d.writable + d.enumerable + d.configurable); return Reflect.defineProperty(t, k, d); }, set() { log.push('set'); return true; } });
  class Base { constructor(o) { return o; } }
  class F extends Base { a = 1; b; ['c' + 1] = 3; }
  const same = new F(px) === px;
  const errs = [];
  for (const o of [Object.freeze({}), Object.preventExtensions({ a: 0 }), Object.defineProperty({}, 'a', { value: 0 })]) {
    try { new F(o); errs.push('none'); } catch (e) { errs.push(e.name); }
  }
  const arr = new F([]); const ta = new F(new Uint8Array(1));
  class I extends Base { 0 = 'zero'; 3 = 'added'; }
  const ia = new I([5, 6, 7]);
  return [same, log, errs, arr.a, 'b' in arr, arr.c1, arr.length, ta.a, JSON.stringify(ia), ia.length].join();
},
array_method_lookup() {
  const a = [1, 2, 3], out = [];
  out.push(a.missing, typeof a.push);
  a.push = () => 'own'; out.push(a.push(4), a.length); delete a.push; out.push(a.push(4));
  Object.defineProperty(Array.prototype, 'extra', { get() { return this.length; }, configurable: true }); out.push(a.extra); delete Array.prototype.extra;
  const seen = []; const b = [1]; Object.setPrototypeOf(b, new Proxy(Array.prototype, { get(t, k, r) { seen.push(String(k)); return Reflect.get(t, k, r === b ? t : r); } }));
  b.map; b[0]; b[5]; b.length; out.push(seen.join('/'));
  Array.prototype[7] = 'hole'; out.push([1, 2][7], [][7]); delete Array.prototype[7];
  Object.setPrototypeOf(a, null); out.push(a.push, a[0], a.length);
  const f = Object.freeze([1]); let e; try { f.push(2); } catch (x) { e = x.name; } out.push(e, f.length);
  const big = []; big[4294967294] = 'last'; big[4294967295] = 'no'; out.push(big.length, big[4294967294], big['4294967295'], big['01'] === undefined);
  return out.join();
},
strict_equality() {
  const rope = 'ab' + String.fromCharCode(99), n = 1.5, sym = Symbol('s');
  const pairs = [[rope, 'abc'], ['abc', 'abd'], ['abc', 'abcd'], [NaN, NaN], [0, -0], [1, 1.0], [n * 2, 3], [1n, 1n], [1n, 1], [10n ** 30n, 10n ** 30n],
    [null, undefined], [undefined, undefined], [null, null], [null, 0], [undefined, false], [true, 1], [true, true], [sym, sym], [sym, Symbol('s')], [{}, {}], ['1', 1], ['', false], [Object(1), 1], ['é', '\u00e9'], ['日本', '日' + '本']];
  return pairs.map(([a, b]) => +(a === b) + '' + +(a !== b) + +(b === a)).join();
},
strict_equality_frees_operands() {
  let n = 0; for (let i = 0; i < 1000; i++) { if (('k' + i) === ('k' + (i & 7))) n++; if ({} === {}) n++; if ([i] !== [i]) n++; }
  return n;
},
function_objects() {
  const out = [];
  function decl(a, b = 1, c) {} const arrow = (x, y) => x; const o = { method(a) {}, get g() { return 1; } }; class K { constructor(a, b) {} static s() {} }
  function* gen(a) {} async function as() {} async function* ag() {}
  for (const f of [decl, arrow, function () {}, o.method, K, K.s, gen, as, ag]) {
    const d = k => { const p = Object.getOwnPropertyDescriptor(f, k); return p ? [k, typeof p.value === 'object' ? 'obj' : p.value, +p.writable, +p.enumerable, +p.configurable].join(':') : k + ':-'; };
    let ctor = 'new'; try { Reflect.construct(Object, [], f); } catch (e) { ctor = e.name; }
    out.push(Object.getOwnPropertyNames(f).filter(k => k !== 'arguments' && k !== 'caller').join('/'), d('length'), d('name'), d('prototype'), ctor);
  }
  out.push(decl.prototype.constructor === decl, Object.getOwnPropertyDescriptor(decl.prototype, 'constructor').enumerable, decl.prototype !== (function () {}).prototype);
  return out.join();
},
function_property_changes_stay_local() {
  const mk = () => function named(a) { return a; };
  const f = mk(), g = mk(), h = mk();
  delete f.name; f.length = 9; f.extra = 1; g.prototype = { tag: 'mine' }; Object.defineProperty(h, 'name', { value: 'other' });
  Object.freeze(h); h.prototype = 0; const i = mk();
  const out = [f.name, f.length, f.extra, new g().tag, h.name, typeof h.prototype, i.name, i.length, 'extra' in i, new i() instanceof i];
  Object.setPrototypeOf(f, { call: 'x' }); out.push(f.call, typeof i.call);
  Function.prototype.viaProto = 5; out.push(mk().viaProto, (() => 0).viaProto); delete Function.prototype.viaProto; out.push(mk().viaProto);
  return out.join();
},
native_calls_from_bytecode() {
  'use strict';
  const out = []; const { slice } = Array.prototype, max = Math.max;
  out.push(max(), max(1), max(3, 1, 2), 'abc'.indexOf(), parseInt('12px'));
  for (const f of [() => slice(), () => max(1n), () => Symbol() + '', () => [].reduce((a, b) => a), () => 'x'.repeat(-1), () => null.foo(), () => (void 0)()]) { try { out.push(typeof f()); } catch (e) { out.push(e.name); } }
  out.push([3, 1, 2].sort((a, b) => a - b).map(String).join('')); 
  const tail = s => s.toUpperCase(); out.push(tail('up'));
  let depth = 0; const rec = () => { depth++; [1].forEach(rec); }; try { rec(); } catch (e) { out.push(e.name, depth > 50); }
  out.push([1, 2, 3].map(x => { try { return JSON.parse('{'); } catch (e) { return x; } }).join(''));
  return out.join();
},
exceptions_unwind_through_calls() {
  const log = []; const thrower = d => { if (!d) throw new Error('deep'); try { thrower(d - 1); } finally { log.push(d); } };
  try { thrower(3); } catch (e) { log.push(e.message); }
  const o = { get bad() { throw 'getter'; }, set bad(v) { throw 'setter' + v; } };
  try { o.bad; } catch (e) { log.push(e); } try { o.bad = 1; } catch (e) { log.push(e); }
  try { ({ a: 1, b: (() => { throw 'mid-literal'; })(), c: 2 }); } catch (e) { log.push(e); }
  const px = new Proxy(function () {}, { apply() { throw 'apply'; }, get(t, k) { return k; }, construct() { return { made: 1 }; } });
  try { px(); } catch (e) { log.push(e); } log.push(px.any, new px().made);
  const r = (() => { for (let i = 0; i < 3; i++) { try { if (i === 1) return 'ret' + i; } finally { log.push('f' + i); } } })(); log.push(r);
  return log.join();
},
generators_and_async_frames() {
  const log = [];
  function* g(a, b) { const c = { a, b }; try { const x = yield c.a; log.push(x); const y = yield* [b, 'inner']; log.push(y); return (yield arguments.length) + 1; } finally { log.push('fin'); } }
  const it = g(1, 2, 3); log.push(it.next('ignored').value, it.next('x').value, it.next().value, it.next().value, JSON.stringify(it.next(41)), it.next().done);
  const j = g(1, 2); j.next(); log.push(JSON.stringify(j.return('early')));
  const k = g(1, 2); k.next(); try { k.throw('boom'); } catch (e) { log.push(e); }
  const fns = []; function* h() { for (let i = 0; i < 3; i++) { fns.push(() => i); yield i; if (i === 1) continue; } } log.push([...h()].join(''), fns.map(f => f()).join(''));
  return log.join();
},
continue_gets_a_new_binding() {
  const run = f => { const p = []; f(p); return p.map(g => g()).join(''); };
  return [
    run(p => { for (let i = 0; i < 4; i++) { p.push(() => i); if (i % 2) continue; } }),
    run(p => { a: for (let i = 0; i < 3; i++) { for (let j = 0; j < 3; j++) { if (j > i) continue a; p.push(() => i + ':' + j + ' '); } } }),
    run(p => { for (let i = 0; i < 3; i++) { try { p.push(() => i); continue; } finally { p.push(() => 'f' + i); } } }),
    run(p => { for (let i = 0; i < 2;) { p.push(() => i); i++; continue; } }),
    run(p => { for (let i = 0; ;) { p.push(() => i); if (++i > 2) break; continue; } }),
    run(p => { for (let i = 0, n = 3; i < n; i++) { switch (i) { case 1: continue; default: p.push(() => i); } } }),
    run(p => { for (let i = 0; i < 3; i++) { const q = i * 2; p.push(() => q + i); if (q) continue; else continue; } }),
    run(p => { let w = 0; while (w < 3) { const v = w++; p.push(() => v); if (v) continue; } do { const v = w--; p.push(() => v); if (v) continue; } while (w); }),
    run(p => { for (const v of [1, 2, 3]) { p.push(() => v); if (v) continue; } for (let k in { a: 1, b: 2 }) { p.push(() => k); continue; } }),
  ].join();
},
deletes_and_readds() {
  const out = [];
  for (let i = 0; i < 3; i++) { const o = { a: 1, b: 2, c: 3 }; delete o.b; o.b = 4; out.push(Object.keys(o).join('')); delete o.a; delete o.b; delete o.c; o.c = 1; o.a = 2; out.push(JSON.stringify(o)); }
  const m = {}; for (let i = 0; i < 40; i++) m['k' + i] = i; for (let i = 0; i < 40; i += 2) delete m['k' + i]; m.k0 = 'back';
  out.push(Object.keys(m).length, Object.keys(m).at(-1), m.k1, m.k2);
  return out.join();
},
copies_of_objects() {
  const log = [], s = Symbol('s'), show = o => Reflect.ownKeys(o).map(k => String(k) + '=' + String(o[k])).join(' ');
  const base = { a: 1, b: 2, c: 3 };
  const copy = { ...base }; copy.d = 4; copy.a = 9; const out = [show(base), show(copy), show({ ...base, a: 5 }), show({ z: 0, ...base, b: 7 })];
  delete copy.b; out.push(show({ ...copy }));
  out.push(show({ ...{ x: 1, [s]: 2, 5: 5, y: 3, 1: 1 } }), show({ ...Object.freeze({ f: 1 }) }), Object.isFrozen({ ...Object.freeze({ f: 1 }) }));
  out.push(show({ ...{ get g() { log.push('get'); return 7; }, h: 1 } }), log.length);
  const hidden = { v: 1, w: 2 }; Object.defineProperty(hidden, 'v', { enumerable: false }); out.push(show({ ...hidden }));
  const ro = Object.defineProperty({}, 'r', { value: 1, enumerable: true }); const c = { ...ro }; c.r = 2; out.push(c.r);
  class P { constructor() { this.p = 1; } get q() { return 2; } } out.push(show({ ...new P() }), Object.getPrototypeOf({ ...new P() }) === Object.prototype);
  const n = Object.create(null); n.k = 1; out.push(show({ ...n }), Object.getPrototypeOf({ ...n }) === Object.prototype);
  out.push(show({ ...'hi' }), show({ ...[1, 2] }), show({ ...null, ...undefined, ...1, ...true }));
  const { a, ...rest } = { ...base, 7: 'i', [s]: 1 }; out.push(a, show(rest)); const { ...all } = base; out.push(show(all), all !== base);
  const proto = { __proto__: { inherited: 1 }, own: 2 }; out.push(show({ ...proto }));
  return out.join();
},
object_assign() {
  const show = o => JSON.stringify(o), out = [], log = [];
  out.push(show(Object.assign({}, { a: 1 }, null, { b: 2, a: 3 })));
  const t = { a: 0, set b(v) { log.push('b' + v + Object.keys(this)); }, c: 0 }; Object.assign(t, { a: 1, b: 2, c: 3, d: 4 }); out.push(t.a, t.c, t.d, log.join('/'));
  class S { set x(v) { log.push('proto' + v); } } const s = Object.assign(new S(), { w: 1, x: 5, y: 6 }); out.push(show(s), log.at(-1));
  const f = Object.freeze({ a: 1 }); try { Object.assign(f, { a: 1 }); } catch (e) { out.push(e.name); } try { Object.assign(f, { z: 1 }); } catch (e) { out.push(e.name); }
  const ro = Object.create(Object.freeze({ a: 1 })); try { Object.assign(ro, { q: 1, a: 2 }); } catch (e) { out.push(e.name, show(ro)); }
  const src = { a: 1, get b() { delete this.c; return 2; }, c: 3, d: 4 }; out.push(show(Object.assign({}, src)));
  const o = { a: 1 }; out.push(Object.assign(o, o) === o, show(o)); out.push(show(Object.assign([1, 2, 3], [9], { length: 2 }))); out.push(show(Object.assign({}, { 2: 'c', b: 1, 1: 'a' })));
  const seen = []; Object.assign(new Proxy({}, { set(t, k, v) { seen.push(k + v); t[k] = v; return true; }, defineProperty(t, k, d) { seen.push('def'); return Reflect.defineProperty(t, k, d); } }), { x: 1, y: 2 }); out.push(seen.join('/'));
  function F() {} Object.assign(F, { prototype: { z: 1 }, extra: 2 }); out.push(new F().z, F.extra); try { Object.assign(F, { name: 'n' }); } catch (e) { out.push(e.name); }
  return out.join();
},
constructors_add_properties() {
  const out = [], log = []; class A { constructor(x) { this.x = x; this.y = 2; this.z = 3; } } const a = new A(1); out.push(JSON.stringify(a));
  Object.defineProperty(A.prototype, 'y', { set(v) { log.push('set' + v); }, configurable: true }); out.push(JSON.stringify(new A(4)), log.join()); delete A.prototype.y;
  Object.defineProperty(A.prototype, 'z', { value: 0, configurable: true }); try { new A(5); } catch (e) { out.push(e.name); }
  Object.defineProperty(A.prototype, 'z', { value: 0, writable: true }); out.push(JSON.stringify(new A(6)));
  function L() { this.a = 1; this.b = 2; } Object.defineProperty(Object.prototype, 'b', { value: 1, configurable: true }); out.push(JSON.stringify(new L()), new L().b); delete Object.prototype.b; out.push(new L().b);
  L.prototype = new Proxy({}, { set(t, k, v, r) { log.push('px' + k); return Reflect.defineProperty(r, k, { value: v * 2, enumerable: true, configurable: true, writable: true }); } }); out.push(JSON.stringify(new L()), log.at(-1));
  class E { constructor() { this.a = 1; Object.preventExtensions(this); this.a = 2; try { this.b = 3; } catch (e) { this.a = e.name; } } } out.push(new E().a);
  class Arr extends Array { constructor() { super(); this.tag = 't'; this[0] = 'e'; this[2] = 'g'; } } const r = new Arr(); out.push(r.length, r.tag, 1 in r);
  return out.join();
},
array_copies() {
  const out = [], s = x => JSON.stringify(x), a = [1, 2, 3, 4, 5];
  out.push(s(a.slice(1)), s(a.slice(-2)), s(a.slice(2, 1)), s(a.slice(1, -1)), s(a.slice()), a.slice() !== a, s(a.concat(6, [7, [8]], 'x')), s([].concat(a, a).length));
  const holes = [1, , 3]; out.push(1 in holes.slice(), holes.slice().length, 1 in holes.concat([, 1]), holes.concat([, 1]).length);
  const long = [1, 2]; long.length = 5; out.push(s(long.slice(1)), 3 in long.slice(), long.concat([9]).length, s([...long]));
  class My extends Array { } const m = My.from([1, 2, 3]); out.push(m.slice(1) instanceof My, m.concat([1]) instanceof My, m.map(x => x).constructor.name, m.filter(x => x > 1).length, [...m] instanceof My);
  const b = [1, 2, 3]; b.constructor = { [Symbol.species]: function (n) { this.n = n; } }; const r = b.slice(1); out.push(r.n, r[0], r.length, Array.isArray(r)); b.constructor = undefined; out.push(b.slice(1).length);
  const spread = { length: 2, 0: 'a', 1: 'b', [Symbol.isConcatSpreadable]: true }; out.push(s([0].concat(spread))); const no = [1, 2]; no[Symbol.isConcatSpreadable] = false; out.push(s([0].concat(no)));
  const d = Object.getOwnPropertyDescriptor(Array, Symbol.species); Object.defineProperty(Array, Symbol.species, { get() { return My; }, configurable: true }); out.push([1].slice() instanceof My, [1].map(x => x) instanceof My, [1].concat() instanceof My); Object.defineProperty(Array, Symbol.species, d); out.push([1].slice() instanceof My);
  const c = Array.prototype.constructor; Array.prototype.constructor = My; out.push([1].slice() instanceof My); Array.prototype.constructor = c;
  out.push(s([3, 1].slice({ valueOf() { return 1; } }))); const grow = [1, 2, 3]; out.push(s(grow.slice({ valueOf() { grow.length = 1; return 0; } })), s(Object.freeze([1, 2]).slice(1)), Object.isFrozen(Object.freeze([1, 2]).slice(1)));
  return out.join(';');
},
splice_moves_elements() {
  const out = [], s = x => JSON.stringify(x), run = (a, ...args) => out.push(s(a.splice(...args)) + s(a) + a.length);
  run([1, 2, 3, 4, 5], 1, 2); run([1, 2, 3], 1, 0, 'a', 'b'); run([1, 2, 3], 0, 1, 'x', 'y', 'z'); run([1, 2, 3], -1); run([1, 2, 3]); run([1, 2, 3], 1); run([], 0, 0, 1); run([1, 2, 3], 5, 1, 9); run([1, 2, 3, 4], 1, 2, 'q'); run([1, 2, 3], 0, undefined, 7); run([1, , 3], 0, 1);
  const o = [{ id: 1 }, { id: 2 }], x = o[0]; o.splice(0, 1); out.push(x.id, o[0].id); const self = [1, 2]; self.splice(1, 0, self); out.push(self[1] === self, self.length);
  for (const f of [Object.freeze, Object.seal, Object.preventExtensions]) { const a = f([1, 2, 3]); for (const args of [[0, 1], [0, 0, 5], [0, 1, 6]]) try { a.splice(...args); out.push(s(a)); } catch (e) { out.push(e.name + s(a)); } }
  const lk = Object.defineProperty([1, 2, 3], 'length', { writable: false }); try { lk.splice(0, 1); out.push('ok'); } catch (e) { out.push(e.name); }
  Object.defineProperty(Array.prototype, 3, { set(v) { out.push('trap' + v); }, configurable: true }); try { const t = [1, 2, 3]; t.splice(0, 0, 0); out.push(t.length, 3 in t); } finally { delete Array.prototype[3]; }
  const args = (function () { return arguments; })(1, 2, 3); Array.prototype.splice.call(args, 0, 1); out.push(args.length, args[0]); const big = Array.from({ length: 300 }, (_, i) => i); while (big.length > 10) big.splice(big.length >> 1, 3, 'm'); out.push(big.join('.'));
  return out.join(';');
},
loops_over_arrays() {
  const out = []; const a = [1, 2, 3]; let r = []; for (const x of a) { r.push(x); if (x < 3) a.push(x * 10); } out.push(r.join('.')); r = []; const b = [1, 2, 3, 4]; for (const x of b) { r.push(x); b.pop(); } out.push(r.join('.'));
  out.push([...[1, , 3]].join('.')); const own = [1, 2]; own[Symbol.iterator] = function* () { yield 'own'; }; out.push([...own].join('.')); for (const x of own) out.push(x); const [q] = own; out.push(q);
  const AI = Object.getPrototypeOf([][Symbol.iterator]()), next = AI.next; AI.next = function () { const v = next.call(this); return v.done ? v : { value: 'n' + v.value, done: false }; };
  try { out.push([...[1, 2]].join('.')); const [z] = [5]; out.push(z); for (const x of [6]) out.push(x); out.push(Math.max(...[1, 2])); } finally { AI.next = next; }
  AI.return = function () { out.push('return'); return {}; }; try { const [z] = [5, 6]; out.push(z); const [y, w] = [5]; out.push(y, w); const [...all] = [1]; out.push(all.length); for (const x of [6, 7]) break; } finally { delete AI.return; }
  const it = Array.prototype[Symbol.iterator]; Array.prototype[Symbol.iterator] = function* () { yield 'p'; }; try { out.push(...[1, 2]); const [z] = [1]; out.push(z); for (const x of [1]) out.push(x); } finally { Array.prototype[Symbol.iterator] = it; }
  const t = []; const f = (...args) => args.length; t.push(f(...a), f(...'héé'), f(...new Set([1, 1, 2])), f(0, ...a, 4, ...[]), [0, ...a, ...a].length); out.push(t.join('.')); const len = [1, 2]; len.length = 4; out.push([...len].length, 3 in [...len]);
  class M extends Array { *[Symbol.iterator]() { yield 'm'; } } out.push([...M.of(1, 2)].join()); try { for (const x of [1, 2, 3]) { if (x == 2) throw new Error('e' + x); } } catch (e) { out.push(e.message); } const n = [[1, 2], [3, 4]]; for (const [i, j = 0, k = 'd'] of n) out.push(i + j + k);
  return out.join(';');
},
callbacks_of_array_methods() {
  const out = [], s = x => JSON.stringify(x); const a = [1, 2, 3]; out.push(s(a.map((x, i, all) => { if (i === 0) all.push(9); return x * 2; })), s([1, 2, 3, 4].map((x, i, all) => { all.length = 2; return x; })), s([1, , 3].map(x => x)), 1 in [1, , 3].map(x => x));
  let res; const mk = [1, 2, 3]; mk.constructor = { [Symbol.species]: function (n) { return res = Array(n); } }; out.push(s(mk.map((x, i) => { if (i === 1) { res.length = 0; } return x; }))); mk.constructor = { [Symbol.species]: function () { return res = Object.freeze([]); } }; try { mk.map(x => x); } catch (e) { out.push(e.name); } try { mk.filter(x => x); } catch (e) { out.push(e.name); }
  mk.constructor = { [Symbol.species]: function () { return res = Object.defineProperty([], 'length', { writable: false }); } }; try { mk.map(x => x); } catch (e) { out.push(e.name); }
  out.push(s([1, 2, 3, 4].filter(x => x & 1)), s([3, 4].filter((x, i, all) => { all[1] = 7; return true; })), [1, 2, 3].reduce((p, c) => p + c), s(Array.prototype.map.call('ab', x => x + x)), s(Array.prototype.filter.call({ length: 2, 1: 'b' }, () => true)));
  try { [1, 2].map(() => { throw new RangeError('cb'); }); } catch (e) { out.push(e.message); } return out.join(';');
},
function_names() {
  const o = { f: () => 1, g() { }, ['h' + 1]: function () { }, i: class { }, j: class { static name = 'own'; }, k: function named() { }, get l() { return 1; } }; const x = () => 1, y = function () { }, [z = () => 1] = [], { w = function () { } } = {}; let v; v = () => 1; const s = Symbol('sy'), q = { [s]: () => 1, '': () => 1 };
  const d = Object.getOwnPropertyDescriptor(x, 'name'); return [o.f.name, o.g.name, o.h1.name, o.i.name, o.j.name, o.k.name, x.name, y.name, z.name, w.name, v.name, q[s].name, q[''].name, (() => 1).name, d.writable, d.enumerable, d.configurable, Object.getOwnPropertyNames(x), Object.getOwnPropertyNames(y)].join();
},
instanceof_and_apply() {
  class A { } class B extends A { } const out = [new B() instanceof A, new A() instanceof B, 1 instanceof A, null instanceof A]; class C { static [Symbol.hasInstance](x) { return x === 1; } } out.push(1 instanceof C, new C() instanceof C); const bound = A.bind(null); out.push(new B() instanceof bound);
  const D = function () { }; Object.defineProperty(D, Symbol.hasInstance, { value: undefined }); out.push(new D() instanceof D); for (const x of [{}, () => 1, { [Symbol.hasInstance]: 1 }]) try { out.push({} instanceof x); } catch (e) { out.push(e.message); } D.prototype = 3; try { ({}) instanceof D; } catch (e) { out.push(e.message); } out.push(1 instanceof D);
  const f = function () { return arguments.length + ':' + [].join.call(arguments, '/'); }; out.push(f.apply(null, [1, 2]), f.apply(null), f.apply(null, { length: 2, 0: 'a' }), f.apply(null, [, 1]), f.apply(null, Array(10).fill(0)), Reflect.apply(f, null, [3])); const g = function (a) { arguments[0] = 5; a++; return a + arguments[0]; }; const args = [1, 2]; out.push(g.apply(null, args), args[0]);
  const change = [1, 2, 3], h = (a, b, c) => { change.length = 0; change.push(7); return [a, b, c].join('/'); }; out.push(h.apply(null, change), h(...change)); const long = (function () { arguments.length = 3; return f.apply(null, arguments); })(1); out.push(long); out.push(new (Function.prototype.bind.apply(Date, [null, 0]))().getTime(), Reflect.construct(Array, [3]).length);
  return out.join(';');
},
comparisons_and_jumps() {
  const vals = [0, -0, 1, NaN, 1.5, '', 'a', '0', null, undefined, true, false, 5n, 0n, Symbol.iterator, {}, [], () => 1, 5, 5.5, 'ab', 'a' + 'b'.repeat(1), new String('a')]; const out = [];
  for (const v of vals) { let r = ''; r += v == null ? 1 : 0; r += v != null ? 1 : 0; r += undefined == v ? 1 : 0; r += v === null ? 1 : 0; r += v !== undefined ? 1 : 0; r += v === 5 ? 1 : 0; r += v !== 0 ? 1 : 0; r += v === 'a' ? 1 : 0; r += v !== 'ab' ? 1 : 0; r += v === '' ? 1 : 0; const n = v == null, m = v === 'a', k = v !== 5, u = v != undefined; r += [n, m, k, u].map(Number).join('');
    r += typeof v === 'string' ? 1 : 0; r += typeof v != 'object' ? 1 : 0; r += typeof v == 'function' ? 1 : 0; const t = typeof v === 'number'; r += +t; r += (v && 1) === 1 ? 1 : 0; r += (v || 2) === 2 ? 1 : 0; r += (v ?? 3) === 3 ? 1 : 0; r += !v ? 1 : 0; const w = !v; r += +w;
    switch (v) { case 0: r += 'z'; break; case 5: r += 'f'; case 'a': r += 'a'; break; case null: r += 'n'; break; case undefined: r += 'u'; break; case 'ab': r += 'b'; break; default: r += 'd'; } out.push(r); }
  let c = 0; for (let i = 0; i < 5 && c < 100; i++) { while (true) { c++; if (c % 3 === 0) break; if (c % 7 !== 1) continue; c += 2; } do { c--; } while (c % 5 !== 0); } out.push(c); return out.join();
},
lengths() {
  class L extends Array { get length() { return 'over'; } } const o = Object.create([1, 2]), p = Object.create(Function.prototype), out = [[1, 2].length, 'héllo'.length, ('a'.repeat(300) + 'b').length, new Uint8Array(3).length, (function () { return arguments.length; })(1, 2), ((a, b) => 1).length, o.length, new String('abc').length, (5).length, {}.length, new L().length];
  const s = [1, 2, 3]; s.length = 1; out.push(s.length); s.length = 4294967295; out.push(s.length); try { undefined.length; } catch (e) { out.push(e.message); } try { null.length; } catch (e) { out.push(e.message); } return out.join();
},
declarations_and_jumps() {
  // `let`, `const`, `class`, `this`: where an access needs no check and where it does
  const run = s => { let r; try { r = new Function(s)(); } catch (e) { r = e.name + ': ' + e.message; } return typeof r === 'string' ? r : JSON.stringify(r); };
  return [
    "for(let x of x){}",
    "for(let x in x){}",
    "let r=[];for(let x of [1,2]){for(let y of [x,x+1]) r.push(y)}return r",
    "for(let i=i;;){}",
    "switch(2){case 1: let a=1;break;case 2: return a}",
    "let r=[];for(let k=1;k<4;k++)try{switch(k){case 1: let a=k; r.push(a); case 2: r.push(a); break; case 3: a=5; r.push(a)}}catch(e){r.push(e.name)}return r",
    "let r=[];for(let k=1;k<3;k++){switch(k){case 1: let a=k; r.push(()=>a); case 2: r.push(()=>a)}}return r.map(f=>{try{return f()}catch(e){return e.name}})",
    "let a=a+1",
    "a=1;let a",
    "a+=1;let a=2",
    "return typeof a;let a",
    "const f=()=>a;let r;try{r=f()}catch(e){r=e.message}let a=3;return [r,f(),a]",
    "let r=[];for(let i=0;i<3;i++){try{r.push(x)}catch(e){r.push(e.name)}let x=i;r.push(x)}return r",
    "let r=[];for(let i=0;i<3;i++){if(i==1){try{x}catch(e){r.push(e.name)}}let x;r.push(x);x=i;r.push(x)}return r",
    "let r=[];for(let i=0;i<4;i++){if(i&1)continue;let x=i;r.push(x,()=>x)}return r.map(f=>typeof f==\"function\"?f():f)",
    "let r=[];a:{ if(1) break a; } let q=1; b:{ let z=2; if(q) break b; r.push(z)} return [q,r]",
    "let {a,b=a,c=b+1}={a:1};return [a,b,c]",
    "let {a=b,b}={};return a",
    "let [a=b,b=1]=[];return a",
    "return (function(a=b,b=1){return a})()",
    "return (function(a=1,b=a+1,{c=b}={}){return [a,b,c]})()",
    "class A{static x=A.name};return A.x",
    "class A extends A{}",
    "class A{[A.name](){}}",
    "const A=class B{static y=B===this;m(){return B}};return [A.y,new A().m()===A]",
    "class A{}class B extends A{constructor(c){if(c)super();return this}};try{new B(0)}catch(e){return e.message}",
    "class A{}class B extends A{constructor(){super();super()}};new B",
    "class A{}class B extends A{constructor(){const f=()=>super();f();this.z=1;const g=()=>this.z;this.w=g()}};return new B",
    "class A{}class B extends A{constructor(c){c?super():0;this.a=1;this.b=2}};let r=[new B(1)];try{new B(0)}catch(e){r.push(e.message)}return r",
    "class A{constructor(){throw 1}}class B extends A{constructor(c){try{super()}catch(e){}this.a=1}};new B",
    "let r;try{throw 1;let a=1}catch(e){let b=e;r=b}finally{let c=r;r=c+1}return r",
    "let r=[];for(let i=0;i<2;i++){try{let v=(()=>{if(i)throw 1;return 5})();r.push(v)}catch{try{r.push(v)}catch(e){r.push(e.name)}}}return r",
    "let r=[];for(let i=0;i<3;i++){try{if(i==1)continue;let a=i;r.push(a)}finally{let b=i;r.push(b)}}return r",
    "function*g(){let a=yield 1;const b=yield a;return a+b}let i=g();return [i.next(),i.next(5),i.next(6)]",
    "function*g(){try{yield 1;yield z}catch(e){yield e.name}let z=3;yield z}return [...g()]",
    "let r=eval(\"let q=1;q+1\");const z=5;return r+eval(\"z\")",
    "try{eval(\"z\")}catch(e){var m=e.message}let z=1;return m",
    "with({x:1}){let y=x;return y}",
    "let x=9;with({x:1}){return x}",
    "with({get x(){return 7}}){let r=[x];{let x=3;r.push(x)}return r}",
    "with({x:1}){var a=x} try{with({}){a=x}}catch(e){a+=e.name}let x=2;return a+x",
    "const a=1;a=2",
    "a=2;const a=1",
    "const f=()=>{const r=[];for(let i=0;i<2;i++){try{r.push(k)}catch(e){r.push(e.name);h()}}return r};let h=()=>{};const o=f();let k=4;return [o,f()]",
    "let set;const f=()=>{const r=[];try{r.push(k)}catch(e){r.push(e.name)}set();r.push(k);k++;r.push(k);return r};const run=()=>{};let r2;set=()=>{};try{f()}catch(e){r2=e.name}let k=4;return [r2,f()]",
    "{let r=[f()];function f(){try{return z}catch(e){return e.name}}let z=1;r.push(f());return r}",
    "let a=1,b=a?a+1:0,c=(b,b&&a);return [a,b,c]",
    "let n=0,r=[];while(n<3){const m=n++;if(m==1)continue;r.push(m)}do{let k=n;r.push(k);if(k>4)break}while(n++<9);return r",
    "let r=[];o:for(const a of [1,2,3]){switch(a){case 2:continue o;default:let z=a;r.push(z)}for(;;){let q=a*2;r.push(q);break}}return r",
    "let s=0;for(let i=0;i<10;i++){s+=i;let t=s;t++;--t;t+=2;t-=1;s=t-1}return s",
    "let s=\"\";for(let i=0;i<5;i++){s+=i;s+=\"x\"}return s",
    "let a=1;a+=a++ + a;return a",
    "let a=1;a+=(a=5);let b=\"x\";b+=(()=>{b=\"y\";return \"z\"})();return [a,b]",
    "const f=()=>{a=2};try{f()}catch(e){var m=e.name}const a=1;try{f()}catch(e){m+=e.name}return m+a",
    "try{a+=1}catch(e){var m=e.name}const a=1;try{a++}catch(e){m+=e.name}try{[a]=[3]}catch(e){m+=e.name}return m+a",
    "\"use strict\";const f=function g(){try{g=1}catch(e){return e.message}};const h=function k(){return (()=>{try{k=1}catch(e){return e.message}})()};return f()+h()",
    "const f=function g(){g=1;return typeof g};const h=function k(){(()=>{k=1})();return typeof k};return f()+h()",
    "return {...(\"a\"+\"bc\"),...\"z\"}",
  ].map(run).join(' | ');
},
for_in_names() {
  const keys = o => { const r = []; for (const k in o) r.push(k); return r.join(); };
  return [
    ()=>keys({b:1,a:2,1:1,0:1}),
    ()=>keys({a:1,[Symbol()]:2,b:3}),
    ()=>keys(Object.create({x:1,y:2},{y:{value:1},z:{value:2,enumerable:true}})),
    ()=>{const o={a:1,b:2,c:3,d:4};const r=[];for(const k in o){r.push(k);if(k=='a')delete o.c;if(k=='b')o.e=5}return r.join()+keys(o)},
    ()=>{const o={a:1,b:2,c:3};const r=[];for(const k in o){r.push(k);if(k=='a'){delete o.c;o.c=9}}return r.join()+keys(o)},
    ()=>{const o={a:1};const r=[];for(const k in o){r.push(k);o.z=1;o.y=2}return r.join()},
    ()=>{const o={a:1,b:2,c:3};const r=[];for(const k in o){r.push(k);if(k=='a')Object.defineProperty(o,'b',{enumerable:false})}return r.join()+'|'+keys(o)},
    ()=>{const p={m:1},o=Object.create(p);o.a=1;o.b=2;const r=[];for(const k in o){r.push(k);if(k=='a')Object.setPrototypeOf(o,null)}return r.join()},
    ()=>{const o={a:1,toString:1,b:2};const r=[];for(const k in o){r.push(k);if(k=='a')delete o.toString}return r.join()},
    ()=>{const o={a:1,b:2};let r='';for(const k in o)for(const j in o)r+=k+j+' ';return r},
    ()=>keys([1,,3])+keys(Object.assign([1],{x:1}))+keys('ab')+keys(5)+keys(null)+keys(new Uint8Array(2)),
    ()=>{class A{constructor(){this.p=1;this.q=2}m(){}}A.prototype.en=1;return keys(new A)},
    ()=>keys({b:1,4294967294:1,4294967295:2,2147483648:3,a:1}),
    ()=>{const o={};for(let i=0;i<500;i++)o['k'+i]=i;for(let i=0;i<500;i+=3)delete o['k'+i];let n=0,s=0;for(const k in o){n++;s+=o[k];if(n%7==0)delete o['k'+(o[k]+40)]}return [n,s]},
  ].map(f => { const r = f(); return typeof r === 'string' ? r : JSON.stringify(r); }).join(' | ');
},
searches_start_where_a_match_can() {
  const s = 'xx foo="a b" FOO=\'c\' é\u212a k1 \u{1F600}z\n<a href="q">t</a>', out = [];
  for (const re of [/foo/, /foo/i, /"[^"]*"/g, /[é-ü]/, /k/i, /\bk\d/, /(?=<)./, /(?!x)x/, /(?<=o)=/g, /(a|b|<)\s*(\w*)/, /z|$/, /^z/m, /\u{1F600}z/u, /[\u{1F600}]/u, /\ud83d/, /\ude00/u, /(?:f|(F))(o)\2/g, /(q)?">/, /x*?=/, /[^]$/, /\s+\S/g, /(a)|(b)/g, /(?:)/, /[]/, /\u212a/i, /é|É/i, /(?:ab?|<)a?/])
    out.push(JSON.stringify([s.match(re), s.search(re), re.exec(s)?.index, s.replace(re, '[$&]').length]));
  const y = /o=/y; y.lastIndex = 5; out.push(y.test(s), y.lastIndex, y.test(s)); const g = /a|b/g; out.push(g.exec('ccacb').index, g.lastIndex, g.exec('ccacb').index, g.exec('ccacb'));
  out.push('a'.repeat(3000).search(/b/), 'a'.repeat(3000).concat('b').search(/[bc]/), 'aaab'.match(/(a*)*b/)[1], 'x'.repeat(9).replace(/x{2,3}?/g, 'y'), 'ab12'.split(/(\d)/).join('.'));
  return out.join();
},
regular_expressions_have_many_groups() {
  const out = [], many = n => Array.from({ length: n }, (_, i) => '(' + (i % 7 ? 'a' + i : '\\d{' + (1 + i % 3) + '}') + ')?').join('');
  const re = new RegExp('^' + many(400) + '$'), m = re.exec('1a1a300a399'); out.push(m.length, m[1], m[2], m[301], m[400], m.filter(Boolean).length, re.test('a300a1'));
  out.push(/x/.source, new RegExp('(?:' + '(z)|'.repeat(299) + '(ab))\\300').exec('--abab')?.index, new RegExp('(?:' + '(z)|'.repeat(299) + '(ab)c?)+', 'g').exec('zabcz').map(x => x ?? '').join(''));
  out.push('k5v'.replace(new RegExp('(q)?'.repeat(260) + '(\\d)'), (...a) => a.length + a[261]), new RegExp('(q)?'.repeat(256) + '(?<last>v)').exec('k5v').groups.last, new RegExp('(?<n>b)' + '()'.repeat(300) + '\\k<n>').test('abb'), new RegExp('(?<=(b)' + '()'.repeat(300) + '(c)\\1)d').exec('bcbd')?.length);
  for (const n of [32767, 32768]) try { out.push(new RegExp('(a)|'.repeat(n)).exec('ba').length); } catch (e) { out.push(e.name + e.message.slice(-19)); }
  return out.join();
},
};
const report = () => Object.entries(cases).map(([name, f]) => { let r; try { r = f(); } catch (e) { r = 'THROWN ' + e; } return name + ' => ' + r; }).join('\n');
