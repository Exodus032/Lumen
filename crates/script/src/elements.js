// The less used members of element interfaces: reflected attributes (many of
// them obsolete, all of them read by real pages), table editing, `<meter>` and
// `<progress>` numbers. The `dom` chunk loads this one; a class gets its
// members when it is first made, so pages pay for the tags they use.
//# chunk elements
'use strict';
{
const { I, N } = this;
const G = globalThis;
const { ID, KEY, getters, defineProps, memo, domErr, setAttr, removeAttr, nid, wrap, liveElements, insertNode, removeNode, document, HTML_CLASSES, htmlInits, HTMLElement, tokenList } = I;
const attrOf = (el, a) => N.getAttr(nid(el), a);
const constants = I.constants = (C, prefix, names, from = 0) => names.split(' ').forEach((k, i) => { for (const o of [C, C.prototype]) Object.defineProperty(o, prefix + k, { value: i + from, enumerable: true }); });
const setterError = (C, k, why) => `Failed to set the '${k}' property on '${C}': ${why}`;

// --- reflection -------------------------------------------------------------
// HTML's rules for parsing integers, non-negative integers and numbers; NaN
// when there is none.
const parseInteger = v => { const m = v === null ? null : /^[ \t\n\f\r]*([-+]?\d+)/.exec(v); return m ? +m[1] : NaN; };
const parseUnsigned = v => { const n = parseInteger(v); return n >= 0 && n <= 0x7fffffff ? n + 0 : NaN; };
const parseNumber = v => { const m = v === null ? null : /^[ \t\n\f\r]*([-+]?(?:\d+(?:\.\d+)?|\.\d+)(?:[eE][-+]?\d+)?)/.exec(v); return m && isFinite(+m[1]) ? +m[1] : NaN; };
const finite = (C, k, v) => { v = +v; if (!Number.isFinite(v)) throw new TypeError(setterError(C, k, 'The provided double value is non-finite.')); return v; };
// Keywords of enumerated attributes: [missing value, invalid value, keywords].
const REFERRER = ['', '', 'no-referrer no-referrer-when-downgrade same-origin origin strict-origin origin-when-cross-origin strict-origin-when-cross-origin unsafe-url'];
const PRIORITY = ['auto', 'auto', 'high low'];
const DIRECTION = ['', '', 'ltr rtl auto'];
const URLENCODED = 'application/x-www-form-urlencoded', ENCTYPES = `${URLENCODED} multipart/form-data text/plain`;
const ENUMS = {
  referrerPolicy: REFERRER, fetchPriority: PRIORITY, dir: DIRECTION,
  decoding: ['auto', 'auto', 'sync async'],
  enterKeyHint: ['', '', 'enter done go next previous search send'],
  inputMode: ['', '', 'none text tel url email numeric decimal search'],
  scope: ['', '', 'row col rowgroup colgroup'],
  kind: ['subtitles', 'metadata', 'subtitles captions descriptions chapters metadata'],
  as: ['', '', 'fetch audio document embed font image object script style track video worker json frame iframe manifest report xslt audioworklet paintworklet serviceworker sharedworker'],
  formEnctype: ['', URLENCODED, ENCTYPES],
  formMethod: ['', 'get', 'get post dialog'],
  closedBy: ['none', 'none', 'any closerequest none'],
  shadowRootMode: ['', '', 'open closed'],
  shadowRootSlotAssignment: ['named', 'named', 'named manual'],
  autocomplete: ['on', 'on', 'on off'],
  preload: ['metadata', 'metadata', 'none metadata auto'],
  loading: ['eager', 'eager', 'lazy eager'],
};
// Members by class: `name[=attribute][:kind[default]]`. No kind: a string.
//   n string, null empties it   u URL        b boolean
//   w unsigned long, default 0  W the same, 0 not allowed (default 1)
//   i long, default 0           e enumerated t token list
//   c text content              l length limit (-1: none)    a autofill tokens
const MEMBERS = {
  HTMLElement: 'dir:e enterKeyHint:e inputMode:e',
  HTMLAnchorElement: 'charset coords name rev shape referrerPolicy:e text:c',
  HTMLAreaElement: 'noHref:b ping referrerPolicy:e relList=rel:t',
  HTMLBRElement: 'clear',
  HTMLBodyElement: 'text:n link:n vLink:n aLink:n bgColor:n background',
  HTMLButtonElement: 'formEnctype:e formMethod:e',
  HTMLDListElement: 'compact:b',
  HTMLDialogElement: 'closedBy:e',
  HTMLDirectoryElement: 'compact:b',
  HTMLDivElement: 'align',
  HTMLEmbedElement: 'align name',
  HTMLFormElement: 'relList=rel:t autocomplete:e',
  HTMLFrameElement: 'name scrolling src:u frameBorder longDesc:u noResize:b marginHeight:n marginWidth:n',
  HTMLFontElement: 'color:n face size',
  HTMLFrameSetElement: 'cols rows',
  HTMLHRElement: 'align color noShade:b size width',
  HTMLHeadingElement: 'align',
  HTMLHtmlElement: 'version',
  HTMLIFrameElement: 'align frameBorder longDesc:u marginHeight:n marginWidth:n scrolling referrerPolicy:e',
  HTMLImageElement: 'align border:n hspace:w longDesc:u lowsrc:u name vspace:w decoding:e fetchPriority:e referrerPolicy:e',
  HTMLInputElement: 'align useMap formEnctype:e formMethod:e autocomplete:a maxLength:l minLength:l incremental:b',
  HTMLLIElement: 'type',
  HTMLLegendElement: 'align',
  HTMLLinkElement: 'charset imageSizes imageSrcset rev target sizes:t blocking:t fetchPriority:e as:e referrerPolicy:e',
  HTMLMapElement: 'name',
  HTMLMarqueeElement: 'bgColor direction height width behavior hspace:w vspace:w trueSpeed:b',
  HTMLMediaElement: 'controlsList:t disableRemotePlayback:b preload:e loading:e',
  HTMLMenuElement: 'compact:b',
  HTMLMetaElement: 'scheme',
  HTMLOListElement: 'compact:b',
  HTMLObjectElement: 'align archive border:n code codeType declare:b hspace:w standby useMap vspace:w',
  HTMLOutputElement: 'htmlFor=for:t',
  HTMLParagraphElement: 'align',
  HTMLParamElement: 'name type value valueType',
  HTMLPreElement: 'width:i',
  HTMLScriptElement: 'blocking:t fetchPriority:e referrerPolicy:e text:c',
  HTMLSelectElement: 'size:w autocomplete:a',
  HTMLSourceElement: 'width:w height:w',
  HTMLStyleElement: 'blocking:t',
  HTMLTableCaptionElement: 'align',
  HTMLTableCellElement: 'colSpan:W rowSpan:R align axis bgColor:n ch=char chOff=charoff height noWrap:b vAlign width scope:e',
  HTMLTableColElement: 'align ch=char chOff=charoff span:W vAlign width',
  HTMLTableElement: 'align bgColor:n border cellPadding:n cellSpacing:n frame rules summary width',
  HTMLTableRowElement: 'align bgColor:n ch=char chOff=charoff vAlign',
  HTMLTableSectionElement: 'align ch=char chOff=charoff vAlign',
  HTMLTemplateElement: 'shadowRootMode:e shadowRootDelegatesFocus:b shadowRootClonable:b shadowRootSerializable:b shadowRootSlotAssignment:e',
  HTMLTextAreaElement: 'cols:D20 rows:D2 defaultValue:c autocomplete:a maxLength:l minLength:l',
  HTMLTitleElement: 'text:c',
  HTMLTrackElement: 'kind:e',
  HTMLUListElement: 'compact:b type',
  HTMLVideoElement: 'width:w height:w',
};
// A `defaults to `d`, `zero` allowed` unsigned long; at most `max`.
const unsigned = (a, d, zero, max = 0x7fffffff) => [
  function () { const v = parseUnsigned(attrOf(this, a)); return isNaN(v) || (!v && !zero) ? d : Math.min(v, max); },
  function (v) { v = Math.trunc(+v) >>> 0; setAttr(nid(this), a, String(v > 0x7fffffff || (d && !v && !zero && a !== 'colspan' && a !== 'span') ? d : v)); },
];
const enumerated = (a, [missing, invalid, words]) => [
  function () { const v = attrOf(this, a); if (v === null) return missing; const l = v.toLowerCase(); return l !== '' && ` ${words} `.includes(` ${l} `) ? l : invalid; },
  function (v) { setAttr(nid(this), a, v); },
];
const KINDS = {
  '': a => [function () { return attrOf(this, a) ?? ''; }, function (v) { setAttr(nid(this), a, v); }],
  n: a => [function () { return attrOf(this, a) ?? ''; }, function (v) { setAttr(nid(this), a, v === null ? '' : v); }],
  u: a => [function () { const v = attrOf(this, a); return v === null ? '' : N.resolve(v) ?? v; }, function (v) { setAttr(nid(this), a, v); }],
  b: a => [function () { return attrOf(this, a) !== null; }, function (v) { if (v) setAttr(nid(this), a, ''); else removeAttr(nid(this), a); }],
  i: a => [function () { const v = parseInteger(attrOf(this, a)); return isNaN(v) ? 0 : v; }, function (v) { setAttr(nid(this), a, String(v | 0)); }],
  w: a => unsigned(a, 0, true),
  W: a => unsigned(a, 1, false, 1000),
  R: a => unsigned(a, 1, true, 65534),
  D: (a, k, d) => unsigned(a, d, false),
  e: (a, k) => enumerated(a, ENUMS[k]),
  t: (a, k) => [function () { return memo(this, `tl ${a}`, () => tokenList(this, a)); }, function (v) { setAttr(nid(this), a, v); }],
  a: a => [function () { return autofill(attrOf(this, a)); }, function (v) { setAttr(nid(this), a, v); }],
  l: (a, k) => [function () { const v = parseUnsigned(attrOf(this, a)); return isNaN(v) ? -1 : v; }, function (v) {
    v |= 0;
    if (v < 0) throw domErr('IndexSizeError', setterError(this.constructor.name, k, `The value provided (${v}) is not positive or 0.`));
    setAttr(nid(this), a, String(v));
  }],
  c: () => [function () { return this.textContent; }, function (v) { this.textContent = String(v); }],
};
// `autocomplete` of a control: '' unless it is `on`, `off` or a list of
// autofill tokens that means something.
const FIELDS = ' name honorific-prefix given-name additional-name family-name honorific-suffix nickname username new-password current-password one-time-code organization-title organization street-address address-line1 address-line2 address-line3 address-level4 address-level3 address-level2 address-level1 country country-name postal-code cc-name cc-given-name cc-additional-name cc-family-name cc-number cc-exp cc-exp-month cc-exp-year cc-csc cc-type transaction-currency transaction-amount language bday bday-day bday-month bday-year sex url photo ';
const CONTACT = ' tel tel-country-code tel-national tel-area-code tel-local tel-local-prefix tel-local-suffix tel-extension email impp ';
function autofill(v) {
  const words = (v ?? '').trim().toLowerCase().split(/[ \t\n\f\r]+/), rest = words.slice();
  if (words[0] === '') return '';
  if (words.length === 1 && (words[0] === 'on' || words[0] === 'off')) return words[0];
  if (rest.length > 1 && rest[rest.length - 1] === 'webauthn') rest.pop();
  const field = ` ${rest.pop()} `, contact = CONTACT.includes(field);
  if (!contact && !FIELDS.includes(field)) return '';
  if (contact && /^(?:home|work|mobile|fax|pager)$/.test(rest[rest.length - 1])) rest.pop();
  if (/^(?:shipping|billing)$/.test(rest[rest.length - 1])) rest.pop();
  if (rest.length && rest[rest.length - 1].startsWith('section-')) rest.pop();
  return rest.length ? '' : words.join(' ');
}
const reflect = (proto, spec) => {
  for (const entry of spec.split(' ')) {
    const [, name, attribute, kind = '', initial] = /^(\w+)(?:=(\w+))?(?::(\w)(\d*))?$/.exec(entry);
    getters(proto, { [name]: KINDS[kind](attribute || name.toLowerCase(), name, +initial) });
  }
};
const EXTRA = {};
// Runs after a class' own members are installed (the `dom`, `forms` and
// `media` chunks call it).
I.moreMembers = (name, proto) => {
  if (MEMBERS[name]) reflect(proto, MEMBERS[name]);
  if (EXTRA[name]) EXTRA[name](proto);
  if (HTML_CLASSES[name]) { I.loadChunk('util'); I.fixShape(name, HTML_CLASSES[name]); I.fixInterface(HTML_CLASSES[name]); }
};

// --- tables -----------------------------------------------------------------
const isHtml = (id, name) => N.kind(id) === 1 && N.ns(id) === 0 && N.name(id) === name;
const childrenNamed = (id, ...names) => N.elementChildIds(id).filter(c => names.some(n => isHtml(c, n)));
const create = name => I.make(name);
// The rows of a table in its order: those of `<thead>`, then its own and
// `<tbody>`'s, then those of `<tfoot>`.
const rowIds = table => {
  const head = [], body = [], foot = [];
  for (const c of N.elementChildIds(table)) {
    if (isHtml(c, 'tr')) body.push(c);
    else if (isHtml(c, 'thead')) head.push(...childrenNamed(c, 'tr'));
    else if (isHtml(c, 'tbody')) body.push(...childrenNamed(c, 'tr'));
    else if (isHtml(c, 'tfoot')) foot.push(...childrenNamed(c, 'tr'));
  }
  return [...head, ...body, ...foot];
};
const badIndex = (C, member, i, n) => domErr('IndexSizeError', `Failed to execute '${member}' on '${C}': ${C !== 'HTMLTableElement' ? `The value provided (${i}) is outside the range [${member.startsWith('delete') ? `0, ${n})` : `-1, ${n}]`}` : i < -1 ? `The index provided (${i}) is less than -1` : `The index provided (${i}) is greater than the number of rows in the table (${n})`}.`);
const inserted = (C, member, parent, ids, i, name) => {
  i |= 0;
  if (i < -1 || i > ids.length) throw badIndex(C, member, i, ids.length);
  const el = create(name);
  insertNode(parent, el, i < 0 || i === ids.length ? null : wrap(ids[i]));
  return el;
};
const removed = (C, member, ids, i) => {
  i |= 0;
  if (i < -1 || i >= ids.length) throw badIndex(C, member, i, ids.length);
  if (i < 0) i = ids.length - 1;
  if (i >= 0) removeNode(wrap(ids[i]));
};
const first = (table, name) => childrenNamed(nid(table), name)[0];
// `caption`, `tHead`, `tFoot`: the first such child, replaceable.
const part = (key, name, Class, place) => [
  function () { return wrap(first(this, name)); },
  function (v) {
    if (v !== null && v !== undefined) {
      if (!(v instanceof G[Class])) throw new TypeError(setterError('HTMLTableElement', key, `Failed to convert value to '${Class}'.`));
      if (v.localName !== name && name !== 'caption') throw domErr('HierarchyRequestError', setterError('HTMLTableElement', key, `Not a ${name} element.`));
    }
    const old = first(this, name);
    if (old != null) removeNode(wrap(old));
    if (v) insertNode(this, v, place(this));
  },
];
const atStart = t => t.firstChild;
// A head goes before the first child that is neither caption nor colgroup.
const afterCaption = t => wrap(N.childIds(nid(t)).find(c => N.kind(c) === 1 && !isHtml(c, 'caption') && !isHtml(c, 'colgroup')));
const atEnd = () => null;
const PARTS = { caption: ['caption', 'HTMLTableCaptionElement', atStart], tHead: ['thead', 'HTMLTableSectionElement', afterCaption], tFoot: ['tfoot', 'HTMLTableSectionElement', atEnd] };
EXTRA.HTMLTableElement = p => {
  getters(p, {
    rows() { const id = nid(this); return memo(this, 'rows', () => liveElements(() => rowIds(id), true)); },
    tBodies() { const id = nid(this); return memo(this, 'bodies', () => liveElements(() => childrenNamed(id, 'tbody'), true)); },
    ...Object.fromEntries(Object.entries(PARTS).map(([k, a]) => [k, part(k, ...a)])),
  });
  const maker = (member, key) => ({ [member]() {
    const [name, , place] = PARTS[key], old = first(this, name);
    if (old != null) return wrap(old);
    const el = create(name);
    insertNode(this, el, place(this));
    return el;
  } }[member]);
  const dropper = (member, key) => ({ [member]() { const old = first(this, PARTS[key][0]); if (old != null) removeNode(wrap(old)); } }[member]);
  defineProps(p, {
    createCaption: maker('createCaption', 'caption'), deleteCaption: dropper('deleteCaption', 'caption'),
    createTHead: maker('createTHead', 'tHead'), deleteTHead: dropper('deleteTHead', 'tHead'),
    createTFoot: maker('createTFoot', 'tFoot'), deleteTFoot: dropper('deleteTFoot', 'tFoot'),
    createTBody() {
      const last = childrenNamed(nid(this), 'tbody').pop();
      const el = create('tbody');
      insertNode(this, el, last == null ? null : wrap(N.next(last)));
      return el;
    },
    insertRow(index = -1) {
      const ids = rowIds(nid(this));
      index |= 0;
      if (index < -1 || index > ids.length) throw badIndex('HTMLTableElement', 'insertRow', index, ids.length);
      const row = create('tr');
      if (!ids.length) {
        const body = childrenNamed(nid(this), 'tbody').pop();
        const into = body == null ? this.createTBody() : wrap(body);
        insertNode(into, row, null);
      } else {
        const end = index < 0 || index === ids.length, at = wrap(ids[end ? ids.length - 1 : index]);
        insertNode(at.parentNode, row, end ? null : at);
      }
      return row;
    },
    deleteRow(index) { I.needArgs(arguments.length, 1, 'deleteRow', 'HTMLTableElement'); removed('HTMLTableElement', 'deleteRow', rowIds(nid(this)), index); },
  });
  I.fixLengths(p, 'insertRow:0');
};
EXTRA.HTMLTableSectionElement = p => {
  getters(p, { rows() { const id = nid(this); return memo(this, 'rows', () => liveElements(() => childrenNamed(id, 'tr'), true)); } });
  defineProps(p, {
    insertRow(index = -1) { return inserted('HTMLTableSectionElement', 'insertRow', this, childrenNamed(nid(this), 'tr'), index, 'tr'); },
    deleteRow(index) { I.needArgs(arguments.length, 1, 'deleteRow', 'HTMLTableSectionElement'); removed('HTMLTableSectionElement', 'deleteRow', childrenNamed(nid(this), 'tr'), index); },
  });
  I.fixLengths(p, 'insertRow:0');
};
EXTRA.HTMLTableRowElement = p => {
  getters(p, {
    cells() { const id = nid(this); return memo(this, 'cells', () => liveElements(() => childrenNamed(id, 'td', 'th'), true)); },
    rowIndex() {
      const id = nid(this);
      let t = N.parent(id);
      if (t != null && !isHtml(t, 'table')) t = N.parent(t);
      return t != null && isHtml(t, 'table') ? rowIds(t).indexOf(id) : -1;
    },
    sectionRowIndex() {
      const id = nid(this), s = N.parent(id);
      if (s == null) return -1;
      return isHtml(s, 'table') ? rowIds(s).indexOf(id) : /^t(?:head|body|foot)$/.test(N.name(s)) ? childrenNamed(s, 'tr').indexOf(id) : -1;
    },
  });
  defineProps(p, {
    insertCell(index = -1) { return inserted('HTMLTableRowElement', 'insertCell', this, childrenNamed(nid(this), 'td', 'th'), index, 'td'); },
    deleteCell(index) { I.needArgs(arguments.length, 1, 'deleteCell', 'HTMLTableRowElement'); removed('HTMLTableRowElement', 'deleteCell', childrenNamed(nid(this), 'td', 'th'), index); },
  });
  I.fixLengths(p, 'insertCell:0');
};
EXTRA.HTMLTableCellElement = p => getters(p, {
  cellIndex() { const id = nid(this), r = N.parent(id); return r != null && isHtml(r, 'tr') ? childrenNamed(r, 'td', 'th').indexOf(id) : -1; },
});

// --- numbers ----------------------------------------------------------------
const labels = function () { I.loadChunk('forms'); return I.labelsOf(this); };
const clamp = (v, lo, hi) => Math.min(Math.max(v, lo), hi);
const number = (el, a, d) => { const v = parseNumber(attrOf(el, a)); return isNaN(v) ? d : v; };
const numeric = (C, k, read) => [read, function (v) { setAttr(nid(this), k, String(finite(C, k, v))); }];
EXTRA.HTMLMeterElement = p => {
  const low = m => number(m, 'min', 0), high = m => Math.max(low(m), number(m, 'max', 1));
  const between = (k, d) => numeric('HTMLMeterElement', k, function () { return clamp(number(this, k, d(this)), low(this), high(this)); });
  getters(p, {
    min: numeric('HTMLMeterElement', 'min', function () { return low(this); }),
    max: numeric('HTMLMeterElement', 'max', function () { return high(this); }),
    value: between('value', () => 0),
    low: between('low', low),
    high: numeric('HTMLMeterElement', 'high', function () { return clamp(number(this, 'high', high(this)), this.low, high(this)); }),
    optimum: between('optimum', m => (low(m) + high(m)) / 2),
    labels,
  });
};
EXTRA.HTMLProgressElement = p => {
  const top = el => { const v = number(el, 'max', 1); return v > 0 ? v : 1; };
  getters(p, {
    value: [function () { return clamp(number(this, 'value', 0), 0, top(this)); }, function (v) { setAttr(nid(this), 'value', String(Math.max(0, finite('HTMLProgressElement', 'value', v)))); }],
    max: [function () { return top(this); }, function (v) { v = finite('HTMLProgressElement', 'max', v); if (v > 0) setAttr(nid(this), 'max', String(v)); }],
    position() { return attrOf(this, 'value') === null ? -1 : this.value / this.max; },
    labels,
  });
};

// --- others -----------------------------------------------------------------
// Handlers of the window that are attributes of `<body>` and `<frameset>`.
const windowHandlers = p => getters(p, Object.fromEntries('afterprint beforeprint beforeunload blur error focus hashchange languagechange load message messageerror offline online pagehide pagereveal pageshow pageswap popstate rejectionhandled resize scroll storage unhandledrejection unload gamepadconnected gamepaddisconnected'.split(' ').map(type => ['on' + type, [
  function () { return this.ownerDocument === document ? I.getHandler(G, type) : null; },
  function (f) { if (this.ownerDocument === document) I.setHandler(G, type, f); },
]])));
EXTRA.HTMLBodyElement = EXTRA.HTMLFrameSetElement = windowHandlers;
EXTRA.HTMLMarqueeElement = p => {
  const amount = (a, k, d) => [function () { const v = parseUnsigned(attrOf(this, a)); return isNaN(v) ? d : v; }, function (v) { v = Math.trunc(+v) >>> 0; setAttr(nid(this), a, String(v > 0x7fffffff ? d : v)); }];
  getters(p, {
    scrollAmount: amount('scrollamount', 'scrollAmount', 6), scrollDelay: amount('scrolldelay', 'scrollDelay', 85),
    loop: [function () { const v = parseInteger(attrOf(this, 'loop')); return v > 0 ? v : -1; }, function (v) {
      v |= 0;
      if (v <= 0 && v !== -1) throw domErr('IndexSizeError', setterError('HTMLMarqueeElement', 'loop', `The provided value (${v}) is neither positive nor -1.`));
      setAttr(nid(this), 'loop', String(v));
    }],
  });
  defineProps(p, { start() { I.loadChunk('marquee'); I.marquee(this, true); }, stop() { I.loadChunk('marquee'); I.marquee(this, false); } });
};
// (Of their own because Trusted Types guard them.)
EXTRA.HTMLScriptElement = p => {
  const set = function (v) { const id = nid(this); I.replaceChildrenWith(id, () => N.setText(id, v === null || v === undefined ? '' : String(v))); };
  getters(p, { textContent: [function () { return N.text(nid(this)); }, set], innerText: [function () { return N.text(nid(this)); }, set] });
};
EXTRA.HTMLObjectElement = p => { I.frameMembers(p); defineProps(p, I.svgDocument); };
EXTRA.HTMLDataListElement = p => getters(p, { options() { const id = nid(this); return memo(this, 'options', () => liveElements(() => N.byTag(id, 'option'), true)); } });
EXTRA.HTMLMediaElement = p => {
  constants(I.ours.HTMLMediaElement, 'NETWORK_', 'EMPTY IDLE LOADING NO_SOURCE');
  constants(I.ours.HTMLMediaElement, 'HAVE_', 'NOTHING METADATA CURRENT_DATA FUTURE_DATA ENOUGH_DATA');
  const { get, set } = Object.getOwnPropertyDescriptor(p, 'preload');
  getters(p, { preload: [function () { return attrOf(this, 'preload') === '' ? 'auto' : get.call(this); }, set] });
};
EXTRA.HTMLMapElement = p => getters(p, { areas() { const id = nid(this); return memo(this, 'areas', () => liveElements(() => N.byTag(id, 'area'), true)); } });
EXTRA.HTMLLegendElement = p => getters(p, { form() { const f = this.parentNode; return f && f.localName === 'fieldset' ? f.form : null; } });
const loadingOf = el => (/^(lazy|eager)$/i.exec(attrOf(el, 'loading') ?? '')?.[1] ?? 'auto').toLowerCase();
EXTRA.HTMLImageElement = p => {
  // Where the image's box is in the document, 0 without one.
  const size = (key, i) => [function () { const r = N.rects(nid(this)); if (r.length) return Math.round(r[i + 2] / N.zoom(this[ID])); const v = parseUnsigned(attrOf(this, key)); return isNaN(v) ? N.imgState(nid(this))[i] : v; }, unsigned(key, 0, true)[1]];
  getters(p, { width: size('width', 0), height: size('height', 1) });
  const place = i => function () { const r = N.rects(nid(this)); return r.length ? Math.round(r[i]) : 0; };
  getters(p, { x: place(0), y: place(1) });
  getters(p, { loading: [function () { return loadingOf(this); }, function (v) { setAttr(nid(this), 'loading', v); }] });
};
EXTRA.HTMLIFrameElement = p => getters(p, { loading: [function () { return loadingOf(this); }, function (v) { setAttr(nid(this), 'loading', v); }] });
EXTRA.HTMLOutputElement = p => {
  // `defaultValue` is the content until `value` is set; then the two part.
  const own = el => I.ownState(el);
  getters(p, {
    value: [function () { return this.textContent; }, function (v) { const s = own(this); if (s.initial === undefined) s.initial = this.textContent; this.textContent = String(v); }],
    defaultValue: [function () { return own(this).initial ?? this.textContent; }, function (v) { const s = own(this); if (s.initial === undefined) this.textContent = String(v); else s.initial = String(v); }],
  });
  I.outputReset = el => { const s = own(el); if (s.initial !== undefined) { el.textContent = s.initial; s.initial = undefined; } };
};
EXTRA.HTMLInputElement = p => {
  const rendered = (key, i) => [function () { const r = N.rects(nid(this)); return this.type === 'image' && r.length ? Math.round(r[i] / N.zoom(this[ID])) : 0; }, unsigned(key, 0, true)[1]];
  getters(p, {
    width: rendered('width', 2), height: rendered('height', 3),
    size: [function () { return parseUnsigned(attrOf(this, 'size')) || 20; }, function (v) {
      v = Math.trunc(+v) >>> 0;
      if (!v) throw domErr('IndexSizeError', setterError('HTMLInputElement', 'size', 'The value provided is 0, which is an invalid size.'));
      setAttr(nid(this), 'size', String(v > 0x7fffffff ? 20 : v));
    }],
    formAction: action,
  });
};
const action = [function () { const v = attrOf(this, 'formaction'); return v ? N.resolve(v) ?? v : N.docUrl(); }, function (v) { setAttr(nid(this), 'formaction', v); }];
EXTRA.HTMLButtonElement = p => getters(p, { formAction: action });
EXTRA.HTMLBaseElement = p => getters(p, { href: [function () { const v = attrOf(this, 'href'); return v === null ? N.docUrl() : N.resolve(v) ?? v; }, function (v) { setAttr(nid(this), 'href', v); }] });
EXTRA.HTMLStyleElement = p => getters(p, { disabled: [function () { const s = this.sheet; return !!s && s.disabled; }, function (v) { const s = this.sheet; if (s) s.disabled = !!v; }] });
EXTRA.HTMLCanvasElement = p => {
  for (const key of ['width', 'height']) {
    const { get, set } = Object.getOwnPropertyDescriptor(p, key), initial = key === 'width' ? 300 : 150;
    getters(p, { [key]: [get, function (v) { v = Math.trunc(+v) >>> 0; set.call(this, v > 0x7fffffff ? initial : v); }] });
  }
};
EXTRA.HTMLOptionElement = p => getters(p, { text: [function () { return this.textContent.replace(/[ \t\n\f\r]+/g, ' ').replace(/^ | $/g, ''); }, function (v) { this.textContent = String(v); }] });
// Light dismiss of dialogs (`closedby`): the `dom` chunk asks.
I.closedBy = dlg => { const v = (attrOf(dlg, 'closedby') ?? '').toLowerCase(); return v === 'any' || v === 'closerequest' || v === 'none' ? v : 'auto'; };

// --- every HTML element -----------------------------------------------------
const stateOf = (el, a) => (N.getAttr(el, a) ?? '').toLowerCase();
const inherited = (el, a, read, initial) => { for (let id = nid(el); id != null && N.kind(id) === 1; id = N.parent(id)) { const v = N.getAttr(id, a); if (v !== null) { const r = read(v.toLowerCase()); if (r !== undefined) return r; } } return initial; };
const CAPITALIZE = v => (v === 'off' || v === 'none' ? 'none' : v === 'on' || v === 'sentences' || v === 'words' || v === 'characters' ? (v === 'on' ? 'sentences' : v) : 'sentences');
reflect(HTMLElement.prototype, MEMBERS.HTMLElement);
getters(HTMLElement.prototype, {
  spellcheck: [function () { return inherited(this, 'spellcheck', v => (v === 'false' ? false : v === 'true' || v === '' ? true : undefined), true); }, function (v) { setAttr(nid(this), 'spellcheck', String(!!v)); }],
  translate: [function () { return inherited(this, 'translate', v => (v === 'no' ? false : v === 'yes' || v === '' ? true : undefined), true); }, function (v) { setAttr(nid(this), 'translate', v ? 'yes' : 'no'); }],
  autocapitalize: [function () { const v = attrOf(this, 'autocapitalize'); return v === null || v === '' ? '' : CAPITALIZE(v.toLowerCase()); }, function (v) { setAttr(nid(this), 'autocapitalize', v); }],
  writingSuggestions: [function () { return String(inherited(this, 'writingsuggestions', v => v !== 'false', true)); }, function (v) { setAttr(nid(this), 'writingsuggestions', v); }],
  autocorrect: [function () { return stateOf(nid(this), 'autocorrect') !== 'off'; }, function (v) { setAttr(nid(this), 'autocorrect', v ? 'on' : 'off'); }],
  popover: [function () { const v = attrOf(this, 'popover'); if (v === null) return null; const l = v.toLowerCase(); return l === '' || l === 'auto' ? 'auto' : l === 'hint' ? 'hint' : 'manual'; }, function (v) { if (v === null || v === undefined) removeAttr(nid(this), 'popover'); else setAttr(nid(this), 'popover', v); }],
  contentEditable: [function () {
    const v = attrOf(this, 'contenteditable'), l = v === null ? null : v.toLowerCase();
    return l === '' || l === 'true' ? 'true' : l === 'false' || l === 'plaintext-only' ? l : 'inherit';
  }, function (v) {
    const l = String(v).toLowerCase();
    if (l === 'inherit') removeAttr(nid(this), 'contenteditable');
    else if (l === 'true' || l === 'false' || l === 'plaintext-only') setAttr(nid(this), 'contenteditable', l);
    else throw domErr('SyntaxError', setterError('HTMLElement', 'contentEditable', `The value provided ('${v}') is not one of 'true', 'false', 'plaintext-only', or 'inherit'.`));
  }],
});
getters(I.Element.prototype, { part: [function () { return memo(this, 'tl part', () => tokenList(this, 'part')); }, function (v) { setAttr(nid(this), 'part', v); }] });
// ARIA references to elements: the ones set (while the attribute says so with
// an empty value), else those its ids name.
{
  const explicit = new WeakMap();
  const root = id => I.WC ? I.WC.W.rootNode(id, false) : N.root(id);
  // A reference counts when its target is in the element's tree or one that
  // holds it.
  const reachable = (id, target) => {
    const W = I.wcN || (I.wcN = N.wc()), of = root(target);
    for (let r = root(id); r != null;) { if (r === of) return true; const host = W.host(r); r = host == null ? null : root(host); }
    return false;
  };
  const named = (el, ids) => ids.map(i => wrap(N.byIdIn(root(nid(el)), i))).filter(Boolean);
  for (const name of ['ActiveDescendantElement', 'ActionsElements', 'ControlsElements', 'DescribedByElements', 'DetailsElements', 'ErrorMessageElements', 'FlowToElements', 'LabelledByElements']) {
    const key = `aria${name}`, a = `aria-${name.replace(/Elements?$/, '').toLowerCase()}`, one = name.endsWith('Element');
    const bad = why => new TypeError(setterError('Element', key, why));
    getters(I.Element.prototype, { [key]: [function () {
      const id = nid(this), v = N.getAttr(id, a);
      if (v === null) return null;
      const set = (explicit.get(this) || {})[key];
      const list = v === '' && set ? set.filter(e => reachable(id, e[ID])) : named(this, v.split(/[ \t\n\f\r]+/).filter(Boolean).slice(0, one ? 1 : Infinity));
      if (one) return list[0] ?? null;
      const m = memo(this, key, () => ({ list: null }));
      if (!m.list || m.list.length !== list.length || m.list.some((e, i) => e !== list[i])) m.list = Object.freeze(list);
      return m.list;
    }, function (v) {
      const id = nid(this);
      let all = explicit.get(this);
      if (v === null || v === undefined) { if (all) delete all[key]; removeAttr(id, a); return; }
      if (!one && (typeof v !== 'object' || typeof v[Symbol.iterator] !== 'function')) throw bad('The provided value cannot be converted to a sequence.');
      const list = one ? [v] : [...v];
      if (!list.every(e => I.isA(e, 1))) throw bad("Failed to convert value to 'Element'.");
      if (!all) explicit.set(this, (all = {}));
      setAttr(id, a, '');
      all[key] = list;
    }] });
  }
}
// The members HTML shares with MathML elements (SVG has its own).
{
  const D = Object.getOwnPropertyDescriptors(HTMLElement.prototype), M = I.ours.MathMLElement.prototype;
  for (const k of ['style', 'dataset', 'tabIndex', 'autofocus', 'nonce', 'attributeStyleMap']) Object.defineProperty(M, k, D[k]);
  for (const k of ['focus', 'blur']) Object.defineProperty(M, k, D[k]);
}

// Classes without members of their own elsewhere, and those made already (the
// `forms` chunk does the form controls').
for (const name of new Set([...Object.keys(MEMBERS), ...Object.keys(EXTRA)])) {
  if (name === 'HTMLElement' || I.FORM_CLASSES.includes(` ${name} `)) continue;
  if (!htmlInits[name]) htmlInits[name] = p => I.moreMembers(name, p);
  if (HTML_CLASSES[name]) I.moreMembers(name, HTML_CLASSES[name].prototype);
}
({});
}
//# chunk named
'use strict';
{
const { I } = this;
const { document, htmlClassOf } = I;
const named = {
  Image: function Image(w, h) { const i = I.make('img'); if (w !== undefined) i.width = w; if (h !== undefined) i.height = h; return i; },
  Option: function Option(text, value, defaultSelected, selected) {
    const o = I.make('option');
    if (text !== undefined) o.text = text;
    if (value !== undefined) o.value = value;
    if (defaultSelected) o.defaultSelected = true;
    if (defaultSelected || selected) o.selected = !!selected;
    return o;
  },
};
// They share the prototype of the interface.
for (const k in named) {
  Object.defineProperty(named[k], 'prototype', { value: htmlClassOf('HTML' + k + 'Element').prototype, writable: false });
  Object.defineProperty(named[k], 'length', { value: 0, configurable: true });
}
(named);
}
//# chunk namedaudio
'use strict';
{
// (Its interface brings all of `media`.)
const { I } = this;
const named = {
  Audio: function Audio(src) { const a = I.make('audio'); I.setAttr(I.nid(a), 'preload', 'auto'); if (src !== undefined) a.src = src; return a; },
};
for (const k in named) {
  Object.defineProperty(named[k], 'prototype', { value: I.htmlClassOf('HTML' + k + 'Element').prototype, writable: false });
  Object.defineProperty(named[k], 'length', { value: 0, configurable: true });
}
(named);
}
//# chunk svgparts
'use strict';
{
// The rest of the SVG element members (the `svg` chunk loads this one):
// lengths with units, `preserveAspectRatio`, angles, length lists and the
// attributes of gradients, patterns, markers, masks, filters and text.
const { I, N } = this;
const G = globalThis;
I.loadChunk('dom');
I.loadChunk('svg');
const { ID, KEY, getters, defineProps, memo, domErr, nid, wrap } = I;
const { shown, lengthOf, cssPx, PER_UNIT, viewBoxOf, transformListOf, SVGLength, SVGAnimatedLength, SVGAnimatedRect, SVGAnimatedTransformList, SVGPreserveAspectRatio } = I.svgKit;
const illegal = name => { throw new TypeError(`Failed to construct '${name}': Illegal constructor`); };
const make = name => {
  const C = { [name]: class { constructor() { illegal(name); } } }[name];
  Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  return C;
};
const object = (C, state) => { const o = Object.create(C.prototype); o[KEY] = state; return o; };
const constants = I.constants;
const attr = (el, a) => N.getAttr(nid(el), a);
const words = (text, list, invalid) => (text === null ? list[0] : list.includes(text) ? text : invalid);

// --- lengths ----------------------------------------------------------------
// State: `{ el, name }` (an attribute), or `{ text }` of its own, with
// `write` when it belongs to a list.
const UNITS = ['', '%', 'em', 'ex', 'px', 'cm', 'mm', 'in', 'pt', 'pc'];
const INITIAL = {
  'svg width': '100%', 'svg height': '100%', 'filter x': '-10%', 'filter y': '-10%', 'filter width': '120%', 'filter height': '120%',
  'mask x': '-10%', 'mask y': '-10%', 'mask width': '120%', 'mask height': '120%', 'linearGradient x2': '100%', 'radialGradient cx': '50%',
  'radialGradient cy': '50%', 'radialGradient r': '50%', 'radialGradient fr': '0%', 'marker markerWidth': '3', 'marker markerHeight': '3',
};
const initial = (el, name) => {
  const tag = N.name(el[ID]);
  if (tag === 'radialGradient' && (name === 'fx' || name === 'fy')) return attr(el, `c${name[1]}`) ?? '50%';
  return INITIAL[`${tag} ${name}`] ?? '0';
};
const parse = text => {
  const m = /^\s*([-+]?(?:\d+\.?\d*|\.\d+)(?:e[-+]?\d+)?)(%|[a-z]*)\s*$/i.exec(text);
  return m ? [+m[1], m[2].toLowerCase()] : null;
};
const textOf = k => (k.el ? (k.live ? shown(k.el[ID], k.name) : attr(k.el, k.name)) ?? initial(k.el, k.name) : k.text);
const partsOf = k => parse(textOf(k)) || [0, ''];
const write = (k, number, unit) => {
  const text = `${number}${unit}`;
  if (k.el) I.setAttr(k.el[ID], k.name, text);
  else { k.text = text; if (k.write) k.write(); }
};
// What one `unit` is in user units.
const unitSize = (k, unit) => {
  const on = k.el || k.context;
  if (!unit) return 1;
  if (unit === 'em' || unit === 'ex') return (on ? cssPx(on, 'font-size') : 16) / (unit === 'ex' ? 2 : 1);
  if (unit === '%') return on ? lengthOf(on, k.name || 'x', '', '100%') / 100 : 0;
  return PER_UNIT[unit] || 0;
};
const typed = (u, member) => {
  u &= 0xffff;
  if (u < 1 || u > 10) throw domErr('NotSupportedError', `Failed to execute '${member}' on 'SVGLength': Cannot set value with unknown or invalid units (${u}).`);
  return UNITS[u - 1];
};
const number = (k, v) => { v = +v; if (!Number.isFinite(v)) throw new TypeError(`Failed to set the '${k}' property on 'SVGLength': The provided float value is non-finite.`); return Math.fround(v); };
const short = v => +Math.fround(v).toPrecision(6);
for (const C of [SVGLength, SVGPreserveAspectRatio, I.ours.SVGSVGElement, I.ours.SVGTextPathElement, I.ours.SVGTextContentElement]) I.touched(C);
getters(SVGLength.prototype, {
  unitType() { return UNITS.indexOf(partsOf(this[KEY])[1]) + 1; },
  value: [function () { const k = this[KEY]; return k.el ? lengthOf(k.el, k.name, initial(k.el, k.name), k.live ? undefined : attr(k.el, k.name) ?? undefined) : partsOf(k)[0] * unitSize(k, partsOf(k)[1]); },
    function (v) { const k = this[KEY], unit = partsOf(k)[1]; write(k, short(number('value', v) / (unitSize(k, unit) || 1)), unit); }],
  valueInSpecifiedUnits: [function () { return partsOf(this[KEY])[0]; }, function (v) { const k = this[KEY]; write(k, short(number('valueInSpecifiedUnits', v)), partsOf(k)[1]); }],
  valueAsString: [function () { return partsOf(this[KEY]).join(''); }, function (v) {
    const p = parse(String(v));
    if (!p || !UNITS.includes(p[1])) throw domErr('SyntaxError', `Failed to set the 'valueAsString' property on 'SVGLength': The value provided ('${v}') is invalid.`);
    write(this[KEY], ...p);
  }],
});
defineProps(SVGLength.prototype, {
  newValueSpecifiedUnits(unitType, valueInSpecifiedUnits) { I.needArgs(arguments.length, 2, 'newValueSpecifiedUnits', 'SVGLength'); write(this[KEY], short(+valueInSpecifiedUnits), typed(unitType, 'newValueSpecifiedUnits')); },
  convertToSpecifiedUnits(unitType) {
    I.needArgs(arguments.length, 1, 'convertToSpecifiedUnits', 'SVGLength');
    const k = this[KEY], unit = typed(unitType, 'convertToSpecifiedUnits');
    write(k, short(this.value / (unitSize(k, unit) || 1)), unit);
  },
});
constants(SVGLength, 'SVG_LENGTHTYPE_', 'UNKNOWN');
const length = name => function () { return memo(this, `len ${name}`, () => object(SVGAnimatedLength, { el: this, name })); };
const lengths = names => Object.fromEntries(names.split(' ').map(n => [n, length(n)]));

// --- length lists -----------------------------------------------------------
const more = () => I.loadChunk('svgmore');
let lengthListClass;
const lengthClass = () => lengthListClass || (more(), lengthListClass = I.svgListClass('SVGLengthList', {
  parse: text => text.trim().split(/\s*,\s*|\s+/).filter(t => parse(t)),
  wrap: (text, changed, context, name) => object(SVGLength, { text, write: changed, context, name }),
  adopt(item, changed) {
    if (!(item instanceof SVGLength)) throw new TypeError("parameter 1 is not of type 'SVGLength'.");
    const k = item[KEY];
    if (k.el || k.write) return this.wrap(textOf(k), changed, k.el || k.context, k.name);
    k.write = changed;
    return item;
  },
  text: item => textOf(item[KEY]),
}));
const SVGAnimatedLengthList = make('SVGAnimatedLengthList');
const SVGAnimatedAngle = make('SVGAnimatedAngle');
const SVGAnimatedPreserveAspectRatio = make('SVGAnimatedPreserveAspectRatio');
for (const C of [SVGAnimatedLengthList, SVGAnimatedAngle, SVGAnimatedPreserveAspectRatio]) getters(C.prototype, { baseVal() { return this[KEY](); }, animVal() { return this[KEY](); } });
const listOf = name => function () { return memo(this, `list of ${name}`, () => object(SVGAnimatedLengthList, () => lengthClass()[1](this, name))); };

// --- preserveAspectRatio ----------------------------------------------------
const ALIGN = ['none', 'xMinYMin', 'xMidYMin', 'xMaxYMin', 'xMinYMid', 'xMidYMid', 'xMaxYMid', 'xMinYMax', 'xMidYMax', 'xMaxYMax'];
const ratioOf = el => {
  const m = /^\s*(?:defer\s+)?(\w+)(?:\s+(meet|slice))?\s*$/.exec(attr(el, 'preserveAspectRatio') ?? ''), a = m ? ALIGN.indexOf(m[1]) : -1;
  return a < 0 ? [6, 1] : [a + 1, m[2] === 'slice' ? 2 : 1];
};
const ratioPart = (key, i, most) => [function () { return ratioOf(this[KEY])[i]; }, function (v) {
  v &= 0xffff;
  if (v < 1 || v > most) throw domErr('NotSupportedError', `Failed to set the '${key}' property on 'SVGPreserveAspectRatio': The ${key === 'align' ? 'alignment' : 'meetOrSlice'} provided is invalid.`);
  const r = ratioOf(this[KEY]);
  r[i] = v;
  I.setAttr(this[KEY][ID], 'preserveAspectRatio', `${ALIGN[r[0] - 1]}${r[1] === 2 ? ' slice' : r[0] === 1 ? '' : ' meet'}`);
}];
getters(SVGPreserveAspectRatio.prototype, { align: ratioPart('align', 0, 10), meetOrSlice: ratioPart('meetOrSlice', 1, 2) });
const fit = {
  preserveAspectRatio() { return memo(this, 'ratio', () => { const v = object(SVGPreserveAspectRatio, this); return object(SVGAnimatedPreserveAspectRatio, () => v); }); },
};
const box = { viewBox() { return memo(this, 'viewBox', () => object(SVGAnimatedRect, { get: live => viewBoxOf(this, live) })); } };

// --- members by class -------------------------------------------------------
const href = { href() { return I.svgString(this, N.getAttr(nid(this), 'href') === null && N.getAttr(this[ID], 'xlink:href') !== null ? 'xlink:href' : 'href'); } };
const tests = { requiredExtensions() { more(); return I.svgStrings(this, 'requiredExtensions'); }, systemLanguage() { more(); return I.svgStrings(this, 'systemLanguage'); } };
const transforms = name => ({ [name]() { return object(SVGAnimatedTransformList, { get: live => transformListOf(this, name, live) }); } });
const numeric = (name, initial) => function () { return I.svgNumber(this, name, initial); };
const enumeration = (name, list, initial) => function () { return I.svgEnum(this, name, list, initial); };
const string = (name, fallback = '') => [function () { return attr(this, name) ?? fallback; }, function (v) { I.setAttr(nid(this), name, v); }];
const flag = name => [function () { return attr(this, name) !== null; }, function (v) { if (v) I.setAttr(nid(this), name, ''); else I.removeAttr(nid(this), name); }];
const add = (name, members) => { I.touched(G[name]); getters(G[name].prototype, members); };
const ANCHOR = Object.getOwnPropertyDescriptors(I.ours.HTMLAnchorElement.prototype);
for (const k of ['download', 'ping', 'rel', 'relList', 'hreflang', 'type', 'referrerPolicy']) Object.defineProperty(I.ours.SVGAElement.prototype, k, ANCHOR[k]);
add('SVGAElement', { target() { return I.svgString(this, 'target'); }, ...href });
add('SVGFilterElement', { ...lengths('x y width height'), ...href });
add('SVGForeignObjectElement', lengths('x y width height'));
add('SVGGeometryElement', { pathLength: numeric('pathLength') });
add('SVGGradientElement', { ...transforms('gradientTransform'), ...href });
add('SVGLinearGradientElement', lengths('x1 y1 x2 y2'));
add('SVGRadialGradientElement', lengths('cx cy r fx fy fr'));
add('SVGMaskElement', { ...lengths('x y width height'), ...tests });
add('SVGPatternElement', { ...lengths('x y width height'), ...tests, ...transforms('patternTransform'), ...href, ...box, ...fit });
add('SVGMarkerElement', {
  ...lengths('refX refY markerWidth markerHeight'), ...box, ...fit,
  markerUnits: enumeration('markerUnits', ['userSpaceOnUse', 'strokeWidth'], 2),
  // `orient`: `auto`, `auto-start-reverse` or an angle.
  orientType() { const el = this; return Object.defineProperty(I.svgEnum(el, 'orient', ['auto', '', 'auto-start-reverse'], 2), 'animVal', { get() { return this.baseVal; }, configurable: true }); },
  orientAngle() {
    const text = attr(this, 'orient') ?? '', a = (more(), I.svgAngle());
    if (/^\s*[-+.\d]/.test(text)) try { a.valueAsString = text.trim(); } catch (_) {}
    return object(SVGAnimatedAngle, () => a);
  },
});
defineProps(I.ours.SVGMarkerElement.prototype, {
  setOrientToAuto() { I.setAttr(nid(this), 'orient', 'auto'); },
  setOrientToAngle(angle) { if (!(angle instanceof I.ours.SVGAngle)) throw new TypeError("Failed to execute 'setOrientToAngle' on 'SVGMarkerElement': parameter 1 is not of type 'SVGAngle'."); I.setAttr(nid(this), 'orient', angle.valueAsString); },
});
constants(I.ours.SVGMarkerElement, 'SVG_MARKERUNITS_', 'UNKNOWN USERSPACEONUSE STROKEWIDTH');
constants(I.ours.SVGMarkerElement, 'SVG_MARKER_ORIENT_', 'UNKNOWN AUTO ANGLE');
// A percentage or number.
add('SVGGraphicsElement', tests);
add('SVGMPathElement', href);
const smil = () => { I.loadChunk('smil'); return I.smil; };
const smilHandler = type => [function () { nid(this); return I.getHandler(this, type); }, function (v) { nid(this); I.setHandler(this, type, v); }];
add('SVGAnimationElement', { targetElement() { return smil().target(this); }, onbegin: smilHandler('begin'), onend: smilHandler('end'), onrepeat: smilHandler('repeat'), ...tests });
defineProps(I.ours.SVGAnimationElement.prototype, {
  beginElement() { smil().begin(this, 0); },
  beginElementAt(offset) { I.needArgs(arguments.length, 1, 'beginElementAt', 'SVGAnimationElement'); smil().begin(this, smil().finite(offset, 'beginElementAt')); },
  endElement() { smil().end(this, 0); },
  endElementAt(offset) { I.needArgs(arguments.length, 1, 'endElementAt', 'SVGAnimationElement'); smil().end(this, smil().finite(offset, 'endElementAt')); },
  getCurrentTime() { return smil().time(this); },
  getSimpleDuration() { return smil().duration(this); },
  getStartTime() { return smil().startTime(this); },
});
add('SVGStopElement', { offset() {
  const el = this, at = () => { const p = parse(attr(el, 'offset') ?? ''); return p ? (p[1] === '%' ? p[0] / 100 : p[0]) : 0; };
  const o = I.svgNumber(el, 'offset');
  getters(o, { baseVal: [at, v => I.setAttr(el[ID], 'offset', String(+v || 0))], animVal: at });
  return o;
} });
add('SVGSymbolElement', { ...box, ...fit, ...tests });
add('SVGSVGElement', { ...box, ...fit, ...lengths('x y width height') });
add('SVGImageElement', {
  ...lengths('x y width height'), ...href, ...fit,
  crossOrigin: [function () { const v = attr(this, 'crossorigin'); return v === null ? null : /^use-credentials$/i.test(v) ? 'use-credentials' : 'anonymous'; }, function (v) { if (v == null) I.removeAttr(nid(this), 'crossorigin'); else I.setAttr(nid(this), 'crossorigin', v); }],
  decoding: [function () { return words((attr(this, 'decoding') ?? 'auto').toLowerCase(), ['auto', 'sync', 'async'], 'auto'); }, function (v) { I.setAttr(nid(this), 'decoding', v); }],
});
add('SVGUseElement', { ...lengths('x y width height'), ...href });
add('SVGScriptElement', { ...href, async: flag('async'), type: string('type') });
add('SVGStyleElement', {
  type: string('type'), media: string('media'), title: string('title'),
  sheet() { I.loadChunk('wc'); return I.WC.sheetOf(this); },
  disabled: [function () { const s = this.sheet; return !!s && s.disabled; }, function (v) { const s = this.sheet; if (s) s.disabled = v; }],
});
add('SVGTextPositioningElement', { x: listOf('x'), y: listOf('y'), dx: listOf('dx'), dy: listOf('dy'), rotate() { more(); return I.svgNumbers(this, 'rotate'); } });
add('SVGTextPathElement', {
  startOffset: length('startOffset'), ...href,
  method: enumeration('method', ['align', 'stretch']), spacing: enumeration('spacing', ['auto', 'exact'], 2), side: enumeration('side', ['left', 'right']),
});
constants(I.ours.SVGTextPathElement, 'TEXTPATH_METHODTYPE_', 'UNKNOWN ALIGN STRETCH');
constants(I.ours.SVGTextPathElement, 'TEXTPATH_SPACINGTYPE_', 'UNKNOWN AUTO EXACT');
constants(I.ours.SVGTextPathElement, 'TEXTPATH_SIDETYPE_', 'UNKNOWN LEFT RIGHT');
constants(I.ours.SVGTextContentElement, 'LENGTHADJUST_', 'UNKNOWN SPACING SPACINGANDGLYPHS');
const zoom = { zoomAndPan: [function () { return attr(this, 'zoomAndPan') === 'disable' ? 1 : 2; }, function (v) { v &= 0xffff; if (v === 1 || v === 2) I.setAttr(nid(this), 'zoomAndPan', v === 1 ? 'disable' : 'magnify'); }] };
add('SVGViewElement', { ...box, ...fit, ...zoom });
add('SVGSVGElement', zoom);
for (const name of ['SVGViewElement', 'SVGSVGElement']) constants(G[name], 'SVG_ZOOMANDPAN_', 'UNKNOWN DISABLE MAGNIFY');
for (const [name, attrs] of [['SVGRectElement', 'x y width height rx ry'], ['SVGCircleElement', 'cx cy r'], ['SVGEllipseElement', 'cx cy rx ry'], ['SVGLineElement', 'x1 y1 x2 y2'], ['SVGTextContentElement', 'textLength']]) add(name, lengths(attrs));
defineProps(I.ours.SVGSVGElement.prototype, {
  createSVGLength() { return object(SVGLength, { text: '0' }); },
  // Shapes whose boxes meet, or lie within, `rect` (this image's user space).
  getIntersectionList(rect, reference) { return hits(this, rect, reference, false); },
  getEnclosureList(rect, reference) { return hits(this, rect, reference, true); },
  checkIntersection(element, rect) { return meets(element, rect, false); },
  checkEnclosure(element, rect) { return meets(element, rect, true); },
  suspendRedraw() { return 1; }, unsuspendRedraw() {}, unsuspendRedrawAll() {},
});
const SHAPES = 'circle, ellipse, image, line, path, polygon, polyline, rect, text, use';
function meets(el, rect, whole) {
  if (!(el instanceof I.ours.SVGGraphicsElement)) return false;
  const svg = el.ownerSVGElement;
  if (!svg || !el.matches(SHAPES)) return false;
  const b = el.getBBox(), m = svg.getScreenCTM().inverse().multiply(el.getScreenCTM());
  const xs = [], ys = [];
  for (const [x, y] of [[b.x, b.y], [b.x + b.width, b.y], [b.x, b.y + b.height], [b.x + b.width, b.y + b.height]]) { xs.push(m.a * x + m.c * y + m.e); ys.push(m.b * x + m.d * y + m.f); }
  const x0 = Math.min(...xs), x1 = Math.max(...xs), y0 = Math.min(...ys), y1 = Math.max(...ys), r = [+rect.x, +rect.y, +rect.x + +rect.width, +rect.y + +rect.height];
  if (whole) return x0 >= r[0] && y0 >= r[1] && x1 <= r[2] && y1 <= r[3];
  return x0 < r[2] && x1 > r[0] && y0 < r[3] && y1 > r[1];
}
const hits = (svg, rect, reference, whole) => I.staticList([...(reference || svg).querySelectorAll(SHAPES)].filter(el => meets(el, rect, whole)));
Object.defineProperty(G, 'SVGLengthList', { get: function pending() { const [C] = lengthClass(); defineProps(G, { SVGLengthList: C }); I.fixInterface(C, true); return C; }, configurable: true });
({ SVGAnimatedLengthList, SVGAnimatedAngle, SVGAnimatedPreserveAspectRatio });
}
//# chunk internals
'use strict';
{
// `ElementInternals`: form-associated custom elements, their validity and
// value, custom states and default ARIA semantics (which nothing reads: there
// is no accessibility tree).
const { I, N } = this;
const G = globalThis;
I.loadChunk('wc');
I.loadChunk('forms');
const { ID, KEY, getters, defineProps, domErr, wrap, report, illegal } = I;
const F = I.F;
const on = member => `Failed to execute '${member}' on 'ElementInternals': `;
const FLAGS = ['valueMissing', 'typeMismatch', 'patternMismatch', 'tooLong', 'tooShort', 'rangeUnderflow', 'rangeOverflow', 'stepMismatch', 'badInput', 'customError'];

class CustomStateSet {
  constructor() { illegal(); }
  has(value) { return this[KEY].set.has(String(value)); }
  add(value) { const k = this[KEY]; k.set.add(String(value)); k.changed(); return this; }
  delete(value) { const k = this[KEY], had = k.set.delete(String(value)); if (had) k.changed(); return had; }
  clear() { const k = this[KEY]; k.set.clear(); k.changed(); }
  forEach(callback, self) { for (const v of [...this[KEY].set]) callback.call(self, v, v, this); }
  keys() { return this[KEY].set.keys(); }
  values() { return this[KEY].set.values(); }
  entries() { return this[KEY].set.entries(); }
  [Symbol.iterator]() { return this[KEY].set.values(); }
}
getters(CustomStateSet.prototype, { size() { return this[KEY].set.size; } });

// State: `{ el, id, states, aria }`.
const states = new WeakMap();
const associated = (internals, member, set) => {
  const k = internals[KEY];
  if (!F.associated(k.id)) throw domErr('NotSupportedError', (set ? `Failed to read the '${member}' property from 'ElementInternals': ` : on(member)) + 'The target element is not a form-associated custom element.');
  return k;
};
const value = (v, where) => {
  if (v === null || v === undefined) return [];
  if (v instanceof I.ours.FormData) return I.formEntries(v);
  if (v instanceof I.ours.File) return [null, I.formValue(v)];
  return [null, String(v)];
};
const fire = (el, type) => {
  const ev = new I.Event(type, { cancelable: true });
  ev[I.EV].trusted = true;
  return I.dispatch(el, ev);
};
const invalid = id => { const v = F.validity(id); return v[1] && v[0] !== 0; };
class ElementInternals {
  constructor() { illegal(); }
  setFormValue(v, state) {
    I.needArgs(arguments.length, 1, 'setFormValue', 'ElementInternals');
    const k = associated(this, 'setFormValue');
    F.setInternalsValue(k.id, value(v));
  }
  setValidity(flags = {}, message = '', anchor) {
    const k = associated(this, 'setValidity');
    if (flags === null || typeof flags !== 'object') flags = {};
    const bits = FLAGS.reduce((n, f, i) => (flags[f] ? n | (1 << i) : n), 0);
    message = String(message);
    if (bits && message === '') throw new TypeError(on('setValidity') + 'The second argument should not be empty if one or more flags in the first argument are true.');
    if (anchor !== undefined && anchor !== null) {
      if (!I.isA(anchor, 1)) throw new TypeError(on('setValidity') + "parameter 3 is not of type 'HTMLElement'.");
      let n = anchor;
      while (n && n !== k.el) n = n.parentNode || n.host || null;
      if (!n) throw domErr('NotFoundError', on('setValidity') + 'The Element argument should be a shadow-including inclusive descendant of the target element.');
    }
    F.setInternalsValidity(k.id, bits, bits ? message : '', bits && anchor ? anchor[ID] : undefined);
  }
  checkValidity() { const k = associated(this, 'checkValidity'); return !invalid(k.id) || (fire(k.el, 'invalid'), false); }
  reportValidity() {
    const k = associated(this, 'reportValidity');
    if (!invalid(k.id)) return true;
    if (fire(k.el, 'invalid')) F.showMessage(k.id);
    return false;
  }
}
getters(ElementInternals.prototype, {
  form() { return wrap(F.owner(associated(this, 'form', true).id)); },
  labels() { return I.labelsOf(associated(this, 'labels', true).el); },
  willValidate() { return F.validity(associated(this, 'willValidate', true).id)[1]; },
  validity() { const k = associated(this, 'validity', true); if (!k.validity) { k.validity = Object.create(I.ours.ValidityState.prototype); k.validity[KEY] = k.id; } return k.validity; },
  validationMessage() { return F.validity(associated(this, 'validationMessage', true).id)[2]; },
  shadowRoot() { const r = I.wcN.shadowOf(this[KEY].id); return r == null ? null : wrap(r); },
  states() {
    const k = this[KEY];
    if (!k.states) {
      k.states = Object.create(CustomStateSet.prototype);
      const set = new Set();
      k.states[KEY] = { set, changed: () => { F.setCustomStates(k.id, [...set]); I.mark(); } };
    }
    return k.states;
  },
});
// ARIAMixin: kept here instead of in attributes.
for (const name of Object.getOwnPropertyNames(I.Element.prototype)) {
  if (name !== 'role' && (!/^aria[A-Z]/.test(name) || name === 'ariaNotify')) continue;
  const list = name.endsWith('Elements');
  getters(ElementInternals.prototype, { [name]: [function () { const a = this[KEY].aria; return (a && a[name]) ?? null; }, function (v) {
    const k = this[KEY];
    (k.aria || (k.aria = { __proto__: null }))[name] = v === null || v === undefined ? null : list ? Object.freeze([...v]) : name.endsWith('Element') ? v : String(v);
  }] });
}
if (!I.wcN) I.wcN = N.wc();
I.attachInternals = el => {
  const fail = why => { throw domErr('NotSupportedError', `Failed to execute 'attachInternals' on 'HTMLElement': ${why}`); };
  const id = I.nid(el), d = I.ceDefinition(id);
  if (N.getAttr(id, 'is') !== null) fail('Unable to attach ElementInternals to a customized built-in element.');
  if (!d) fail('Unable to attach ElementInternals to non-custom elements.');
  if (d.disabled.includes('internals')) fail('ElementInternals is disabled by disabledFeature static field.');
  if (states.has(el)) fail('ElementInternals for the specified element was already attached.');
  states.set(el, true);
  if (d.form) F.associate(id);
  const i = Object.create(ElementInternals.prototype);
  i[KEY] = { el, id, states: null, aria: null, validity: null };
  return i;
};

// --- reactions --------------------------------------------------------------
// Form owner and disabledness of each form-associated element as last told.
const faces = new Map();
const callback = (el, f, args) => { try { Reflect.apply(f, el, args); } catch (e) { report(e); } };
const DISABLED = 1 << 9;
const tell = (id, s) => {
  const el = wrap(id);
  if (!el) { faces.delete(id); return; }
  const owner = F.owner(id);
  if (owner !== s.owner) { s.owner = owner; if (s.form.associated) callback(el, s.form.associated, [wrap(owner)]); }
  const disabled = (F.flags(id) & DISABLED) !== 0;
  if (disabled !== s.disabled) { s.disabled = disabled; if (s.form.disabled) callback(el, s.form.disabled, [disabled]); }
};
const tellAll = () => { for (const [id, s] of [...faces]) tell(id, s); };
const tellWithin = roots => { for (const [id, s] of [...faces]) if (roots.some(r => contains(r, id))) tell(id, s); };
const contains = (r, id) => { for (let n = id; n != null; n = N.parent(n) ?? I.wcN.host(n)) if (n === r) return true; return false; };
I.formAssociate = (el, d) => {
  const id = el[ID];
  F.associate(id);
  const s = { form: d.form, owner: null, disabled: false };
  faces.set(id, s);
  tell(id, s);
};
I.formReset = form => {
  const own = [...faces].filter(([, s]) => s.form.reset && s.owner === form[ID]);
  for (const [id, s] of own) callback(wrap(id), s.form.reset, []);
};
const { ceIns, ceRem, ceAttr, ceGone } = I;
I.ceIns = (pid, added, moved) => { ceIns(pid, added, moved); if (faces.size) tellWithin(added); };
I.ceRem = (pid, removed) => {
  const post = ceRem(pid, removed);
  if (!faces.size) return post;
  const gone = [...faces].filter(([id]) => removed.some(r => contains(r, id)));
  return !gone.length ? post : () => { if (post) post(); for (const [id, s] of gone) tell(id, s); };
};
I.ceAttr = (id, name) => {
  const post = ceAttr(id, name);
  if (!faces.size || !/^(?:disabled|form|id)$/.test(name)) return post;
  return (v, ns) => { if (post) post(v, ns); if (name !== 'id' || N.name(id) === 'form') tellAll(); };
};
I.ceGone = id => { faces.delete(id); ceGone(id); };
for (const C of [ElementInternals, CustomStateSet]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
({ ElementInternals, CustomStateSet });
}
