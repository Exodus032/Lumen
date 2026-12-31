// Rarely used interfaces, one chunk per feature (see `natives::chunk_source`).
//# chunk xml
'use strict';
{
// XML documents, namespaced nodes and XPath. Parsing, serialization and
// expressions run in Rust (`webxml.rs`); this is their WebIDL surface.
const { I, N } = this;
I.loadChunk('dom');
const { KEY, ID, NS, wrap, domErr, defineProps, getters, illegal, idOf } = I;
const G = globalThis;
const X = I.X || (I.X = N.xml());
const XML_NS = 'http://www.w3.org/XML/1998/namespace', XMLNS_NS = 'http://www.w3.org/2000/xmlns/';
const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
const fail = (on, member, message) => `Failed to execute '${member}' on '${on}': ${message}`;
const need = (args, n, on, member) => {
  if (args.length < n) throw new TypeError(fail(on, member, `${n} argument${n > 1 ? 's' : ''} required, but only ${args.length} present.`));
};

class XMLDocument extends I.Document {
  constructor() { illegal(); }
}
tag(XMLDocument, 'XMLDocument');
Object.defineProperty(XMLDocument, 'length', { value: 0 });
I.XMLDocument = XMLDocument;

// DOM "validate and extract" for elements: the message, or nothing.
const prefixOf = n => { const i = n.indexOf(':'); return i < 0 ? null : n.slice(0, i); };
const badNamespace = (ns, qname) => {
  const p = prefixOf(qname);
  return (p !== null && !ns) || (p === 'xml' && ns !== XML_NS) || ((qname === 'xmlns' || p === 'xmlns') !== (ns === XMLNS_NS));
};
// (`what`: 0 an element's name, 1 an attribute's.)
const checkName = (n, member, what = 0) => {
  const p = prefixOf(n);
  if ((p !== null && !X.validName(p, 2)) || !X.validName(p === null ? n : n.slice(p.length + 1), what)) throw domErr('InvalidCharacterError', fail('Document', member, `The qualified name provided ('${n}') contains the invalid name-start character '${n[0] || ''}'.`));
};
I.createNS = (ns, qname) => {
  ns = ns == null ? '' : String(ns);
  checkName(qname, 'createElementNS');
  if (badNamespace(ns, qname)) throw domErr('NamespaceError', fail('Document', 'createElementNS', `The namespace URI provided ('${ns}') is not valid for the qualified name provided ('${qname}').`));
  return wrap(X.element(ns, qname));
};
I.checkAttrNS = (ns, qname) => {
  checkName(qname, 'setAttributeNS', 1);
  if (badNamespace(ns, qname)) throw domErr('NamespaceError', fail('Element', 'setAttributeNS', `'${ns}' is an invalid namespace for attributes.`));
};
I.createXmlElement = (type, name) => {
  name = String(name);
  if (!X.validName(name, 0)) throw domErr('InvalidCharacterError', fail('Document', 'createElement', `The tag name provided ('${name}') is not a valid name.`));
  // (All of it is the local name.)
  return wrap(X.element(type === 'application/xhtml+xml' ? NS[0] : '', name, true));
};
// The page's own document is an XML one.
I.mainXml = () => {
  const d = I.document, type = N.contentType();
  Object.setPrototypeOf(d, XMLDocument.prototype);
  Object.defineProperty(d, 'createElement', { value: name => I.createXmlElement(type, name), writable: true, configurable: true });
};
I.createCdata = (doc, data) => {
  if (doc.contentType === 'text/html') throw domErr('NotSupportedError', fail('Document', 'createCDATASection', 'This operation is not supported for HTML documents.'));
  if (data.includes(']]>')) throw domErr('InvalidCharacterError', fail('Document', 'createCDATASection', "String cannot contain ']]>' since that is the end delimiter of a CData section."));
  return wrap(X.cdata(data));
};
I.createInstruction = (doc, target, data) => {
  if (!X.isName(target)) throw domErr('InvalidCharacterError', fail('Document', 'createProcessingInstruction', `The target provided ('${target}') is not a valid name.`));
  if (data.includes('?>')) throw domErr('InvalidCharacterError', fail('Document', 'createProcessingInstruction', `The data provided ('${data}') contains '?>'.`));
  return wrap(X.instruction(target, data));
};
I.createDoctype = (doc, name, publicId, systemId) => {
  if (systemId === undefined) throw new TypeError(fail('DOMImplementation', 'createDocumentType', '3 arguments required, but fewer present.'));
  name = String(name);
  if (!X.validName(name, 3)) throw domErr('InvalidCharacterError', fail('DOMImplementation', 'createDocumentType', `The qualified name provided ('${name}') contains the invalid name-start character '${name[0]}'.`));
  return I.own(doc, wrap(X.doctype(name, String(publicId), String(systemId))));
};
I.createXmlDocument = (ns, qname, doctype) => {
  ns = ns == null ? '' : String(ns);
  qname = qname === null ? '' : String(qname);
  if (doctype != null && !(doctype instanceof I.ours.DocumentType)) throw new TypeError(fail('DOMImplementation', 'createDocument', "parameter 3 is not of type 'DocumentType'."));
  if (qname !== '') {
    checkName(qname, 'createDocument');
    if (badNamespace(ns, qname)) throw domErr('NamespaceError', fail('DOMImplementation', 'createDocument', `The namespace URI provided ('${ns}') is not valid for the qualified name provided ('${qname}').`));
  }
  const d = I.liteDocument(null, ns === NS[0] ? 'application/xhtml+xml' : ns === NS[1] ? 'image/svg+xml' : 'application/xml');
  if (doctype) d.appendChild(doctype);
  if (qname !== '') d.appendChild(d.createElementNS(ns, qname));
  return I.blankDocument(d);
};
// `strict` (XMLHttpRequest): null instead of a document showing the errors.
I.parseXml = (src, type, strict) => {
  const d = I.liteDocument(null, type);
  return X.parse(d[ID], src) && strict ? null : d;
};
I.xmlDeclaration = (doc, key) => {
  const m = new RegExp(`${key}="([^"]*)"`).exec(X.declaration(doc[ID]));
  return m ? m[1] : null;
};

// --- XPath ------------------------------------------------------------------
class XPathResult {
  constructor() { illegal(); }
  // (An iterator is dead after any change to the document: ids stay valid.)
  iterateNext() {
    const s = this[KEY];
    if (s.type !== 4 && s.type !== 5) throw new TypeError(fail('XPathResult', 'iterateNext', 'The result type is not an iterator.'));
    if (stale(s)) throw domErr('InvalidStateError', fail('XPathResult', 'iterateNext', 'The document has mutated since the result was returned.'));
    return s.next < s.value.length ? nodeOf(s.value[s.next++]) : null;
  }
  snapshotItem(index) {
    const s = this[KEY];
    if (!arguments.length) need(arguments, 1, 'XPathResult', 'snapshotItem');
    if (s.type !== 6 && s.type !== 7) throw new TypeError(fail('XPathResult', 'snapshotItem', 'The result type is not a snapshot.'));
    return s.value[index >>> 0] ?? null;
  }
}
const nodeOf = i => (typeof i === 'number' ? wrap(i) : wrap(i[0]).getAttributeNode(i[1]));
const stale = s => s.epoch !== I.epoch();
const TYPES = ['ANY_TYPE', 'NUMBER_TYPE', 'STRING_TYPE', 'BOOLEAN_TYPE', 'UNORDERED_NODE_ITERATOR_TYPE', 'ORDERED_NODE_ITERATOR_TYPE', 'UNORDERED_NODE_SNAPSHOT_TYPE', 'ORDERED_NODE_SNAPSHOT_TYPE', 'ANY_UNORDERED_NODE_TYPE', 'FIRST_ORDERED_NODE_TYPE'];
TYPES.forEach((k, value) => { for (const o of [XPathResult, XPathResult.prototype]) Object.defineProperty(o, k, { value, enumerable: true }); });
const typed = (key, types, what) => [key, function () {
  const s = this[KEY];
  if (!types.includes(s.type)) throw new TypeError(`Failed to read the '${key}' property from 'XPathResult': The result type is not ${what}.`);
  return key === 'snapshotLength' ? s.value.length : key === 'singleNodeValue' ? s.value[0] ?? null : s.value;
}];
getters(XPathResult.prototype, Object.fromEntries([
  ['resultType', function () { return this[KEY].type; }],
  typed('numberValue', [1], 'a number'), typed('stringValue', [2], 'a string'), typed('booleanValue', [3], 'a boolean'),
  typed('singleNodeValue', [8, 9], 'a single node'),
  ['invalidIteratorState', function () { const s = this[KEY]; return (s.type === 4 || s.type === 5) && stale(s); }],
  typed('snapshotLength', [6, 7], 'a snapshot'),
]));
class XPathExpression {
  constructor() { illegal(); }
  evaluate(contextNode, type = 0, inResult = null) {
    need(arguments, 1, 'XPathExpression', 'evaluate');
    return evaluate(this[KEY], contextNode, type, 'XPathExpression', 1);
  }
}
function resolvePrefix(resolver, prefix) {
  let uri = null;
  // (A resolver that throws resolves nothing, as in Blink.)
  try {
    if (typeof resolver === 'function') uri = resolver.call(undefined, prefix);
    else if (resolver && typeof resolver.lookupNamespaceURI === 'function') uri = resolver.lookupNamespaceURI(prefix);
  } catch (_) {}
  return uri == null ? null : String(uri);
}
function compile(source, resolver, on, member, position) {
  source = String(source);
  if (resolver != null && typeof resolver !== 'object' && typeof resolver !== 'function') throw new TypeError(fail(on, member, `parameter ${position} is not of type 'Object'.`));
  const parsed = X.xpath(source);
  if (!parsed) throw domErr('SyntaxError', fail(on, member, `The string '${source}' is not a valid XPath expression.`));
  const uris = parsed[0].map(p => resolvePrefix(resolver, p));
  if (uris.includes(null)) throw domErr('NamespaceError', fail(on, member, `The string '${source}' contains unresolvable namespaces.`));
  return { run: parsed[1], uris };
}
function evaluate(expression, node, type, on, position) {
  const attr = node instanceof I.ours.Attr ? node : null;
  if (!attr && (node === null || typeof node !== 'object' || !(ID in node))) throw new TypeError(fail(on, 'evaluate', `parameter ${position} is not of type 'Node'.`));
  if (!attr && [2, 10, 11].includes(node.nodeType)) throw domErr('NotSupportedError', fail(on, 'evaluate', `The node provided is '${node.nodeName}', which is not a valid context node type.`));
  type = type & 0xffff;
  const el = attr ? attr.ownerElement : node;
  let r = null;
  if (el) r = expression.run(el[ID], attr && attr.name, type > 9 ? 0 : type, expression.uris);
  // An attribute without an element: nothing to walk.
  else r = [type === 0 || type > 9 ? 4 : type, type === 1 ? NaN : type === 2 ? '' : type === 3 ? false : []];
  if (r === 'conversion') throw domErr('SyntaxError', fail(on, 'evaluate', 'Type conversion failed while evaluating the expression.'));
  if (r === 'node set') throw new TypeError(fail(on, 'evaluate', 'The result is not a node set, and therefore cannot be converted to the desired type.'));
  const out = Object.create(XPathResult.prototype);
  // Snapshots and single nodes outlive changes: hold the nodes themselves.
  out[KEY] = { type: r[0], value: r[0] >= 6 ? r[1].map(nodeOf) : r[1], next: 0, epoch: I.epoch() };
  return out;
}
I.xpathCompile = (on, args) => {
  need(args, 1, on, 'createExpression');
  const e = Object.create(XPathExpression.prototype);
  e[KEY] = compile(args[0], args[1], on, 'createExpression', 2);
  return e;
};
I.xpathEvaluate = (self, on, args) => {
  need(args, 2, on, 'evaluate');
  const [source, node, resolver, type = 0] = args;
  if (node === null || typeof node !== 'object' || !(ID in node || node instanceof I.ours.Attr)) throw new TypeError(fail(on, 'evaluate', "parameter 2 is not of type 'Node'."));
  return evaluate(compile(source, resolver, on, 'evaluate', 3), node, type, on, 2);
};
class XPathEvaluator {
  constructor() {}
  createExpression(expression) { return I.xpathCompile('XPathEvaluator', arguments); }
  createNSResolver(nodeResolver) { return nodeResolver; }
  evaluate(expression, contextNode) { return I.xpathEvaluate(this, 'XPathEvaluator', arguments); }
}
tag(XPathResult, 'XPathResult');
tag(XPathExpression, 'XPathExpression');
tag(XPathEvaluator, 'XPathEvaluator');
I.loadChunk('util');
I.fixLengths(XPathExpression.prototype, 'evaluate:1');
({ XMLDocument, XPathEvaluator, XPathExpression, XPathResult });
}
//# chunk trusted
'use strict';
{
// Trusted Types. The brand of the values, the CSP and the `eval` check are
// native (`trusted.rs`). Where the document's CSP requires trusted types,
// `enforce` puts a check before each injection sink. (Workers use the first
// part.)
const { I, N } = this;
const { KEY, ID, NS, wrap, getters, defineProps } = I;
const G = globalThis;
//# part trustedtypes
const T = N.trusted();
const HTML = 1, SCRIPT = 2, URL = 3;
const NAMES = [, 'TrustedHTML', 'TrustedScript', 'TrustedScriptURL'];
const CREATE = [, 'createHTML', 'createScript', 'createScriptURL'];
const evaluate = eval;
const tag = (C, name) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
const illegalConstructor = name => { throw new TypeError(`Failed to construct '${name}': Illegal constructor`); };
const execute = (iface, member) => `Failed to execute '${member}' on '${iface}': `;

const textOf = (v, kind) => {
  const s = T.text(v, kind);
  if (s === null) throw new TypeError('Illegal invocation');
  return s;
};
class TrustedHTML {
  constructor() { illegalConstructor('TrustedHTML'); }
  toString() { return textOf(this, HTML); }
  toJSON() { return textOf(this, HTML); }
}
class TrustedScript {
  constructor() { illegalConstructor('TrustedScript'); }
  toString() { return textOf(this, SCRIPT); }
  toJSON() { return textOf(this, SCRIPT); }
}
class TrustedScriptURL {
  constructor() { illegalConstructor('TrustedScriptURL'); }
  toString() { return textOf(this, URL); }
  toJSON() { return textOf(this, URL); }
}
const CLASSES = [, TrustedHTML, TrustedScript, TrustedScriptURL];
for (const kind of [HTML, SCRIPT, URL]) tag(CLASSES[kind], NAMES[kind]);
const make = (kind, text) => T.make(kind, text, CLASSES[kind].prototype);

// --- policies ---------------------------------------------------------------
class TrustedTypePolicy {
  constructor() { illegalConstructor('TrustedTypePolicy'); }
}
getters(TrustedTypePolicy.prototype, { name() { return this[KEY].name; } });
defineProps(TrustedTypePolicy.prototype, Object.fromEntries([HTML, SCRIPT, URL].map(kind => {
  const member = CREATE[kind];
  return [member, { [member](input, ...args) {
    if (!arguments.length) throw new TypeError(execute('TrustedTypePolicy', member) + '1 argument required, but only 0 present.');
    const { name, rules } = this[KEY];
    if (!rules[kind]) throw new TypeError(execute('TrustedTypePolicy', member) + `Policy ${name}'s TrustedTypePolicyOptions did not specify a '${member}' member.`);
    const text = rules[kind](String(input), ...args);
    return make(kind, text == null ? '' : String(text));
  } }[member]];
})));
tag(TrustedTypePolicy, 'TrustedTypePolicy');

const created = new Set();
let defaultPolicy = null, emptyHTML, emptyScript;
const HTML_SINKS = ['innerHTML', 'outerHTML'];
const isHandler = name => name.startsWith('on') && ((I.HTMLElement && name in I.HTMLElement.prototype) || name in G);
// The kind an attribute of an element needs, 0 for none.
function attributeKind(local, attr, uri, attrUri) {
  if (!attrUri && isHandler(attr)) return SCRIPT;
  if (uri === NS[0] && !attrUri) {
    if (local === 'script' && attr === 'src') return URL;
    if (local === 'iframe' && attr === 'srcdoc') return HTML;
    if (local === 'embed' && attr === 'src') return URL;
    if (local === 'object' && (attr === 'data' || attr === 'codebase')) return URL;
  }
  if (uri === NS[1] && local === 'script' && attr === 'href' && (!attrUri || attrUri === 'http://www.w3.org/1999/xlink')) return URL;
  return 0;
}
function propertyKind(local, key, uri) {
  if (HTML_SINKS.includes(key)) return HTML;
  if (uri !== NS[0]) return 0;
  if (local === 'script') return key === 'src' ? URL : ['text', 'innerText', 'textContent'].includes(key) ? SCRIPT : 0;
  if (local === 'iframe') return key === 'srcdoc' ? HTML : 0;
  if (local === 'embed') return key === 'src' ? URL : 0;
  return local === 'object' && (key === 'data' || key === 'codeBase') ? URL : 0;
}
class TrustedTypePolicyFactory {
  constructor() { illegalConstructor('TrustedTypePolicyFactory'); }
  createPolicy(policyName, policyOptions = undefined) {
    const on = execute('TrustedTypePolicyFactory', 'createPolicy');
    if (!arguments.length) throw new TypeError(on + '1 argument required, but only 0 present.');
    const name = String(policyName);
    const o = policyOptions == null ? {} : policyOptions;
    if (typeof o !== 'object' && typeof o !== 'function') throw new TypeError(on + "The provided value is not of type 'TrustedTypePolicyOptions'.");
    const rules = [];
    for (const kind of [HTML, SCRIPT, URL]) {
      const f = o[CREATE[kind]];
      if (f == null) continue;
      if (typeof f !== 'function') throw new TypeError(on + `Failed to read the '${CREATE[kind]}' property from 'TrustedTypePolicyOptions': The given value is not a function.`);
      rules[kind] = (...args) => Reflect.apply(f, undefined, args);
    }
    const exists = created.has(name);
    const [reason, csp] = T.rejects(name, exists);
    if (reason) N.trustedViolation(csp, 'policy', name.slice(0, 40), name, null);
    if (reason === 'disallowed') throw new TypeError(on + `Policy "${name}" disallowed.`);
    if (reason || (exists && name === 'default')) throw new TypeError(on + `Policy with name "${name}" already exists.`);
    created.add(name);
    const p = Object.create(TrustedTypePolicy.prototype);
    p[KEY] = { name, rules };
    if (name === 'default') defaultPolicy = p;
    return p;
  }
  isHTML(value) { return T.text(value, HTML) !== null; }
  isScript(value) { return T.text(value, SCRIPT) !== null; }
  isScriptURL(value) { return T.text(value, URL) !== null; }
  getAttributeType(tagName, attribute, elementNs = '', attrNs = '') {
    return NAMES[attributeKind(String(tagName).toLowerCase(), String(attribute).toLowerCase(), elementNs || NS[0], attrNs)] || null;
  }
  getPropertyType(tagName, property, elementNs = '') {
    return NAMES[propertyKind(String(tagName).toLowerCase(), String(property), elementNs || NS[0])] || null;
  }
}
getters(TrustedTypePolicyFactory.prototype, {
  emptyHTML() { return emptyHTML || (emptyHTML = make(HTML, '')); },
  emptyScript() { return emptyScript || (emptyScript = make(SCRIPT, '')); },
  defaultPolicy() { return defaultPolicy; },
});
tag(TrustedTypePolicyFactory, 'TrustedTypePolicyFactory');
const trustedTypes = Object.create(TrustedTypePolicyFactory.prototype);

// --- enforcement ------------------------------------------------------------
const required = T.required();
// `text` through the default policy: the approved text, or null after the
// violation was reported; `why` receives the reason.
function byDefault(kind, text, sink, el, why) {
  const rule = defaultPolicy && defaultPolicy[KEY].rules[kind];
  const r = rule ? rule(text, NAMES[kind], sink) : null;
  if (r != null) return String(r);
  if (why) why.text = !defaultPolicy ? '' : rule ? " and the 'default' policy failed to execute" : ` and no 'default' policy for '${NAMES[kind]}' has been defined`;
  const shown = sink === 'Function' ? text.replace(/^\((?:async )?function\*? anonymous/, '') : text;
  N.trustedViolation(required, 'sink', `${sink}|${shown.slice(0, 40)}`, NAMES[kind], el && el.isConnected ? el[ID] : null);
  return null;
}
// The text a sink may use, or a TypeError (`on`: its first words).
function trust(kind, v, sink, on, el) {
  const s = T.text(v, kind);
  if (s !== null) return s;
  const why = {};
  const r = byDefault(kind, String(v), sink, el, why);
  if (r === null) throw new TypeError(`${on}This document requires '${NAMES[kind]}' assignment${why.text}.`);
  return r;
}
const checkEval = source => {
  const compiled = /^\((?:async )?function\*? anonymous\(/.test(source) && source.endsWith('\n})');
  const r = byDefault(SCRIPT, source, compiled ? 'Function' : 'eval', null);
  if (r === null) throw new EvalError("Evaluating a string as JavaScript violates this document's Trusted Type assignment requirements.");
  return r;
};
//# end part
I.loadChunk('util');
I.fixLengths(TrustedTypePolicyFactory.prototype, 'createPolicy:1');
function enforce() {
  I.loadChunk('dom');
  T.hook(checkEval);
  // The platform's own code: handler attributes and `javascript:` URLs that
  // passed their own check.
  I.trustedFunction = (...params) => {
    const body = params.pop();
    return evaluate(make(SCRIPT, `(function anonymous(${params}\n) {\n${body}\n})`));
  };
  I.trustedUrl = code => byDefault(SCRIPT, code, 'Location href', null);
  I.trustedCode = code => { const s = I.trustedUrl(code); return s === null ? null : make(SCRIPT, s); };
  // Sinks of chunks that may load later ask these.
  I.sink = {
    html: (v, iface, member) => trust(HTML, v, `${iface} ${member}`, execute(iface, member)),
    setHtml: (v, iface, key) => trust(HTML, v === null ? '' : v, `${iface} ${key}`, `Failed to set the '${key}' property on '${iface}': `),
    url: (v, iface, member) => trust(URL, v, `${iface} ${member}`, execute(iface, member)),
    worker: (v, iface) => trust(URL, v, `${iface} constructor`, `Failed to construct '${iface}': `),
  };
  // Property sinks over `own`'s accessor `source`; `after` runs once the value
  // is set.
  const accessor = (proto, key, kind, iface, own = proto, after = null, source = key) => {
    const d = Object.getOwnPropertyDescriptor(own, source);
    if (!d) return;
    getters(proto, { [key]: [function () { return d.get.call(this); }, function (v) {
      const s = trust(kind, v === null && kind === HTML ? '' : v, `${iface} ${key}`, `Failed to set the '${key}' property on '${iface}': `, this);
      d.set.call(this, s);
      if (after) after(this);
    }] });
  };
  for (const key of HTML_SINKS) accessor(I.Element.prototype, key, HTML, 'Element');
  const script = I.ours.HTMLScriptElement.prototype;
  accessor(script, 'src', URL, 'HTMLScriptElement');
  accessor(script, 'text', SCRIPT, 'HTMLScriptElement', I.Node.prototype, approve, 'textContent');
  accessor(script, 'textContent', SCRIPT, 'HTMLScriptElement', I.Node.prototype, approve);
  accessor(script, 'innerText', SCRIPT, 'HTMLScriptElement', I.Node.prototype, approve, 'textContent');
  accessor(I.ours.HTMLIFrameElement.prototype, 'srcdoc', HTML, 'HTMLIFrameElement');
  accessor(I.ours.HTMLEmbedElement.prototype, 'src', URL, 'HTMLEmbedElement');
  I.loadChunk('forms');
  for (const key of ['data', 'codeBase']) accessor(I.ours.HTMLObjectElement.prototype, key, URL, 'HTMLObjectElement');

  // Attribute sinks.
  const IFACE = { script: 'HTMLScriptElement', iframe: 'HTMLIFrameElement', embed: 'HTMLEmbedElement', object: 'HTMLObjectElement' };
  // (Members implemented with others check once.)
  let checked = false;
  const once = (f, self, ...args) => {
    const outer = checked;
    checked = true;
    try { return f.apply(self, args); } finally { checked = outer; }
  };
  const attribute = (el, uri, name, v, member) => {
    if (checked || !(ID in el)) return v;
    const html = N.ns(el[ID]) === 0;
    const key = html ? name.toLowerCase() : name;
    const kind = attributeKind(el.localName, key.slice(uri ? key.indexOf(':') + 1 : 0), el.namespaceURI, uri);
    if (!kind) return v;
    const sink = kind === SCRIPT ? `Element ${key}` : html ? `${IFACE[el.localName]} ${key}` : 'SVGScriptElement href';
    return trust(kind, v, sink, execute('Element', member), el);
  };
  const P = I.Element.prototype;
  const { setAttribute, setAttributeNS, setAttributeNode, toggleAttribute, insertAdjacentHTML } = P;
  const attributeNode = member => ({ [member](attr) {
    if (attr instanceof I.ours.Attr && !attr.ownerElement) {
      const v = attribute(this, attr.namespaceURI || '', attr.name, attr.value, member);
      if (v !== attr.value) attr.value = v;
    }
    return once(setAttributeNode, this, attr);
  } }[member]);
  defineProps(P, {
    setAttribute(name, value) {
      name = String(name);
      return setAttribute.call(this, name, attribute(this, '', name, value, 'setAttribute'));
    },
    setAttributeNS(ns, name, value) {
      name = String(name);
      return setAttributeNS.call(this, ns, name, attribute(this, ns == null ? '' : String(ns), name, value, 'setAttributeNS'));
    },
    toggleAttribute(name, ...force) { return once(toggleAttribute, this, name, ...force); },
    setAttributeNode: attributeNode('setAttributeNode'),
    setAttributeNodeNS: attributeNode('setAttributeNodeNS'),
    insertAdjacentHTML(position, text) { return insertAdjacentHTML.call(this, position, trust(HTML, text, 'Element insertAdjacentHTML', execute('Element', 'insertAdjacentHTML'), this)); },
  });
  // `<svg><script>`'s `href.baseVal`.
  const { setAttr } = I;
  I.setAttr = (id, name, v) => {
    if (name === 'href' && N.ns(id) === 1 && N.name(id) === 'script') v = trust(URL, v, 'SVGScriptElement href', "Failed to set the 'baseVal' property on 'SVGAnimatedString': ", wrap(id));
    return setAttr(id, name, v);
  };

  // `document.write`: one untrusted part makes the whole text untrusted.
  const D = I.Document.prototype;
  const { write } = D;
  const writer = (member, end) => ({ [member](...text) {
    const all = text.map(t => T.text(t, HTML));
    const s = all.includes(null) ? trust(HTML, text.join(''), `Document ${member}`, execute('Document', member)) : all.join('');
    write.call(this, s + end);
  } }[member]);
  defineProps(D, { write: writer('write', ''), writeln: writer('writeln', '\n') });

  // String timers.
  for (const member of ['setTimeout', 'setInterval']) {
    const timer = G[member];
    defineProps(G, { [member]: { [member](handler, ...rest) {
      if (typeof handler !== 'function') {
        const code = make(SCRIPT, trust(SCRIPT, handler, `Window ${member}`, execute('Window', member)));
        // (The policies' answer about `eval` comes first, as in `addTimer`.)
        handler = N.cspTimer(String(code)) ? () => { N.evalPass(); evaluate(code); } : () => {};
      }
      return timer(handler, ...rest);
    } }[member] });
    Object.defineProperty(G[member], 'length', { value: 1 });
  }

  // Script text changed by other means (text nodes, clones, `innerHTML`) is
  // checked when the script would run.
  const unapproved = new Map();
  function approve(el) { unapproved.delete(el[ID]); }
  const isScript = id => N.kind(id) === 1 && N.ns(id) === 0 && N.name(id) === 'script';
  const suspect = id => { if (id != null && isScript(id)) unapproved.set(id, wrap(id)); };
  const vet = (id, inserting) => {
    const el = unapproved.get(id);
    unapproved.delete(id);
    const type = (N.getAttr(id, 'type') || '').trim().toLowerCase();
    if (N.getAttr(id, 'src') !== null || (type !== '' && type !== 'module' && !/^(?:text|application)\/(?:x-)?(?:java|ecma)script$/.test(type))) return;
    const text = N.text(id);
    const ok = text === '' ? text : byDefault(SCRIPT, text, 'HTMLScriptElement text', el);
    if (ok === null && inserting && type !== 'module') T.deny(id);
    else if (ok !== text) N.setText(id, ok || '');
  };
  const { insert, clone, setData, setInnerHTML, setText } = N;
  N.insert = (parent, child, ...rest) => {
    if (unapproved.size && N.connected(parent)) for (const id of [...unapproved.keys()]) if (id !== parent && N.contains(child, id)) vet(id, true);
    const added = insert(parent, child, ...rest);
    if (N.kind(parent) === 1 && isScript(parent)) { suspect(parent); if (N.connected(parent)) vet(parent, false); }
    return added;
  };
  N.clone = (id, deep) => {
    const copy = clone(id, deep);
    if (N.kind(copy) === 1) suspect(copy);
    if (deep) for (const s of N.byTag(copy, 'script')) suspect(s);
    return copy;
  };
  N.setData = (id, text) => { setData(id, text); suspect(N.parent(id)); };
  N.setInnerHTML = (id, markup) => { setInnerHTML(id, markup); suspect(id); };
}
if (required !== null) enforce();
else T.hook(null);
({ TrustedHTML, TrustedScript, TrustedScriptURL, TrustedTypePolicy, TrustedTypePolicyFactory, trustedTypes });
}
//# chunk urlpattern
'use strict';
{
// The URL Pattern standard (urlpattern.spec.whatwg.org), step by step; URL
// parts are canonicalized by the URL parser natives.
const { I, N } = this;
const { KEY, getters } = I;
const COMPONENTS = ['protocol', 'username', 'password', 'hostname', 'port', 'pathname', 'search', 'hash'];
const PORTS = { http: '80', https: '443', ws: '80', wss: '443', ftp: '21', file: '' };
const isSpecial = scheme => Object.hasOwn(PORTS, scheme);
const [PROTOCOL, USERNAME, PASSWORD, , HOSTNAME, PORT, PATHNAME, SEARCH, HASH] = [2, 3, 4, 5, 6, 7, 8, 9, 10];
const isNameChar = (c, first) => (first ? /[\p{ID_Start}$_]/u : /[\p{ID_Continue}$\u200c\u200d]/u).test(c);
const at = i => ` at index ${i}`;

// --- tokens -----------------------------------------------------------------
// `strict`: throw on the first malformed one; otherwise (constructor strings)
// it becomes an `invalid` token.
function tokenize(input, strict) {
  const list = [];
  const chars = [...input];
  // Tokens carry UTF-16 indices.
  const offsets = [0];
  for (const c of chars) offsets.push(offsets[offsets.length - 1] + c.length);
  const push = (type, from, to, value) => { list.push({ type, index: offsets[from], value }); return to; };
  const text = (from, to) => chars.slice(from, to).join('');
  const bad = (from, to, message) => {
    if (strict) throw new TypeError(message);
    return push('invalid', from, to, text(from, to));
  };
  for (let i = 0; i < chars.length;) {
    const c = chars[i];
    if (c === '*') i = push('asterisk', i, i + 1, c);
    else if (c === '+' || c === '?') i = push('modifier', i, i + 1, c);
    else if (c === '{') i = push('open', i, i + 1, c);
    else if (c === '}') i = push('close', i, i + 1, c);
    else if (c === '\\') i = i + 1 < chars.length ? push('escaped', i, i + 2, chars[i + 1]) : bad(i, i + 1, `Trailing escape character${at(offsets[i])}.`);
    else if (c === ':') {
      let e = i + 1;
      while (e < chars.length && isNameChar(chars[e], e === i + 1)) e++;
      i = e > i + 1 ? push('name', i, e, text(i + 1, e)) : bad(i, i + 1, `Missing parameter name${at(offsets[i])}.`);
    } else if (c === '(') {
      let depth = 1, e = i + 1, error = null;
      while (e < chars.length && depth && !error) {
        const r = chars[e];
        if (r > '\x7f') error = `Invalid non-ASCII character 0x${r.codePointAt(0).toString(16)}${at(offsets[e])}.`;
        else if (e === i + 1 && r === '?') error = `Regex cannot start with '?'${at(offsets[e])}.`;
        else if (r === '\\') {
          if (e + 1 >= chars.length) error = `Trailing escape character${at(offsets[e])}.`;
          else if (chars[e + 1] > '\x7f') error = `Invalid non-ASCII character 0x${chars[e + 1].codePointAt(0).toString(16)}${at(offsets[e + 1])}.`;
          e += 2;
        } else {
          if (r === ')') depth--;
          else if (r === '(') {
            depth++;
            if (chars[e + 1] !== '?') error = e + 1 < chars.length ? `Unnamed capturing groups are not allowed${at(offsets[e + 1])}.` : `Unbalanced regex${at(offsets[i])}.`;
          }
          e++;
        }
      }
      if (!error && depth) error = `Unbalanced regex${at(offsets[i])}.`;
      if (!error && e === i + 2) error = `Missing regex${at(offsets[i])}.`;
      i = error ? bad(i, i + 1, error) : push('regexp', i, e, text(i + 1, e - 1));
    } else i = push('char', i, i + 1, c);
  }
  push('end', chars.length, 0, '');
  return list;
}

// --- pattern strings --------------------------------------------------------
const TOKEN_NAMES = { modifier: 'modifier', open: "'{'", close: "'}'", end: 'end of pattern', asterisk: 'asterisk', regexp: 'regex', name: 'name', char: 'character', escaped: 'escaped character' };
const escapeRegExp = s => bare(s.replace(/[.+*?^${}()[\]|/\\]/g, '\\$&'));
// QuickJS applies the `v` flag's reserved double punctuators (`--`, `::` …)
// outside character classes too; there they are written as escapes.
const bare = source => {
  let out = '', depth = 0;
  for (let i = 0; i < source.length; i++) {
    const c = source[i];
    // Escapes (`\k<name>` whole) and the head of a `(?…` group stay.
    const kept = /^(?:\\k<[^>]*>|\\[^]|\(\?(?:<[=!]|<[^>]*>|[a-z-]*[:=!]))/.exec(source.slice(i, i + 64));
    if (kept) { out += kept[0]; i += kept[0].length - 1; continue; }
    if (c === '[') depth++;
    else if (c === ']' && depth) depth--;
    out += !depth && '&!#%,:;<=>@`~-'.includes(c) ? `\\x${c.charCodeAt(0).toString(16)}` : c;
  }
  return out;
};
const escapePattern = s => s.replace(/[+*?:{}()\\]/g, '\\$&');
const segmentOf = options => (options.delimiter ? `[^${escapeRegExp(options.delimiter)}]+?` : '[^]+?');
// Parts: `{ type: fixed | regexp | segment | full, value, modifier, name,
// prefix, suffix }`.
function parsePattern(input, options, encode) {
  const tokens = tokenize(input, true), parts = [], segment = segmentOf(options), names = new Set();
  let i = 0, pending = '', numeric = 0;
  const take = type => (tokens[i].type === type ? tokens[i++] : null);
  const flush = () => {
    if (pending === '') return;
    const value = encode(pending);
    pending = '';
    parts.push({ type: 'fixed', value, modifier: '', name: '', prefix: '', suffix: '' });
  };
  const matcher = name => take('regexp') || (name ? null : take('asterisk'));
  const modifier = () => (take('modifier') || take('asterisk') || { value: '' }).value;
  const text = () => { let s = '', t; while ((t = take('char') || take('escaped'))) s += t.value; return s; };
  const require = type => {
    const t = tokens[i];
    if (!take(type)) throw new TypeError(`Unexpected ${TOKEN_NAMES[t.type]} '${t.value}'${at(t.index)}, expected ${TOKEN_NAMES[type]}.`);
  };
  const add = (prefix, name, match, suffix, mod) => {
    if (!name && !match && !mod) { pending += prefix; return; }
    flush();
    if (!name && !match) {
      if (prefix !== '') parts.push({ type: 'fixed', value: encode(prefix), modifier: mod, name: '', prefix: '', suffix: '' });
      return;
    }
    let value = !match ? segment : match.type === 'asterisk' ? '.*' : match.value, type = 'regexp';
    if (value === segment) { type = 'segment'; value = ''; } else if (value === '.*') { type = 'full'; value = ''; }
    const key = name ? name.value : String(numeric++);
    if (names.has(key)) throw new TypeError(`Duplicate group name '${key}'${at(name.index + name.value.length + 1)}.`);
    names.add(key);
    parts.push({ type, value, modifier: mod, name: key, prefix: encode(prefix), suffix: encode(suffix) });
  };
  while (i < tokens.length) {
    const char = take('char'), name = take('name'), match = matcher(name);
    if (name || match) {
      let prefix = char ? char.value : '';
      if (prefix !== '' && prefix !== options.prefix) { pending += prefix; prefix = ''; }
      flush();
      add(prefix, name, match, '', modifier());
      continue;
    }
    const fixed = char || take('escaped');
    if (fixed) { pending += fixed.value; continue; }
    if (take('open')) {
      const prefix = text(), name = take('name'), match = matcher(name), suffix = text();
      require('close');
      add(prefix, name, match, suffix, modifier());
      continue;
    }
    flush();
    require('end');
  }
  return parts;
}
function regExpOf(parts, options) {
  let s = '^';
  const names = [];
  for (const p of parts) {
    if (p.type === 'fixed') {
      s += p.modifier ? `(?:${escapeRegExp(p.value)})${p.modifier}` : escapeRegExp(p.value);
      continue;
    }
    names.push(p.name);
    const value = p.type === 'segment' ? segmentOf(options) : p.type === 'full' ? '.*' : bare(p.value);
    const once = p.modifier === '' || p.modifier === '?';
    const before = escapeRegExp(p.prefix), after = escapeRegExp(p.suffix);
    if (!before && !after) s += once ? `(${value})${p.modifier}` : `((?:${value})${p.modifier})`;
    else if (once) s += `(?:${before}(${value})${after})${p.modifier}`;
    else s += `(?:${before}((?:${value})(?:${after}${before}(?:${value}))*)${after})${p.modifier === '*' ? '?' : ''}`;
  }
  return [s + '$', names];
}
const isDigit = c => c >= '0' && c <= '9';
function patternOf(parts, options) {
  let s = '';
  parts.forEach((p, i) => {
    const previous = parts[i - 1], next = parts[i + 1];
    if (p.type === 'fixed') { s += p.modifier ? `{${escapePattern(p.value)}}${p.modifier}` : escapePattern(p.value); return; }
    const custom = !isDigit(p.name[0]);
    let group = p.suffix !== '' || (p.prefix !== '' && p.prefix !== options.prefix);
    if (!group && custom && p.type === 'segment' && !p.modifier && next && !next.prefix && !next.suffix) {
      group = next.type === 'fixed' ? isNameChar([...next.value][0] || '', false) : isDigit(next.name[0]);
    }
    if (!group && !p.prefix && previous && previous.type === 'fixed' && options.prefix && previous.value.endsWith(options.prefix)) group = true;
    s += (group ? '{' : '') + escapePattern(p.prefix) + (custom ? `:${p.name}` : '');
    if (p.type === 'regexp') s += `(${p.value})`;
    else if (p.type === 'segment') s += custom ? '' : `(${segmentOf(options)})`;
    else s += !custom && (!previous || previous.type === 'fixed' || previous.modifier || group || p.prefix) ? '*' : '(.*)';
    if (p.type === 'segment' && custom && p.suffix && isNameChar([...p.suffix][0], false)) s += '\\';
    s += escapePattern(p.suffix) + (group ? '}' : '') + p.modifier;
  });
  return s;
}

// --- canonical URL parts (throw a TypeError on an invalid one) --------------
const DUMMY = 'https://dummy.invalid/';
const invalid = (what, v) => { throw new TypeError(`Invalid ${what} '${v}'.`); };
const partAfterSet = (key, index, v) => { const h = N.urlSet(DUMMY, key, v); return h == null ? null : N.urlParse(h, null)[index]; };
const protocolOf = v => {
  if (v === '') return v;
  const u = /^[A-Za-z][A-Za-z0-9+.-]*$/.test(v) && N.urlParse(`${v}://dummy.invalid/`, null);
  return u ? u[PROTOCOL].slice(0, -1) : invalid('protocol', v);
};
const usernameOf = v => (v === '' ? v : partAfterSet('username', USERNAME, v));
const passwordOf = v => (v === '' ? v : partAfterSet('password', PASSWORD, v));
const hostnameOf = v => {
  if (v === '') return v;
  const host = v.split(/[/?#\\]/, 1)[0];
  const u = host !== '' && !/[:@]/.test(host) && N.urlParse(`https://${host}/`, null);
  return u ? u[HOSTNAME] : invalid('hostname', v);
};
const ipv6Of = v => (/^[0-9a-fA-F[\]:]*$/.test(v) ? v.toLowerCase() : invalid('IPv6 hostname', v));
const portOf = (v, scheme) => {
  if (v === '') return v;
  const m = /^[0-9]+/.exec(v);
  if (!m || +m[0] > 65535) invalid('port', v);
  const port = String(+m[0]);
  return scheme !== undefined && PORTS[scheme] === port ? '' : port;
};
const pathnameOf = v => {
  if (v === '') return v;
  const absolute = v[0] === '/';
  const path = partAfterSet('pathname', PATHNAME, absolute ? v : `/-${v}`);
  return absolute ? path : path.slice(2);
};
const opaquePathnameOf = v => {
  if (v === '') return v;
  const u = N.urlParse(`data:${v.replace(/\?/g, '%3F').replace(/#/g, '%23')}`, null);
  return u ? u[PATHNAME] : invalid('pathname', v);
};
const searchOf = v => (v === '' ? v : partAfterSet('search', SEARCH, v).slice(1));
const hashOf = v => (v === '' ? v : partAfterSet('hash', HASH, v).slice(1));

// --- URLPatternInit ---------------------------------------------------------
function initFrom(o) {
  const init = {};
  for (const k of ['baseURL', ...COMPONENTS]) { const v = o[k]; if (v !== undefined) init[k] = String(v); }
  return init;
}
// "Process a URLPatternInit". `asPattern`: values are patterns, kept as they
// are; else URL parts to canonicalize.
function processInit(init, asPattern) {
  const out = {};
  const given = (...keys) => keys.some(k => init[k] !== undefined);
  let base = null;
  if (init.baseURL !== undefined) {
    base = N.urlParse(init.baseURL, null);
    if (!base) throw new TypeError(`Invalid baseURL '${init.baseURL}'.`);
    const from = asPattern ? escapePattern : v => v;
    if (!given('protocol')) out.protocol = from(base[PROTOCOL].slice(0, -1));
    if (!asPattern && !given('protocol', 'hostname', 'port', 'username')) out.username = base[USERNAME];
    if (!asPattern && !given('protocol', 'hostname', 'port', 'username', 'password')) out.password = base[PASSWORD];
    if (!given('protocol', 'hostname')) out.hostname = from(base[HOSTNAME]);
    if (!given('protocol', 'hostname', 'port')) out.port = base[PORT];
    if (!given('protocol', 'hostname', 'port', 'pathname')) out.pathname = from(base[PATHNAME]);
    if (!given('protocol', 'hostname', 'port', 'pathname', 'search')) out.search = from(base[SEARCH].slice(1));
    if (!given('protocol', 'hostname', 'port', 'pathname', 'search', 'hash')) out.hash = from(base[HASH].slice(1));
  }
  const set = (key, clean, canonical) => {
    if (init[key] === undefined) return;
    const v = clean(init[key]);
    out[key] = asPattern ? v : canonical(v);
  };
  const same = v => v;
  set('protocol', v => v.replace(/:$/, ''), protocolOf);
  set('username', same, usernameOf);
  set('password', same, passwordOf);
  set('hostname', same, v => (v[0] === '[' ? ipv6Of(v) : hostnameOf(v)));
  set('port', same, v => portOf(v, out.protocol));
  if (init.pathname !== undefined) {
    let v = init.pathname;
    const absolute = v[0] === '/' || (asPattern && (v.startsWith('\\/') || v.startsWith('{/')));
    if (base && !absolute && base[PATHNAME][0] === '/') {
      const path = asPattern ? escapePattern(base[PATHNAME]) : base[PATHNAME];
      v = path.slice(0, path.lastIndexOf('/') + 1) + v;
    }
    out.pathname = asPattern ? v : !out.protocol || isSpecial(out.protocol) ? pathnameOf(v) : opaquePathnameOf(v);
  }
  set('search', v => v.replace(/^\?/, ''), searchOf);
  set('hash', v => v.replace(/^#/, ''), hashOf);
  return out;
}

// --- constructor strings ----------------------------------------------------
function parseConstructorString(input) {
  const tokens = tokenize(input, false), out = {};
  let start = 0, i = 0, step = 1, depth = 0, brackets = 0, special = false, state = 'init';
  const token = n => tokens[Math.min(n, tokens.length - 1)];
  const plain = (n, value) => { const t = token(n); return t.value === value && (t.type === 'char' || t.type === 'escaped' || t.type === 'invalid'); };
  const component = () => input.slice(token(start).index, token(i).index);
  const rewind = next => { i = start; step = 0; if (next) state = next; };
  const change = (next, skip) => {
    if (!['init', 'authority', 'done'].includes(state)) out[state] = component();
    if (state !== 'init' && next !== 'done') {
      const order = ['protocol', 'authority', 'username', 'password', 'hostname', 'port', 'pathname', 'search', 'hash'];
      const from = order.indexOf(state), to = order.indexOf(next);
      if (from < 4 && to > 4 && out.hostname === undefined) out.hostname = '';
      if (from < 6 && to > 6 && out.pathname === undefined) out.pathname = special ? '/' : '';
      if (from < 7 && to > 7 && out.search === undefined) out.search = '';
    }
    state = next;
    i += skip;
    start = i;
    step = 0;
  };
  const isSearch = () => {
    if (plain(i, '?')) return true;
    if (token(i).value !== '?' || token(i).type !== 'modifier') return false;
    return i === 0 || !['name', 'regexp', 'close', 'asterisk'].includes(token(i - 1).type);
  };
  const isHash = () => plain(i, '#');
  const isProtocolEnd = () => plain(i, ':');
  const tail = () => {
    if (state !== 'search' && isSearch()) change('search', 1);
    else if (isHash()) change('hash', 1);
  };
  for (; i < tokens.length; i += step) {
    step = 1;
    const { type } = tokens[i];
    if (type === 'end') {
      if (state === 'init') {
        rewind();
        if (isHash()) change('hash', 1); else if (isSearch()) change('search', 1); else change('pathname', 0);
        continue;
      }
      if (state === 'authority') { rewind('hostname'); continue; }
      change('done', 0);
      break;
    }
    if (type === 'open') { depth++; continue; }
    if (depth) { if (type !== 'close') continue; depth--; }
    switch (state) {
      case 'init':
        if (isProtocolEnd()) rewind('protocol');
        break;
      case 'protocol':
        if (isProtocolEnd()) {
          special = matchesSpecial(compile(component(), protocolOf, {}));
          const slashes = plain(i + 1, '/') && plain(i + 2, '/');
          change(slashes || special ? 'authority' : 'pathname', slashes ? 3 : 1);
        }
        break;
      case 'authority':
        if (plain(i, '@')) rewind('username');
        else if (plain(i, '/') || isSearch() || isHash()) rewind('hostname');
        break;
      case 'username':
        if (plain(i, ':')) change('password', 1); else if (plain(i, '@')) change('hostname', 1);
        break;
      case 'password':
        if (plain(i, '@')) change('hostname', 1);
        break;
      case 'hostname':
        if (plain(i, '[')) brackets++;
        else if (plain(i, ']')) brackets--;
        else if (plain(i, ':') && !brackets) change('port', 1);
        else if (plain(i, '/')) change('pathname', 0);
        else tail();
        break;
      case 'port':
        if (plain(i, '/')) change('pathname', 0); else tail();
        break;
      case 'pathname': case 'search': tail(); break;
    }
  }
  if (out.hostname !== undefined && out.port === undefined) out.port = '';
  return out;
}

// --- components -------------------------------------------------------------
function compile(input, encode, options) {
  const parts = parsePattern(input, options, encode);
  const [source, names] = regExpOf(parts, options);
  let regexp;
  try { regexp = new I.RE(source, options.ignoreCase ? 'vi' : 'v'); } catch (_) {
    for (const p of parts) if (p.type === 'regexp') try { new I.RE(p.value, 'v'); } catch (_) { throw new TypeError(`Custom regular expression group '${p.value}' is invalid.`); }
    throw new TypeError('The regular expression is invalid.');
  }
  return { regexp, names, pattern: patternOf(parts, options), custom: parts.some(p => p.type === 'regexp') };
}
const matchesSpecial = c => Object.keys(PORTS).some(s => I.reExec.call(c.regexp, s));

class URLPattern {
  constructor(input = {}, baseURL = undefined, options = undefined) {
    try { this[KEY] = build(input, baseURL, options); } catch (e) {
      throw e instanceof TypeError ? new TypeError(`Failed to construct 'URLPattern': ${e.message}`) : e;
    }
  }
  exec(input = {}, baseURL = undefined) { return match(this, input, baseURL, 'exec', true); }
  test(input = {}, baseURL = undefined) { return match(this, input, baseURL, 'test', false) !== null; }
}
const isInit = input => input === null || typeof input === 'object' || typeof input === 'function';
function build(input, baseURL, options) {
  if (baseURL !== null && typeof baseURL === 'object') { options = baseURL; baseURL = undefined; }
  if (baseURL !== undefined) baseURL = String(baseURL);
  let init;
  if (isInit(input)) {
    if (baseURL !== undefined) throw new TypeError(secondArgument(baseURL));
    init = initFrom(input || {});
  } else {
    input = String(input);
    init = parseConstructorString(input);
    if (baseURL !== undefined) init.baseURL = baseURL;
    else if (init.protocol === undefined) throw new TypeError(`Relative constructor string '${input}' must have a base URL passed as the second argument.`);
  }
  const p = processInit(init, true);
  for (const k of COMPONENTS) if (p[k] === undefined) p[k] = '*';
  if (isSpecial(p.protocol) && p.port !== '' && PORTS[p.protocol] === p.port) p.port = '';
  const ignoreCase = !!(options && options.ignoreCase);
  const out = {};
  const add = (key, encode, o = {}) => {
    try { out[key] = compile(p[key], encode, o); } catch (e) {
      throw e instanceof TypeError ? new TypeError(`Invalid ${key} pattern '${p[key]}'. ${e.message}`) : e;
    }
  };
  add('protocol', protocolOf);
  add('username', usernameOf);
  add('password', passwordOf);
  // (An IPv6 pattern escapes its colons.)
  add('hostname', /^(?:\[|\{\[|\\\[)/.test(p.hostname) ? ipv6Of : hostnameOf, { delimiter: '.', prefix: '' });
  add('port', v => portOf(v));
  if (matchesSpecial(out.protocol)) add('pathname', pathnameOf, { delimiter: '/', prefix: '/', ignoreCase });
  else add('pathname', opaquePathnameOf, { ignoreCase });
  add('search', searchOf, { ignoreCase });
  add('hash', hashOf, { ignoreCase });
  return out;
}
const secondArgument = base => `Invalid second argument baseURL '${base}' provided with a URLPatternInit input. Use the URLPatternInit.baseURL property instead.`;
function match(self, input, baseURL, member, wanted) {
  const components = self[KEY];
  const inputs = [];
  let parts;
  if (isInit(input)) {
    if (baseURL !== undefined) throw new TypeError(`Failed to execute '${member}' on 'URLPattern': ${secondArgument(baseURL)}`);
    const init = initFrom(input || {});
    inputs.push(init);
    try { parts = processInit(init, false); } catch (e) {
      if (e instanceof TypeError) return null;
      throw e;
    }
  } else {
    inputs.push(input = String(input));
    if (baseURL !== undefined) inputs.push(baseURL = String(baseURL));
    const u = N.urlParse(input, baseURL === undefined ? null : baseURL);
    if (!u) return null;
    parts = { protocol: u[PROTOCOL].slice(0, -1), username: u[USERNAME], password: u[PASSWORD], hostname: u[HOSTNAME], port: u[PORT], pathname: u[PATHNAME], search: u[SEARCH].slice(1), hash: u[HASH].slice(1) };
  }
  // (Members in WebIDL order: by name.)
  const result = { hash: null, hostname: null, inputs };
  for (const k of [...COMPONENTS].sort()) {
    const { regexp, names } = components[k], text = parts[k] ?? '';
    const m = I.reExec.call(regexp, text);
    if (!m) return null;
    if (!wanted) continue;
    const groups = {};
    names.forEach((n, i) => { groups[n] = m[i + 1]; });
    result[k] = { input: text, groups };
  }
  return result;
}
getters(URLPattern.prototype, Object.fromEntries(COMPONENTS.map(k => [k, function () { return this[KEY][k].pattern; }])));
getters(URLPattern.prototype, { hasRegExpGroups() { return COMPONENTS.some(k => this[KEY][k].custom); } });
Object.defineProperty(URLPattern.prototype, Symbol.toStringTag, { value: 'URLPattern', configurable: true });
({ URLPattern });
}
//# chunk misc
'use strict';
{
// Small window interfaces: touch, motion and command events, data transfer
// items, close watchers …
const { I, N } = this;
I.loadChunk('win');
const { KEY, ID, EV, Event, UIEvent, EventTarget, evClass, dispatch, domErr, getters, defineProps, getHandler, setHandler, needArgs } = I;
const G = globalThis;
const illegal = name => { throw new TypeError(`Failed to construct '${name}': Illegal constructor`); };
const tag = (...classes) => { for (const C of classes) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true }); };
const handler = (C, ...types) => { for (const t of types) Object.defineProperty(C.prototype, 'on' + t, { get() { return getHandler(this, t); }, set(f) { setHandler(this, t, f); }, enumerable: true, configurable: true }); };
// Array-likes with `item` and iteration.
const fill = (C, items) => {
  const list = Object.assign(Object.create(C.prototype), items);
  Object.defineProperty(list, KEY, { value: items.length });
  return list;
};

// --- touch ------------------------------------------------------------------
const TOUCH_NUMBERS = ['clientX', 'clientY', 'screenX', 'screenY', 'pageX', 'pageY', 'radiusX', 'radiusY', 'rotationAngle', 'force'];
class Touch {
  constructor(init) {
    needArgs(arguments.length, 1, 'Touch');
    const member = (k, why) => { throw new TypeError(`Failed to construct 'Touch': Failed to read the '${k}' property from 'TouchInit': ${why}`); };
    const o = init || {};
    if (o.identifier === undefined) member('identifier', 'Required member is undefined.');
    if (o.target === undefined) member('target', 'Required member is undefined.');
    if (o.target !== G && !(o.target instanceof EventTarget)) member('target', "Failed to convert value to 'EventTarget'.");
    this[KEY] = { identifier: o.identifier | 0, target: o.target };
    for (const k of TOUCH_NUMBERS) this[KEY][k] = o[k] === undefined ? 0 : Number(o[k]);
  }
}
getters(Touch.prototype, Object.fromEntries(['identifier', 'target', ...TOUCH_NUMBERS].map(k => [k, function () { return this[KEY][k]; }])));
class TouchList {
  constructor() { illegal('TouchList'); }
  get length() { return this[KEY]; }
  item(i) { return this[i >>> 0] ?? null; }
}
TouchList.prototype[Symbol.iterator] = Array.prototype.values;
const LISTS = ['touches', 'targetTouches', 'changedTouches'];
const TouchEvent = evClass(UIEvent, 'TouchEvent', { touches: null, targetTouches: null, changedTouches: null, altKey: false, metaKey: false, ctrlKey: false, shiftKey: false }, null, {
  before(args) { needArgs(args, 1, 'TouchEvent'); },
  after(ev, init) {
    for (const k of LISTS) {
      const v = init && init[k];
      const bad = why => { throw new TypeError(`Failed to construct 'TouchEvent': Failed to read the '${k}' property from 'TouchEventInit': ${why}`); };
      if (v !== undefined && (v === null || typeof v !== 'object' || typeof v[Symbol.iterator] !== 'function')) bad('The provided value cannot be converted to a sequence.');
      const list = v === undefined ? [] : [...v];
      if (!list.every(t => t instanceof Touch)) bad("Failed to convert value to 'Touch'.");
      ev[EV]['$' + k] = fill(TouchList, list);
    }
  },
});

// --- motion and orientation -------------------------------------------------
// (No sensors: the events only come from script.)
const nullable = (C, keys) => {
  getters(C.prototype, Object.fromEntries(keys.map(k => [k, function () { return this[KEY][k]; }])));
  return init => {
    if (init == null) return null;
    const o = Object.create(C.prototype);
    o[KEY] = Object.fromEntries(keys.map(k => [k, init[k] == null ? null : Number(init[k])]));
    return o;
  };
};
class DeviceMotionEventAcceleration { constructor() { illegal('DeviceMotionEventAcceleration'); } }
class DeviceMotionEventRotationRate { constructor() { illegal('DeviceMotionEventRotationRate'); } }
const acceleration = nullable(DeviceMotionEventAcceleration, ['x', 'y', 'z']);
const rotationRate = nullable(DeviceMotionEventRotationRate, ['alpha', 'beta', 'gamma']);
class DeviceMotionEvent extends Event {
  constructor(type, init) {
    needArgs(arguments.length, 1, 'DeviceMotionEvent');
    super(type, init);
    const o = init || {};
    this[KEY] = { acceleration: acceleration(o.acceleration), accelerationIncludingGravity: acceleration(o.accelerationIncludingGravity), rotationRate: rotationRate(o.rotationRate), interval: Number(o.interval) || 0 };
  }
}
// (There are no sensors: nothing to ask the user for.)
const askForSensors = C => { C.requestPermission = { requestPermission() { return Promise.resolve('granted'); } }.requestPermission; };
askForSensors(DeviceMotionEvent);
getters(DeviceMotionEvent.prototype, Object.fromEntries(['acceleration', 'accelerationIncludingGravity', 'rotationRate', 'interval'].map(k => [k, function () { return this[KEY][k]; }])));
class DeviceOrientationEvent extends Event {
  constructor(type, init) {
    needArgs(arguments.length, 1, 'DeviceOrientationEvent');
    super(type, init);
    const o = init || {};
    this[KEY] = { absolute: !!o.absolute };
    for (const k of ['alpha', 'beta', 'gamma']) this[KEY][k] = o[k] == null ? null : Number(o[k]);
  }
}
askForSensors(DeviceOrientationEvent);
getters(DeviceOrientationEvent.prototype, Object.fromEntries(['alpha', 'beta', 'gamma', 'absolute'].map(k => [k, function () { return this[KEY][k]; }])));

// --- data transfer items ----------------------------------------------------
class DataTransferItem {
  constructor() { illegal('DataTransferItem'); }
  getAsString(callback) {
    if (typeof callback !== 'function') return;
    const { dt, kind, type } = this[KEY];
    if (kind !== 'string') return;
    const text = dt.getData(type);
    I.later(() => callback(text), 0);
  }
  getAsFile() { const { dt, file } = this[KEY]; return file && dt[KEY].mode !== 'protected' ? file : null; }
}
getters(DataTransferItem.prototype, { kind() { return this[KEY].kind; }, type() { return this[KEY].type; } });
class DataTransferItemList {
  constructor() { illegal('DataTransferItemList'); }
  add(data, type) {
    const on = "Failed to execute 'add' on 'DataTransferItemList': ";
    const dt = this[KEY], k = dt[KEY];
    if (arguments.length < 2) {
      if (!I.ours.File || !(data instanceof I.ours.File)) throw new TypeError(`${on}parameter 1 is not of type 'File'.`);
      if (!writable(k)) return null;
      (k.files || (k.files = [])).push(data);
    } else {
      type = String(type).toLowerCase();
      if (!writable(k)) return null;
      if (k.items.has(type)) throw domErr('NotSupportedError', `${on}An item already exists for type '${type}'.`);
      dt.setData(type, String(data));
    }
    const list = itemsOf(dt);
    return arguments.length < 2 ? list[list.length - 1] : list.find(i => i[KEY].type === type && i[KEY].kind === 'string');
  }
  remove(index) {
    const dt = this[KEY], k = dt[KEY], item = itemsOf(dt)[index >>> 0];
    if (!writable(k)) throw domErr('InvalidStateError', "Failed to execute 'remove' on 'DataTransferItemList': The list is not writable.");
    if (!item) return;
    if (item[KEY].kind === 'file') k.files.splice(k.files.indexOf(item[KEY].file), 1);
    else k.items.delete(item[KEY].type);
  }
  clear() { const k = this[KEY][KEY]; if (writable(k)) { k.items.clear(); k.files = []; } }
}
const writable = k => !k.paste && (!k.drag || k.mode === 'rw');
// The items now: strings, then files (item objects are kept while the
// data they stand for is there).
function itemsOf(dt) {
  const k = dt[KEY], known = k.known || (k.known = new Map());
  const item = (key, kind, type, file) => {
    let o = known.get(key);
    if (!o) { o = Object.create(DataTransferItem.prototype); o[KEY] = { dt, kind, type, file }; known.set(key, o); }
    return o;
  };
  const files = k.files ? k.files.map(f => item(f, 'file', f.type, f)) : ((k.drag && k.drag.fileTypes) || []).map((type, i) => item(i, 'file', type, null));
  return [...dt.types.filter(t => t !== 'Files').map(t => item(t, 'string', t, null)), ...files];
}
// `webkitGetAsEntry()`: dropped files and folders (classes no page names).
const tagged = (C, name) => { Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true }); return C; };
const later = (f, ...args) => { if (typeof f === 'function') G.setTimeout(() => f(...args), 0); };
const FileSystem = tagged(class { }, 'DOMFileSystem');
const Entry = class {
  get isFile() { return !!this[KEY].file; }
  get isDirectory() { return !this[KEY].file; }
  get name() { return this[KEY].path.slice(this[KEY].path.lastIndexOf('/') + 1); }
  get fullPath() { return this[KEY].path; }
  get filesystem() { return this[KEY].fs; }
  getParent(ok) { const { path, fs } = this[KEY]; later(ok, folder(fs, path.slice(0, path.lastIndexOf('/')) || '/')); }
};
const FileEntry = tagged(class extends Entry { file(ok) { later(ok, this[KEY].file); } }, 'FileEntry');
const DirectoryReader = tagged(class {
  // (All at once, then none, which ends a page's loop.)
  readEntries(ok) { const k = this[KEY], list = k.done ? [] : k.list(); k.done = true; later(ok, list); }
}, 'DirectoryReader');
const DirectoryEntry = tagged(class extends Entry {
  createReader() { const r = Object.create(DirectoryReader.prototype), { fs, path } = this[KEY]; r[KEY] = { done: false, list: () => below(fs, path) }; return r; }
  getFile(path, options, ok, bad) { this[KEY].find(path, true, ok, bad); }
  getDirectory(path, options, ok, bad) { this[KEY].find(path, false, ok, bad); }
}, 'DirectoryEntry');
const make = (C, state) => { const e = Object.create(C.prototype); e[KEY] = state; return e; };
function folder(fs, path) {
  const base = path === '/' ? '' : path;
  return make(DirectoryEntry, { fs, path, find(name, isFile, ok, bad) {
    const at = String(name).startsWith('/') ? String(name) : base + '/' + name;
    const parent = at.slice(0, at.lastIndexOf('/')) || '/';
    const found = below(fs, parent).find(e => e.fullPath === at);
    if (found && found.isFile === isFile) later(ok, found);
    else later(bad, found ? domErr('TypeMismatchError', 'The path supplied exists, but was not an entry of requested type.') : domErr('NotFoundError', 'A requested file or directory could not be found at the time an operation was processed.'));
  } });
}
// The entries right below folder `path`.
function below(fs, path) {
  const base = path === '/' ? '/' : path + '/', out = new Map();
  for (const [at, file] of fs[KEY].files) {
    if (!at.startsWith(base)) continue;
    const rest = at.slice(base.length), cut = rest.indexOf('/'), child = base + (cut < 0 ? rest : rest.slice(0, cut));
    if (!out.has(child)) out.set(child, cut < 0 ? make(FileEntry, { fs, path: child, file }) : folder(fs, child));
  }
  return [...out.values()];
}
Object.defineProperties(FileSystem.prototype, { name: { get() { return this[KEY].name; }, configurable: true }, root: { get() { return folder(this, '/'); }, configurable: true } });
defineProps(DataTransferItem.prototype, { webkitGetAsEntry() {
  const { dt, kind, file } = this[KEY], k = dt[KEY];
  if (kind !== 'file' || !file || !k.files || !k.files.includes(file)) return null;
  if (!k.fs) {
    const files = new Map();
    for (const f of k.files) {
      const tree = k.trees && k.trees.get(f);
      if (tree) for (const t of tree) files.set('/' + t.webkitRelativePath, t); else files.set('/' + f.name, f);
    }
    k.fs = make(FileSystem, { files, name: 'Dropped files' });
  }
  return k.trees && k.trees.has(file) ? folder(k.fs, '/' + file.name) : make(FileEntry, { fs: k.fs, path: '/' + file.name, file });
} });
getters(DataTransferItemList.prototype, { length() { return itemsOf(this[KEY]).length; } });
DataTransferItemList.prototype[Symbol.iterator] = function () { return itemsOf(this[KEY])[Symbol.iterator](); };
const index = k => (typeof k === 'string' && /^(?:0|[1-9]\d*)$/.test(k) ? +k : -1);
I.transferItems = dt => {
  const k = dt[KEY];
  if (!k.list) {
    const list = Object.create(DataTransferItemList.prototype);
    list[KEY] = dt;
    k.list = new Proxy(list, {
      get(t, p, r) { const i = index(p); return i >= 0 ? itemsOf(dt)[i] : Reflect.get(t, p, r); },
      has(t, p) { const i = index(p); return i >= 0 ? i < itemsOf(dt).length : Reflect.has(t, p); },
    });
  }
  return k.list;
};

// --- caret positions --------------------------------------------------------
class CaretPosition {
  constructor() { illegal('CaretPosition'); }
  getClientRect() {
    const { offsetNode, offset } = this[KEY];
    const r = I.document.createRange();
    r.setStart(offsetNode, offset);
    return r.getClientRects()[0] ?? null;
  }
}
getters(CaretPosition.prototype, { offsetNode() { return this[KEY].offsetNode; }, offset() { return this[KEY].offset; } });
I.caretPosition = (offsetNode, offset) => { const c = Object.create(CaretPosition.prototype); c[KEY] = { offsetNode, offset }; return c; };

// --- `document.featurePolicy`, `iframe.featurePolicy` --------------------------
class FeaturePolicy {
  constructor() { illegal(); }
  // (The state: the document, null, or the frame's number.)
  allowedFeatures() { return N.featureLists(this[KEY].id).filter(l => l.length > 1).map(l => l[0]); }
  allowsFeature(feature, origin = undefined) {
    const list = this.getAllowlistForFeature(feature);
    if (!list.length || origin === undefined) return list.length > 0;
    const url = N.resolve(String(origin));
    return list[0] === '*' || url != null && list.includes(new I.ours.URL(url).origin);
  }
  features() { return N.featureLists(null).map(l => l[0]); }
  getAllowlistForFeature(feature) { feature = String(feature); return (N.featureLists(this[KEY].id).find(l => l[0] === feature) || []).slice(1); }
}
I.featurePolicyOf = id => { const p = Object.create(FeaturePolicy.prototype); p[KEY] = { id }; return p; };

// --- invoker commands (`<button command commandfor>`) ------------------------
const CommandEvent = evClass(Event, 'CommandEvent', { command: '', source: null });
// Whether `button` has a target (its click is then used up).
I.runCommand = button => {
  const target = button.commandForElement, command = button.command;
  if (!target) return false;
  if (command === '') return true;
  const A = I.overlayActions, popover = A.popoverKind(target) !== null, dialog = target.localName === 'dialog';
  const builtin = !command.startsWith('--');
  if (builtin && !(command.endsWith('-popover') ? popover : dialog)) return true;
  if (!dispatch(target, new CommandEvent('command', { command, source: button, cancelable: true })) || !builtin) return true;
  switch (command) {
    case 'toggle-popover': A.setPopover(target, !A.popoverOpen(target), false, button); break;
    case 'show-popover': A.setPopover(target, true, false, button); break;
    case 'hide-popover': A.setPopover(target, false, false); break;
    case 'show-modal': if (!target.open) A.openDialog(target, true); break;
    case 'close': A.closeDialog(target, button.hasAttribute('value') ? button.value : undefined); break;
    case 'request-close': A.requestDialogClose(target, button.hasAttribute('value') ? button.value : undefined); break;
  }
  return true;
};

// --- close watchers ---------------------------------------------------------
// Innermost last; Escape asks the last one unless a dialog or popover opened
// after it.
const watchers = [];
class CloseWatcher extends EventTarget {
  constructor(options) {
    super();
    const signal = options && options.signal;
    this[KEY] = { open: true, overlays: overlays() };
    if (signal && signal.aborted) { this[KEY].open = false; return; }
    if (signal) I.listen.call(signal, 'abort', () => this.destroy(), { once: true });
    watchers.push(this);
  }
  requestClose() {
    if (!this[KEY].open || this[KEY].asking) return;
    this[KEY].asking = true;
    const go = dispatch(this, new Event('cancel', { cancelable: true }));
    this[KEY].asking = false;
    if (go) this.close();
  }
  close() {
    if (!this[KEY].open) return;
    this.destroy();
    dispatch(this, new Event('close'));
  }
  destroy() {
    this[KEY].open = false;
    const i = watchers.indexOf(this);
    if (i >= 0) watchers.splice(i, 1);
  }
}
handler(CloseWatcher, 'cancel', 'close');
const overlays = () => { I.loadChunk('dom'); return I.overlayActions.count(); };
const handled = new WeakSet();
I.closeTopWatcher = e => {
  if (handled.has(e)) return true;
  const top = watchers[watchers.length - 1];
  if (!top || e.defaultPrevented || overlays() > top[KEY].overlays) return false;
  handled.add(e);
  top.requestClose();
  return true;
};

// --- errors and events ------------------------------------------------------
class QuotaExceededError extends I.ours.DOMException {
  constructor(message = '', options = undefined) {
    super(message, 'QuotaExceededError');
    const number = k => (options && options[k] !== undefined ? Number(options[k]) : null);
    this[KEY] = { quota: number('quota'), requested: number('requested') };
  }
}
getters(QuotaExceededError.prototype, { quota() { return this[KEY].quota; }, requested() { return this[KEY].requested; } });
I.QuotaExceededError = QuotaExceededError;
const TaskPriorityChangeEvent = I.TaskPriorityChangeEvent = evClass(Event, 'TaskPriorityChangeEvent', { previousPriority: 'user-visible' });
const WebGLContextEvent = I.WebGLContextEvent = evClass(Event, 'WebGLContextEvent', { statusMessage: '' });

tag(Touch, TouchList, TouchEvent, DeviceMotionEventAcceleration, DeviceMotionEventRotationRate, DeviceMotionEvent, DeviceOrientationEvent, DataTransferItem, DataTransferItemList, CaretPosition, CloseWatcher, QuotaExceededError);
({ Touch, TouchList, TouchEvent, DeviceMotionEvent, DeviceMotionEventAcceleration, DeviceMotionEventRotationRate, DeviceOrientationEvent, DataTransferItem, DataTransferItemList, CaretPosition, FeaturePolicy, CommandEvent, CloseWatcher, QuotaExceededError, TaskPriorityChangeEvent, WebGLContextEvent });
}
//# chunk transition
'use strict';
{
// View transitions (CSS View Transitions 1 and 2). This is the state machine;
// `page/src/transition.rs` keeps the pictures and the pseudo-elements.
const { I, N } = this;
I.loadChunk('win');
const { KEY, Event, evClass, domErr, getters } = I;
const G = globalThis;
const illegal = name => { throw new TypeError(`Failed to construct '${name}': Illegal constructor`); };
const { requestAnimationFrame, setTimeout, clearTimeout } = G;

class ViewTransitionTypeSet {
  constructor() { illegal('ViewTransitionTypeSet'); }
  has(v) { return this[KEY].set.has(String(v)); }
  add(v) { this[KEY].set.add(String(v)); this[KEY].tell(); return this; }
  delete(v) { const had = this[KEY].set.delete(String(v)); if (had) this[KEY].tell(); return had; }
  clear() { this[KEY].set.clear(); this[KEY].tell(); }
  forEach(f, self) { this[KEY].set.forEach(v => f.call(self, v, v, this)); }
  keys() { return this[KEY].set.keys(); }
  values() { return this[KEY].set.values(); }
  entries() { return this[KEY].set.entries(); }
  [Symbol.iterator]() { return this[KEY].set.values(); }
}
getters(ViewTransitionTypeSet.prototype, { size() { return this[KEY].set.size; } });
class ViewTransition {
  constructor() { illegal('ViewTransition'); }
  skipTransition() { skip(this, domErr('AbortError', 'Transition was skipped. skipTransition() called')); }
  waitUntil(promise) { const s = this[KEY]; s.waits++; Promise.resolve(promise).then(() => s.waits--, () => s.waits--); }
}
getters(ViewTransition.prototype, Object.fromEntries(['ready', 'finished', 'updateCallbackDone'].map(k => [k, function () { return this[KEY][k].promise; }])));
getters(ViewTransition.prototype, { types() { return this[KEY].types; } });

// Phases: `pending`, `capture` (the old state is kept, nothing is drawn),
// `run`, `done`.
let current = null;
I.activeTransition = () => current;
const failure = text => { const at = text.indexOf(': '); return domErr(text.slice(0, at), text.slice(at + 2)); };
const step = (what, types = null) => { const e = (I.wcN || (I.wcN = N.wc())).viewTransition(what, types); return e === '' ? null : failure(e); };
function make(update, names) {
  const t = Object.create(ViewTransition.prototype), types = Object.create(ViewTransitionTypeSet.prototype);
  const s = t[KEY] = { update, types, phase: 'pending', called: false, timer: 0, waits: 0, ready: Promise.withResolvers(), finished: Promise.withResolvers(), updateCallbackDone: Promise.withResolvers() };
  types[KEY] = { set: new Set(names), tell() { if (current === t) step('types', [...this.set]); } };
  // A skipped transition's rejections are no page errors.
  s.ready.promise.catch(() => {});
  s.finished.promise.catch(() => {});
  return t;
}
function begin(t) {
  current = t;
  t[KEY].types[KEY].tell();
}
// "Clear a view transition".
function over(t) {
  t[KEY].phase = 'done';
  if (current !== t) return;
  current = null;
  step('end');
  step('types');
}
async function call(t) {
  const s = t[KEY];
  if (s.called) return;
  s.called = true;
  s.timer = setTimeout(() => skip(t, domErr('TimeoutError', 'Transition was aborted because of timeout in DOM update')), 4000);
  try { if (s.update) await (0, s.update)(); } catch (e) {
    s.updateCallbackDone.reject(e);
    s.finished.reject(e);
    skip(t, e);
    return;
  } finally { clearTimeout(s.timer); s.update = null; }
  s.updateCallbackDone.resolve();
  activate(t);
}
function skip(t, reason) {
  const s = t[KEY];
  if (s.phase === 'done') return;
  over(t);
  if (!s.called) setTimeout(() => call(t), 0);
  s.ready.reject(reason);
  s.updateCallbackDone.promise.then(() => s.finished.resolve(), e => s.finished.reject(e));
}
function capture(t) {
  const s = t[KEY];
  if (s.phase !== 'pending') return;
  const e = step('capture');
  if (e) return skip(t, e);
  s.phase = 'capture';
  setTimeout(() => call(t), 0);
}
function activate(t) {
  const s = t[KEY];
  if (s.phase === 'done') return;
  const e = step('activate');
  if (e) return skip(t, e);
  s.phase = 'run';
  s.ready.resolve();
  requestAnimationFrame(() => watch(t));
}
// It lasts as long as something moves its pseudo-elements.
function watch(t) {
  const s = t[KEY];
  if (s.phase !== 'run') return;
  const e = step('check');
  if (e) return skip(t, e);
  const own = p => typeof p === 'string' && p.startsWith('::view-transition');
  if (s.waits || I.cssRuns(undefined).some(r => own(r.pseudo)) || (I.pseudoPlays && I.pseudoPlays(own))) { requestAnimationFrame(() => watch(t)); return; }
  over(t);
  s.finished.resolve();
}
const invalid = () => domErr('InvalidStateError', 'Transition was aborted because of invalid state');
I.startViewTransition = (doc, options) => {
  const on = "Failed to execute 'startViewTransition' on 'Document': ";
  if (options != null && typeof options !== 'object' && typeof options !== 'function') throw new TypeError(`${on}parameter 1 is not of type 'Function'.`);
  const update = typeof options === 'function' ? options : options && options.update;
  if (update != null && typeof update !== 'function') throw new TypeError(`${on}Failed to read the 'update' property from 'StartViewTransitionOptions': The given value is not a function.`);
  const names = typeof options === 'object' && options && options.types != null ? [...options.types].map(String) : [];
  I.loadChunk('dom');
  const t = make(update, names);
  if (current) skip(current, domErr('AbortError', 'Transition was skipped. New ViewTransition started'));
  if (doc !== document) { skip(t, invalid()); return t; }
  begin(t);
  if (doc.hidden) skip(t, invalid());
  else requestAnimationFrame(() => capture(t));
  return t;
};
I.listen.call(document, 'visibilitychange', () => { if (document.hidden && current) skip(current, invalid()); });

const PageSwapEvent = evClass(Event, 'PageSwapEvent', { activation: null, viewTransition: null });
const PageRevealEvent = evClass(Event, 'PageRevealEvent', { viewTransition: null });
// `pageswap` and `pagereveal`, with the types of the view transition between
// the documents (null: none). Whether that goes on.
I.pageMoment = (type, types, next) => {
  const swap = type === 'pageswap', t = types && make(null, types), s = t && t[KEY];
  if (t) {
    s.called = true;
    s.updateCallbackDone.resolve();
    s.phase = swap ? 'swap' : 'capture';
    if (!swap) begin(t);
  }
  const init = swap ? { activation: next ? (I.loadChunk('navigation'), I.activationTo(next)) : null, viewTransition: t } : { viewTransition: t };
  I.dispatch(G, I.trusted(swap ? PageSwapEvent : PageRevealEvent, type, false, false, init));
  if (!t || s.phase === 'done') return false;
  if (!swap) activate(t);
  return true;
};
class FragmentDirective { constructor() { throw new TypeError("Failed to construct 'FragmentDirective': Illegal constructor"); } }
for (const C of [ViewTransition, ViewTransitionTypeSet, FragmentDirective]) Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
({ FragmentDirective, ViewTransition, ViewTransitionTypeSet, PageSwapEvent, PageRevealEvent });
}
//# chunk svgmore
'use strict';
{
// SVG lists, angles and the filter primitives' interfaces: views of the
// attributes (the renderer reads those).
const { I, N } = this;
I.loadChunk('svg');
const { KEY, ID, memo, getters, defineProps, domErr } = I;
const G = globalThis;
const illegal = name => { throw new TypeError(`Failed to construct '${name}': Illegal constructor`); };
const make = (name, Base) => {
  const C = Base
    ? { [name]: class extends Base { constructor() { illegal(name); } } }[name]
    : { [name]: class { constructor() { illegal(name); } } }[name];
  Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
  return C;
};
const constants = (C, prefix, names) => names.forEach((k, value) => { for (const o of [C, C.prototype]) Object.defineProperty(o, prefix + k, { value, enumerable: true }); });
const object = (C, state) => { const o = Object.create(C.prototype); o[KEY] = state; return o; };

// --- lists ------------------------------------------------------------------
const SVGNumber = make('SVGNumber');
getters(SVGNumber.prototype, { value: [function () { return this[KEY].value; }, function (v) { this[KEY].value = Number(v); }] });
I.svgNumberValue = value => object(SVGNumber, { value });
// An item of a list writes its fields through to the attribute.
const attach = (item, fields, state, changed) => {
  const values = Object.fromEntries(fields.map(f => [f, state[f]]));
  const live = { list: true, values };
  for (const f of fields) Object.defineProperty(live, f, { get: () => values[f], set(v) { values[f] = v; changed(); } });
  item[KEY] = live;
  return item;
};
const itemKind = (Class, fields) => ({
  Class,
  parse(text) {
    const n = (text.match(/[-+]?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?/g) || []).map(Number), out = [];
    for (let i = 0; i + fields.length <= n.length; i += fields.length) out.push(Object.fromEntries(fields.map((f, k) => [f, n[i + k]])));
    return out;
  },
  wrap: (state, changed) => attach(Object.create(Class.prototype), fields, state, changed),
  adopt(item, changed) {
    if (!(item instanceof Class)) throw new TypeError(`parameter 1 is not of type '${Class.name}'.`);
    // (An item of a list is copied into the other one.)
    return item[KEY].list ? this.wrap(item[KEY], changed) : attach(item, fields, item[KEY], changed);
  },
  text: item => fields.map(f => item[KEY][f]).join(' '),
});
const strings = { parse: text => text.split(/[\s,]+/).filter(Boolean), wrap: s => s, adopt: s => String(s), text: s => s };
function listClass(name, kind) {
  const C = make(name);
  const read = l => {
    const s = l[KEY], text = N.getAttr(s.el[ID], s.name) || '';
    if (text !== s.text) { s.text = text; s.items = kind.parse(text).map(v => kind.wrap(v, s.write, s.el, s.name)); }
    return s;
  };
  const at = (s, i, member, most = s.items.length - 1) => {
    i >>>= 0;
    if (i > most) throw domErr('IndexSizeError', `Failed to execute '${member}' on '${name}': The index provided (${i}) is greater than ${i > s.items.length ? '' : 'or equal to '}the maximum bound (${s.items.length}).`);
    return i;
  };
  const adopt = (s, item, member) => {
    try { return kind.adopt(item, s.write); } catch (e) { throw e instanceof TypeError ? new TypeError(`Failed to execute '${member}' on '${name}': ${e.message}`) : e; }
  };
  defineProps(C.prototype, {
    clear() { const s = read(this); s.items = []; s.write(); },
    initialize(item) { const s = read(this); item = adopt(s, item, 'initialize'); s.items = [item]; s.write(); return item; },
    getItem(i) { const s = read(this); return s.items[at(s, i, 'getItem')]; },
    insertItemBefore(item, i) { const s = read(this); item = adopt(s, item, 'insertItemBefore'); s.items.splice(Math.min(i >>> 0, s.items.length), 0, item); s.write(); return item; },
    replaceItem(item, i) { const s = read(this); i = at(s, i, 'replaceItem'); item = adopt(s, item, 'replaceItem'); s.items[i] = item; s.write(); return item; },
    removeItem(i) { const s = read(this); const [item] = s.items.splice(at(s, i, 'removeItem'), 1); s.write(); return item; },
    appendItem(item) { const s = read(this); item = adopt(s, item, 'appendItem'); s.items.push(item); s.write(); return item; },
  });
  Object.defineProperty(C.prototype, Symbol.iterator, { value() { return read(this).items[Symbol.iterator](); }, writable: true, configurable: true });
  getters(C.prototype, { length() { return read(this).items.length; }, numberOfItems() { return read(this).items.length; } });
  const index = p => (typeof p === 'string' && /^(?:0|[1-9]\d*)$/.test(p) ? +p : -1);
  const of = (el, attribute) => memo(el, `list ${attribute}`, () => {
    const s = { el, name: attribute, text: null, items: [] };
    s.write = () => { s.text = s.items.map(kind.text).join(' '); I.setAttr(el[ID], attribute, s.text); };
    const l = object(C, s);
    return new Proxy(l, {
      get(t, p, r) { const i = index(p); return i >= 0 ? read(l).items[i] : Reflect.get(t, p, t); },
      has(t, p) { const i = index(p); return i >= 0 ? i < read(l).items.length : Reflect.has(t, p); },
    });
  });
  return [C, of];
}
I.svgListClass = listClass;
const [SVGPointList, points] = listClass('SVGPointList', itemKind(I.ours.SVGPoint, ['x', 'y']));
const [SVGNumberList, numbers] = listClass('SVGNumberList', itemKind(SVGNumber, ['value']));
const [SVGStringList, stringsOf] = listClass('SVGStringList', strings);
I.svgPoints = el => points(el, 'points');
I.svgStrings = stringsOf;
I.svgNumbers = (el, name) => object(SVGAnimatedNumberList, [el, name]);

// --- angles -----------------------------------------------------------------
const SVGAngle = make('SVGAngle');
constants(SVGAngle, 'SVG_ANGLETYPE_', ['UNKNOWN', 'UNSPECIFIED', 'DEG', 'RAD', 'GRAD']);
const DEGREES = [NaN, 1, 1, 180 / Math.PI, 0.9], SUFFIX = ['', '', 'deg', 'rad', 'grad'];
const checkUnit = (u, member) => { u &= 0xffff; if (u < 1 || u > 4) throw domErr('NotSupportedError', `Failed to execute '${member}' on 'SVGAngle': Cannot set value with unknown or invalid units (${u}).`); return u; };
getters(SVGAngle.prototype, {
  unitType() { return this[KEY].unit; },
  value: [function () { const s = this[KEY]; return s.value * DEGREES[s.unit]; }, function (v) { const s = this[KEY]; s.value = Number(v) / DEGREES[s.unit]; }],
  valueInSpecifiedUnits: [function () { return this[KEY].value; }, function (v) { this[KEY].value = Number(v); }],
  valueAsString: [function () { const s = this[KEY]; return s.value + SUFFIX[s.unit]; }, function (v) {
    const m = /^\s*([-+]?(?:\d+\.?\d*|\.\d+)(?:e[-+]?\d+)?)(deg|rad|grad)?\s*$/i.exec(v);
    if (!m) throw domErr('SyntaxError', `Failed to set the 'valueAsString' property on 'SVGAngle': The value provided ('${v}') is invalid.`);
    this[KEY] = { value: Number(m[1]), unit: m[2] ? SUFFIX.indexOf(m[2].toLowerCase()) : 1 };
  }],
});
defineProps(SVGAngle.prototype, {
  newValueSpecifiedUnits(unit, value) { this[KEY] = { unit: checkUnit(unit, 'newValueSpecifiedUnits'), value: Number(value) }; },
  convertToSpecifiedUnits(unit) { unit = checkUnit(unit, 'convertToSpecifiedUnits'); this[KEY] = { value: this.value / DEGREES[unit], unit }; },
});
I.svgAngle = () => object(SVGAngle, { value: 0, unit: 1 });
const SVGUnitTypes = make('SVGUnitTypes');
constants(SVGUnitTypes, 'SVG_UNIT_TYPE_', ['UNKNOWN', 'USERSPACEONUSE', 'OBJECTBOUNDINGBOX']);

// --- animated values --------------------------------------------------------
const animated = (name, get, set) => {
  const C = make(name);
  getters(C.prototype, { baseVal: set ? [get, set] : get, animVal: get });
  return C;
};
const SVGAnimatedBoolean = animated('SVGAnimatedBoolean', function () { const [el, name] = this[KEY]; return N.getAttr(el[ID], name) === 'true'; }, function (v) { const [el, name] = this[KEY]; I.setAttr(el[ID], name, String(!!v)); });
const SVGAnimatedInteger = animated('SVGAnimatedInteger', function () { const [el, name, initial, at] = this[KEY]; return Math.trunc(I.svgNumber(el, name, initial, at).baseVal); }, function (v) { const [el, name, initial, at] = this[KEY]; I.svgNumber(el, name, initial, at).baseVal = v | 0; });
const SVGAnimatedNumberList = animated('SVGAnimatedNumberList', function () { return numbers(...this[KEY]); });

// --- filter primitives ------------------------------------------------------
// Accessors over an attribute; `at`: the component of a pair (`order`,
// `stdDeviation`: `orderX`/`orderY` …).
const string = attribute => function () { return I.svgString(this, attribute); };
const number = (attribute, initial, at) => function () { return I.svgNumber(this, attribute, initial, at); };
const integer = (attribute, initial, at) => function () { return object(SVGAnimatedInteger, [this, attribute, initial, at]); };
const keyword = (attribute, words, initial) => function () { return I.svgEnum(this, attribute, words, initial); };
const numberList = attribute => function () { return object(SVGAnimatedNumberList, [this, attribute]); };
const length = attribute => function () { return I.svgLength(this, attribute); };
const pair = (name, initial, kind = number) => ({ [`${name}X`]: kind(name, initial, 0), [`${name}Y`]: kind(name, initial, 1) });
const in1 = string('in'), in2 = string('in2');
const box = { x: length('x'), y: length('y'), width: length('width'), height: length('height'), result: string('result') };
const FILTERS = {};
const define = (name, members, Base = I.SVGElement) => {
  const full = `SVGFE${name}Element`;
  FILTERS[full] = make(full, Base);
  getters(FILTERS[full].prototype, members);
  return FILTERS[full];
};
const deviation = { setStdDeviation(x, y) { I.setAttr(this[ID], 'stdDeviation', `${Number(x)} ${Number(y)}`); } };
const enumeration = (C, prefix, words) => { constants(C, prefix, ['UNKNOWN', ...words.map(w => w.replace(/-/g, '_').toUpperCase())]); };
const BLEND = ['normal', 'multiply', 'screen', 'darken', 'lighten', 'overlay', 'color-dodge', 'color-burn', 'hard-light', 'soft-light', 'difference', 'exclusion', 'hue', 'saturation', 'color', 'luminosity'];
enumeration(define('Blend', { ...box, in1, in2, mode: keyword('mode', BLEND) }), 'SVG_FEBLEND_MODE_', BLEND);
enumeration(define('ColorMatrix', { ...box, in1, type: keyword('type', ['matrix', 'saturate', 'hueRotate', 'luminanceToAlpha']), values: numberList('values') }), 'SVG_FECOLORMATRIX_TYPE_', ['matrix', 'saturate', 'hueRotate', 'luminanceToAlpha']);
define('ComponentTransfer', { ...box, in1 });
enumeration(define('Composite', { ...box, in1, in2, operator: keyword('operator', ['over', 'in', 'out', 'atop', 'xor', 'arithmetic']), k1: number('k1'), k2: number('k2'), k3: number('k3'), k4: number('k4') }), 'SVG_FECOMPOSITE_OPERATOR_', ['over', 'in', 'out', 'atop', 'xor', 'arithmetic']);
const EDGES = ['duplicate', 'wrap', 'none'];
enumeration(define('ConvolveMatrix', {
  ...box, in1, ...pair('order', 3, integer), kernelMatrix: numberList('kernelMatrix'), divisor: number('divisor', 1), bias: number('bias'),
  targetX: integer('targetX'), targetY: integer('targetY'), edgeMode: keyword('edgeMode', EDGES), ...pair('kernelUnitLength'),
  preserveAlpha() { return object(SVGAnimatedBoolean, [this, 'preserveAlpha']); },
}), 'SVG_EDGEMODE_', EDGES);
define('DiffuseLighting', { ...box, in1, surfaceScale: number('surfaceScale', 1), diffuseConstant: number('diffuseConstant', 1), ...pair('kernelUnitLength') });
const CHANNELS = ['R', 'G', 'B', 'A'];
enumeration(define('DisplacementMap', { ...box, in1, in2, scale: number('scale'), xChannelSelector: keyword('xChannelSelector', CHANNELS, 4), yChannelSelector: keyword('yChannelSelector', CHANNELS, 4) }), 'SVG_CHANNEL_', CHANNELS);
define('DistantLight', { azimuth: number('azimuth'), elevation: number('elevation') });
defineProps(define('DropShadow', { ...box, in1, dx: number('dx', 2), dy: number('dy', 2), ...pair('stdDeviation', 2) }).prototype, deviation);
define('Flood', box);
const SVGComponentTransferFunctionElement = make('SVGComponentTransferFunctionElement', I.SVGElement);
const TRANSFER = ['identity', 'table', 'discrete', 'linear', 'gamma'];
getters(SVGComponentTransferFunctionElement.prototype, { type: keyword('type', TRANSFER), tableValues: numberList('tableValues'), slope: number('slope', 1), intercept: number('intercept'), amplitude: number('amplitude', 1), exponent: number('exponent', 1), offset: number('offset') });
enumeration(SVGComponentTransferFunctionElement, 'SVG_FECOMPONENTTRANSFER_TYPE_', TRANSFER);
for (const c of ['R', 'G', 'B', 'A']) define(`Func${c}`, {}, SVGComponentTransferFunctionElement);
defineProps(define('GaussianBlur', { ...box, in1, ...pair('stdDeviation'), edgeMode: keyword('edgeMode', EDGES, 3) }).prototype, deviation);
enumeration(FILTERS.SVGFEGaussianBlurElement, 'SVG_EDGEMODE_', EDGES);
define('Image', { ...box, href: string('href'), preserveAspectRatio() { return Object.getOwnPropertyDescriptor(I.ours.SVGImageElement.prototype, 'preserveAspectRatio').get.call(this); }, crossOrigin() { return N.getAttr(this[ID], 'crossorigin'); } });
define('Merge', box);
define('MergeNode', { in1 });
enumeration(define('Morphology', { ...box, in1, operator: keyword('operator', ['erode', 'dilate']), ...pair('radius') }), 'SVG_MORPHOLOGY_OPERATOR_', ['erode', 'dilate']);
define('Offset', { ...box, in1, dx: number('dx'), dy: number('dy') });
define('PointLight', { x: number('x'), y: number('y'), z: number('z') });
define('SpecularLighting', { ...box, in1, surfaceScale: number('surfaceScale', 1), specularConstant: number('specularConstant', 1), specularExponent: number('specularExponent', 1), ...pair('kernelUnitLength') });
define('SpotLight', { x: number('x'), y: number('y'), z: number('z'), pointsAtX: number('pointsAtX'), pointsAtY: number('pointsAtY'), pointsAtZ: number('pointsAtZ'), specularExponent: number('specularExponent', 1), limitingConeAngle: number('limitingConeAngle') });
define('Tile', { ...box, in1 });
define('Turbulence', { ...box, ...pair('baseFrequency'), numOctaves: integer('numOctaves', 1), seed: number('seed'), stitchTiles: keyword('stitchTiles', ['stitch', 'noStitch'], 2), type: keyword('type', ['fractalNoise', 'turbulence'], 2) });
enumeration(FILTERS.SVGFETurbulenceElement, 'SVG_TURBULENCE_TYPE_', ['fractalNoise', 'turbulence']);
constants(FILTERS.SVGFETurbulenceElement, 'SVG_STITCHTYPE_', ['UNKNOWN', 'STITCH', 'NOSTITCH']);
I.svgFilterClass = name => FILTERS[`SVGFE${name.slice(2)}Element`];
({ SVGAngle, SVGAnimatedBoolean, SVGAnimatedInteger, SVGAnimatedNumberList, SVGNumber, SVGNumberList, SVGPointList, SVGStringList, SVGUnitTypes, SVGComponentTransferFunctionElement, ...FILTERS });
}

//# chunk realms
'use strict';
{
// What other same-origin realms ask of this one (`JS_SetRealmHook`).
const { I, N } = this;
const { ID, OWNER, DOCID, CACHE, LS, wrap, table, weakIds, listenerIds, registry, Text, DocumentFragment, Node, Comment } = I;

// Cross-document move (adoptNode / appendChild of a node from another
// same-origin realm): clone into this document, detach the source subtree,
// then re-key every existing wrapper. Identity and prototypes are kept, as in
// Chrome; the prototypes' functions belong to the realm that made the node
// and are replaced per call by this realm's (`twinOf`, patched QuickJS).
function reown(w, newId) {
  const old = w[ID];
  w[ID] = newId;
  w[OWNER] = DOCID;
  // `old` numbers a node of the other document: this table's entry under
  // it (if any) is another node's unless it is this wrapper.
  const e = table.get(old);
  if (e && I.wrapperIn(e) === w) { I.letGo(e); table.delete(old); }
  // Registered like `adopt` (the page must know the node is wrapped, or
  // a detached subtree holding it could be recycled under the wrapper).
  const entry = { id: newId, s: w, r: null };
  registry.register(w, entry);
  N.wrap(newId);
  table.set(newId, entry);
  I.dirty(newId);
  if (w[LS]) listenerIds.add(newId);
  N.markAdopted(w);
}
I.adoptOther = node => {
  const owner = node[OWNER];
  const pairs = N.adopt(owner, node[ID]);
  const wrappers = N.askRealm(owner, pairs.map(p => p[0]));
  if (wrappers) for (let i = 0; i < pairs.length; i++) if (wrappers[i]) reown(wrappers[i], pairs[i][1]);
  return node;
};
// The wrappers of this realm's nodes `ids`, which another realm adopts (made
// now if need be: with this realm's prototypes).
function handOver(ids) {
  I.mark();
  return ids.map(id => {
    const w = wrap(id), e = table.get(id);
    if (e) I.letGo(e);
    table.delete(id);
    weakIds.delete(id);
    listenerIds.delete(id);
    if (!w || w[OWNER] !== DOCID) return null;
    I.leaveTree(w);
    // Objects made for the old id (`childNodes`, `style`, …).
    delete w[CACHE];
    I.moveWatched?.(w, id);
    return w;
  });
}
I.importForeign = node => {
  const id = N.importForeign(node[OWNER], node[ID]);
  return id ? wrap(id) : null;
};
// A fragment of another realm stays there; its children move.
I.insertForeignFragment = (parent, node, ref) => {
  const own = new DocumentFragment();
  for (const c of [...node.childNodes]) I.insertNode(own, c, null);
  I.insertNode(parent, own, ref);
  return node;
};
// Another realm posts `q.item`: if this one made it, what the message takes of
// it (`I.offer` in `messaging.js`).
function offerForeign(q) {
  const v = q.item, S = I.streams;
  const mine = (I.ImageBitmap && v instanceof I.ImageBitmap) || (I.ocState && I.ocState(v)) || (S && (v instanceof S.ReadableStream || v instanceof S.WritableStream || v instanceof S.TransformStream));
  if (!mine) return undefined;
  I.loadChunk('worker');
  return I.offer(q);
}
// This realm's counterpart of `fn`, a function another realm's browser code
// has on the prototypes of `w`, a node of this document.
const twins = new WeakMap();
function twinOf(fn, w) {
  if (typeof fn !== 'function') return 'item' in fn ? offerForeign(fn) : handOver(fn);
  let twin = twins.get(fn);
  if (twin === undefined) {
    const d = Object.getOwnPropertyDescriptor(fn, 'name'), name = d ? String(d.value) : '';
    const kind = name.startsWith('get ') ? 'get' : name.startsWith('set ') ? 'set' : 'value';
    const key = kind === 'value' ? name : name.slice(4);
    twin = null;
    if (key in I.NODE_TRAPS) twin = I.NODE_TRAPS[key];
    else if (key) {
      const id = w[ID], k = N.kind(id);
      const top = k === 1 ? I.elementProto(N.name(id), N.ns(id)) : k === 3 ? Text.prototype : k === 8 ? Comment.prototype : k === 11 ? DocumentFragment.prototype : Node.prototype;
      // (`in` loads the chunk that defines it.)
      if (key in top) for (let p = top; p && !twin; p = Object.getPrototypeOf(p)) {
        const own = Object.getOwnPropertyDescriptor(p, key);
        if (own && typeof own[kind] === 'function') twin = own[kind];
      }
    }
    twins.set(fn, twin);
  }
  return twin === null || twin === fn ? undefined : twin;
}
I.twinOf = twinOf;
({});
}
