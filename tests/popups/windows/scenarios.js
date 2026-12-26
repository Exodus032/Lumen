'use strict';
S.blank = async () => {
  const w = open('', '_blank');
  L('url', () => w.document.URL); L('href', () => w.location.href); L('origin', () => w.origin); L('base', () => w.document.baseURI);
  L('ready', () => w.document.readyState); L('opener', () => w.opener === window); L('name', () => w.name);
  L('parent', () => w.parent === w && w.top === w && w.self === w && w.window === w); L('closed', () => w.closed);
  L('html', () => w.document.documentElement.outerHTML); L('view', () => w.document.defaultView === w); L('length', () => w.length);
  L('referrer', () => w.document.referrer); L('history', () => w.history.length); L('compat', () => w.document.compatMode);
  L('instance', () => [w instanceof w.Window, w instanceof Window, w.Array === Array, w.frameElement]);
  w.document.write('<title>made</title><p id=p>hi</p><script>var made = 1; function add(a) { return a + made; }</' + 'script>');
  L('after write', () => [w.document.readyState, w.made, w.add(2), w.document.title, w.document.querySelector('p').textContent]);
  w.onload = () => LOG.push('onload');
  w.addEventListener('load', e => LOG.push('load ' + (e.target === w.document) + e.isTrusted));
  w.document.close();
  L('after close', () => w.document.readyState);
  await sleep(300);
  L('later', () => [w.document.readyState, w.document.URL, w.document.title, w.made]);
  L('stay', () => { w.fromOpener = { a: 1 }; return w.eval('fromOpener.a + made'); });
  w.document.body.append(document.createElement('hr'));
  L('hr', () => w.document.querySelector('hr') instanceof HTMLElement);
  L('focus', () => w.focus());
  w.close(); L('closed', () => w.closed);
  await sleep(300);
  L('closed later', () => [w.closed, w.opener === window, w.document && w.document.title, w.made, w.location.href]);
};
S.blankLoad = async () => {
  const w = open('about:blank');
  w.onload = () => LOG.push('onload'); w.addEventListener('load', () => LOG.push('load')); w.kept = 1;
  L('ready', () => w.document.readyState);
  await sleep(400);
  L('kept', () => w.kept); L('href', () => w.location.href);
  w.close();
};
S.same = async () => {
  const w = open(child('')); const d = w.document;
  L('at once', () => [w.location.href, w.document.readyState, w.document.URL]);
  w.early = 'early'; w.addEventListener('load', () => LOG.push('load')); w.onload = () => LOG.push('onload');
  await loaded(w);
  L('kept', () => [w.early, w.atParse]);
  L('document', () => w.document !== d);
  L('same', () => [w.document.title, w.childVar, w.childFn(1), w.opener === window, w.length, w[0] === w.inner, w.frames.length]);
  window.fromChild = x => 'opener got ' + x;
  L('back', () => w.eval('opener.fromChild(childVar)'));
  L('error', () => w.eval('missing.x'));
  L('late', () => { w.later = 1; return w.later; });
  w.location.href = '/child.html?two';
  await until(() => w.location.search === '?two' && w.document.readyState === 'complete');
  L('second', () => [w.early, w.later, w.childVar, w.opener === window, w.document.referrer]);
  w.onbeforeunload = () => { LOG.push('beforeunload'); };
  w.onpagehide = () => LOG.push('pagehide'); w.onunload = () => LOG.push('unload');
  w.close(); L('closed', () => w.closed);
  await sleep(300);
  L('after', () => [w.closed, w.opener, w.parent, w.top, w.length]);
  L('window', () => w.window === w); L('document', () => w.document.title);
};
S.stopped = async () => {
  const w = open('/child.html?slow=400');
  w.document.write('<p>wait</p>');
  await sleep(1200);
  L('where', () => [w.location.href, w.document.body.textContent.trim().slice(0, 5)]);
  w.close();
};
S.redirected = async () => {
  const w = open('/child.html?slow=300');
  w.location = '/child.html?other';
  await sleep(1000);
  L('where', () => w.location.href);
  w.location.replace('/child.html?third'); await until(() => w.location.search === '?third');
  L('history', () => w.history.length);
  w.close();
};
const probe = (n, w) => {
  for (const k of ['foo', 'document', 'eval', 'name', 'localStorage', 'innerWidth', 'constructor', '__proto__', 'then', 'missingChild']) L(`${n}.${k}`, () => w[k]);
  L(`${n}.closed`, () => w.closed); L(`${n}.length`, () => w.length); L(`${n}.window`, () => w.window === w && w.self === w && w.frames === w);
  L(`${n}[0]`, () => typeof w[0]); L(`${n}[9]`, () => w[9]);
  L(`${n}.foo=`, () => { w.foo = 1; }); L(`${n}.name=`, () => { w.name = 'x'; }); L(`${n}.closed=`, () => { w.closed = 1; });
  L(`foo in ${n}`, () => 'foo' in w); L(`close in ${n}`, () => 'close' in w); L(`delete ${n}.foo`, () => delete w.foo); L(`define ${n}`, () => Object.defineProperty(w, 'x', { value: 1 }));
  L(`keys ${n}`, () => Object.keys(w)); L(`names ${n}`, () => Object.getOwnPropertyNames(w)); L(`symbols ${n}`, () => Object.getOwnPropertySymbols(w).map(String));
  L(`proto ${n}`, () => Object.getPrototypeOf(w)); L(`set proto ${n}`, () => Object.setPrototypeOf(w, {})); L(`string ${n}`, () => Object.prototype.toString.call(w)); L(`'' + ${n}`, () => w + '');
  for (const k of ['close', 'postMessage', 'closed', 'location', 'length', 'opener', 'window', 'foo', 'then', '0'])
    L(`descriptor ${n}.${k}`, () => { const x = Object.getOwnPropertyDescriptor(w, k); return x && Object.entries(x).map(([a, b]) => `${a}:${typeof b === 'boolean' ? b : typeof b}${typeof b === 'function' ? b.length + b.name : ''}`); });
  L(`extensible ${n}`, () => Object.isExtensible(w)); L(`prevent ${n}`, () => Reflect.preventExtensions(w)); L(`typeof ${n}`, () => [typeof w, typeof w.close, w.close === w.close, w.close.name, w.close.length, w.postMessage.name, w.postMessage.length, w.focus.name]);
  const l = w.location;
  L(`${n}.location`, () => w.location === l);
  for (const k of ['href', 'host', 'reload', 'assign', 'origin', 'foo', 'toString', 'then', 'replace']) L(`${n}.location.${k}`, () => l[k]);
  L(`${n}.location.foo=`, () => { l.foo = 1; }); L(`${n}.location.hash=`, () => { l.hash = 'a'; }); L(`'' + ${n}.location`, () => l + ''); L(`names ${n}.location`, () => Object.getOwnPropertyNames(l));
  L(`proto ${n}.location`, () => Object.getPrototypeOf(l)); L(`descriptor ${n}.location.href`, () => Object.entries(Object.getOwnPropertyDescriptor(l, 'href')).map(([a, b]) => a + ':' + typeof b));
  L(`js url ${n}`, () => { l.href = 'javascript:1'; }); L(`bad url ${n}`, () => { l.href = 'http://[/'; });
};
S.cross = async () => {
  const w = open(B + '/child.html');
  L('first', () => w.location.href);
  await isCross(w);
  await until(() => w.length === 1);
  probe('w', w);
  L('opener', () => w.opener === window); L('parent', () => w.parent === w && w.top === w);
  w.postMessage({ ping: 1 }, '*');
  let e = await message();
  L('answer', () => [e.data, e.origin, e.source === w]);
  L('wrong target', () => w.postMessage({ ping: 2 }, A));
  w.postMessage({ ping: 3 }, B);
  e = await message(); L('answer', () => e.data);
  // Back to this origin: the same object is a window of ours.
  w.location = A + '/child.html?back';
  await loaded(w);
  L('back', () => [w.childVar, w.childFn(2), w.opener === window, w.atParse, w.eval('opener === window.opener')]);
  w.mine = 1;
  w.location.href = B + '/child.html?again';
  await isCross(w);
  L('again', () => w.mine); L('closed', () => w.closed);
  w.close(); L('closed', () => w.closed);
  await sleep(300); L('closed later', () => w.closed); L('reading', () => w.foo); L('length', () => w.length); L('opener after', () => w.opener);
};
S.crossScripts = async () => {
  // What a window of another origin sees of its opener.
  const w = open(child(`
    const out = [], L = (k, f) => { let t; try { t = f(); t = typeof t === 'object' && t ? '{}' : typeof t + ' ' + t; } catch (e) { t = e.name + ': ' + e.message; } out.push(k + ' = ' + t); };
    L('opener.foo', () => opener.foo); L('opener.closed', () => opener.closed); L('opener.location.href', () => opener.location.href); L('opener.length', () => opener.length);
    L('opener.opener', () => opener.opener); L('opener.document', () => opener.document); L('opener.fn()', () => opener.fromChild(1)); L('self', () => opener.window === opener); L('top', () => opener.top === opener);
    opener.postMessage(out, '*');`, '', B));
  const e = await message();
  for (const line of e.data) LOG.push(clean(line));
  L('source', () => e.source === w);
  w.close();
};
S.disown = async () => {
  const w = open(child(''));
  await loaded(w);
  w.eval('opener = null');
  L('null', () => [w.opener, w.eval('window.opener')]);
  w.location.href = '/child.html?next'; await until(() => w.location.search === '?next' && w.childVar);
  L('next document', () => [w.opener, w.atParse.opener]);
  L('still reached', () => w.childFn(1));
  w.eval('opener = 5'); L('assigned', () => w.opener);
  L('descriptor', () => { const d = Object.getOwnPropertyDescriptor(w, 'opener'); return Object.keys(d); });
  w.close(); L('closed', () => w.closed);
};
S.noopener = async () => {
  L('noopener', () => open('/child.html', '_blank', 'noopener')); await click();
  L('noreferrer', () => open('/child.html', '_blank', 'noreferrer')); await click();
  L('noopener=0', () => { const w = open('/child.html', '_blank', 'noopener=0'); const r = w !== null; if (w) w.close(); return r; });
};
S.report = () => new Promise(async done => {
  // Links: which windows know their opener. Each child posts what it sees to the server through a channel.
  const seen = new BroadcastChannel('links');
  const link = async (rel, target) => {
    const got = new Promise(r => { seen.onmessage = e => r(e.data); setTimeout(r, 20000, 'nothing'); });
    const a = document.createElement('a'); a.rel = rel; a.target = target; a.textContent = 'x';
    a.href = child(`const c = new BroadcastChannel('links'); c.postMessage([opener === null, window.name, document.referrer !== '']); setTimeout(close, 50)`);
    document.body.append(a); await click(); a.click();
    const result = await got;
    L(`rel="${rel}" target="${target}"`, () => result);
    await sleep(200);
  };
  await link('', '_blank'); await link('opener', '_blank'); await link('noopener', 'n1'); await link('', 'n2'); await link('noreferrer', '_blank'); await link('opener noreferrer', '_blank');
  done();
});
S.named = async () => {
  const w = open('/child.html?1', 'mine');
  L('name at once', () => w.name);
  await loaded(w);
  L('name', () => w.name);
  L('found', () => open('', 'mine') === w); L('stays', () => w.location.search);
  L('navigates', () => open('/child.html?2', 'mine') === w); await until(() => w.location.search === '?2' && w.childVar);
  w.name = 'renamed'; L('renamed', () => open('', 'renamed') === w);
  L('from the popup', () => w.eval(`open('', 'renamed') === window`));
  window.name = 'main'; await click(1, w); L('main from the popup', () => { const x = w.eval(`open('', 'main')`); const r = [x === null, x === window]; if (x && x !== window) x.close(); return r; });
  const f = await frame('about:blank', document, { name: 'myframe' }); await click(1, w); L('frame of the opener', () => { const x = w.eval(`open('', 'myframe')`); const r = [x === null, x === f.contentWindow]; if (x && x !== f.contentWindow) x.close(); return r; });
  L('noopener finds', () => open('', 'renamed', 'noopener'));
  L('self', () => open('', '_self') === window); L('top', () => w.eval(`open('', '_top') === window && open('', '_parent') === window`));
  w.close();
};
S.nested = async () => {
  const w = open(child('')); await loaded(w); await click(1, w);
  const v = w.open(child('')); L('opened', () => v !== null); await loaded(v);
  L('chain', () => [v.opener === w, v.opener.opener === window, w.opener === window]);
  L('through', () => { window.top1 = 'x'; return v.eval('opener.opener.top1'); });
  w.close(); await sleep(300);
  L('middle gone', () => [w.closed, v.closed, v.opener === w, v.opener && v.opener.closed, v.childVar]);
  v.close(); L('closed', () => v.closed); await sleep(200); L('both', () => [w.closed, v.closed]);
};
S.openerLeaves = async () => {
  // The middle window navigates; its popup keeps reaching it.
  const w = open(child('var gen = 1')); await loaded(w); await click(1, w);
  const v = w.open(child('')); await loaded(v);
  v.held = v.opener;
  w.location.href = '/child.html?gen2'; await until(() => w.location.search === '?gen2' && w.childVar);
  L('same origin', () => [v.opener === w, v.held === w, v.held.childVar, v.held.gen, v.opener.location.search]);
  w.location.href = B + '/child.html'; await isCross(w);
  L('cross', () => [v.opener === w, v.opener.closed]); L('read', () => v.opener.childVar); L('read inside', () => v.eval('opener.childVar'));
  L('realm', () => v.eval(`try { opener.childVar } catch (e) { [e instanceof DOMException, e.message].join() }`));
  w.location.href = A + '/child.html?home'; await loaded(w);
  L('home', () => [v.opener === w, v.held.childVar]);
  w.close(); await sleep(200); L('gone', () => [v.opener === null, v.held.closed]);
  v.close();
};
for (const [name, own] of [['coopSame', 'same-origin'], ['coopAllow', 'same-origin-allow-popups'], ['coopNoopener', 'noopener-allow-popups'], ['coopNone', '']]) S[name] = async () => {
  // A document with the policy `own` opens one with another; it is itself a popup of this page, which has none.
  for (const theirs of ['', 'same-origin', 'same-origin-allow-popups', 'noopener-allow-popups']) for (const at of [A, B]) {
    await click();
    const seen = new BroadcastChannel('coop');
    const got = new Promise(r => { seen.onmessage = e => r(e.data); setTimeout(r, 20000, ['nothing']); });
    const inner = child('setTimeout(close, 3000)', theirs ? `&coop=${theirs}` : '', at);
    const w = open(child(`onclick = () => { onclick = null; const w = open(${JSON.stringify(inner)}); const first = [opener === null, w === null, w && w.closed];
      const look = tries => { let r; try { r = w.childVar } catch (e) { r = e.name } if (r === undefined && tries) return setTimeout(look, 50, tries - 1);
        new BroadcastChannel('coop').postMessage([...first, w && w.closed, String(r)]); try { w.close() } catch (_) {} setTimeout(close, 50); }; look(60); };
      fetch('/need', { method: 'POST', body: '-1' })`, own ? `&coop=${own}` : ''));
    const r = await got; seen.close();
    L(`${own || 'none'} opens ${theirs || 'none'} at ${at === A ? 'A' : 'B'}`, () => [w.closed, ...r]);
    await sleep(700);
  }
};
S.sandbox = async () => {
  for (const box of ['allow-scripts allow-popups', 'allow-scripts allow-popups allow-same-origin', 'allow-scripts allow-popups allow-popups-to-escape-sandbox', 'allow-scripts allow-popups allow-same-origin allow-popups-to-escape-sandbox', 'allow-scripts allow-same-origin']) {
    const got = message();
    const f = await frame(child(`onclick = () => { onclick = null; const w = open('/child.html'); const first = w ? (() => { try { return w.document.URL } catch (e) { return e.message } })() : null; setTimeout(() => { let r; try { r = w.childVar + ' ' + w.origin } catch (e) { r = e.message } parent.postMessage([first, w && w.closed, r], '*'); try { w.close() } catch (_) {} }, 700); }`), document, { box, style: 'position:fixed;left:0;top:0;width:100%;height:100%;border:0;z-index:9' });
    await need(0);
    const e = await got;
    L(box, () => e.data); L('origin', () => e.origin); f.remove();
    await sleep(200);
  }
};
S.inherits = async () => {
  const w = open('', '_blank');
  w.document.write('<base><img src="/headers?img"><a href="child.html">x</a><form></form>');
  L('link', () => w.document.querySelector('a').href);
  L('fetch referrer', () => w.document.referrer);
  const r = await w.fetch('/headers').then(r => r.json());
  L('headers', () => [r.referer, r['sec-fetch-site'], r['sec-fetch-mode'], r['sec-fetch-dest']]);
  L('storage', () => { localStorage.k = 'v'; const x = w.localStorage.k; localStorage.removeItem('k'); return x; });
  L('session', () => { sessionStorage.s = 1; w.sessionStorage.s = 2; const x = sessionStorage.s; sessionStorage.clear(); return x; });
  L('policy', () => w.document.referrerPolicy);
  w.close();
  // A document with policies.
  await click(); const v = open(child('', '&csp=' + encodeURIComponent("img-src 'none'; script-src 'self' 'unsafe-inline'") + '&rp=origin')); await loaded(v); await click(1, v);
  const by = v.document.createElement('script'); by.textContent = `x = open('', '_blank')`; v.document.body.append(by); const x = v.x; await sleep(50);
  L('eval refused', () => x.eval('1')); L('base', () => x.document.baseURI === v.document.baseURI);
  const h = await x.fetch('/headers').then(r => r.json()); L('referer', () => h.referer);
  let refused = 0; x.document.addEventListener('securitypolicyviolation', e => { refused = e.violatedDirective; });
  const img = x.document.createElement('img'); img.src = '/headers'; x.document.body.append(img); await sleep(200); L('img', () => refused);
  x.close(); v.close();
};
S.frames = async () => {
  // A > B > A
  window.topVar = 'top value'; window.topFn = x => 'top got ' + x;
  const f = await frame(child(`const f = document.createElement('iframe'); f.name = 'deep'; f.src = ${JSON.stringify(child('var deepVar = "deep value"; function deepFn() { return parent.parent.topVar }'))}; document.body.append(f);`, '', B));
  const b = f.contentWindow;
  await sleep(500);
  L('b.length', () => b.length); L('b[0]', () => typeof b[0]); L('b.childVar', () => b.childVar);
  const a = b[1]; L('index', () => [b[0] === b.inner, b[1] === b.deep]);
  L('a', () => [a.deepVar, a.document.title, a.location.pathname, a.origin]);
  L('calls', () => [a.deepFn(), a.eval('top.topFn(1)'), a.eval('parent.parent === top'), a.eval('top.topVar')]);
  L('identity', () => [a.top === window, a.parent === b, a.parent.parent === window, a === b.deep, a.frameElement]);
  L('named', () => b.deep === a); L('a.parent.childVar', () => a.parent.childVar); L('inner', () => a.eval('parent[1] === window'));
  L('siblings', () => a.eval('top.frames[0] === parent'));
  L('write', () => { a.fromTop = { x: 1 }; return a.eval('fromTop.x'); });
  a.eval('top.document.body.append(document.createElement("hr"))'); L('hr', () => document.querySelectorAll('hr').length);
  a.eval('addEventListener("message", e => e.source.postMessage([e.data, e.origin, e.source === top], "*"))');
  const m = message(a); a.postMessage('hello', '*'); const e = await m; L('message', () => [e.data, e.origin, e.source === a]);
  a.location.href = '/child.html?moved'; await until(() => a.location.search === '?moved' && a.childVar); L('moved', () => [b.deep === a, a.childVar, a.parent.parent === window]);
  a.location.href = B + '/child.html'; await until(() => { try { a.childVar; return false; } catch (_) { return true; } }); L('gone', () => a.childVar); L('still', () => b.deep === a);
  f.remove(); L('removed', () => [a.closed, b.closed, b.length, a.parent, a.top]);
};
S.siblings = async () => {
  const one = await frame(child('var n = 1', '', B), document, { name: 'one' }), two = await frame(child('var n = 2', '', B), document, { name: 'two' });
  const ask = js => { const m = message(two.contentWindow); two.contentWindow.postMessage(js, '*'); return m; };
  two.src = child(`addEventListener('message', e => { let r; try { r = eval(e.data) } catch (x) { r = x.name + ': ' + x.message } e.source.postMessage(r, '*') })`, '', B);
  await new Promise(r => { two.onload = r; });
  for (const js of ['parent[0].n', 'parent.one.n', 'parent.frames.one.childFn(3)', 'parent[0].parent === parent', 'parent[1] === window', 'parent.length', 'parent.foo', 'top === parent']) { const e = await ask(js); L(js, () => e.data); }
};
S.probeFrame = async () => { const f = await frame(B + '/child.html'); await sleep(200); probe('f', f.contentWindow); L('opener', () => f.contentWindow.opener); L('parent', () => f.contentWindow.parent === window && f.contentWindow.top === window); };
S.history = async () => {
  const n = () => history.length;
  const load = f => new Promise(r => { f.onload = () => { f.onload = null; r(); }; });
  const at = f => { try { return f.contentWindow.location.pathname + f.contentWindow.location.search; } catch (_) { return 'elsewhere'; } };
  const step = async (label, f, act) => { const before = n(), p = load(f); act(); await Promise.race([p, sleep(1500)]); await sleep(100); L(label, () => [n() - before, at(f)]); };
  const f = document.createElement('iframe'); let before = n(); document.body.append(f); await sleep(100); L('blank inserted', () => n() - before);
  await step('src of a blank frame', f, () => { f.src = '/child.html?1'; });
  await step('src again', f, () => { f.src = '/child.html?2'; });
  await step('same src', f, () => { f.src = '/child.html?2'; });
  await step('location', f, () => { f.contentWindow.location = '/child.html?3'; });
  await step('location.replace', f, () => { f.contentWindow.location.replace('/child.html?4'); });
  await step('location same url', f, () => { f.contentWindow.location.href = f.contentWindow.location.href; });
  await step('hash', f, () => { f.contentWindow.location.hash = 'x'; });
  await step('src only hash', f, () => { f.src = '/child.html?4#y'; });
  await step('srcdoc', f, () => { f.srcdoc = '<p>doc'; });
  await step('src with srcdoc', f, () => { f.src = '/child.html?5'; });
  await step('srcdoc removed', f, () => { f.removeAttribute('srcdoc'); });
  await step('src removed', f, () => { f.removeAttribute('src'); });
  await step('src set back', f, () => { f.src = '/child.html?6'; });
  await step('open into it', f, () => { f.contentWindow.name = 'h'; open('/child.html?7', 'h'); });
  await step('back', f, () => history.back());
  await step('back', f, () => history.back());
  await step('forward', f, () => history.forward());
  await step('go', f, () => history.go(-3));
  await step('src after back', f, () => { f.src = '/child.html?8'; });
  const g = document.createElement('iframe'); g.src = '/child.html?g1'; before = n(); document.body.append(g); g.src = '/child.html?g2'; await load(g); await sleep(100); L('src twice at once', () => [n() - before, g.contentWindow.location.search]);
  await step('two in a row', g, () => { g.src = '/child.html?g3'; g.src = '/child.html?g4'; });
  await step('cross', g, () => { g.src = B + '/child.html'; });
  before = n(); g.remove(); L('removed', () => n() - before);
  const h = document.createElement('iframe'); h.src = '/child.html?slow=400'; before = n(); document.body.append(h); await sleep(100); h.src = '/child.html?late'; await load(h); await sleep(100); L('src while loading', () => n() - before);
  const k = document.createElement('iframe'); before = n(); document.body.append(k); k.contentDocument.open(); k.contentDocument.write('x'); k.contentDocument.close(); await sleep(100); await step('after a write', k, () => { k.src = '/child.html?w'; });
};
S.leaves = async () => {
  const w = open(child('')); await loaded(w);
  w.onbeforeunload = e => { LOG.push('beforeunload ' + (e.target === w.document)); };
  w.location.href = '/child.html?n'; await until(() => w.location.search === '?n' && w.childVar);
  L('handler', () => w.onbeforeunload);
  w.addEventListener('pagehide', () => LOG.push('pagehide')); w.document.addEventListener('visibilitychange', () => LOG.push('hidden'));
  w.eval('close()'); L('closed', () => w.closed); await sleep(300); L('later', () => w.closed);
  L('main cannot', () => { close(); return closed; });
};
S.errors = async () => {
  const w = open(child('')); await loaded(w);
  L('type', () => { try { w.eval('null.x'); } catch (e) { return [e instanceof TypeError, e instanceof w.TypeError, e.message]; } });
  w.onerror = m => { LOG.push('onerror ' + m); return true; }; window.onerror = m => { LOG.push('own onerror ' + m); return true; };
  w.setTimeout(() => { throw new Error('in timer'); }, 0); await sleep(100);
  w.setTimeout('throw new Error("text timer")', 0); await sleep(100);
  const p = new w.Promise(r => r(7)); L('promise', await p);
  w.fetch('/headers').then(r => r.json()).then(j => LOG.push('fetched ' + typeof j)); await sleep(200);
  const x = new w.XMLHttpRequest(); x.open('GET', 'headers'); x.onload = () => LOG.push('xhr ' + x.status); x.send(); await sleep(200);
  const dead = w.setTimeout; w.close(); await sleep(200); L('timer of the gone', () => typeof dead.call(w, () => LOG.push('ran'), 0)); await sleep(100);
};
S.features = async () => {
  // Which feature strings ask for a small window: it has no bars of its own.
  for (const text of ['', 'popup', 'popup=0', 'popup=false', 'popup=yes', 'width=300,height=200', 'width=300', 'left=10,top=20', 'resizable', 'resizable=no', 'location,toolbar', 'location,toolbar,menubar,scrollbars,status', 'location=no,toolbar=yes,menubar,scrollbars,status,resizable', 'status', 'noopener=0', 'noopener=0,width=300,height=200', 'WIDTH=320;HEIGHT=220', 'width = 310 , height = 210', 'popup=0,width=300', 'unknown']) {
    const w = open('', '_blank', text);
    L(text || '(none)', () => ['toolbar', 'menubar', 'locationbar', 'scrollbars', 'statusbar', 'personalbar'].map(k => w[k].visible).join());
    w.close(); await sleep(50); await click();
  }
  L('noopener', () => open('/child.html', '_blank', 'noopener,width=300,height=200')); await click();
  // One gesture, one window, however it looks.
  const w = open('', '_blank', 'width=300,height=200'); L('second', () => [w !== null, open('', '_blank', 'width=300,height=200')]); w.close();
};
S.geometry = async () => {
  const w = open(child(''), '_blank', 'popup,width=400,height=300'); await loaded(w); await sleep(400);
  const step = async (label, act) => { act(); await sleep(400); L(label, () => [w.screenX, w.screenY, w.outerWidth, w.outerHeight]); };
  await step('sized', () => { w.resizeTo(500, 400); w.moveTo(200, 150); });
  await step('moveTo', () => w.moveTo(220, 160)); await step('moveBy', () => w.moveBy(10, -20));
  await step('resizeTo', () => w.resizeTo(550, 460)); await step('resizeBy', () => w.resizeBy(50, 60)); await step('tiny', () => w.resizeTo(10, 10));
  await step('own', () => w.eval('moveTo(300, 200); resizeTo(400, 300)')); await step('away', () => w.moveTo(-500, -500));
  w.moveTo(9999, 9999); await sleep(400); L('far', () => [w.screenX + w.outerWidth === w.screen.availWidth, w.screenY + w.outerHeight === w.screen.availHeight]);
  w.moveTo(0, 0); w.resizeTo(9999, 9999); await sleep(400); L('huge', () => [w.outerWidth === w.screen.availWidth, w.outerHeight === w.screen.availHeight]);
  const before = [outerWidth, outerHeight]; moveTo(5, 5); resizeTo(300, 300); await sleep(300); L('a tab stays', () => outerWidth === before[0] && outerHeight === before[1]);
  w.close();
};
S.sameSrc = async () => {
  const f = await frame('/child.html?s'); f.contentWindow.mark = 1; const n = history.length;
  const again = act => new Promise(r => { f.onload = () => r('load'); act(); setTimeout(r, 1000, 'nothing'); });
  L('same src', await again(() => { f.src = f.getAttribute('src'); })); L('mark', () => [f.contentWindow.mark, history.length - n]);
  f.contentWindow.mark = 2; L('attribute', await again(() => f.setAttribute('src', '/child.html?s'))); L('mark', () => [f.contentWindow.mark, history.length - n]);
  f.contentWindow.mark = 3; L('fragment', await again(() => { f.src = '/child.html?s#x'; })); L('mark', () => [f.contentWindow.mark, history.length - n]);
  L('same fragment', await again(() => { f.src = '/child.html?s#x'; })); L('mark', () => [f.contentWindow.mark, history.length - n]);
  f.contentWindow.mark = 4; L('other attribute', await again(() => { f.title = 't'; f.width = 200; })); L('mark', () => [f.contentWindow.mark, history.length - n]);
  f.srcdoc = 'doc'; await sleep(300); f.contentWindow.mark = 5; L('under srcdoc', await again(() => { f.src = '/child.html?s'; })); L('mark', () => [f.contentWindow.mark, history.length - n]);
};
S.activated = async () => {
  // A > B > A: who has the user's gesture.
  const f = await frame(child(`const f = document.createElement('iframe'); f.name = 'deep'; f.src = ${JSON.stringify(child(''))}; document.body.append(f); addEventListener('message', e => { if (e.data === 'active?') e.source.postMessage(navigator.userActivation.hasBeenActive, '*'); });`, '', B));
  await sleep(500); const a = f.contentWindow.deep; const state = w => [w.navigator.userActivation.isActive, w.navigator.userActivation.hasBeenActive];
  L('after the click', () => [state(window), state(a)]);
  await click(); L('again', () => [state(window)[0], state(a)[0]]);
  const w = open('', '_blank'); L('used', () => [w !== null, state(window)[0], state(a)[0], a.open('', '_blank')]); w.close();
  const m = message(f.contentWindow); f.contentWindow.postMessage('active?', '*'); const e = await m; L('between', () => e.data);
};
S.elsewhere = async () => {
  // Script of one window calls `open` of another.
  const w = open(child('')); await loaded(w);
  const base = w.document.createElement('base'); base.href = '/sub/'; w.document.head.append(base); await click(1, w);
  const v = w.open('', '_blank'); L('blank', () => [v.document.baseURI, v.opener === w]); v.close(); await sleep(50); await click(1, w);
  const x = w.open('child.html?rel', '_blank'); await loaded(x); L('address', () => [x.location.href, x.opener === w]); x.close();
  w.close();
};
S.leaving = async () => {
  // A page that is going away opens nothing; it may still reach a window there is.
  const js = `for (const t of ['beforeunload', 'pagehide', 'visibilitychange', 'unload']) addEventListener(t, () => { let r; try { const n = open('', 'known'); r = [String(open('/child.html?' + t, '_blank')), String(open('', 'new' + t, 'width=200,height=200')), n && n !== window]; } catch (e) { r = e.name; } opener.log(t + ' ' + JSON.stringify(r)); });`;
  window.log = t => LOG.push(t); const k = open('', 'known'); await click();
  for (const how of ['goes', 'closes']) {
    const w = open(child(js)); await loaded(w); await click(-1, w); LOG.push(how);
    if (how === 'goes') { w.location.href = '/child.html?next'; await until(() => w.location.search === '?next'); await click(); }
    w.close(); await sleep(400); await click();
  }
  const f = await frame(child(js.replace('opener.', 'parent.'))); LOG.push('frame'); await click(); f.remove(); await sleep(200);
  k.close();
};
S.screens = async () => {
  // Where the pointer is on the screen, seen from frames.
  const say = `addEventListener('click', e => top.postMessage(['click', e.screenX, e.screenY, e.clientX, e.clientY], '*'));`;
  document.body.append(Object.assign(document.createElement('style'), { textContent: 'iframe { position: fixed; z-index: 2; border: 5px solid; left: 100px; top: 50px; width: 600px; height: 500px }' }));
  const [ox, oy] = await new Promise(r => { document.addEventListener('click', e => r([e.screenX - e.clientX, e.screenY - e.clientY]), { once: true }); need(0); });
  for (const [label, at] of [['same', A], ['other', B]]) {
    const deep = `const s = document.createElement('style'); s.textContent = 'iframe { position: fixed; left: 40px; top: 30px; width: 500px; height: 400px; border: 0 }'; document.head.append(s); const f = document.createElement('iframe'); f.src = ${JSON.stringify(child(say))}; document.body.append(f);`;
    for (const [depth, js] of [['frame', say], ['inner', deep]]) {
      const f = await frame(child(js, '', at)); await sleep(700); const m = message(); await need(-1); const e = await m;
      L(`${label} ${depth}`, () => [e.data[1] - e.data[3] - ox, e.data[2] - e.data[4] - oy]); f.remove(); await sleep(100);
    }
  }
};
S.focus = async () => {
  // What a tab and the one it opens are told as the new one closes, each in order. (Without a screen Chromium says nothing to a page it covers, and has small windows leave the focus where it is.)
  const watch = (w, name) => {
    const say = e => { if (e.target === w || e.target === w.document) LOG.push(`${name} ${e.type} ${w.document.hasFocus()} ${w.document.visibilityState}`); };
    for (const t of ['focus', 'blur', 'pagehide', 'visibilitychange']) w.addEventListener(t, say);
  };
  const now = (label, ...w) => L(label, () => w.map(w => [w.document.hasFocus(), w.document.visibilityState]));
  now('before', window); const w = open(child('')); await loaded(w); await sleep(400); now('open', window, w);
  watch(window, 'opener'); watch(w, 'popup'); w.close(); await sleep(600); LOG.push(...LOG.splice(2).sort((a, b) => a.startsWith('opener') - b.startsWith('opener'))); now('closed', window);
};
