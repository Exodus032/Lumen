// Shared event logger for the popup/button interaction tests.
window.__log = [];
function __desc(t) {
  if (!t) return 'null';
  if (t === window) return 'window';
  if (t === document) return 'document';
  if (t.nodeType === 3) t = t.parentNode;
  if (t.id) return '#' + t.id;
  const tag = (t.localName || t.nodeName || '?').toLowerCase();
  const cls = typeof t.className === 'string' && t.className ? '.' + t.className.trim().split(/\s+/)[0] : '';
  return tag + cls;
}
function L(msg) { __log.push(msg); }
for (const type of ['pointerdown', 'mousedown', 'focusin', 'focusout', 'pointerup', 'mouseup', 'click', 'dblclick', 'change', 'submit', 'close', 'cancel']) {
  window.addEventListener(type, e => {
    let t = e.composedPath ? e.composedPath()[0] : e.target;
    L(type + '@' + __desc(t));
  }, true);
}
document.addEventListener('toggle', e => L('toggle@' + __desc(e.target) + ':' + e.newState), true);
// Point in viewport CSS px inside the element matching `sel` (fractions of its box).
window.__pt = (sel, fx = 0.5, fy = 0.5) => {
  let el = null;
  for (const part of sel.split(' >>> ')) el = el ? (el.shadowRoot || el).querySelector(part) : document.querySelector(part);
  if (!el) return null;
  const r = el.getBoundingClientRect();
  return [Math.round(r.left + r.width * fx), Math.round(r.top + r.height * fy)];
};
window.__state = () => JSON.stringify(__log);
