// What the scroll methods answer and how smooth scrolling runs.
'use strict';
async function run() {
  const work = document.getElementById('work');
  work.innerHTML = '<div id="s" style="width:100px;height:100px;overflow:auto"><div style="width:1000px;height:1000px"></div><p id="p" style="margin:0;height:20px">x</p></div>';
  const s = document.getElementById('s'), p = document.getElementById('p');
  const later = ms => new Promise(r => setTimeout(r, ms));
  const at = async (label, fn) => { let v; try { v = await fn(); } catch (e) { v = failure(e); } t(label, () => v); };
  t('promises', () => ['scroll', 'scrollTo', 'scrollBy', 'scrollIntoView'].map(k => Object.prototype.toString.call(s[k]())));
  t('of the window', () => ['scroll', 'scrollTo', 'scrollBy'].map(k => Object.prototype.toString.call(window[k](0, 0))));
  await at('to', async () => [await s.scrollTo({ top: 50 }), s.scrollLeft, s.scrollTop]);
  await at('by', async () => [await s.scrollBy(10, 10), s.scrollLeft, s.scrollTop]);
  await at('to numbers', async () => { s.scrollTo('30', NaN); return [s.scrollLeft, s.scrollTop]; });
  await at('detached', () => document.createElement('div').scrollTo(0, 1));
  await at('a number', () => s.scrollTo(1));
  await at('wrong behavior', () => s.scrollTo({ behavior: 'zz' }));
  await at('wrong block', () => s.scrollIntoView({ block: 'zz' }));
  await at('wrong receiver', () => Element.prototype.scrollTo.call({}));
  await at('smooth', async () => { s.scrollTo(0, 0); const q = s.scrollTo({ top: 300, behavior: 'smooth' }), first = s.scrollTop; await later(60); const mid = s.scrollTop; return [first, mid > 0 && mid < 300, await q, s.scrollTop]; });
  await at('interrupted', async () => { const q = s.scrollTo({ top: 0, behavior: 'smooth' }); await later(60); s.scrollTop = 5; return [await q, s.scrollTop]; });
  await at('replaced', async () => { const q = s.scrollTo({ top: 400, behavior: 'smooth' }); await later(40); const r = s.scrollTo({ top: 200, behavior: 'smooth' }); return [await q, await r, s.scrollTop]; });
  s.style.scrollBehavior = 'smooth';
  await at('by style', async () => { s.scrollTo({ top: 0, behavior: 'instant' }); s.scrollTop = 200; const first = s.scrollTop; await later(500); return [first, s.scrollTop]; });
  await at('into view', async () => { s.scrollTo({ top: 0, behavior: 'instant' }); const q = p.scrollIntoView({ block: 'end' }), first = s.scrollTop; await q; return [first, s.scrollTop]; });
  await at('instant wins', async () => { s.scrollTo({ top: 7, behavior: 'instant' }); return s.scrollTop; });
}
