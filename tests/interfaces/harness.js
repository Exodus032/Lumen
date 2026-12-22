// Shared by every case table: `t(label, fn)` records the value of `fn()` or
// the error it throws.
const results = [];
function show(v) {
  if (v === undefined) return 'undefined';
  if (typeof v === 'number') return Object.is(v, -0) ? '-0' : String(v);
  if (typeof v === 'string' || typeof v === 'boolean' || v === null) return v;
  return JSON.stringify(v);
}
function failure(e) {
  return `${e instanceof DOMException ? 'DOMException ' : ''}${e && e.name}: ${e && e.message}`;
}
function t(label, fn) {
  let v;
  try { v = show(fn()); } catch (e) { v = failure(e); }
  results.push([label, v]);
}
