// Shadow roots: their options, manual slots, declarative ones, `getHTML`.
'use strict';
async function run() {
  const el = (tag = 'div') => document.createElement(tag);
  const facts = r => r && [r.mode, r.clonable, r.serializable, r.delegatesFocus, r.slotAssignment];
  const ALL = { mode: 'open', clonable: true, serializable: true, slotAssignment: 'manual', delegatesFocus: true };
  t('defaults', () => facts(el().attachShadow({ mode: 'closed' })));
  t('all options', () => facts(el().attachShadow(ALL)));
  for (const [k, init] of Object.entries({ slotAssignment: { mode: 'open', slotAssignment: 'zz' }, mode: { mode: 'zz' }, none: {}, null: null, number: 1 })) t(`wrong ${k}`, () => el().attachShadow(init));
  t('twice', () => { const d = el(); d.attachShadow({ mode: 'open' }); d.attachShadow({ mode: 'open' }); });
  t('no host', () => el('b').attachShadow({ mode: 'open' }));

  const slotted = [];
  t('manual slots', () => {
    const d = el(), r = d.attachShadow({ mode: 'open', slotAssignment: 'manual' });
    r.innerHTML = '<slot id=one></slot><slot id=two></slot>';
    const [one, two] = r.children, a = d.appendChild(el('i')), b = d.appendChild(new Text('t'));
    for (const s of [one, two]) s.addEventListener('slotchange', () => slotted.push(s.id));
    const before = one.assignedNodes().length;
    one.assign(b, a);
    const order = one.assignedNodes().map(n => n.nodeName);
    two.assign(a);
    const rest = one.assignedNodes().length, slot = a.assignedSlot === two;
    a.remove();
    const gone = two.assignedNodes().length;
    d.append(a);
    return [before, order, rest, slot, gone, two.assignedNodes().length, a.slot];
  });
  await 0;
  await 0;
  t('slotchange', () => slotted);
  t('assign checks', () => el('slot').assign(1));
  t('manual slots show nothing by name', () => { const d = el(), r = d.attachShadow({ mode: 'open', slotAssignment: 'manual' }); r.innerHTML = '<slot></slot>'; d.append('x'); return [r.firstChild.assignedNodes().length, d.firstChild.assignedSlot]; });

  t('getHTML', () => { const d = el(), r = d.attachShadow(ALL); r.innerHTML = '<p>a</p>'; d.append('light'); return [d.getHTML(), d.getHTML({ serializableShadowRoots: true }), d.getHTML({ shadowRoots: [r] }), r.getHTML({ serializableShadowRoots: true }), d.innerHTML]; });
  t('getHTML of others', () => {
    const d = el(), r = d.attachShadow({ mode: 'closed' });
    r.innerHTML = '<div id="q"></div>';
    r.firstChild.attachShadow({ mode: 'open', serializable: true }).innerHTML = 'z';
    return [d.getHTML({ serializableShadowRoots: true }), d.getHTML({ shadowRoots: [r] }), d.getHTML({ shadowRoots: [r], serializableShadowRoots: true })];
  });
  t('getHTML checks', () => el().getHTML({ shadowRoots: [1] }));

  const DECLARED = '<span><template shadowrootmode=open shadowrootclonable shadowrootserializable shadowrootdelegatesfocus shadowrootslotassignment=manual><i>x</i></template>t</span>';
  t('declared', () => { const d = el(); d.setHTMLUnsafe(DECLARED); const r = d.firstChild.shadowRoot; return [facts(r), r.innerHTML, d.innerHTML, d.getHTML({ serializableShadowRoots: true })]; });
  t('innerHTML declares none', () => { const d = el(); d.innerHTML = DECLARED; return [d.firstChild.shadowRoot, d.innerHTML]; });
  t('insertAdjacentHTML declares none', () => { const d = el(); d.insertAdjacentHTML('beforeend', DECLARED); return d.firstChild.shadowRoot; });
  t('two templates', () => { const d = el(); d.setHTMLUnsafe('<span><template shadowrootmode=open>x</template><template shadowrootmode=closed>y</template></span>'); return [d.firstChild.shadowRoot.innerHTML, d.innerHTML]; });
  t('declared, then attached', () => {
    const d = el();
    d.setHTMLUnsafe('<span><template shadowrootmode=open>x</template></span>');
    const s = d.firstChild, r = s.shadowRoot, out = [];
    try { s.attachShadow({ mode: 'closed' }); } catch (e) { out.push(e.message); }
    const again = s.attachShadow({ mode: 'open' });
    out.push(again === r, again.childNodes.length);
    try { s.attachShadow({ mode: 'open' }); } catch (e) { out.push(e.message); }
    return out;
  });
  t('parseHTMLUnsafe', () => facts(Document.parseHTMLUnsafe('<p><template shadowrootmode=closed>x</template></p>').querySelector('p').shadowRoot));
  t('DOMParser', () => new DOMParser().parseFromString('<p><template shadowrootmode=open>x</template></p>', 'text/html').querySelector('p').shadowRoot);
  t('template members', () => { const m = el('template'); m.shadowRootMode = 'open'; m.shadowRootClonable = m.shadowRootDelegatesFocus = m.shadowRootSerializable = true; const html = m.outerHTML; m.shadowRootMode = 'zz'; return [html, m.shadowRootMode]; });

  t('clones', () => {
    const d = el(), r = d.attachShadow({ mode: 'open', clonable: true });
    r.innerHTML = '<div></div>';
    r.firstChild.attachShadow({ mode: 'open', clonable: true }).innerHTML = 'inner';
    const c = d.cloneNode(false);
    const other = el();
    other.attachShadow({ mode: 'open' });
    return [facts(c.shadowRoot), c.shadowRoot !== r, c.shadowRoot.firstChild.shadowRoot.innerHTML, other.cloneNode(true).shadowRoot];
  });
  t('importNode of a template', () => { const m = el('template'); m.setHTMLUnsafe('<div><template shadowrootmode=open shadowrootclonable>q</template></div>'); return document.importNode(m.content, true).firstChild.shadowRoot.innerHTML; });
}
