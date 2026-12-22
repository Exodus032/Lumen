// The builtins `messaging.js` relies on, evaluated before any page script
// runs: the chunk itself loads on first use, when a page may have replaced
// them. Nothing here is looked up on a prototype later.
'use strict';
(() => {
const { getOwnPropertyDescriptor: gopd, getPrototypeOf, setPrototypeOf } = Object;
const getter = (proto, key) => gopd(proto, key).get;
// The methods of a prototype, as one for the chunk's own objects.
const only = (proto, names) => { const o = { __proto__: null }; for (const k of names) o[k] = proto[k]; return o; };
const U8 = Uint8Array, typed = getPrototypeOf(U8.prototype), view = DataView.prototype;
const classes = (...list) => { const o = { __proto__: null }; for (const C of list) o[C.name] = C; return o; };
return {
  __proto__: null,
  apply: Reflect.apply, stringify: JSON.stringify, parse: JSON.parse,
  defineProperty: Object.defineProperty, getOwnPropertySymbols: Object.getOwnPropertySymbols,
  getPrototypeOf, setPrototypeOf, hasOwn: Object.hasOwn, keys: Object.keys, freeze: Object.freeze, create: Object.create,
  isArray: Array.isArray, isView: ArrayBuffer.isView, isError: Error.isError,
  objectProto: Object.prototype, objectToString: Object.prototype.toString, functionToString: Function.prototype.toString,
  push: Array.prototype.push, slice: String.prototype.slice, indexOf: String.prototype.indexOf,
  description: getter(Symbol.prototype, 'description'), iterator: Symbol.iterator, toStringTag: Symbol.toStringTag,
  Map, Set, Date, RegExp, Object, String, BigInt, TypeError, Error, Promise, DataView, DOMException, U8,
  then: Promise.prototype.then,
  mapProto: only(Map.prototype, ['get', 'set', 'has', 'delete']),
  mapEach: Map.prototype.forEach, mapSet: Map.prototype.set, setEach: Set.prototype.forEach, setAdd: Set.prototype.add,
  // Platform brand checks: they see through `Symbol.toStringTag` and work on
  // objects of other realms, which `instanceof` does not.
  brands: {
    __proto__: null,
    Map: getter(Map.prototype, 'size'), Set: getter(Set.prototype, 'size'), Date: Date.prototype.getTime,
    RegExp: getter(RegExp.prototype, 'source'), ArrayBuffer: getter(ArrayBuffer.prototype, 'byteLength'),
    Number: Number.prototype.valueOf, String: String.prototype.valueOf, Boolean: Boolean.prototype.valueOf, BigInt: BigInt.prototype.valueOf,
  },
  flags: getter(RegExp.prototype, 'flags'), exceptionName: getter(DOMException.prototype, 'name'),
  viewName: getter(typed, Symbol.toStringTag),
  typedParts: [getter(typed, 'buffer'), getter(typed, 'byteOffset'), getter(typed, 'length')],
  dataParts: [getter(view, 'buffer'), getter(view, 'byteOffset'), getter(view, 'byteLength')],
  views: classes(DataView, Int8Array, U8, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array, Float32Array, Float64Array, BigInt64Array, BigUint64Array, ...(typeof Float16Array === 'function' ? [Float16Array] : [])),
  errors: classes(Error, EvalError, RangeError, ReferenceError, SyntaxError, TypeError, URIError),
};
})()
