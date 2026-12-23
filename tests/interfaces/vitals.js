// `PerformanceObserver` entries of rendering and requests: their fields and
// which ones come. (Times and sizes differ between browsers.)
'use strict';
window.AFTER_LOAD = true;
async function run() {
  const later = ms => new Promise(r => setTimeout(r, ms));
  const kinds = o => Object.fromEntries(Object.keys(o).map(k => [k, typeof o[k]]));
  const observe = (type, more) => {
    const list = [];
    const o = new PerformanceObserver(l => list.push(...l.getEntries()));
    o.observe({ type, buffered: true, ...more });
    return list;
  };
  const work = document.getElementById('work');
  const lcp = observe('largest-contentful-paint'), shifts = observe('layout-shift'), tasks = observe('longtask'), visible = observe('visibility-state');
  await later(100);
  t('first largest paint', () => { const e = lcp[0]; return [lcp.length > 0, e.size > 0, e.element instanceof Element, e.element.isConnected, e.renderTime === e.startTime, e.url, e.loadTime, e.id === e.element.id, e.duration]; });
  t('fields', () => kinds(lcp[0].toJSON()));
  const before = lcp.length;
  work.innerHTML = '<div id="big" style="font-size:60px">A much larger block of text that is the largest paint by far</div>';
  await later(300);
  t('larger paint', () => [lcp.length > before, lcp.at(-1).element.id, lcp.at(-1).id, lcp.at(-1).size > lcp[0].size]);
  const count = lcp.length;
  const small = document.createElement('p');
  small.textContent = 'small';
  work.append(small);
  await later(200);
  t('small paint', () => lcp.length === count);

  shifts.length = 0;
  const push = document.createElement('div');
  push.style.height = '120px';
  document.body.prepend(push);
  await later(300);
  t('shift', () => { const e = shifts[0], s = e.sources[0]; return [shifts.length, e.value > 0.02 && e.value < 1, e.hadRecentInput, e.lastInputTime, Object.isFrozen(e.sources), e.sources.length > 0 && e.sources.length <= 5, s.node instanceof Node, s.currentRect instanceof DOMRectReadOnly, s.currentRect.y - s.previousRect.y > 0]; });
  t('shift fields', () => kinds(shifts[0].toJSON()));
  shifts.length = 0;
  push.style.transform = 'translateY(50px)';
  push.style.color = 'red';
  await later(200);
  t('no shift', () => shifts.length);

  tasks.length = 0;
  await new Promise(r => setTimeout(() => { const end = performance.now() + 90; while (performance.now() < end); r(); }, 0));
  await later(200);
  t('long task', () => { const e = tasks[0]; return [tasks.length > 0, e.name, e.duration >= 80, e.attribution[0].containerType, e.attribution[0].name, Object.isFrozen(e.attribution)]; });
  t('long task fields', () => Object.keys(tasks[0].toJSON()).sort());
  t('visibility', () => visible.map(e => [e.name, e.entryType, e.startTime, e.duration]));

  document.getElementById('field').click();
  await later(150);
  t('untrusted events', () => [performance.eventCounts.get('click'), performance.eventCounts.size, performance.interactionCount, String(performance.eventCounts), performance.eventCounts.has('scroll'), [...performance.eventCounts.keys()].sort().join()]);
  t('not in the timeline', () => ['event', 'first-input', 'largest-contentful-paint', 'layout-shift', 'longtask', 'visibility-state', 'navigation'].map(k => performance.getEntriesByType(k).length));
  t('timeline', () => [...new Set(performance.getEntries().map(e => e.entryType))].sort());

  const n = performance.getEntriesByType('navigation')[0];
  t('navigation', () => [n instanceof PerformanceResourceTiming, n.type, n.nextHopProtocol, n.responseStatus, n.redirectCount, n.contentType, n.initiatorType, n.transferSize - n.encodedBodySize, n.encodedBodySize === n.decodedBodySize, n.decodedBodySize > 500, n.activationStart, n.startTime, n.deliveryType]);
  t('navigation order', () => { const l = [n.fetchStart, n.requestStart, n.responseStart, n.responseEnd, n.domInteractive, n.domContentLoadedEventStart, n.domContentLoadedEventEnd, n.domComplete, n.loadEventStart, n.loadEventEnd]; return l.every((v, i) => !i || v >= l[i - 1]) && l[2] > 0; });
  t('navigation fields', () => { const o = kinds(n.toJSON()); for (const k of ['confidence', 'notRestoredReasons', 'criticalCHRestart', 'systemEntropy']) delete o[k]; return Object.entries(o).filter(([k]) => !/^worker[RCMF]/.test(k)).sort(); });
  const r = observe('resource');
  const res = await fetch('/timed?a#x');
  await res.text();
  await later(100);
  t('resource', () => { const e = r.find(x => x.name.includes('/timed')); return [e.name.split('/').pop(), e.initiatorType, e.nextHopProtocol, e.responseStatus, e.contentType, e.transferSize, e.encodedBodySize, e.decodedBodySize, e.renderBlockingStatus, e.deliveryType, JSON.stringify(e.serverTiming)]; });
  t('resource order', () => { const e = r.find(x => x.name.includes('/timed')), l = [e.startTime, e.requestStart, e.responseStart, e.responseEnd]; return e.fetchStart === e.startTime && l.every((v, i) => !i || v >= l[i - 1]); });
  t('illegal', () => ['LayoutShift', 'EventCounts', 'PerformanceEventTiming', 'LargestContentfulPaint'].map(k => { try { new globalThis[k](); } catch (e) { return e.message; } }));
}
