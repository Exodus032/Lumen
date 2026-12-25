// Animations along scroll and view timelines.
'use strict';
async function run() {
  const work = document.getElementById('work');
  work.innerHTML = '<style>@keyframes k{from{opacity:0}to{opacity:1}}#s{width:100px;height:100px;overflow:auto;position:relative;scrollbar-width:none}#s>div{height:500px}#s p{position:absolute;margin:0;top:250px;height:50px;width:50px}'
    + '#c{animation:k linear;animation-timeline:scroll()}#v{animation:k linear both;animation-timeline:view();animation-range:entry 20% contain 50%}#n{animation:k 1s linear infinite}</style><div id=s><div><p id=t></p><p id=c>x</p><p id=v>y</p></div></div><p id=n></p>';
  const s = document.getElementById('s'), e = document.getElementById('t');
  const later = ms => new Promise(r => setTimeout(r, ms));
  const show = v => {
    if (v === null || typeof v !== 'object') return typeof v === 'number' ? Math.round(v * 1000) / 1000 : String(v);
    if (v instanceof CSSUnitValue) return `${Math.round(v.value * 1000) / 1000} ${v.unit}`;
    if (v instanceof CSSNumericValue) return String(v);
    if (v instanceof Element) return v.localName + '#' + v.id;
    if (v instanceof AnimationTimeline) return v.constructor.name;
    return Object.keys(v).sort().map(k => `${k}: ${show(v[k])}`).join(', ');
  };
  const of = (label, fn) => t(label, () => show(fn()));
  const root = 'the root', make = (C, ...o) => new C(...o);
  of('source', () => make(ScrollTimeline).source === document.documentElement ? root : 'other');
  of('axis', () => make(ScrollTimeline).axis);
  of('wrong axis', () => make(ScrollTimeline, { axis: 'z' }));
  of('wrong source', () => make(ScrollTimeline, { source: 1 }));
  of('no source', () => make(ScrollTimeline, { source: null }).source);
  of('no time', () => make(ScrollTimeline, { source: null }).currentTime);
  of('duration', () => make(ScrollTimeline, { source: null }).duration);
  of('view without options', () => make(ViewTimeline));
  const st = new ScrollTimeline({ source: s }), view = new ViewTimeline({ subject: e });
  s.scrollTop = 100;
  await later(60);
  of('time', () => st.currentTime);
  for (const k of ['source', 'subject', 'axis', 'currentTime', 'startOffset', 'endOffset', 'duration']) of('view ' + k, () => view[k]);
  const insets = { one: '10px', two: '10px 20%', value: CSS.px(10), values: [CSS.px(10), CSS.percent(20)], auto: ['auto', CSS.px(5)], word: 'zz', number: 5, three: [CSS.px(1), CSS.px(1), CSS.px(1)], angle: CSS.deg(1) };
  for (const k of Object.keys(insets)) of('inset ' + k, () => { const v = new ViewTimeline({ subject: e, inset: insets[k] }); return [v.startOffset, v.endOffset]; });
  const cases = {
    plain: { timeline: st }, 'a duration': { timeline: st, duration: 1000 }, 'a delay': { timeline: st, duration: 100, delay: 100, fill: 'both' }, twice: { timeline: st, iterations: 2, fill: 'both' },
    'a range': { timeline: st, rangeStart: '10%', rangeEnd: '50%', fill: 'both' }, 'a view': { timeline: view, fill: 'both' },
    'part of a view': { timeline: view, rangeStart: 'entry 50%', rangeEnd: { rangeName: 'cover', offset: CSS.percent(80) }, fill: 'both' }, 'no timeline': { timeline: null, duration: 100 },
    'without a scroller': { timeline: new ScrollTimeline({ source: null }), fill: 'both' },
  };
  for (const k of Object.keys(cases)) {
    const a = e.animate({ opacity: [0, 1] }, cases[k]);
    of(k + ', new', () => [a.playState, a.currentTime, a.pending]);
    await later(60);
    of(k, () => [a.playState, a.currentTime, a.startTime, a.pending, Number(getComputedStyle(e).opacity), a.overallProgress]);
    of(k + ', timing', () => a.effect.getTiming());
    of(k + ', computed', () => a.effect.getComputedTiming());
    of(k + ', range', () => [a.rangeStart, a.rangeEnd]);
    a.cancel();
    of(k + ', canceled', () => [a.playState, a.currentTime, a.startTime]);
  }
  const a = e.animate({ opacity: [0, 1] }, { timeline: st }), log = [];
  a.onfinish = x => log.push(show(x.currentTime), show(x.timelineTime));
  const state = () => [a.playState, a.currentTime, a.startTime, Number(getComputedStyle(e).opacity)];
  const to = async (label, y) => { s.scrollTop = y; await later(80); of(label, state); };
  await to('half way', 200);
  s.style.overflow = 'hidden';
  await to('further', 300);
  t('the events', () => log);
  of('a number', () => { a.currentTime = 5; });
  of('a length', () => { a.startTime = CSS.px(3); });
  of('a start number', () => { a.startTime = 3; });
  of('a time', () => { a.currentTime = CSS.percent(30); return [a.currentTime, a.startTime]; });
  await to('from there', 200);
  of('a start', () => { a.startTime = CSS.percent(10); return [a.currentTime, a.startTime]; });
  a.pause();
  await to('paused', 300);
  of('on the clock', () => { a.timeline = document.timeline; return [a.playState, a.currentTime, a.startTime, a.timeline]; });
  a.cancel();
  const b = e.animate({ opacity: [0, 1] }, 1000);
  for (const [k, v] of Object.entries({ text: 'contain 5%', word: 'zz', name: 'exit', object: { rangeName: 'exit' }, 'wrong name': { rangeName: 'exits' }, normal: 'normal', sum: 'entry calc(10% + 5px)' })) of('range from ' + k, () => { b.rangeStart = v; return b.rangeStart; });
  of('a percentage of the clock', () => { b.currentTime = CSS.percent(5); });
  of('a clock time', () => { b.currentTime = CSS.s(0.5); b.pause(); return b.currentTime; });
  b.cancel();
  s.scrollTop = 200;
  await later(80);
  for (const id of ['c', 'v', 'n']) {
    const q = document.getElementById(id).getAnimations()[0], css = id === 'n' ? 'clock' : id === 'c' ? 'scroll()' : 'view()';
    of(css, () => [q.timeline, q.timeline.source ?? null, q.timeline.subject ?? null, q.timeline.axis ?? null, q.rangeStart, q.rangeEnd]);
    if (id === 'n') continue;
    of(css + ', state', () => [q.playState, q.currentTime, q.startTime]);
    of(css + ', computed', () => q.effect.getComputedTiming());
    t(css + ', the same', () => q.timeline === document.getElementById(id).getAnimations()[0].timeline);
  }
}
