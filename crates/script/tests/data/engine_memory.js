(()=>{const cases={literals_share_shapes_safely() {
  const make = (a, b) => ({ x: a, y: b, z: null });
  const o = make(1, 2), p = make(3, 4), q = make(5, 6);
  delete o.y; o.w = 9;
  Object.freeze(p);
  let frozen = ''; try { (() => { 'use strict'; p.x = 0; })(); } catch (e) { frozen = e.name; }
  try { (() => { 'use strict'; p.n = 0; })(); } catch (e) { frozen += e.name; }
  Object.defineProperty(q, 'y', { get() { return 'got'; }, configurable: true });
  const r = make(7, 8);
  return JSON.stringify([o, p, q, r, Object.keys(o), frozen, Object.isFrozen(r), Object.getOwnPropertyDescriptor(r, 'y')]);
},};for(const k in cases)cases[k]()+""})()
//---
(()=>{const cases={literal_keys_and_accessors() {
  const o = { a: 1, get a() { return 'g'; }, 2: 'two', 1: 'one', a: 3, __proto__: { inherited: 1 }, ['__proto__']: 5 };
  const s = { set v(x) { this.got = x; } }; s.v = 4;
  return JSON.stringify([Object.keys(o), o.a, o.inherited, Object.getOwnPropertyDescriptor(o, '__proto__').value, s.got, typeof s.v]);
},};for(const k in cases)cases[k]()+""})()
//---
(()=>{const cases={literal_ignores_prototype_setters() {
  Object.defineProperty(Object.prototype, 'trap', { set() { throw 1; }, get() { return 'proto'; }, configurable: true });
  try {
    const o = { trap: 2 }; let put = 'no';
    try { const e = {}; e.trap = 1; } catch (x) { put = 'setter ' + x; }
    return [o.trap, Object.hasOwn(o, 'trap'), put, {}.trap].join();
  } finally { delete Object.prototype.trap; }
},};for(const k in cases)cases[k]()+""})()
//---
(()=>{const cases={same_key_different_flags() {
  const mk = f => { const o = {}; Object.defineProperty(o, 'k', { value: 1, writable: f, enumerable: !f, configurable: true }); return o; };
  const out = [];
  for (let i = 0; i < 4; i++) { const d = Object.getOwnPropertyDescriptor(mk(i % 2 === 0), 'k'); out.push(d.writable, d.enumerable); }
  const plain = {}; plain.k = 1; out.push(JSON.stringify(Object.getOwnPropertyDescriptor(plain, 'k')));
  return out.join();
},};for(const k in cases)cases[k]()+""})()
//---
(()=>{const cases={prototype_mutation_after_caching() {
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
},};for(const k in cases)cases[k]()+""})()
//---
(()=>{const cases={class_fields_on_exotic_receivers() {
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
},};for(const k in cases)cases[k]()+""})()
//---
(()=>{const cases={array_method_lookup() {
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
},};for(const k in cases)cases[k]()+""})()
//---
(()=>{const cases={strict_equality() {
  const rope = 'ab' + String.fromCharCode(99), n = 1.5, sym = Symbol('s');
  const pairs = [[rope, 'abc'], ['abc', 'abd'], ['abc', 'abcd'], [NaN, NaN], [0, -0], [1, 1.0], [n * 2, 3], [1n, 1n], [1n, 1], [10n ** 30n, 10n ** 30n],
    [null, undefined], [undefined, undefined], [null, null], [null, 0], [undefined, false], [true, 1], [true, true], [sym, sym], [sym, Symbol('s')], [{}, {}], ['1', 1], ['', false], [Object(1), 1], ['é', '\u00e9'], ['日本', '日' + '本']];
  return pairs.map(([a, b]) => +(a === b) + '' + +(a !== b) + +(b === a)).join();
},};for(const k in cases)cases[k]()+""})()
//---
(()=>{const cases={strict_equality_frees_operands() {
  let n = 0; for (let i = 0; i < 1000; i++) { if (('k' + i) === ('k' + (i & 7))) n++; if ({} === {}) n++; if ([i] !== [i]) n++; }
  return n;
},};for(const k in cases)cases[k]()+""})()
//---
(()=>{const cases={function_objects() {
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
},};for(const k in cases)cases[k]()+""})()
//---
(()=>{const cases={function_property_changes_stay_local() {
  const mk = () => function named(a) { return a; };
  const f = mk(), g = mk(), h = mk();
  delete f.name; f.length = 9; f.extra = 1; g.prototype = { tag: 'mine' }; Object.defineProperty(h, 'name', { value: 'other' });
  Object.freeze(h); h.prototype = 0; const i = mk();
  const out = [f.name, f.length, f.extra, new g().tag, h.name, typeof h.prototype, i.name, i.length, 'extra' in i, new i() instanceof i];
  Object.setPrototypeOf(f, { call: 'x' }); out.push(f.call, typeof i.call);
  Function.prototype.viaProto = 5; out.push(mk().viaProto, (() => 0).viaProto); delete Function.prototype.viaProto; out.push(mk().viaProto);
  return out.join();
},};for(const k in cases)cases[k]()+""})()
//---
(()=>{const cases={native_calls_from_bytecode() {
  'use strict';
  const out = []; const { slice } = Array.prototype, max = Math.max;
  out.push(max(), max(1), max(3, 1, 2), 'abc'.indexOf(), parseInt('12px'));
  for (const f of [() => slice(), () => max(1n), () => Symbol() + '', () => [].reduce((a, b) => a), () => 'x'.repeat(-1), () => null.foo(), () => (void 0)()]) { try { out.push(typeof f()); } catch (e) { out.push(e.name); } }
  out.push([3, 1, 2].sort((a, b) => a - b).map(String).join('')); 
  const tail = s => s.toUpperCase(); out.push(tail('up'));
  let depth = 0; const rec = () => { depth++; [1].forEach(rec); }; try { rec(); } catch (e) { out.push(e.name, depth > 50); }
  out.push([1, 2, 3].map(x => { try { return JSON.parse('{'); } catch (e) { return x; } }).join(''));
  return out.join();
},};for(const k in cases)cases[k]()+""})()
//---
(()=>{const cases={exceptions_unwind_through_calls() {
  const log = []; const thrower = d => { if (!d) throw new Error('deep'); try { thrower(d - 1); } finally { log.push(d); } };
  try { thrower(3); } catch (e) { log.push(e.message); }
  const o = { get bad() { throw 'getter'; }, set bad(v) { throw 'setter' + v; } };
  try { o.bad; } catch (e) { log.push(e); } try { o.bad = 1; } catch (e) { log.push(e); }
  try { ({ a: 1, b: (() => { throw 'mid-literal'; })(), c: 2 }); } catch (e) { log.push(e); }
  const px = new Proxy(function () {}, { apply() { throw 'apply'; }, get(t, k) { return k; }, construct() { return { made: 1 }; } });
  try { px(); } catch (e) { log.push(e); } log.push(px.any, new px().made);
  const r = (() => { for (let i = 0; i < 3; i++) { try { if (i === 1) return 'ret' + i; } finally { log.push('f' + i); } } })(); log.push(r);
  return log.join();
},};for(const k in cases)cases[k]()+""})()
//---
(()=>{const cases={generators_and_async_frames() {
  const log = [];
  function* g(a, b) { const c = { a, b }; try { const x = yield c.a; log.push(x); const y = yield* [b, 'inner']; log.push(y); return (yield arguments.length) + 1; } finally { log.push('fin'); } }
  const it = g(1, 2, 3); log.push(it.next('ignored').value, it.next('x').value, it.next().value, it.next().value, JSON.stringify(it.next(41)), it.next().done);
  const j = g(1, 2); j.next(); log.push(JSON.stringify(j.return('early')));
  const k = g(1, 2); k.next(); try { k.throw('boom'); } catch (e) { log.push(e); }
  const fns = []; function* h() { for (let i = 0; i < 3; i++) { fns.push(() => i); yield i; if (i === 1) continue; } } log.push([...h()].join(''), fns.map(f => f()).join(''));
  return log.join();
},};for(const k in cases)cases[k]()+""})()
//---
(()=>{const cases={continue_gets_a_new_binding() {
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
},};for(const k in cases)cases[k]()+""})()
//---
(()=>{const cases={deletes_and_readds() {
  const out = [];
  for (let i = 0; i < 3; i++) { const o = { a: 1, b: 2, c: 3 }; delete o.b; o.b = 4; out.push(Object.keys(o).join('')); delete o.a; delete o.b; delete o.c; o.c = 1; o.a = 2; out.push(JSON.stringify(o)); }
  const m = {}; for (let i = 0; i < 40; i++) m['k' + i] = i; for (let i = 0; i < 40; i += 2) delete m['k' + i]; m.k0 = 'back';
  out.push(Object.keys(m).length, Object.keys(m).at(-1), m.k1, m.k2);
  return out.join();
},};for(const k in cases)cases[k]()+""})()
//---
Error.prepareStackTrace=(e,s)=>s.map(c=>[c.getTypeName(),c.getFunctionName(),c.getMethodName(),c.getFileName(),c.getEvalOrigin(),c.getThis(),c.getFunction(),c+'']).join();class A{m(){return new Error('q').stack}};new A().m()+[1].map(()=>eval("new Error('z').stack"));
//---
async function f(n){await null;if(!n)throw new Error('deep');await f(n-1)}f(3).catch(e=>e.stack);Promise.all([f(1),f(2)]).catch(e=>e.stack);Promise.any([Promise.reject(1)]).catch(e=>e.errors+e.stack)
//---
function*g(){try{yield 1;yield*[2,3]}finally{yield 4}}for(const x of g())if(x==2)break;const it=g();it.next();it.return(5);it.next();[...g()];async function*h(){yield 1;yield Promise.resolve(2);yield*g()}(async()=>{for await(const x of h())x+'';const i=h();i.next();i.return(1);i.throw(new Error).catch(()=>0)})()
//---
const o=Object.fromEntries(Array.from({length:40},(_,i)=>['k'+i,{i,a:[i,'x'+i]}]));o.self={toJSON(){return 5}};const s=JSON.stringify(o,null,2);JSON.parse(s,(k,v)=>typeof v=='number'?v+1:v);JSON.stringify(o,(k,v)=>k=='a'?undefined:v);JSON.stringify([o],['i','a']);const c={};c.x=[c];try{JSON.stringify(c)}catch(e){e.message}
//---
const m=new Map,w=new WeakMap,s=new Set,ws=new WeakSet;for(let i=0;i<40;i++){const k={i};m.set(k,i);w.set(k,{k});s.add(k);ws.add(k);if(i%3==0){m.delete(k);w.delete(k)}}for(const[k,v]of m)if(v==5)m.clear();new Map([[1,2]]).forEach(()=>0);Map.groupBy([1,2,3],x=>x%2);s.union(new Set([1])).intersection(s).difference(s).symmetricDifference(s).isSubsetOf(s);new FinalizationRegistry(()=>0).register({},1);new WeakRef({}).deref()
//---
'a-b_c'.replace(/(?<x>\w)-(\w)/g,(...a)=>a.length+a[0]);'aXbX'.split(/x/i);[...'a1b2'.matchAll(/(?<l>[a-z])(\d)/g)].map(m=>m.groups.l+m.index);/(a+)+b/.exec('aaab').input;RegExp.$1+RegExp.lastMatch;'x'.replaceAll('x','$&$`');/[\p{L}--[a-z]]/v.test('A');new RegExp('(?:a|b){2,3}?(?<=c)|(?=d)(q)\\1','gimsuy').flags;RegExp.escape('a.b')
//---
const p=new Proxy(function(){},{get(t,k,r){return Reflect.get(t,k,r)},has:()=>true,ownKeys:()=>['a','prototype','length','name'],getOwnPropertyDescriptor:(t,k)=>k=='a'?{value:1,configurable:true,enumerable:true}:Reflect.getOwnPropertyDescriptor(t,k),apply:(t,h,a)=>a.length,construct:(t,a)=>({a}),defineProperty:()=>true,set:()=>true,deleteProperty:()=>true,getPrototypeOf:()=>null});p(1,2);new p(1);for(const k in p)k;Object.keys(p);({...p});p.x=1;delete p.x;'q' in p;const r=Proxy.revocable({},{});r.revoke();try{r.proxy.x}catch(e){e.message}
//---
class A{#x=1;static #s=2;static{this.y=A.#s}get #g(){return this.#x}#m(){return this.#g}static t(o){return #x in o&&o.#m()}accessor=3;['c'+1](){}};class B extends A{constructor(...a){super(...a);this.z=super.constructor.name}static async*[Symbol.iterator](){}};A.t(new B(1));try{A.t({})}catch(e){};new (class extends Array{})(3).map(x=>x);new (class extends Error{})('m').stack;new (class extends Promise{})(r=>r(1)).then(x=>x);class C{constructor(){return Object(1)}}new C;Reflect.construct(A,[],B)
//---
const a=new Uint8Array([3,1,2]);a.sort((x,y)=>x-y);a.map(x=>x*2);a.subarray(1).set([1]);a.toReversed();a.with(0,1);new Float64Array(a.buffer.slice(0,0));new DataView(a.buffer).setUint8(0,1);Uint8Array.from({length:3},(_,i)=>i);a.toHex();a.toBase64();Uint8Array.fromBase64('AAEC');new BigInt64Array(2).fill(1n);const rb=new ArrayBuffer(4,{maxByteLength:8});const v=new Uint8Array(rb);rb.resize(8);v.length;rb.transfer(4);Atomics.add(new Int32Array(2),0,1);structuredClone=0
//---
const x=123456789012345678901234567890n;(x*x/7n**5n%1000007n).toString(36);BigInt.asUintN(65,-x);x<<70n>>3n;BigInt('0x'+'f'.repeat(50));(-x).toLocaleString();x==1.5;x<1e30;[3n,1n,2].sort();try{x>>>0n}catch(e){};BigInt.asIntN(8,255n)
//---
new Date(2020,1,30,25).toString();Date.parse('Jan 2 2020 10:00 PM (x) GMT+0100');new Date('2020-01-02T03:04:05.678Z').toISOString();new Date(NaN)+'';new Date(0).toLocaleString();Date.UTC(1,2);new Date(8.64e15+1).getTime();JSON.stringify(new Date(0));new Date(0)[Symbol.toPrimitive]('number')
//---
var {a,b:{c=1,...d}={},...e}={a:1,b:{x:2,y:3},f:4};const [g,,h=3,...i]=[1,2,undefined,4,5];function f({a}={a:1},[b]=[2],...r){return arguments.length+a+b+r.length}f();f({a:3},[4],5,6);for(const [k,v] of Object.entries({a:1}))k+v;label:for(;;){for(;;)break label}switch(3){case 1:default:case 2:}try{throw 1}catch{}finally{};`a${1}b${{}}`;String.raw`\n${1}`;(x=>y=>z=>x+y+z)(1)(2)(3);a??=1;d?.x?.y;void 0;typeof zz;with({q:1})q
//---
{using r={[Symbol.dispose](){}}}(async()=>{await using r={async[Symbol.asyncDispose](){throw 1}}})().catch(e=>e+'');const ds=new DisposableStack;ds.defer(()=>0);ds.use({[Symbol.dispose](){throw 2}});ds.adopt(1,()=>{throw 3});try{ds.dispose()}catch(e){e.error+e.suppressed+e.stack}
//---
Iterator.from({next(){return{done:this.i>3,value:this.i=(this.i||0)+1}}}).map(x=>x).filter(x=>x).take(2).drop(1).flatMap(x=>[x,x]).toArray();Iterator.concat([1],[2]).toArray();[1,2].values().reduce((a,b)=>a+b);Iterator.zip([[1],[2]]).toArray();Iterator.zipKeyed({a:[1],b:[2]}).toArray();Array.fromAsync([1,Promise.resolve(2)]).then(x=>x)
//---
const a=[5,3,,1];a.sort();a.splice(1,1,7,8,9);a.flat();[[1,[2]]].flat(9);a.concat([1],{length:1,0:2,[Symbol.isConcatSpreadable]:true});a.copyWithin(0,1);try{a.toSorted((x,y)=>{throw 1}).length}catch{}
//---
eval('var ev=1;let el=2;function ef(){return ev+el}ef()');new Function('a','b=1','...c','return a+b')(1);(0,eval)('var gv=1;const gc=2;function gf(){}');try{eval('let gv2;let gv2')}catch(e){e.stack};try{new Function('a b')}catch(e){};try{(0,eval)('let gc')}catch(e){e.message};with({x:1}){eval('var x=2;y=3')}
//---
function r(){return r()+1}try{r()}catch(e){e.stack}try{[].reduce((a,b)=>a)}catch(e){}try{null.x.y}catch(e){e.message}try{undefined.f()}catch(e){}try{({}).a.b.c()}catch(e){e.message}try{x1y}catch(e){}try{const c=1;c=2}catch(e){}try{let[a]=1}catch(e){e.message}try{let{a}=null}catch(e){e.message}try{new(()=>1)}catch(e){e.message}try{({}).x()}catch(e){e.message}try{[...1]}catch(e){}try{class Q{constructor(){this.x}}Q()}catch(e){}
//---
const s='x'.repeat(300)+'é'+'\u{1f600}'.repeat(20);s.slice(10,290).slice(5).toUpperCase().padEnd(400,'ab').split('').reverse().join('').normalize('NFC').at(-1);let q='';for(let i=0;i<200;i++)q+=i+'é';q.length+q.indexOf('19')+encodeURIComponent(q).length+decodeURI('%C3%A9')+escape(q).length+unescape('%u1234%41');isWellFormed='\ud800'.toWellFormed();'abc'.localeCompare('abd');Symbol.for('k'+1).description;Symbol('d').toString();({[Symbol('p')]:1})
//---
Object.groupBy([1,2,3],x=>x%2?'a':'b');Object.defineProperties({},{a:{get(){return 1},configurable:true},b:{value:2}});Object.freeze([1,{a:1}]);Object.assign({},'ab',{x:1},null);Object.getOwnPropertyDescriptors(class{static x=1});Object.setPrototypeOf({},{a:1}).a;const o={get a(){return 1},set a(v){},__proto__:{b:1},'c-d':1,5:1};for(const k in o)delete o[k];Object.entries(o);Reflect.ownKeys(o);({}).__defineGetter__('x',()=>1);o.__lookupGetter__('a');Object.seal(o);Object.is(1,1)
//---
class P{};for(let i=0;i<30;i++){const o=new P;for(let j=0;j<i;j++)o['p'+j]=j;for(let j=0;j<i;j+=2)delete o['p'+j]}const f=function(){return f.caller};f();(function(a,b){arguments[0]=2;a=3;return arguments.length+[...arguments].join()})(1);globalThis.nv=1;delete globalThis.nv;Error.captureStackTrace({});Error.stackTraceLimit=0;new Error().stack;setTimeout(()=>{throw 1});queueMicrotask?.(()=>{throw new Error('u')})
//---
//module
import {f,c,ns} from 'm1';import d,{x} from 'm2';export {x};f()+c+ns.x;import('m3').then(m=>m.y);import('m4').catch(e=>e.stack);import('m5').catch(e=>e.stack);import('m6').catch(e=>e.stack);import('zz').catch(e=>e.stack);import.meta;
//---
//modulecode
import {f,c,ns} from 'm1';import d,{x} from 'm2';export {x};export * from 'm3';const t=s=>s;export function g(a){return t`q${a}w`.raw[0]+f()+c+ns.x}g(1);import('m4').catch(e=>e.stack);await 0;import.meta;
//---
//modulecode
import 'zz'
//---
//module
import 'm5'
//---
//module
import 'm6'
//---
//module
import 'm4'
//---
//module
import 'zz';
//---
//module
export let a=1;export function f(){return import('m1')};const m=await f();m.f();export default 5
//---
//bytecode
class A{#x=1;static #s=2;static{this.y=A.#s}get #g(){return this.#x}#m(){return this.#g}static t(o){return #x in o&&o.#m()}accessor=3;['c'+1](){}};class B extends A{constructor(...a){super(...a);this.z=super.constructor.name}static async*[Symbol.iterator](){}};A.t(new B(1));try{A.t({})}catch(e){};new (class extends Array{})(3).map(x=>x);new (class extends Error{})('m').stack;new (class extends Promise{})(r=>r(1)).then(x=>x);class C{constructor(){return Object(1)}}new C;Reflect.construct(A,[],B)
//---
//bytecode
new Date(2020,1,30,25).toString();Date.parse('Jan 2 2020 10:00 PM (x) GMT+0100');new Date('2020-01-02T03:04:05.678Z').toISOString();new Date(NaN)+'';new Date(0).toLocaleString();Date.UTC(1,2);new Date(8.64e15+1).getTime();JSON.stringify(new Date(0));new Date(0)[Symbol.toPrimitive]('number')
//---
//bytecode
async function f(n){await null;if(!n)throw new Error('deep');await f(n-1)}f(3).catch(e=>e.stack);Promise.all([f(1),f(2)]).catch(e=>e.stack);Promise.any([Promise.reject(1)]).catch(e=>e.errors+e.stack)
//---
//bytecode
const p=new Proxy(function(){},{get(t,k,r){return Reflect.get(t,k,r)},has:()=>true,ownKeys:()=>['a','prototype','length','name'],getOwnPropertyDescriptor:(t,k)=>k=='a'?{value:1,configurable:true,enumerable:true}:Reflect.getOwnPropertyDescriptor(t,k),apply:(t,h,a)=>a.length,construct:(t,a)=>({a}),defineProperty:()=>true,set:()=>true,deleteProperty:()=>true,getPrototypeOf:()=>null});p(1,2);new p(1);for(const k in p)k;Object.keys(p);({...p});p.x=1;delete p.x;'q' in p;const r=Proxy.revocable({},{});r.revoke();try{r.proxy.x}catch(e){e.message}
//---
//bytecode
var big=12345678901234567890n,re=/a(b)/gi,tpl=x=>x`a${1}b`;class Z{#p=1;static q=2;m(){return this.#p}};tpl((a,b)=>a.raw[0]+b);async function*g(a=1,{b}={}){yield a}new Z().m()+'é\u{1f600}'
//---
const w=new WeakMap,a=[];for(let i=0;i<9;i++){const o={};a.push(o);w.set(o,i)}for(const o of a)w.get(o);w.delete(a[0]);a.length=2;w.has(a[1])
//---
const s=new WeakSet,o={},f=()=>1;s.add(o);s.add(f);s.add([1]);const y=Symbol('x');s.add(y);s.delete(y);const r=new WeakRef(o);r.deref();new WeakRef(y)
//---
const F=new FinalizationRegistry(()=>{});let o={};F.register(o,1,o);F.register([1],{});F.unregister(o);F.register(Symbol('q'),2);o=null
//---
const v=JSON.parse('[[1.5,2.5],[1,2,3,4,5],{"a":1,"b":[],"c":{}},[]]');v[0].x=1;v[0].y=2;v[0].z=3;delete v[0].x;v[1].length=2;Object.freeze(v[1]);v[3].q=1
//---
class S extends Array{constructor(...a){super(...a);this.k=1}}const s=new S(1,2,3);s.push(4);s.map(x=>x);Object.setPrototypeOf([1],null);const p=Object.create([1]);p.a=1
//---
const t=new Float32Array(3);t.e=1;t.f=2;t.g=3;const b=t.buffer;b.z=1;new DataView(b).w=2;new Uint8Array([1,2]).slice(1);globalThis.z=JSON.parse(JSON.stringify({t:[...t]}))
//---
const a=[1,2];Object.defineProperty(a,'5',{get(){return 1}});a.sort();const c=[...a,...a];c.concat(a);Object.assign({},a);({...a});a.p0=1;for(let i=0;i<12;i++)a['p'+i]=i;for(let i=0;i<12;i++)delete a['p'+i]
//---
const f=(a,b)=>0,g=function(){},o={m(){},1(){},['x'+1]:()=>1,[Symbol('s')]:function(){}};f.length;g.prototype.x=1;f.z=1;delete g.name;g.name;Object.defineProperty(f,'name',{value:'q'});o.m.name;Object.freeze(o.m);Object.getOwnPropertyNames(o.x1);Object.setPrototypeOf(o[1],null);o[1].name;class A{static name(){}k(){}}class B extends A{};new B().k.name;f.bind().name
