// Uninitialised events, handlers taken off the window, element timing.
'use strict';
async function run() {
  const b = document.body;
  t('uninitialised', () => b.dispatchEvent(document.createEvent('Event')));
  t('initialised', () => { const e = document.createEvent('MouseEvents'); e.initEvent('', true, true); return b.dispatchEvent(e); });
  t('without a type', () => b.dispatchEvent(new Event('')));
  t('while dispatched', () => { let r; const f = e => { try { b.dispatchEvent(e); } catch (x) { r = failure(x); } }; b.addEventListener('q', f); b.dispatchEvent(new Event('q')); return r; });
  t('deleted handler', () => { const gone = delete window.onplay; window.onplay = 1; return [gone, delete window.onstalled, 'onstalled' in window, Object.getOwnPropertyDescriptor(window, 'onplay')]; });
  t('elementTiming', () => { const p = document.createElement('p'), a = p.elementTiming; p.elementTiming = 'x'; return [a, p.outerHTML]; });
  const seen = [];
  new PerformanceObserver(l => seen.push(...l.getEntries())).observe({ type: 'element', buffered: true });
  document.getElementById('main').remove();
  document.getElementById('work').innerHTML = `<p id="one" elementtiming="words" style="position:fixed;left:10px;top:20px;margin:0;font:16px/20px monospace">hello <b>bold</b></p><img id="two" elementtiming="pic" style="position:fixed;left:30px;top:60px;width:50px;height:40px" src="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='20' height='10'/%3E">`;
  for (let i = 0; i < 100 && seen.length < 2; i++) await new Promise(r => setTimeout(r, 50));
  const name = e => [e.name, e.entryType, e.duration, e.identifier, e.id, e.element.id, e.naturalWidth, e.naturalHeight, e.renderTime > 0, e.startTime === e.renderTime, e.loadTime > 0, e.url.slice(0, 18)];
  t('element timing', () => seen.sort((a, c) => (a.id < c.id ? -1 : 1)).map(name));
  t('where', () => { const r = seen.find(e => e.id === 'two').intersectionRect; return [r.x, r.y, r.width, r.height]; });
  t('fields', () => Object.keys(seen[0].toJSON()));
  t('not in the timeline', () => performance.getEntriesByType('element').length);
}
