'use strict';
// A = this origin, B = the other one.
const A = location.origin, B = A.includes('127.0.0.1') ? A.replace('127.0.0.1', 'localhost') : A.replace('localhost', '127.0.0.1');
const LOG = [];
const show = v => v === undefined ? 'undefined' : v === null ? 'null' : typeof v === 'function' ? 'function' : typeof v === 'object' ? JSON.stringify(v) : `${typeof v === 'string' ? '' : typeof v + ' '}${v}`;
const clean = s => s.replaceAll(A, 'A').replaceAll(B, 'B');
// Record what `f` gives or throws.
const L = (label, f) => {
  let text;
  try { text = show(typeof f === 'function' ? f() : f); }
  catch (e) { text = `${e.name}: ${e.message}${e.name === 'SecurityError' ? ` ${e.constructor === DOMException} ${e.code}` : ''}`; }
  LOG.push(clean(`${label} = ${text}`));
};
const sleep = ms => new Promise(r => setTimeout(r, ms));
const until = async (f, ms = 4000) => {
  for (const end = Date.now() + ms; Date.now() < end; await sleep(20)) { try { if (f()) return true; } catch (_) {} }
  LOG.push('timed out: ' + f);
  return false;
};
const reads = (w, k) => { try { return w[k]; } catch (_) { return undefined; } };
const loaded = w => until(() => w.document.readyState === 'complete' && w.location.href !== 'about:blank');
const isCross = w => until(() => { try { w.document; return false; } catch (_) { return true; } });
const message = (from = null) => new Promise(r => addEventListener('message', function on(e) { if (from && e.source !== from) return; removeEventListener('message', on); r(e); }));
const child = (js, more = '', at = A) => `${at}/child.html?js=${encodeURIComponent(js)}${more}#run`;
const frame = (src, doc = document, more = {}) => new Promise(r => { const f = doc.createElement('iframe'); Object.assign(f, more); if (more.box !== undefined) f.setAttribute('sandbox', more.box); f.onload = () => r(f); f.src = src; doc.body.append(f); });
// The runner clicks into top-level window `n` (0: this one, then in the order they opened; -1: the last one): opening a window takes a gesture each.
const click = (n = 0, w = window) => new Promise(r => { w.document.addEventListener('click', r, { once: true, capture: true }); need(n); });
const need = n => fetch(`${A}/need`, { method: 'POST', body: String(n) });
const S = {};
addEventListener('DOMContentLoaded', () => {
  const name = location.search.slice(1);
  let started = false;
  document.getElementById('go').onclick = async () => {
    if (started) return;
    started = true;
    try { await S[name](); } catch (e) { LOG.push(`FAILED ${e.name}: ${e.message}`); }
    await fetch(`${A}/log?${name}`, { method: 'POST', body: LOG.join('\n') });
  };
});
