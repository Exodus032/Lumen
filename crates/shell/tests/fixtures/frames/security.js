// A page of A_ORIGIN and frames of its and of another origin (B_ORIGIN).
const S = f => { const w = f.contentWindow; return [t(() => f.contentDocument), t(() => w.document), t(() => w.secret), t(() => w.location.href), t(() => w.frames === w)].join(); };
const add = (id, at) => { const f = document.createElement('iframe'); f.id = f.name = id; for (const k in at) f.setAttribute(k, at[k]); document.body.append(f); return f; };
const load = f => new Promise(r => f.addEventListener('load', r, { once: true }));
const go = async (f, src) => { const l = load(f); f.src = src; await l; };
const say = (k, ...v) => console.log('is ' + k + ' ' + v.join());
(async () => {
  let ticks = 0; const timer = setInterval(() => ticks++, 5);
  const slow = add('slow', { src: '/slow' }); await load(slow); clearInterval(timer);
  say('loading', ticks > 10, slow.contentWindow.secret);
  const own = add('own', { src: '/doc' }); await load(own);
  say('own', S(own));
  const csp = add('csp', { src: '/boxed' }); await load(csp);
  say('sandbox header', S(csp));
  const away = add('away', { src: '/away' }); await load(away);
  say('redirected away', S(away));
  const home = add('home', { src: 'B_ORIGIN/home' }); await load(home);
  say('redirected home', S(home));
  const box = add('box', { src: '/doc', sandbox: 'allow-scripts' }); await load(box);
  say('sandbox', S(box));
  const data = add('data', { src: 'data:text/html,<script>var secret=1<\/script>' }); await load(data);
  say('data', S(data));
  const strict = add('strict', { src: '/strict' }); await load(strict);
  say('strict', S(strict), t(() => strict.contentWindow.ran), t(() => strict.contentWindow.eval('1')), eval('2'), t(() => { const s = strict.contentDocument.createElement('script'); s.textContent = 'var ran = 1'; strict.contentDocument.body.append(s); return strict.contentWindow.ran; }));
  // What was kept of a document its frame has left.
  const w = own.contentWindow, d = w.document, L = w.location, get = w.eval('() => typeof document + secret'), via = w.eval('() => window.secret'), later = w.eval('() => fetch');
  own.contentWindow.location.href = 'B_ORIGIN/doc'; await load(own);
  say('left', own.contentWindow === w, S(own), t(() => w.secret), t(get), t(via), t(() => d.body.textContent), t(() => d.defaultView), t(() => L.href), t(() => { w.foo = 1; }), t(() => delete w.foo), t(() => Object.keys(w).length), t(() => w.frameElement), t(() => w[0]), t(() => frames.own.document));
  await go(own, '/doc?back');
  say('back', own.contentWindow === w, S(own), t(() => w.foo), t(() => w.document === d), t(get), t(via), t(() => L.href));
  // The two sides of a frame of another origin, and its own frame of ours.
  const cross = add('cross', { src: 'B_ORIGIN/nest' }); const said = [];
  await new Promise(r => { onmessage = e => { said.push(e.origin + ' ' + e.data); if (said.length === 2) r(); }; });
  say('nested', said.sort().join(' | '));
  t(() => { document.domain = location.hostname; });
  say('domain', S(cross), t(() => { document.domain = 'test'; }));
  own.remove();
  say('removed', own.contentWindow, w.closed, t(() => w.parent), t(() => w.secret));
  console.log('end');
})().catch(e => { console.log('failed ' + e.stack); console.log('end'); });
