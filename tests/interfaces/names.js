// Global names of interface objects and namespaces (capitalized), plus the
// lazily resolved ones a `has` lookup finds.
function run() {
  const seen = new Set();
  for (let o = globalThis; o; o = Object.getPrototypeOf(o)) for (const k of Object.getOwnPropertyNames(o)) seen.add(k);
  for (const k of KNOWN) if (k in globalThis) seen.add(k);
  for (const k of [...seen].sort()) if (/^(webkit)?[A-Z]/.test(k) && globalThis[k] !== undefined) results.push([k, typeof globalThis[k]]);
}
