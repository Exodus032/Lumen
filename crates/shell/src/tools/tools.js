'use strict';
// The page of the developer tools (`shell/src/tools.rs`). `lumenTools` leads to
// the tab they look at: `ask(session, method, params)` one way, answers and
// events (`on`) the other. Everything shown comes from a page nobody trusts:
// it is only ever put into text and attributes, never into markup.
(() => {
const line = window.lumenTools;
if (!line) return; // (Someone typed the address into a tab.)
const $ = id => document.getElementById(id);
const h = (tag, name, ...kids) => {
  const e = document.createElement(tag);
  if (name) e.className = name;
  for (const kid of kids) if (kid != null) e.append(kid);
  return e;
};
const icon = name => {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  const use = document.createElementNS('http://www.w3.org/2000/svg', 'use');
  use.setAttribute('href', '#i-' + name);
  svg.append(use);
  return svg;
};
const click = (e, f) => { e.addEventListener('click', f); return e; };
const plural = (n, one, more) => `${n} ${n === 1 ? one : more}`;

// --- the line to the tab ----------------------------------------------------
let last = 0;
const waits = new Map(), on = {};
const ask = (to, method, params = {}) => new Promise((ok, no) => {
  waits.set(++last, { ok, no });
  line.send({ do: 'send', to, message: { id: last, method, params } });
});
// For what may fail because the page has moved on.
const tell = (to, method, params) => ask(to, method, params).catch(() => {});
line.got = m => {
  if (m.command) return command(m.command);
  if (m.place) return setPlace(m.place);
  const { from, message } = m;
  if (message.method) { if (on[message.method]) on[message.method](from, message.params || {}); return; }
  const wait = waits.get(message.id);
  if (!wait) return;
  waits.delete(message.id);
  if (message.error) wait.no(new Error(message.error.message));
  else wait.ok(message.result || {});
};

// The documents of the tab: { id, parent, url, owner: node, root: node }.
const sessions = new Map();
// The elements that frames are in, by session: a frame in another process may
// be heard of before or after the page around it has named its element.
const owners = new Map();
let top = null;
on['Target.attachedToTarget'] = (_, p) => {
  if (p.parentId == null && top !== null && top !== p.sessionId) command('reset'); // (It goes on in another process.)
  if (!sessions.has(p.sessionId)) sessions.set(p.sessionId, { id: p.sessionId, parent: p.parentId, url: p.url, owner: owners.get(p.sessionId) || null, root: null });
  if (p.parentId == null) {
    top = p.sessionId;
    network.settings();
    elements.load();
  }
  consoles.contexts();
};
on['Target.detachedFromTarget'] = (_, p) => { sessions.delete(p.sessionId); owners.delete(p.sessionId); consoles.contexts(); };
on['Page.frameNavigated'] = (from, p) => {
  const session = sessions.get(from);
  if (session) session.url = p.url;
  if (from === top && p.new) { network.navigated(); consoles.navigated(p.url); }
  consoles.contexts();
};

// --- the frame around the views ---------------------------------------------
const views = {};
let shown = '';
function show(name) {
  if (name === shown) return;
  shown = name;
  for (const tab of document.querySelectorAll('[data-view]')) {
    tab.classList.toggle('on', tab.dataset.view === name);
    tab.setAttribute('aria-selected', tab.dataset.view === name);
    $(tab.dataset.view).hidden = tab.dataset.view !== name;
  }
  if (views[name].shown) views[name].shown();
}
for (const tab of document.querySelectorAll('[data-view]')) click(tab, () => show(tab.dataset.view));
let place = 'right';
function setPlace(now) {
  place = now;
  document.body.className = now;
  const other = now === 'right' ? 'bottom' : 'right';
  const button = $('dock');
  button.title = other === 'bottom' ? 'Dock at the bottom' : 'Dock at the right';
  button.setAttribute('aria-label', button.title);
  button.firstChild.firstChild.setAttribute('href', other === 'bottom' ? '#i-bottom' : '#i-side');
}
click($('dock'), () => line.send({ do: 'place', place: place === 'right' ? 'bottom' : 'right' }));
click($('close'), () => line.send({ do: 'close' }));
const copy = text => line.send({ do: 'copy', text });

let picking = false;
function pick(wanted) {
  picking = wanted;
  $('pick').classList.toggle('on', wanted);
  for (const id of sessions.keys()) tell(id, 'Overlay.setInspectMode', { mode: wanted ? 'searchForNode' : 'none' });
}
click($('pick'), () => pick(!picking));
on['Overlay.inspectModeCanceled'] = () => pick(false);
on['Overlay.inspectNodeRequested'] = async (from, p) => {
  pick(false);
  show('elements');
  await elements.reveal(from, p.backendNodeId);
  $('tree').focus();
};
function command(name) {
  if (name === 'pick') { show('elements'); pick(!picking); }
  if (name === 'elements') show('elements');
  if (name === 'console') { show('console'); $('code').focus(); }
  if (name === 'reset') { sessions.clear(); owners.clear(); waits.clear(); top = null; elements.forget(); consoles.contexts(); }
}
addEventListener('keydown', e => {
  if (e.key === 'Escape' && !$('menu').hidden) { closeMenu(); e.preventDefault(); return; }
  if (e.key === 'Escape' && picking) { pick(false); e.preventDefault(); return; }
  if (e.ctrlKey && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'f') { views[shown].find(); e.preventDefault(); }
  if (e.ctrlKey && !e.shiftKey && !e.altKey && e.key.toLowerCase() === 'l' && views[shown].clear) { views[shown].clear(); e.preventDefault(); }
});

// A menu at (x, y): [text, action, marked] or null for a line.
let menuFrom = null;
function menu(x, y, items) {
  const box = $('menu');
  menuFrom = document.activeElement;
  box.replaceChildren(...items.map(item => {
    if (!item) return h('hr');
    const button = h('button', item[2] ? 'on' : '', item[0]);
    button.setAttribute('role', 'menuitem');
    return click(button, () => { closeMenu(); item[1](); });
  }));
  box.hidden = false;
  box.style.left = Math.max(4, Math.min(x, innerWidth - box.offsetWidth - 4)) + 'px';
  box.style.top = Math.max(4, Math.min(y, innerHeight - box.offsetHeight - 4)) + 'px';
  box.querySelector('button').focus();
}
function closeMenu() { $('menu').hidden = true; if (menuFrom) menuFrom.focus(); }
const under = (button, items) => { const r = button.getBoundingClientRect(); menu(r.left, r.bottom + 4, items); };
addEventListener('mousedown', e => { if (!$('menu').hidden && !$('menu').contains(e.target)) { menuFrom = null; closeMenu(); } }, true);
$('menu').addEventListener('keydown', e => {
  const buttons = [...$('menu').querySelectorAll('button')], at = buttons.indexOf(document.activeElement);
  const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
  if (step) { buttons[(at + step + buttons.length) % buttons.length].focus(); e.preventDefault(); }
});

// Text that is changed in place: `done(text)` with Enter or by leaving,
// `undone()` with Escape; `live(text)` at every change; `next(back)` with Tab.
function edit(where, text, { done, undone, live, next, step, long }) {
  const input = h(long ? 'textarea' : 'input', 'edit');
  input.value = text;
  input.spellcheck = false;
  const fit = () => { if (!long) input.style.width = Math.max(2, input.value.length + 1) + 'ch'; };
  fit();
  where.replaceChildren(input);
  input.focus();
  input.select();
  let over = false;
  const end = (keep, after) => {
    if (over) return;
    over = true;
    // (What is drawn next may take its place.)
    input.classList.remove('edit');
    if (keep) done(input.value); else undone();
    if (after) after();
  };
  input.addEventListener('input', () => { fit(); if (live) live(input.value); });
  input.addEventListener('blur', () => end(true));
  input.addEventListener('keydown', e => {
    e.stopPropagation();
    if (e.key === 'Escape') { e.preventDefault(); end(false); }
    else if (e.key === 'Enter' && (!long || e.ctrlKey)) { e.preventDefault(); end(true, next && (() => next(false))); }
    else if (e.key === 'Tab' && next) { e.preventDefault(); end(true, () => next(e.shiftKey)); }
    else if (step && (e.key === 'ArrowUp' || e.key === 'ArrowDown')) {
      const by = (e.key === 'ArrowUp' ? 1 : -1) * (e.shiftKey ? 10 : e.altKey ? 0.1 : 1);
      const at = input.selectionStart;
      for (const m of input.value.matchAll(/-?(?:\d+\.?\d*|\.\d+)/g)) {
        if (at < m.index || at > m.index + m[0].length) continue;
        const number = String(+(parseFloat(m[0]) + by).toFixed(3));
        input.value = input.value.slice(0, m.index) + number + input.value.slice(m.index + m[0].length);
        input.setSelectionRange(m.index, m.index + number.length);
        fit();
        live(input.value);
        break;
      }
      e.preventDefault();
    }
  });
  for (const type of ['click', 'dblclick', 'mousedown']) input.addEventListener(type, e => e.stopPropagation());
  return input;
}

// --- elements ---------------------------------------------------------------
const elements = views.elements = (() => {
  const tree = $('tree');
  const nodes = new Map();
  let selected = null, loading = null;
  const key = (s, id) => s + ':' + id;

  function make(s, json, parent) {
    const node = {
      s, id: json.nodeId, type: json.nodeType, parent, name: json.localName || json.nodeName,
      value: json.nodeValue, attributes: [], frame: json.frameId, badge: json.badge || '',
      pseudos: (json.pseudoElements || []).map(p => p.pseudoType), shadow: json.shadowRootType,
      count: json.childNodeCount || 0, children: null, open: false, box: null, row: null, kids: null,
    };
    node.attributes = pairs(json.attributes);
    nodes.set(key(s, node.id), node);
    if (json.children) node.children = json.children.map(c => make(s, c, node));
    return node;
  }
  const pairs = list => { const out = []; for (let i = 0; i < (list || []).length; i += 2) out.push([list[i], list[i + 1]]); return out; };
  function drop(node) {
    nodes.delete(key(node.s, node.id));
    for (const child of node.children || []) drop(child);
  }
  const onlyText = n => n.children && n.children.length === 1 && n.children[0].type === 3 && !n.pseudos.length && n.children[0].value.length < 200;
  const hasKids = n => n.frame != null || (n.count > 0 || n.pseudos.length > 0) && !onlyText(n);

  function rowOf(node) {
    const row = h('div', 'row');
    let deep = 0;
    for (let up = node.parent; up; up = up.parent) deep++;
    node.deep = deep;
    row.style.setProperty('--deep', deep);
    row.setAttribute('role', 'treeitem');
    if (hasKids(node)) {
      const twist = h('span', 'twist', icon('right'));
      twist.addEventListener('mousedown', e => { e.stopPropagation(); e.preventDefault(); toggle(node); });
      row.append(twist);
      row.setAttribute('aria-expanded', node.open);
    }
    if (node.type === 1) {
      row.append(h('span', 'tag', '<' + node.name));
      for (const [name, value] of node.attributes) {
        const one = h('span', 'pair', h('span', 'attr', name));
        if (value !== '') one.append('="', h('span', 'string', value.length > 500 ? value.slice(0, 500) + '…' : value), '"');
        one.addEventListener('dblclick', e => { e.stopPropagation(); editAttribute(node, one, name, value); });
        row.append(' ', one);
      }
      row.append(h('span', 'tag', '>'));
      if (onlyText(node)) {
        const text = h('span', '', node.children[0].value);
        text.addEventListener('dblclick', e => { e.stopPropagation(); editText(node.children[0], text); });
        row.append(text, h('span', 'tag', `</${node.name}>`));
      } else if (!node.open && hasKids(node)) row.append(h('span', 'quiet', '…'), h('span', 'tag', `</${node.name}>`));
      if (node.badge) row.append(h('span', 'badge', node.badge));
    } else if (node.type === 3) {
      const text = h('span', '', node.value.trim());
      text.addEventListener('dblclick', e => { e.stopPropagation(); editText(node, text); });
      row.append(text);
    } else if (node.type === 8) row.append(h('span', 'quiet', `<!--${node.value}-->`));
    else if (node.type === 10) row.append(h('span', 'quiet', `<!DOCTYPE ${node.name}>`));
    else if (node.type === 9) row.append(h('span', 'quiet', '#document'));
    else row.append(h('span', 'quiet', node.shadow ? `#shadow-root (${node.shadow})` : '#fragment'));
    row.addEventListener('mousedown', e => { if (e.button !== 1) select(node); });
    if (hasKids(node)) row.addEventListener('dblclick', () => toggle(node));
    row.addEventListener('mouseenter', () => { if (node.type !== 9 && node.type !== 11) tell(node.s, 'Overlay.highlightNode', { nodeId: node.id }); });
    row.addEventListener('mouseleave', () => tell(node.s, 'Overlay.hideHighlight'));
    row.addEventListener('contextmenu', e => { e.preventDefault(); select(node); nodeMenu(node, e.clientX, e.clientY); });
    if (node === selected) row.classList.add('on');
    return row;
  }
  function draw(node) {
    const box = h('div', node.open ? 'open' : '');
    node.row = rowOf(node);
    box.append(node.row);
    if (node.open) {
      node.kids = h('div', '');
      for (const child of node.children || []) node.kids.append(draw(child));
      for (const name of node.pseudos) {
        const row = h('div', 'row quiet', '::' + name);
        row.style.setProperty('--deep', node.deep + 1);
        node.kids[name === 'before' ? 'prepend' : 'append'](row);
      }
      box.append(node.kids);
      if (node.type === 1) {
        const end = h('div', 'row', h('span', 'tag', `</${node.name}>`));
        end.style.setProperty('--deep', node.deep);
        end.addEventListener('mousedown', () => select(node));
        box.append(end);
      }
    }
    node.box = box;
    return box;
  }
  // Draw `node` again where it is, unless something in it is being edited.
  function redraw(node) {
    const old = node.box;
    if (!old || !old.isConnected || old.querySelector('.edit')) return;
    old.replaceWith(draw(node));
  }
  // Its own line only: what is below keeps its place.
  function redrawRow(node, changed) {
    const old = node.row;
    if (!old || !old.isConnected || old.querySelector('.edit')) return;
    node.row = rowOf(node);
    if (changed) node.row.classList.add('changed');
    old.replaceWith(node.row);
  }
  async function toggle(node, open = !node.open) {
    if (node.open === open || !hasKids(node)) return;
    node.open = open;
    if (open && node.frame != null && !(node.children || []).length) {
      const root = await load(node.frame).catch(() => null);
      if (root) { root.parent = node; node.children = [root]; }
    } else if (open && !node.children) {
      await tell(node.s, 'DOM.requestChildNodes', { nodeId: node.id, depth: 1 });
    }
    redraw(node);
  }
  // The document of session `s` as far as it is known.
  function load(s) {
    const session = sessions.get(s);
    if (!session) return Promise.reject(new Error('The frame is gone'));
    session.loading ??= ask(s, 'DOM.getDocument', { depth: s === top ? 3 : 2 }).then(r => (session.root = make(s, r.root, session.owner)));
    return session.loading;
  }
  async function loadTop() {
    const s = top, root = await load(s).catch(() => null);
    if (!root || s !== top) return;
    root.open = true;
    const html = (root.children || []).find(n => n.type === 1);
    if (html) html.open = true;
    const body = html && (html.children || []).find(n => n.name === 'body');
    tree.replaceChildren(draw(root));
    if (body) { select(body); toggle(body, true); }
  }
  function forget(s) {
    for (const [k, node] of nodes) if (s === undefined || node.s === s) nodes.delete(k);
    for (const session of sessions.values()) if (s === undefined || session.id === s) session.root = session.loading = null;
    if (selected && !nodes.has(key(selected.s, selected.id))) { selected = null; styles.none(); crumbs(); }
  }

  function select(node, scroll) {
    if (selected && selected.row) selected.row.classList.remove('on');
    selected = node;
    if (node.row) {
      node.row.classList.add('on');
      if (scroll) node.row.scrollIntoView({ block: 'center' });
    }
    crumbs();
    styles.show(node);
  }
  async function reveal(s, id) {
    if (s !== top) {
      const session = sessions.get(s);
      if (!session) return;
      await load(s).catch(() => {});
      // (The frames around it first.)
      if (session.owner) { await reveal(session.owner.s, session.owner.id); await toggle(session.owner, true); }
    } else await load(s).catch(() => {});
    await tell(s, 'DOM.pushNode', { nodeId: id });
    const node = nodes.get(key(s, id));
    if (!node) return;
    const path = [];
    for (let up = node.parent; up; up = up.parent) path.unshift(up);
    for (const up of path) if (!up.open) { up.open = true; if (up.box) redraw(up); }
    if (!node.row || !node.row.isConnected) { const above = path.find(p => p.box && p.box.isConnected); if (above) redraw(above); }
    select(node, true);
  }
  const shortName = n => {
    const of = name => (n.attributes.find(a => a[0] === name) || [])[1];
    const id = of('id'), classes = (of('class') || '').trim().split(/\s+/).filter(Boolean);
    return n.type === 1 ? n.name + (id ? '#' + id : '') + classes.slice(0, 2).map(c => '.' + c).join('') : n.type === 11 ? '#shadow-root' : n.type === 9 ? '#document' : '#text';
  };
  function crumbs() {
    const list = [];
    for (let n = selected; n; n = n.parent) if (n.type === 1 || n.type === 11) {
      const button = h('button', n === selected ? 'on' : '', shortName(n));
      list.unshift(click(button, () => select(n, true)));
    }
    $('crumbs').replaceChildren(h('div', '', ...list));
  }

  // Changes.
  const known = (s, id) => nodes.get(key(s, id));
  const stale = node => { if (selected && (node === selected || node === selected.parent)) styles.soon(); };
  on['DOM.setChildNodes'] = (s, p) => {
    const node = known(s, p.parentId);
    if (!node) return;
    for (const child of node.children || []) drop(child);
    node.children = p.nodes.map(c => make(s, c, node));
    node.count = node.children.length;
    if (node.open) redraw(node);
  };
  on['DOM.childNodeInserted'] = (s, p) => {
    const node = known(s, p.parentNodeId);
    if (!node) return;
    const child = make(s, p.node, node);
    if (node.children) {
      const at = p.previousNodeId ? node.children.findIndex(c => c.id === p.previousNodeId) + 1 : 0;
      node.children.splice(at, 0, child);
      node.count = node.children.length;
    }
    redraw(node);
  };
  on['DOM.childNodeRemoved'] = (s, p) => {
    const node = known(s, p.parentNodeId), child = known(s, p.nodeId);
    if (!node || !child) return;
    if (node.children) { node.children = node.children.filter(c => c !== child); node.count = node.children.length; }
    drop(child);
    let gone = selected;
    while (gone && gone !== child) gone = gone.parent;
    redraw(node);
    if (gone) select(node);
  };
  on['DOM.childNodeCountUpdated'] = (s, p) => { const node = known(s, p.nodeId); if (node) { node.count = p.childNodeCount; redrawRow(node); } };
  on['DOM.attributesUpdated'] = (s, p) => {
    const node = known(s, p.nodeId);
    if (!node) return;
    node.attributes = pairs(p.attributes);
    redrawRow(node, true);
    if (node === selected) crumbs();
    stale(node);
  };
  on['DOM.characterDataModified'] = (s, p) => {
    const node = known(s, p.nodeId);
    if (!node) return;
    node.value = p.characterData;
    redrawRow(node.parent && onlyText(node.parent) ? node.parent : node, true);
  };
  on['DOM.badgesUpdated'] = (s, p) => { for (const { nodeId, badge } of p.nodes) { const node = known(s, nodeId); if (node) { node.badge = badge; redrawRow(node); } } };
  on['DOM.documentUpdated'] = s => {
    forget(s);
    if (s === top) loadTop();
    else { const session = sessions.get(s), owner = session && session.owner; if (owner) { owner.children = null; if (owner.open) { owner.open = false; toggle(owner, true); } } }
  };
  on['DOM.frameOwner'] = async (s, p) => {
    await tell(s, 'DOM.pushNode', { nodeId: p.nodeId });
    const node = known(s, p.nodeId);
    if (!node) return;
    node.frame = p.frameId;
    owners.set(p.frameId, node);
    const session = sessions.get(p.frameId);
    if (session) session.owner = node;
    redrawRow(node);
  };
  on['CSS.changed'] = s => { if (selected && selected.s === s) styles.soon(); };

  // Editing.
  const attributeText = (name, value) => value === '' ? name : `${name}="${value.replaceAll('"', '&quot;')}"`;
  function editAttribute(node, where, name, value) {
    edit(where, attributeText(name, value), {
      done: text => tell(node.s, 'DOM.setAttributesAsText', { nodeId: node.id, name, text }).then(() => redrawRow(node)),
      undone: () => redrawRow(node),
    });
  }
  function addAttribute(node) {
    const where = h('span');
    const tag = node.row.querySelectorAll('.tag')[1];
    tag.before(' ', where);
    editAttribute(node, where, '', '');
  }
  function editText(node, where) {
    const again = () => redrawRow(node.parent && onlyText(node.parent) ? node.parent : node);
    edit(where, node.value, { done: value => tell(node.s, 'DOM.setNodeValue', { nodeId: node.id, value }).then(again), undone: again });
  }
  async function editMarkup(node) {
    const { outerHTML } = await ask(node.s, 'DOM.getOuterHTML', { nodeId: node.id });
    const where = h('div', 'row');
    where.style.setProperty('--deep', node.deep);
    node.box.replaceChildren(where);
    edit(where, outerHTML, {
      long: true,
      done: async text => {
        const r = text === outerHTML ? null : await tell(node.s, 'DOM.setOuterHTML', { nodeId: node.id, outerHTML: text });
        if (r && r.nodeId) reveal(node.s, r.nodeId); else redraw(node);
      },
      undone: () => redraw(node),
    }).setSelectionRange(0, 0);
  }
  const remove = node => tell(node.s, 'DOM.removeNode', { nodeId: node.id });
  function selectorOf(node) {
    const parts = [];
    for (let n = node; n && n.type === 1; n = n.parent) {
      const id = (n.attributes.find(a => a[0] === 'id') || [])[1];
      if (id) { parts.unshift('#' + CSS.escape(id)); break; }
      const alike = ((n.parent && n.parent.children) || []).filter(c => c.type === 1);
      const same = alike.filter(c => c.name === n.name);
      parts.unshift(CSS.escape(n.name) + (same.length > 1 ? `:nth-child(${alike.indexOf(n) + 1})` : ''));
    }
    return parts.join(' > ');
  }
  function nodeMenu(node, x, y) {
    const element = node.type === 1;
    const items = [];
    if (element) items.push(['Add attribute', () => addAttribute(node)]);
    if (element) items.push(['Edit as HTML', () => editMarkup(node)]);
    if (element || node.type === 3 || node.type === 8) items.push(['Delete', () => remove(node)], null);
    if (element) items.push(['Copy selector', () => copy(selectorOf(node))]);
    items.push(['Copy HTML', async () => copy((await ask(node.s, 'DOM.getOuterHTML', { nodeId: node.id })).outerHTML)]);
    if (element) items.push(null, ['Scroll into view', () => tell(node.s, 'DOM.scrollIntoViewIfNeeded', { nodeId: node.id })]);
    if (element) items.push(['Use in console', () => { show('console'); consoles.run('$0'); $('code').focus(); }]);
    menu(x, y, items);
  }

  // Keys.
  const visible = () => {
    const out = [], walk = n => { out.push(n); if (n.open) for (const c of n.children || []) walk(c); };
    const root = sessions.get(top);
    if (root && root.root) walk(root.root);
    return out;
  };
  tree.addEventListener('keydown', e => {
    if (!selected || e.ctrlKey || e.altKey) return;
    const list = visible(), at = list.indexOf(selected);
    const go = n => { if (n) { select(n); n.row.scrollIntoView({ block: 'nearest' }); } };
    if (e.key === 'ArrowDown') go(list[at + 1]);
    else if (e.key === 'ArrowUp') go(list[at - 1]);
    else if (e.key === 'ArrowRight') { if (selected.open) go(list[at + 1]); else toggle(selected, true); }
    else if (e.key === 'ArrowLeft') { if (selected.open) toggle(selected, false); else go(selected.parent); }
    else if (e.key === 'Delete') remove(selected);
    else if (e.key === 'F2' && selected.type === 1) editMarkup(selected);
    else if (e.key === 'Enter' && selected.type === 1) {
      const first = selected.row.querySelector('.pair');
      if (first) editAttribute(selected, first, ...selected.attributes[0]); else addAttribute(selected);
    } else return;
    e.preventDefault();
  });
  tree.addEventListener('focus', () => { if (!selected) { const first = visible()[0]; if (first) select(first); } });

  // Search.
  let search = null, at = -1, typed = 0;
  const input = $('find-text');
  async function find(text) {
    const mine = ++typed;
    if (search) tell(search.s, 'DOM.discardSearchResults', { searchId: search.searchId });
    search = null;
    at = -1;
    $('find-count').textContent = '';
    if (!text || top === null) return;
    const found = await ask(top, 'DOM.performSearch', { query: text }).catch(() => null);
    if (!found || mine !== typed) return;
    search = { s: top, ...found };
    $('find-count').textContent = found.resultCount ? '' : 'None';
    if (found.resultCount) goto(1);
  }
  async function goto(step) {
    if (!search || !search.resultCount) return;
    at = (at + step + search.resultCount) % search.resultCount;
    $('find-count').textContent = `${at + 1} of ${search.resultCount}`;
    const { nodeIds } = await ask(search.s, 'DOM.getSearchResults', { searchId: search.searchId, fromIndex: at, toIndex: at + 1 });
    if (nodeIds[0]) reveal(search.s, nodeIds[0]);
  }
  input.addEventListener('input', () => find(input.value.trim()));
  input.addEventListener('keydown', e => {
    if (e.key === 'Enter') { goto(e.shiftKey ? -1 : 1); e.preventDefault(); }
    if (e.key === 'Escape') { endFind(); e.preventDefault(); }
  });
  const endFind = () => { $('find').hidden = true; find(''); tree.focus(); };
  click($('find-up'), () => goto(-1));
  click($('find-down'), () => goto(1));
  click($('find-close'), endFind);

  return {
    load: loadTop, reveal, get selected() { return selected; },
    forget() { forget(); tree.replaceChildren(); },
    find() { $('find').hidden = false; input.focus(); input.select(); },
  };
})();

// --- styles -----------------------------------------------------------------
const INHERITED = new Set(('azimuth border-collapse border-spacing caption-side caret-color color color-scheme cursor direction empty-cells font-family font-feature-settings font-kerning font-optical-sizing font-size font-size-adjust font-stretch font-style font-variant font-variant-alternates font-variant-caps font-variant-east-asian font-variant-ligatures font-variant-numeric font-variation-settings font-weight hyphens image-rendering letter-spacing line-break line-height list-style-image list-style-position list-style-type orphans overflow-wrap paint-order pointer-events quotes tab-size text-align text-align-last text-indent text-shadow text-transform text-underline-offset text-underline-position text-wrap-mode text-wrap-style visibility white-space-collapse widows word-break word-spacing writing-mode fill stroke stroke-width').split(' '));
const COLOUR = /#[0-9a-f]{3,8}\b|\b(?:rgba?|hsla?|hwb|lab|lch|oklab|oklch|color)\([^()]*\)|\b[a-z]{3,}\b/gi;
const PLAIN = new Set(['inherit', 'initial', 'unset', 'revert', 'auto', 'none', 'normal']);

const styles = (() => {
  let node = null, asked = 0, pane = 'styles', timer = 0, seen = '', used = new Set();
  const box = $('styles'), computed = $('computed'), filter = $('style-filter');
  const passes = d => { const f = filter.value.trim().toLowerCase(); return !f || `${d.name}: ${d.value}`.toLowerCase().includes(f); };
  const longs = d => d.longhandProperties ? d.longhandProperties.map(l => l.name) : [d.name];
  const editing = () => box.querySelector('.edit');

  function none(text = 'Select an element to see its styles') {
    node = null;
    seen = '';
    box.replaceChildren(h('div', 'empty', text));
    computed.replaceChildren(h('div', 'empty', text));
    $('state-row').hidden = true;
  }
  function select(now) {
    if (now.type !== 1) { none(); return; }
    if (now !== node) {
      if (!node) computed.replaceChildren();
      node = now;
      seen = '';
      box.scrollTop = 0;
      drawStates();
    }
    refresh();
  }
  // Something changed: look again soon, not at every picture of an animation.
  function soon() { if (!timer && node) timer = setTimeout(() => { timer = 0; if (!editing() && shown === 'elements') refresh(); }, 250); }
  async function refresh() {
    const mine = ++asked, of = node;
    if (!of) return;
    const what = { nodeId: of.id };
    const matched = await ask(of.s, 'CSS.getMatchedStylesForNode', what).catch(() => null);
    if (mine !== asked || of !== node || !matched) return;
    if (pane === 'computed') {
      const [values, model, fonts] = await Promise.all([
        ask(of.s, 'CSS.getComputedStyleForNode', what).catch(() => ({ computedStyle: [] })),
        ask(of.s, 'DOM.getBoxModel', what).catch(() => null),
        ask(of.s, 'CSS.getPlatformFontsForNode', what).catch(() => ({ fonts: [] })),
      ]);
      if (mine !== asked || of !== node) return;
      settle(matched);
      drawComputed(values.computedStyle, model && model.model, fonts.fonts);
      return;
    }
    const now = JSON.stringify(matched);
    if (now === seen || editing()) return;
    seen = now;
    drawStyles(matched);
  }

  // Which declarations count, strongest rule last.
  function settle(matched) {
    used = new Set();
    const block = (style, rule, found) => ({ style: style || { cssProperties: [] }, rule, found });
    const blocksOf = (inline, rules) => [...(rules || []).map(m => block(m.rule.style, m.rule, m)), ...(inline ? [block(inline)] : [])];
    const win = (blocks, inherits, taken) => {
      const winners = new Map();
      for (const b of blocks) for (const d of b.style.cssProperties) {
        d.wins = false;
        if (d.disabled || !d.parsedOk) continue;
        const weight = d.important ? b.rule && b.rule.origin === 'user-agent' ? 3 : 2 : 1;
        for (const l of longs(d)) {
          if (inherits && !INHERITED.has(l) && !l.startsWith('--')) continue;
          const now = winners.get(l);
          if (!now || weight >= now.weight) winners.set(l, { d, weight });
        }
      }
      for (const [l, { d }] of winners) if (!taken.has(l)) { d.wins = true; taken.add(l); }
    };
    const taken = new Set();
    const own = blocksOf(matched.inlineStyle, matched.matchedCSSRules);
    win(own, false, taken);
    const above = (matched.inherited || []).map(a => {
      const blocks = blocksOf(a.inlineStyle, a.matchedCSSRules);
      win(blocks, true, taken);
      const kept = blocks.map(b => ({ ...b, style: { ...b.style, cssProperties: b.style.cssProperties.filter(d => longs(d).some(l => INHERITED.has(l) || l.startsWith('--'))) } }));
      return { node: a.nodeId, blocks: kept.filter(b => b.style.cssProperties.length) };
    }).filter(a => a.blocks.length);
    for (const l of taken) used.add(l);
    const pseudos = (matched.pseudoElements || []).map(p => { const blocks = blocksOf(null, p.matches); win(blocks, false, new Set()); return { name: p.pseudoType, blocks }; });
    return { own, above, pseudos };
  }
  // The rules shown now.
  let lastBlocks = [];
  function drawStyles(matched) {
    lastBlocks = [];
    const { own, above, pseudos } = settle(matched);
    const out = [];
    const add = blocks => { for (const b of [...blocks].reverse()) { const rule = drawRule(b); if (rule) out.push(rule); } };
    add(own);
    // (The browser has rules for `::backdrop` and others of every element.)
    for (const p of pseudos.filter(p => p.blocks.some(b => b.rule.origin !== 'user-agent'))) { out.push(h('div', 'group', `Pseudo-element ::${p.name}`)); add(p.blocks); }
    for (const a of above) {
      const name = click(h('button', '', nameOf(a.node)), () => elements.reveal(node.s, a.node));
      const at = out.length;
      add(a.blocks);
      if (out.length > at) out.splice(at, 0, h('div', 'group', 'Inherited from ', name));
    }
    for (const k of matched.cssKeyframesRules || []) {
      out.push(h('div', 'group', `@keyframes ${k.animationName.text}`));
      for (const frame of k.keyframes) { for (const d of frame.style.cssProperties) d.wins = true; const rule = drawRule({ style: frame.style, title: frame.keyText.text }); if (rule) out.push(rule); }
    }
    const scroll = box.scrollTop;
    box.replaceChildren(...(out.length ? out : [h('div', 'empty', 'No property matches')]));
    box.scrollTop = scroll;
  }
  const nameOf = id => { let n = node; while (n && n.id !== id) n = n.parent; return n ? n.name + n.attributes.filter(a => a[0] === 'class').map(a => a[1].trim().split(/\s+/).filter(Boolean).slice(0, 2).map(c => '.' + c).join('')).join('') : 'parent'; };

  function drawRule(b) {
    const { style, rule, found, title } = b, id = style.styleSheetId;
    const wanted = style.cssProperties.filter(passes);
    if (filter.value.trim() && !wanted.length) return null;
    lastBlocks.push(b);
    const out = h('div', 'rule' + (id ? ' can' : ''));
    if (rule) for (const [list, word] of [[rule.layers, '@layer'], [rule.supports, '@supports'], [rule.containerQueries, '@container'], [rule.media, '@media'], [rule.scopes, '@scope']]) {
      for (const part of list || []) out.append(h('div', 'around', `${word} ${part.text}`));
    }
    for (const outer of (rule && rule.nestingSelectors || []).slice().reverse()) out.append(h('div', 'around', outer + ' {'));
    const selector = h('span', '');
    if (rule) {
      const matching = new Set(found.matchingSelectors);
      // (Of the browser's long lists only what is about this element.)
      const named = rule.selectorList.selectors.map((s, i) => [s.text, matching.has(i)]).filter(([, is]) => id || is);
      named.forEach(([text, is], i) => selector.append(i ? ', ' : '', h('span', is ? '' : 'quiet', text)));
      if (id) click(selector, () => edit(selector, rule.selectorList.text, {
        done: text => tell(node.s, 'CSS.setRuleSelector', { styleSheetId: id, range: rule.selectorRange, selector: text.trim() || rule.selectorList.text }).then(again),
        undone: again,
      }));
      const spec = found.specificity;
      selector.title = `Specificity ${spec.join(', ')}`;
    } else selector.append(title || 'element.style');
    out.append(h('div', 'top', h('span', 'selector', selector, ' {'), rule ? source(rule, id) : null));
    const list = h('div', '');
    for (const d of wanted) list.append(drawDecl(b, d));
    out.append(list);
    const end = h('div', '', '}');
    out.append(end);
    // (A click below the last one writes another.)
    if (id) out.addEventListener('click', e => { if (e.target === out || e.target === end || e.target === list) write(b, null, list); });
    b.list = list;
    return out;
  }
  function source(rule, id) {
    if (!id) return h('span', 'from', 'browser');
    const where = id[0], at = rule.selectorRange.startLine + 1;
    if (where === 's' && rule.ownerNode) return click(Object.assign(h('button', 'from', `<style>:${at}`), { title: 'Show the element' }), () => elements.reveal(node.s, rule.ownerNode));
    if (where === 't') return h('span', 'from', 'added here');
    if (where === 'c') return h('span', 'from', `script:${at}`);
    const url = rule.sourceURL || '', name = url.split(/[?#]/)[0].split('/').pop() || url;
    return Object.assign(h('span', 'from', `${name}:${at}`), { title: `${url}:${at}` });
  }
  function valueOf(d) {
    const out = h('span', 'value');
    let from = 0;
    for (const m of d.value.matchAll(COLOUR)) {
      if (d.value[m.index - 1] === '-' || d.value[m.index + m[0].length] === '-' || PLAIN.has(m[0].toLowerCase()) || !CSS.supports('color', m[0])) continue;
      const swatch = h('span', 'swatch');
      swatch.style.backgroundColor = m[0];
      out.append(d.value.slice(from, m.index), swatch);
      from = m.index;
    }
    out.append(d.value.slice(from));
    return out;
  }
  function drawDecl(b, d) {
    const can = b.style.styleSheetId && d.range;
    const out = h('div', 'decl' + (d.disabled ? ' off' : !d.parsedOk ? ' wrong' : d.wins ? '' : ' lost'));
    if (!d.parsedOk && !d.disabled) out.title = CSS.supports(d.name, 'inherit') ? 'The value is not valid' : 'Unknown property';
    if (can) {
      const check = Object.assign(h('input'), { type: 'checkbox', checked: !d.disabled });
      check.setAttribute('aria-label', d.name);
      check.addEventListener('change', () => {
        const text = `${d.name}: ${d.value}${d.important ? ' !important' : ''};`;
        put(b, d.range, check.checked ? text : `/* ${text} */`).then(again);
      });
      out.append(check);
    }
    const name = h('span', 'prop', d.name), value = valueOf(d);
    out.append(name, ': ', value, ...(d.important ? [h('span', 'quiet', ' !important')] : []), ';');
    if (can) {
      click(name, () => write(b, d, out, 'name'));
      click(value, () => write(b, d, out, 'value'));
    }
    return out;
  }
  const put = (b, range, text) => tell(node.s, 'CSS.setStyleTexts', { edits: [{ styleSheetId: b.style.styleSheetId, range, text }] });
  const again = () => { seen = ''; return refresh(); };

  // Change declaration `d` of the block, or write a new one at its end; the
  // page follows every key.
  function write(b, d, where, start = 'name') {
    if (editing()) return;
    const line = d ? where : h('div', 'decl');
    if (!d) where.append(line);
    const before = { name: d ? d.name : '', value: d ? d.value + (d.important ? ' !important' : '') : '' };
    const now = { ...before };
    const end = b.style.range;
    const place = d ? { ...d.range } : { startLine: end.endLine, startColumn: end.endColumn, endLine: end.endLine, endColumn: end.endColumn };
    // (What stands before a new one may lack its `;`.)
    const lead = d ? '' : /[^;{}\s/*]\s*$/.test(b.style.cssText) ? '; ' : ' ';
    let queue = Promise.resolve(), sent = null;
    const send = text => {
      if (text === sent) return queue;
      sent = text;
      const range = { ...place };
      place.endLine = place.startLine;
      place.endColumn = place.startColumn + text.length;
      return (queue = queue.then(() => put(b, range, text)));
    };
    const text = () => { const name = now.name.trim(), value = now.value.trim().replace(/;$/, ''); return name && value ? `${lead}${name}: ${value};`.replace(/[\r\n]+/g, ' ') : ''; };
    const original = d ? d.text : '';
    const nameAt = h('span', 'prop', now.name), valueAt = h('span', 'value', now.value);
    line.replaceChildren(nameAt, ': ', valueAt, ';');
    const finish = () => (now.name === before.name && now.value === before.value ? send(sent === null ? null : original) : send(text())).then(again);
    const undo = () => { if (sent !== null) send(original); queue.then(again); };
    let going = false;
    const editName = () => edit(nameAt, now.name, {
      // `color: red` pasted or typed whole goes to both.
      live: t => { const m = /^([\w-]+)\s*:\s*(.*)$/s.exec(t); if (m) { going = true; now.name = m[1]; now.value = m[2]; nameAt.textContent = m[1]; going = false; editValue(); } },
      done: t => { if (going) return; now.name = t.trim(); if (!now.name) { now.value = ''; send('').then(again); } else nameAt.textContent = now.name; },
      undone: undo,
      next: back => { if (!now.name) return; if (back) finish(); else editValue(); },
    });
    const editValue = () => {
      const input = edit(valueAt, now.value, {
        step: true,
        live: t => { now.value = t; if (t.trim()) send(text()); },
        done: t => { now.value = t; if (!following) finish(); },
        undone: undo,
        next: back => { if (back) editName(); else finish().then(() => { if (now.name && now.value.trim()) after(b, d); }); },
      });
      if (!before.value && now.value) input.setSelectionRange(now.value.length, now.value.length);
    };
    let following = false;
    if (start === 'name') {
      editName();
      // (Leaving the name by a click elsewhere, not to the value, ends it.)
      nameAt.addEventListener('focusout', () => setTimeout(() => { if (!editing()) finish(); }));
    } else editValue();
  }
  // Enter behind a value goes on with the next declaration of the same rule.
  function after(b, d) {
    const rules = [...box.querySelectorAll('.rule')];
    const id = b.style.styleSheetId, range = b.rule && b.rule.selectorRange;
    const same = lastBlocks.find(x => x.style.styleSheetId === id && (!range || x.rule && x.rule.selectorRange.startLine === range.startLine && x.rule.selectorRange.startColumn === range.startColumn));
    if (!same || !same.list || !rules.length) return;
    const list = same.style.cssProperties, i = d ? list.findIndex(x => x.range && x.range.startLine === d.range.startLine && x.range.startColumn === d.range.startColumn) : -1;
    const next = i >= 0 ? list[i + 1] : null;
    if (next && same.list.children[i + 1]) write(same, next, same.list.children[i + 1]); else write(same, null, same.list);
  }

  click($('new-rule'), async () => {
    if (!node) return;
    showPane('styles');
    const id = (node.attributes.find(a => a[0] === 'id') || [])[1], names = ((node.attributes.find(a => a[0] === 'class') || [])[1] || '').trim().split(/\s+/).filter(Boolean);
    const selector = id ? '#' + CSS.escape(id) : names.length ? '.' + names.map(c => CSS.escape(c)).join('.') : node.name;
    const { styleSheetId } = await ask(node.s, 'CSS.createStyleSheet', { nodeId: node.id });
    await tell(node.s, 'CSS.addRule', { styleSheetId, ruleText: `${selector} { }` });
    filter.value = '';
    await again();
    const mine = lastBlocks.filter(b => b.style.styleSheetId === styleSheetId).pop();
    if (mine) write(mine, null, mine.list);
  });

  // States the element is held in.
  const STATES = ['hover', 'active', 'focus', 'focus-within', 'focus-visible', 'visited', 'target'];
  function drawStates() {
    node.held ??= new Set();
    $('states').classList.toggle('on', node.held.size > 0);
    $('state-row').replaceChildren(...STATES.map(name => {
      const check = Object.assign(h('input'), { type: 'checkbox', checked: node.held.has(name) });
      check.addEventListener('change', () => {
        if (check.checked) node.held.add(name); else node.held.delete(name);
        $('states').classList.toggle('on', node.held.size > 0);
        tell(node.s, 'CSS.forcePseudoState', { nodeId: node.id, forcedPseudoClasses: [...node.held] }).then(again);
      });
      return h('label', '', check, ':' + name);
    }));
  }
  click($('states'), () => { const row = $('state-row'); if (!node) return; row.hidden = !row.hidden; $('states').setAttribute('aria-expanded', !row.hidden); });

  // Computed values.
  let all = false;
  const px = v => v ? String(Math.round(v * 100) / 100) : '–';
  function drawBox(m) {
    const at = q => ({ l: q[0], t: q[1], r: q[4], b: q[5] });
    const [mg, bd, pd, ct] = [m.margin, m.border, m.padding, m.content].map(at);
    const ring = (name, title, o, i, inner) => h('div', 'box ' + name, h('i', '', title), h('b', 't', px(i.t - o.t)), h('b', '', px(i.l - o.l)), inner, h('b', '', px(o.r - i.r)), h('b', 'b', px(o.b - i.b)));
    const core = h('div', 'c', `${px(ct.r - ct.l)} × ${px(ct.b - ct.t)}`);
    const out = h('div', '', ring('m', 'margin', mg, bd, ring('o', 'border', bd, pd, ring('p', 'padding', pd, ct, core))));
    out.id = 'box';
    return out;
  }
  function drawComputed(values, model, fonts) {
    const wanted = values.filter(([name, value]) => (all || used.has(name) || /^(display|width|height)$/.test(name)) && passes({ name, value })).sort((a, b) => a[0] < b[0] ? -1 : 1);
    const check = Object.assign(h('input'), { type: 'checkbox', checked: all });
    check.addEventListener('change', () => { all = check.checked; refresh(); });
    const scroll = computed.scrollTop;
    computed.replaceChildren(
      ...(model ? [drawBox(model)] : []),
      h('label', 'check', check, 'Show all'),
      h('div', 'values', ...wanted.map(([name, value]) => h('div', '', h('span', 'prop', name), valueOf({ value, name })))),
      ...(fonts.length ? [h('div', 'group', 'Fonts drawn'), h('div', 'values', ...fonts.map(f => h('div', '', h('span', 'prop', f.familyName), h('span', 'value quiet', `${plural(f.glyphCount, 'glyph', 'glyphs')}${f.isCustomFont ? ', web font' : ''}`))))] : []),
    );
    computed.scrollTop = scroll;
  }
  function showPane(name) {
    pane = name;
    for (const tab of document.querySelectorAll('[data-pane]')) { tab.classList.toggle('on', tab.dataset.pane === name); tab.setAttribute('aria-selected', tab.dataset.pane === name); $(tab.dataset.pane).hidden = tab.dataset.pane !== name; }
    seen = '';
    refresh();
  }
  for (const tab of document.querySelectorAll('[data-pane]')) click(tab, () => showPane(tab.dataset.pane));
  filter.addEventListener('input', () => { seen = ''; refresh(); });
  none();
  showPane('styles');
  return { show: select, soon, none, refresh };
})();
views.elements.shown = () => styles.refresh();

// --- console ----------------------------------------------------------------
const consoles = views.console = (() => {
  const log = $('log'), code = $('code'), MOST = 2000;
  const LEVELS = [['error', 'Errors'], ['warning', 'Warnings'], ['log', 'Messages'], ['debug', 'Verbose']];
  const levels = new Set(['error', 'warning', 'log']);
  const kindOf = level => level === 'info' ? 'log' : level;
  let entries = [], context = null, errors = 0;

  // A value and, once opened, what is in it.
  function value(s, v) {
    if (v.objectId === undefined) return h('span', 'v-' + v.type, v.text);
    const button = h('button', '', icon('right'), h('span', 'text v-' + v.type, v.text));
    const out = h('div', 'object', button);
    let members = null;
    click(button, async () => {
      if (members) { members.hidden = out.classList.toggle('open') === false; return; }
      out.classList.add('open');
      members = h('div', 'members');
      out.append(members);
      const r = await ask(s, 'Runtime.getProperties', { objectId: v.objectId }).catch(e => ({ gone: e.message }));
      if (v.type === 'node') members.append(click(h('button', 'v-node', 'Show in Elements'), () => { show('elements'); elements.reveal(s, v.nodeId); }));
      if (r.gone) members.append(h('div', 'quiet', r.gone));
      for (const m of r.members || []) {
        const inner = value(s, m.value), row = h('div', m.quiet ? 'low' : '');
        if (inner.className === 'object') { inner.firstChild.children[1].prepend(h('span', m.quiet ? 'quiet' : 'name', m.name + ': ')); row.append(inner); }
        else row.append(h('span', 'name', m.name), ': ', inner);
        members.append(row);
      }
    });
    if (v.type === 'node') {
      button.addEventListener('mouseenter', () => tell(s, 'Overlay.highlightNode', { nodeId: v.nodeId }));
      button.addEventListener('mouseleave', () => tell(s, 'Overlay.hideHighlight'));
    }
    return out;
  }
  const fits = e => (e.kind === 'ran' || levels.has(e.kind)) && (!$('console-filter').value.trim() || (e.text + ' ' + (e.place || '')).toLowerCase().includes($('console-filter').value.trim().toLowerCase()));
  const short = place => { const m = /^(.*?)(:\d+)?$/.exec(place); return (m[1].split(/[?#]/)[0].split('/').pop() || m[1]) + (m[2] || ''); };
  function add(e, body) {
    const before = entries[entries.length - 1];
    if (before && before.kind === e.kind && e.kind !== 'ran' && before.text === e.text && before.place === e.place && !before.values && !body) {
      before.times++;
      before.count.hidden = false;
      before.count.textContent = before.times;
      if (e.kind === 'error') badge(1);
      return before;
    }
    const sign = { error: 'error', warning: 'warning' }[e.kind];
    e.times = 1;
    e.count = h('span', 'times');
    e.count.hidden = true;
    e.said = h('div', 'said', body || e.text);
    e.row = h('div', 'entry ' + e.kind, sign ? icon(sign) : h('span', 'sign', e.sign || ''), e.count, e.said);
    if (e.place) place(e);
    e.row.hidden = !fits(e);
    const end = log.scrollHeight - log.scrollTop - log.clientHeight < 24;
    if (!entries.length) log.replaceChildren();
    entries.push(e);
    log.append(e.row);
    if (entries.length > MOST) entries.shift().row.remove();
    if (end) log.scrollTop = log.scrollHeight;
    if (e.kind === 'error') badge(1);
    return e;
  }
  const place = e => { const at = h('span', 'place', short(e.place)); at.title = e.place; e.row.append(at); };
  const badge = more => { errors = more ? errors + more : 0; $('errors').textContent = errors || ''; };
  function clear() {
    entries = [];
    badge(0);
    for (const id of sessions.keys()) tell(id, 'Runtime.release');
    log.replaceChildren(h('div', 'empty', 'Messages of the page appear here while the tools are open'));
  }
  const refilter = () => { for (const e of entries) e.row.hidden = !fits(e); log.scrollTop = log.scrollHeight; };

  on['Log.entryAdded'] = (_, p) => add({ kind: kindOf(p.level), text: p.text, place: p.place });
  // The values of a message that is there already, and where it was written.
  on['Runtime.consoleAPICalled'] = (from, p) => {
    for (let i = entries.length - 1; i >= Math.max(0, entries.length - 20); i--) {
      const e = entries[i];
      if (e.text !== p.text || e.kind === 'ran' || e.values) continue;
      if (p.place && !e.place && e.times === 1) { e.place = p.place; place(e); }
      if (p.values.length && e.times === 1) {
        e.values = p.values;
        const end = log.scrollHeight - log.scrollTop - log.clientHeight < 24;
        if (p.plain) e.said.replaceChildren();
        for (const v of p.values) e.said.append(v.type ? value(from, v) : h('span', '', v.text), ' ');
        if (end) log.scrollTop = log.scrollHeight;
      }
      return;
    }
  };
  on['Runtime.consoleCleared'] = () => clear();

  function contexts() {
    if (!sessions.has(context)) context = top;
    const button = $('context'), session = sessions.get(context);
    button.hidden = sessions.size < 2;
    button.textContent = context === top ? 'Page' : short(session ? session.url : '');
  }
  click($('context'), () => under($('context'), [...sessions.values()].map(s => [s.id === top ? 'Page' : s.url.slice(0, 80), () => { context = s.id; contexts(); }, s.id === context])));

  // The prompt.
  const said = [];
  let back = 0;
  const fit = () => { code.style.height = '20px'; code.style.height = Math.min(200, code.scrollHeight) + 'px'; };
  async function run(source) {
    if (said[said.length - 1] !== source) said.push(source);
    back = said.length;
    const s = context ?? top, node = elements.selected && elements.selected.s === s ? elements.selected.id : undefined;
    add({ kind: 'ran', text: source, sign: '›' });
    const r = await ask(s, 'Runtime.evaluate', { expression: source, nodeId: node }).catch(e => ({ text: e.message, thrown: true }));
    if (!r.value) add({ kind: 'error', text: r.text }, r.thrown && r.thrown.objectId !== undefined ? value(s, { ...r.thrown, text: r.text }) : null);
    else add({ kind: 'ran', text: r.value.text, sign: '‹' }, value(s, r.value));
    log.scrollTop = log.scrollHeight;
  }
  code.addEventListener('input', fit);
  code.addEventListener('keydown', e => {
    const one = !code.value.includes('\n');
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault();
      if (!code.value.trim()) return;
      run(code.value);
      code.value = '';
    } else if (e.key === 'ArrowUp' && one && back > 0) { e.preventDefault(); code.value = said[--back]; }
    else if (e.key === 'ArrowDown' && one && back < said.length) { e.preventDefault(); code.value = said[++back] || ''; }
    else return;
    fit();
  });
  log.addEventListener('click', e => { if (e.target === log) code.focus(); });
  $('console-filter').addEventListener('input', refilter);
  $('levels').append(...LEVELS.map(([name, text]) => {
    const button = h('button', levels.has(name) ? 'on' : '', text);
    button.setAttribute('aria-pressed', levels.has(name));
    return click(button, () => {
      if (!levels.delete(name)) levels.add(name);
      button.classList.toggle('on', levels.has(name));
      button.setAttribute('aria-pressed', levels.has(name));
      refilter();
    });
  }));
  click($('console-clear'), clear);
  clear();
  return {
    contexts, run, clear,
    navigated(url) { if (!$('keep-log').checked) clear(); else add({ kind: 'ran', text: `Navigated to ${url}`, sign: '' }); },
    find() { $('console-filter').focus(); $('console-filter').select(); },
    shown() { log.scrollTop = log.scrollHeight; code.focus(); },
  };
})();

// --- network ----------------------------------------------------------------
const network = views.network = (() => {
  const KINDS = [['All', null], ['Document', ['Document']], ['Fetch and XHR', ['Fetch', 'XHR']], ['CSS', ['Stylesheet']], ['JS', ['Script']], ['Font', ['Font']], ['Image', ['Image']], ['WebSocket', ['WebSocket']], ['Other', ['Other', 'TextTrack']]];
  const SPEEDS = [['Full speed', null], ['Fast 4G', [60, 9e6 / 8, 1.5e6 / 8]], ['Slow 4G', [150, 1.6e6 / 8, 750e3 / 8]], ['3G', [400, 400e3 / 8, 400e3 / 8]], ['Offline', 'offline']];
  const MOST = 5000, rows = $('rows');
  let list = [], kind = null, chosen = null, tab = 'Headers', speed = 0, due = 0;
  const byId = new Map(), changed = new Set();

  const size = n => n == null ? '' : n < 1000 ? `${n} B` : n < 999500 ? `${(n / 1000).toFixed(n < 9950 ? 1 : 0)} kB` : `${(n / 1e6).toFixed(1)} MB`;
  const time = s => s == null ? '' : s < 0.01 ? `${+(s * 1000).toFixed(1)} ms` : s < 1 ? `${Math.round(s * 1000)} ms` : `${s.toFixed(2)} s`;
  const nameOf = url => { try { const u = new URL(url); if (u.protocol === 'data:') return url.slice(0, 60); return (u.pathname.split('/').pop() || u.hostname) + u.search; } catch (_) { return url; } };
  const TYPES = { Stylesheet: 'css', Script: 'js', Image: 'image', Document: 'document', Font: 'font', Fetch: 'fetch', XHR: 'xhr', TextTrack: 'track', WebSocket: 'socket', Other: 'other' };
  const status = r => r.failed ? r.canceled ? 'cancelled' : 'failed' : r.status ? String(r.status) : 'waiting';
  const started = r => { const i = r.initiator || {}; return i.type === 'script' ? i.url ? nameOf(i.url) : 'script' : i.type === 'parser' ? nameOf(i.url || '') : i.type === 'redirect' ? 'redirect' : 'browser'; };
  const fits = r => { const f = $('network-filter').value.trim().toLowerCase(); return (!kind || kind.includes(r.type)) && (!f || r.url.toLowerCase().includes(f)); };

  function request(from, id, p) {
    const r = { id, from, url: '', method: 'GET', type: 'Other', start: p.timestamp, requestHeaders: {}, headers: {}, size: 0, wire: null, frames: null };
    list.push(r);
    byId.set(id, r);
    r.row = h('div', 'request', ...Array.from({ length: 7 }, () => h('span')));
    r.row.children[4].className = r.row.children[5].className = 'num';
    r.row.children[6].className = 'wave';
    r.row.children[6].append(h('i'), h('i'));
    r.row.addEventListener('mousedown', e => { if (e.button !== 1) open(r); });
    r.row.addEventListener('contextmenu', e => { e.preventDefault(); menu(e.clientX, e.clientY, [['Copy address', () => copy(r.url)], ['Copy as fetch', () => copy(asFetch(r))], ['Copy as cURL', () => copy(asCurl(r))]]); });
    if (list.length > MOST) forget(list.shift());
    return r;
  }
  const forget = r => { byId.delete(r.id); if (r.row) r.row.remove(); };
  const note = r => { if (!r) return; changed.add(r); due ||= requestAnimationFrame(draw); };

  on['Network.requestWillBeSent'] = (from, p) => {
    let r = byId.get(p.requestId);
    if (r && p.redirectResponse) {
      // The hop before is a request of its own in the list.
      const hop = p.redirectResponse;
      r.status = hop.status; r.statusText = hop.statusText; r.headers = hop.headers; r.requestHeaders = hop.requestHeaders; r.protocol = hop.protocol; r.end = p.timestamp; r.wire = hop.encodedDataLength; r.moved = true;
      byId.delete(r.id);
      note(r);
      r = request(from, p.requestId, p);
      r.initiator = { type: 'redirect' };
    } else if (!r) { r = request(from, p.requestId, p); r.initiator = p.initiator; }
    r.url = p.request.url; r.method = p.request.method; r.type = p.type || r.type; r.requestHeaders = p.request.headers; r.post = p.request.postData; r.wall = p.wallTime;
    note(r);
  };
  on['Network.requestWillBeSentExtraInfo'] = (_, p) => { const r = byId.get(p.requestId); if (r) { r.requestHeaders = p.headers; note(r); } };
  on['Network.responseReceived'] = (_, p) => {
    const r = byId.get(p.requestId), a = p.response;
    if (!r) return;
    Object.assign(r, { status: a.status, statusText: a.statusText, headers: a.headers, mime: a.mimeType, protocol: a.protocol, cached: a.fromDiskCache, worker: a.fromServiceWorker, timing: a.timing, answered: p.timestamp });
    if (a.requestHeaders) r.requestHeaders = a.requestHeaders;
    note(r);
  };
  on['Network.dataReceived'] = (_, p) => { const r = byId.get(p.requestId); if (r) { r.size += p.dataLength; note(r); } };
  on['Network.loadingFinished'] = (_, p) => { const r = byId.get(p.requestId); if (r) { r.end = p.timestamp; r.wire = p.encodedDataLength; r.size = p.decodedBodyLength; note(r); } };
  on['Network.loadingFailed'] = (_, p) => { const r = byId.get(p.requestId); if (r) { r.end = p.timestamp; r.failed = p.errorText; r.canceled = p.canceled; note(r); } };
  on['Network.webSocketCreated'] = (from, p) => { const r = request(from, p.requestId, p); Object.assign(r, { url: p.url, type: 'WebSocket', initiator: p.initiator, frames: [] }); note(r); };
  on['Network.webSocketHandshakeResponseReceived'] = (_, p) => { const r = byId.get(p.requestId); if (r) { Object.assign(r, { status: p.response.status, statusText: p.response.statusText, headers: p.response.headers, answered: p.timestamp }); note(r); } };
  const frame = sent => (_, p) => { const r = byId.get(p.requestId); if (r) { r.frames.push({ sent, at: p.timestamp, ...p.response }); if (r.frames.length > 1000) r.frames.shift(); r.size += p.response.length; note(r); } };
  on['Network.webSocketFrameSent'] = frame(true);
  on['Network.webSocketFrameReceived'] = frame(false);
  on['Network.webSocketFrameError'] = (_, p) => { const r = byId.get(p.requestId); if (r) { r.failed = p.errorMessage; note(r); } };
  on['Network.webSocketClosed'] = (_, p) => { const r = byId.get(p.requestId); if (r) { r.end = p.timestamp; note(r); } };

  // From the first request to the last thing that happened.
  let from = 0, to = 1;
  function wave(r) {
    const [wait, load] = r.row.children[6].children, all = to - from || 1;
    const end = r.end ?? to, first = Math.min(r.answered ?? end, end);
    const put = (e, a, b) => { e.style.left = `calc(8px + (100% - 16px) * ${((a - from) / all).toFixed(4)})`; e.style.width = `calc((100% - 16px) * ${((b - a) / all).toFixed(4)})`; };
    put(wait, r.start, first);
    put(load, first, end);
    load.hidden = r.answered === undefined;
  }
  function draw() {
    due = 0;
    if (shown !== 'network') return;
    const end = rows.scrollHeight - rows.scrollTop - rows.clientHeight < 24;
    for (const r of changed) {
      if (!byId.has(r.id) && !r.moved) continue;
      const [name, code, type, by, bytes, took] = r.row.children;
      name.textContent = nameOf(r.url);
      name.title = r.url;
      code.textContent = status(r);
      type.textContent = TYPES[r.type] || r.type;
      by.textContent = started(r);
      by.title = r.initiator && r.initiator.url || '';
      bytes.textContent = r.cached ? 'cache' : r.worker ? 'worker' : size(r.wire ?? (r.size || null));
      took.textContent = time(r.end !== undefined ? r.end - r.start : null);
      r.row.classList.toggle('bad', !!r.failed && !r.canceled || r.status >= 400);
      r.row.hidden = !fits(r);
    }
    changed.clear();
    const was = [from, to];
    from = Infinity; to = 0;
    let bytes = 0, count = 0, seen = 0;
    for (const r of list) {
      from = Math.min(from, r.start);
      to = Math.max(to, r.end ?? r.answered ?? r.start);
      if (!r.row.isConnected) { if (!rows.querySelector('.request')) rows.replaceChildren(); rows.append(r.row); }
      count++;
      if (r.row.hidden) continue;
      seen++;
      bytes += r.wire || 0;
    }
    if (!list.length) rows.replaceChildren(h('div', 'empty', 'Requests appear here while the tools are open. Press Ctrl+R to load the page again and see all of them'));
    if (was[0] !== from || was[1] !== to) list.forEach(wave); else list.slice(-50).forEach(wave);
    $('sum').textContent = list.length ? `${seen === count ? plural(count, 'request', 'requests') : `${seen} of ${plural(count, 'request', 'requests')}`}  ·  ${size(bytes)} received  ·  ${time(to - from)}` : '';
    $('table').style.setProperty('--bar-width', rows.offsetWidth - rows.clientWidth + 'px');
    if (end) rows.scrollTop = rows.scrollHeight;
    if (chosen && detailOf !== signature(chosen)) drawDetail();
  }
  const redraw = () => { list.forEach(r => changed.add(r)); draw(); };

  // One request.
  let detailOf = '';
  const signature = r => [r.id, tab, r.status, r.end, r.failed, r.frames && r.frames.length].join();
  function open(r) {
    if (chosen) chosen.row.classList.remove('on');
    chosen = r;
    $('requests').classList.toggle('split', !!r);
    $('detail').hidden = !r;
    if (r) { r.row.classList.add('on'); r.row.scrollIntoView({ block: 'nearest' }); drawDetail(); }
  }
  const pairsOf = object => Object.entries(object || {}).flatMap(([k, v]) => String(v).split('\n').map(one => h('div', 'pair', h('span', '', k), h('span', '', one))));
  const pair = (name, value) => value ? h('div', 'pair', h('span', '', name), h('span', '', value)) : null;
  const pretty = text => { try { return JSON.stringify(JSON.parse(text), null, 2); } catch (_) { return text; } };
  function drawDetail() {
    const r = chosen, query = (() => { try { return [...new URL(r.url).searchParams]; } catch (_) { return []; } })();
    detailOf = signature(r);
    const tabs = ['Headers', ...(query.length || r.post ? ['Payload'] : []), r.frames ? 'Messages' : 'Response', 'Timing'];
    if (!tabs.includes(tab)) tab = 'Headers';
    const nav = h('nav', '', ...tabs.map(t => { const b = click(h('button', t === tab ? 'on' : '', t), () => { tab = t; drawDetail(); }); b.setAttribute('role', 'tab'); return b; }));
    const close = click(h('button', 'tool', icon('close')), () => open(null));
    close.title = 'Close (Escape)';
    close.setAttribute('aria-label', 'Close');
    const body = h('div', 'body');
    if (tab === 'Headers') {
      body.append(h('h3', '', 'Request'), ...[pair('Address', r.url), pair('Method', r.method), pair('Status', r.failed || `${r.status || ''} ${r.statusText || ''}`.trim() || 'waiting'), pair('Protocol', r.protocol), pair('Started by', r.initiator && r.initiator.url)].filter(Boolean));
      if (Object.keys(r.headers || {}).length) body.append(h('h3', '', 'Response headers'), ...pairsOf(r.headers));
      if (Object.keys(r.requestHeaders || {}).length) body.append(h('h3', '', 'Request headers'), ...pairsOf(r.requestHeaders));
    } else if (tab === 'Payload') {
      if (query.length) body.append(h('h3', '', 'Address parameters'), ...query.map(([k, v]) => pair(k, v || ' ')));
      if (r.post) {
        body.append(h('h3', '', 'Body'));
        const type = String(Object.entries(r.requestHeaders).find(([k]) => k.toLowerCase() === 'content-type')?.[1] || '');
        if (type.includes('x-www-form-urlencoded')) body.append(...[...new URLSearchParams(r.post)].map(([k, v]) => pair(k, v || ' ')));
        else body.append(h('pre', '', pretty(r.post)));
      }
    } else if (tab === 'Messages') {
      if (!r.frames.length) body.append(h('div', 'empty', 'Nothing was sent or received yet'));
      for (const f of r.frames.slice(-300)) body.append(h('div', 'pair', h('span', '', `${f.sent ? 'sent' : 'received'} ${size(f.length)}`), h('span', '', f.opcode === 1 ? f.payloadData : 'binary')));
    } else if (tab === 'Response') response(r, body);
    else timing(r, body);
    $('detail').replaceChildren(h('div', 'strip', nav, close), body);
  }
  async function response(r, body) {
    const got = r.end === undefined ? null : await ask(r.from, 'Network.getResponseBody', { requestId: r.id }).catch(() => null);
    if (r.end === undefined) body.append(h('div', 'empty', 'The answer is not complete yet'));
    else if (!got || r.moved) body.append(h('div', 'empty', 'The body of this answer was not kept'));
    else if (/^image\//.test(r.mime || '')) {
      const image = h('img');
      image.alt = '';
      image.src = got.base64Encoded ? `data:${r.mime};base64,${got.body}` : `data:${r.mime},${encodeURIComponent(got.body)}`;
      body.append(image);
    } else if (got.base64Encoded) body.append(h('div', 'empty', `${size(r.size)} of binary data`));
    else if (!got.body) body.append(h('div', 'empty', 'The answer has no body'));
    else {
      const text = /json/.test(r.mime || '') ? pretty(got.body) : got.body, MOST_SHOWN = 300000;
      body.append(h('pre', '', text.slice(0, MOST_SHOWN)));
      if (text.length > MOST_SHOWN) body.append(click(h('button', 'tool wide', `Show the other ${size(text.length - MOST_SHOWN)}`), e => { e.target.previousSibling.textContent = text; e.target.remove(); }));
    }
  }
  function timing(r, body) {
    const sent = r.timing ? r.timing.requestTime : r.start, first = r.timing ? sent + r.timing.receiveHeadersEnd / 1000 : r.answered ?? r.end;
    if (r.end === undefined) { body.append(h('div', 'empty', 'The request is still under way')); return; }
    const all = r.end - r.start || 1;
    for (const [name, a, b] of [['Before it is sent', r.start, sent], ['Waiting for the server', sent, first], ['Loading the body', first, r.end]]) {
      const bar = h('b');
      bar.style.left = `${(a - r.start) / all * 100}%`;
      bar.style.width = `${Math.max(0, b - a) / all * 100}%`;
      body.append(h('div', 'phase', h('span', '', name), h('i', '', bar), h('span', 'num', time(Math.max(0, b - a)))));
    }
    body.append(h('h3', '', 'Altogether'), h('div', 'pair', h('span', '', 'Time'), h('span', '', time(r.end - r.start))), h('div', 'pair', h('span', '', 'Size'), h('span', '', `${size(r.size)}${r.cached ? ' from the cache' : ''}`)));
  }
  const sentHeaders = r => Object.entries(r.requestHeaders).filter(([k]) => !/^(host|cookie|content-length|connection|accept-encoding)$/i.test(k));
  const asFetch = r => `fetch(${JSON.stringify(r.url)}, ${JSON.stringify({ method: r.method, headers: Object.fromEntries(sentHeaders(r)), body: r.post ?? undefined, credentials: 'include' }, null, 2)});`;
  const shell = text => `'${text.replaceAll("'", "'\\''")}'`;
  const asCurl = r => [`curl ${shell(r.url)}`, `-X ${r.method}`, ...sentHeaders(r).map(([k, v]) => `-H ${shell(`${k}: ${v}`)}`), ...(r.post ? [`--data-raw ${shell(r.post)}`] : [])].join(' \\\n  ');

  rows.addEventListener('keydown', e => {
    const visible = list.filter(r => !r.row.hidden), at = visible.indexOf(chosen);
    if (e.key === 'ArrowDown') open(visible[Math.min(at + 1, visible.length - 1)] || null);
    else if (e.key === 'ArrowUp') open(visible[Math.max(at - 1, 0)] || null);
    else if (e.key === 'Escape' && chosen) open(null);
    else return;
    e.preventDefault();
  });
  $('detail').addEventListener('keydown', e => { if (e.key === 'Escape') { open(null); rows.focus(); e.preventDefault(); } });

  function clear() { open(null); list.forEach(forget); list = []; byId.clear(); changed.clear(); rows.replaceChildren(); draw(); }
  function settings() {
    tell(top, 'Network.enable');
    tell(top, 'Network.setCacheDisabled', { cacheDisabled: $('no-cache').checked });
    const limits = SPEEDS[speed][1];
    tell(top, 'Network.emulateNetworkConditions', limits === 'offline' ? { offline: true } : limits ? { latency: limits[0], downloadThroughput: limits[1], uploadThroughput: limits[2] } : {});
  }
  $('no-cache').addEventListener('change', settings);
  click($('speed'), () => under($('speed'), SPEEDS.map(([name], i) => [name, () => { speed = i; $('speed').textContent = name; $('speed').classList.toggle('on', i > 0); settings(); }, i === speed])));
  click($('network-clear'), clear);
  $('network-filter').addEventListener('input', redraw);
  $('kinds').append(...KINDS.map(([name, types], i) => click(h('button', i ? '' : 'on', name), e => {
    kind = types;
    for (const b of $('kinds').children) b.classList.toggle('on', b === e.target);
    redraw();
  })));
  return {
    settings, clear,
    // Of the page before nothing stays, but the request that led here.
    navigated() {
      if ($('keep-log').checked) return;
      let at = list.length - 1;
      while (at >= 0 && !(list[at].from === top && list[at].type === 'Document')) at--;
      while (at > 0 && list[at].initiator && list[at].initiator.type === 'redirect') at--;
      if (at <= 0) return;
      if (chosen && list.indexOf(chosen) < at) open(null);
      list.splice(0, at).forEach(forget);
      if (shown === 'network') redraw();
    },
    find() { $('network-filter').focus(); $('network-filter').select(); },
    shown: redraw,
  };
})();

setPlace('right');
show('elements');
line.send({ do: 'ready' });
})();
