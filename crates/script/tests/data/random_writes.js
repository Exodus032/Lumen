// Random writes to the tree, the same ones for the same seed, in an empty
// document. The answer is what each of them did, a line each: two engines, or
// one on its short and on its long ways, have to say the same.
// `how`: `slow`: an observer that hears nothing keeps the short ways off;
// `custom`: with a custom element; `hoard`: what is made is never let go.
function randomWrites(seed, steps, how) {
  'use strict';
  let state = (seed * 2654435761 | 0) || 1;
  const random = n => {
    state ^= state << 13; state ^= state >>> 17; state ^= state << 5;
    return (state >>> 0) % n;
  };
  const one = list => list[random(list.length)];
  const log = [];
  let said = [], depth = 0;
  // Numbers for nodes in the order they are met.
  const numbers = new WeakMap();
  let last = 0;
  const number = n => {
    if (n === null || n === undefined) return '-';
    if (n === window) return 'W';
    if (n === document) return 'D';
    if (!numbers.has(n)) numbers.set(n, ++last);
    return numbers.get(n) + (n.nodeType === 3 ? 't' : n.nodeType === 8 ? 'c' : n.nodeType === 11 ? 'f' : n.localName);
  };
  const show = n => number(n) + (n.nodeType === 1 ? n.outerHTML : n.nodeType === 11 ? `[${[...n.childNodes].map(show)}]` : JSON.stringify(n.data));

  const root = document.createElement('div');
  root.id = 'root';
  document.body.textContent = '';
  document.body.append(root);
  let nodes = [root];
  const kept = [];
  if (how.slow) new MutationObserver(() => {}).observe(document.createElement('div'), { childList: true });

  if (how.custom) {
    customElements.define('x-a', class extends HTMLElement {
      static observedAttributes = ['class', 'style', 'id'];
      constructor() { super(); this.made = true; }
      connectedCallback() {
        said.push(`in ${number(this)}`);
        const what = this.getAttribute('title');
        if (what === 't0') this.remove();
        if (what === 't1') this.textContent = 'connected';
        if (what === 't2' && this.parentNode) this.parentNode.append('after');
      }
      disconnectedCallback() { said.push(`out ${number(this)}`); if (this.getAttribute('title') === 't3') this.className = 'gone'; }
      attributeChangedCallback(name, old, now) { said.push(`${number(this)}.${name} ${old} ${now}`); }
    });
  }
  const TAGS = ['div', 'p', 'span', 'b', 'ul', 'li', 'input', 'a', 'section', 'template', 'button', how.custom ? 'x-a' : 'i'];
  const WORDS = ['', 'one', 'two words', ' ', '<&">', '\u00e4\u00f6', '\ud83d\ude00', 'x'.repeat(300), 'line\nline', '7'];
  const MARKUP = ['', 'plain', '<b>1</b><i>2</i>', '<p>a<p>b', 'x<!--c-->y', '<ul><li>1<li title=t1>2</ul>', '<input value=v>', '&amp;&lt;', '<div class="a b"><span style="left: 1px">s</span></div>', how.custom ? '<x-a class=m>q</x-a>' : '<em id=m>q</em>'];
  const TOKENS = ['a', 'b', 'c', 'dd', '', 'a b', 'e\tf', null, 7];
  const PROPERTIES = ['width', 'left', 'opacity', 'color', 'transform', 'marginTop', 'margin', 'zIndex', 'display', 'nonsense'];
  const NAMES = ['width', 'left', 'opacity', 'color', 'margin', '--x', 'Z-INDEX', 'nonsense'];
  const VALUES = ['', '1px', '12.50px', '-0.25px', '50%', '0.3333333', '1', 'red', 'none', 'block', 'translate(1px, 2px)', 'rotate(45deg)', '1px 2px', 'inherit', 'bad value', ' 3px ', null, 5, '1px;left:2px', 'calc(1px + 2%)'];
  const ATTRIBUTES = ['title', 'id', 'class', 'data-a', 'TITLE', 'style', 'hidden', 'bad name'];
  const TYPES = ['x', 'y', 'foo'];

  // Any node: one we hold, or one found on a walk from there.
  const pick = () => {
    let n = one(nodes);
    for (let i = random(4); i > 0; i--) {
      const next = one([n.firstChild, n.lastChild, n.nextSibling, n.parentNode]);
      if (next && next !== document && next !== document.body && next !== document.documentElement) n = next;
    }
    return n;
  };
  const element = () => { for (let i = 0; i < 9; i++) { const n = pick(); if (n.nodeType === 1) return n; } return root; };
  const keep = n => { if (how.hoard) kept.push(n, n.textContent); if (n) nodes.push(n); return n; };
  const make = () => {
    const k = random(8);
    const n = k < 5 ? document.createElement(one(TAGS)) : k < 6 ? document.createTextNode(one(WORDS)) : k < 7 ? document.createComment(one(WORDS)) : document.createDocumentFragment();
    if (k < 5 && random(3) === 0) n.setAttribute('title', 't' + random(5));
    if (k === 7) n.append('f', document.createElement(one(TAGS)));
    return keep(n);
  };

  // The places of the properties that are looked up: always the same code.
  const gets = [o => o.q0, o => o.q1, o => o.q2];
  const sets = [(o, v) => { o.q0 = v; }, (o, v) => { o.q1 = v; }, (o, v) => { o.q2 = v; }];
  const PROTOTYPES = [Node.prototype, EventTarget.prototype, Element.prototype, HTMLElement.prototype, HTMLDivElement.prototype, Object.prototype, CharacterData.prototype];

  const listeners = [];
  const listener = () => {
    const what = random(9), target = pick(), id = listeners.length;
    const f = function (e) {
      said.push(`L${id} ${e.type} at ${number(this)} ${e.eventPhase} of ${number(e.target)} path ${e.composedPath().length}${e.defaultPrevented ? ' no' : ''}`);
      if (depth > 3) return;
      depth++;
      try {
        if (what === 0) target.remove();
        else if (what === 1) target.textContent = 'heard';
        else if (what === 2) e.stopPropagation();
        else if (what === 3) e.stopImmediatePropagation();
        else if (what === 4) e.preventDefault();
        else if (what === 5) target.addEventListener(e.type, f, { once: true });
        else if (what === 6) this.removeEventListener(e.type, f);
        else if (what === 7) root.append(target);
        else if (listeners.length < 40) target.dispatchEvent(new Event(one(TYPES), { bubbles: true }));
      } catch (error) { said.push(error.name); } finally { depth--; }
    };
    listeners.push(f);
    return f;
  };

  let observer = null, range = null;
  const watch = () => { const o = new MutationObserver(() => {}); o.observe(root, { childList: true, subtree: true, attributes: true, characterData: true, attributeOldValue: true, characterDataOldValue: true }); return o; };
  const record = r => `${r.type} ${number(r.target)} ${r.attributeName || ''} ${r.oldValue === null ? '' : r.oldValue.slice(0, 40)} +${[...r.addedNodes].map(number)} -${[...r.removedNodes].map(number)} ${number(r.previousSibling)} ${number(r.nextSibling)}`;

  const OPERATIONS = {
    make() { return show(make()); },
    append() { const p = pick(), n = random(2) ? make() : pick(); p.appendChild(n); return `${number(n)} in ${number(p)}`; },
    appendRoot() { const n = make(); root.appendChild(n); return number(n); },
    insert() { const p = pick(), n = random(2) ? make() : pick(), r = one([p.firstChild, p.lastChild, null, pick()]); p.insertBefore(n, r); return `${number(n)} in ${number(p)} before ${number(r)}`; },
    remove() { const n = pick(); if (n === root) return 'root'; n.remove(); return number(n); },
    removeChild() { const p = pick(), c = one([p.firstChild, p.lastChild, pick()]); if (c === root) return 'root'; p.removeChild(c); return number(c); },
    replace() { const p = pick(), c = p.firstChild, n = make(); p.replaceChild(n, c); return number(n); },
    replaceWith() { const n = pick(); if (n === root || !n.replaceWith) return ''; const m = make(); n.replaceWith(m, 'r'); return number(m); },
    appendMany() { const p = pick(); p.append(make(), 'text', pick()); return number(p); },
    clone() { const n = pick().cloneNode(random(2) === 0); keep(n); return show(n); },
    text() { const n = pick(), v = one(WORDS); n.textContent = v; return number(n); },
    textRow() { const n = element(); for (let i = 0; i < 5; i++) n.textContent = i % 2 ? 'x' : 'y' + i; const held = n.firstChild; n.textContent = 'end'; return `${held && held.data} ${held === n.firstChild} ${n.textContent}`; },
    data() { const n = pick(); if (!('data' in n)) return ''; n.data = one(WORDS); return n.data; },
    html() { const n = element(); n.innerHTML = one(MARKUP); return n.innerHTML; },
    split() { const n = pick(); return n.nodeType === 3 ? show(keep(n.splitText(random(4)))) : ''; },
    normalize() { const n = pick(); n.normalize(); return show(n); },
    attribute() { const n = element(), name = one(ATTRIBUTES); n.setAttribute(name, name === 'title' ? 't' + random(5) : one(WORDS)); return show(n.cloneNode()); },
    unattribute() { const n = element(); n.removeAttribute(one(ATTRIBUTES)); return n.getAttributeNames().join(); },
    className() { const n = element(); n.className = one([' a  b', 'c', '', 'a a b']); return n.getAttribute('class'); },
    dataset() { const n = element(); n.dataset[one(['a', 'bC', 'd-e'])] = one(WORDS); return n.getAttributeNames().join(); },
    classAdd() { const n = element(), a = one(TOKENS); if (random(2)) n.classList.add(a); else n.classList.add(a, one(TOKENS)); return n.className; },
    classRemove() { const n = element(), a = one(TOKENS); if (random(2)) n.classList.remove(a); else n.classList.remove(a, one(TOKENS)); return `${n.getAttribute('class')} ${n.classList.length}`; },
    classToggle() { const n = element(), a = one(TOKENS); const r = random(2) ? n.classList.toggle(a) : n.classList.toggle(a, one([true, false, 0, 1, undefined])); return `${r} ${n.getAttribute('class')} ${n.classList.contains(a)}`; },
    style() { const n = element(); if (!n.style) return ''; for (let i = random(4); i >= 0; i--) n.style[one(PROPERTIES)] = one(VALUES); return n.getAttribute('style'); },
    styleTwo() { const a = element(), b = element(), p = one(PROPERTIES), v = one(VALUES); a.style[p] = v; b.style[p] = v; a.style.left = random(99) / 8 + 'px'; return `${a.getAttribute('style')} | ${b.getAttribute('style')}`; },
    styleSet() { const n = element(); n.style.setProperty(one(NAMES), one(VALUES), one(['', 'important', undefined, 'wrong'])); return n.getAttribute('style'); },
    styleText() { const n = element(); if (random(2)) n.style.cssText = one(['', 'left: 1px; color: red', 'margin: 1px 2px', 'width:1px;width:2px']); else n.style.removeProperty(one(NAMES)); return `${n.getAttribute('style')} ${n.style.length} ${n.style.left}`; },
    listen() { const n = pick(); n.addEventListener(one(TYPES), listener(), one([undefined, true, false, { once: true }, { capture: true, once: true }, { passive: true }])); return number(n); },
    unlisten() { const n = pick(); if (listeners.length) n.removeEventListener(one(TYPES), one(listeners), random(2) === 0); return number(n); },
    dispatch() { const n = pick(), e = new Event(one(TYPES), one([undefined, { bubbles: true }, { bubbles: true, cancelable: true }, { cancelable: true }])); const r = n.dispatchEvent(e); return `${r} ${e.defaultPrevented} ${number(e.target)} ${e.composedPath().length}`; },
    dispatchAgain() { const n = pick(), e = new CustomEvent(one(TYPES), { bubbles: true, detail: 3 }); n.dispatchEvent(e); pick().dispatchEvent(e); return `${e.detail} ${e.eventPhase}`; },
    focus() { const n = element(); n.tabIndex = -1; n.focus(); return number(document.activeElement); },
    blur() { document.activeElement.blur(); return number(document.activeElement); },
    observe() { if (observer) { const r = observer.takeRecords().map(record); observer.disconnect(); observer = null; return r.join('\n  '); } observer = watch(); return 'on'; },
    range() { if (range) { const r = `${number(range.startContainer)} ${range.startOffset} ${number(range.endContainer)} ${range.endOffset}`; if (random(2)) range = null; return r; } range = document.createRange(); range.selectNodeContents(pick()); return 'made'; },
    expando() { const n = pick(); const r = n.mine; n.mine = number(n); return `${r} ${n.mine}`; },
    forget() { nodes = [root, ...nodes.filter(() => random(3) === 0)]; for (let i = random(400); i > 0; i--) document.createElement('b').textContent = 'garbage'; return nodes.length; },
    throws() { one([() => root.appendChild(document), () => pick().appendChild(null), () => root.insertBefore(make(), document), () => document.createElement('a b'), () => root.classList.add(''), () => { throw new RangeError('own'); }])(); return 'nothing'; },
    define() {
      const p = one(PROTOTYPES), k = 'q' + random(3);
      const d = one([() => ({ value: 'v' + random(9), writable: true }), () => ({ value: 'fixed' }), () => ({ get() { return 'got ' + number(this); } }), () => ({ set(v) { said.push(`set ${v}`); }, get() { return 1; } }), () => ({ set(v) { said.push(`only set ${v}`); } })])();
      Object.defineProperty(p, k, { ...d, configurable: true });
      return `${PROTOTYPES.indexOf(p)} ${k}`;
    },
    undefine() { const p = one(PROTOTYPES), k = 'q' + random(3); return delete p[k]; },
    look() { const i = random(3), all = [pick(), root, pick(), document, [], {}, 'text']; return all.map(o => { try { return gets[i](o); } catch (e) { return e.name; } }).join(); },
    put() { const i = random(3), o = one([pick(), root, document, {}]); sets[i](o, random(9)); const own = Object.hasOwn(o, 'q' + i); if (own && random(2)) delete o['q' + i]; return `${own} ${gets[i](o)}`; },
    frozen() { const n = document.createElement('i'), i = random(3); Object.preventExtensions(n); try { sets[i](n, 1); return Object.hasOwn(n, 'q' + i); } catch (e) { return e.name; } },
  };
  const names = Object.keys(OPERATIONS);

  for (let step = 0; step < steps; step++) {
    const name = one(names);
    let line;
    said = [];
    try { line = String(OPERATIONS[name]()); } catch (e) { line = `! ${e.name}`; }
    log.push(`${step} ${name}: ${line}${said.length ? `\n  ${said.join('\n  ')}` : ''}`);
    if (step % 40 === 39) log.push(show(root));
    if (nodes.length > 60) nodes = [root, ...nodes.slice(-30)];
    // (It would only grow.)
    if (root.outerHTML.length > 20000) { root.textContent = ''; log.push('emptied'); }
  }
  for (const p of PROTOTYPES) for (const k of ['q0', 'q1', 'q2']) delete p[k];
  if (observer) { log.push(...observer.takeRecords().map(record)); observer.disconnect(); }
  log.push(show(root), ...nodes.map(show));
  return log;
}
