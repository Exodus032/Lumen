// Own members of every interface object both browsers may have:
// `Interface.prototype.member` and `Interface.member` (static).
function run() {
  const seen = new Set(KNOWN.map(k => k.split('.')[0]));
  for (let o = globalThis; o; o = Object.getPrototypeOf(o)) for (const k of Object.getOwnPropertyNames(o)) seen.add(k);
  // (Members of interfaces that live in lazily loaded parts.)
  const el = document.getElementById('work');
  void [el.style, el.classList, document.styleSheets, navigator.userAgent, performance.now(), document.fonts];
  const skip = ['length', 'name', 'prototype', 'arguments', 'caller', 'constructor'];
  for (const name of [...seen].sort()) {
    if (!/^(webkit)?[A-Z]/.test(name)) continue;
    const C = globalThis[name];
    if (typeof C !== 'function') continue;
    const own = (o, prefix) => { for (const k of Object.getOwnPropertyNames(o)) if (!skip.includes(k)) results.push([prefix + k, 1]); };
    // A member counts wherever the chain holds it: which prototype carries it
    // is a separate question.
    if (C.prototype && typeof C.prototype === 'object') {
      own(C.prototype, `${name}.`);
      for (const k of KNOWN) if (k.startsWith(`${name}.`) && k.slice(name.length + 1) in C.prototype) results.push([k, 1]);
    }
    own(C, `${name}::`);
  }
  for (const k of KNOWN) if (k.startsWith('window.') && k.slice(7) in globalThis) results.push([k, 1]);
  for (const k of Object.getOwnPropertyNames(globalThis)) if (/^[a-z]/.test(k)) results.push([`window.${k}`, 1]);
}
