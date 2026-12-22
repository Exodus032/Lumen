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
};
const report = () => Object.entries(cases).map(([name, f]) => { let r; try { r = f(); } catch (e) { r = 'THROWN ' + e; } return name + ' => ' + r; }).join('\n');
