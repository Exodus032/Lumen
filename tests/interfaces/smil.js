// SVG animations: times, values, events and the methods of their elements.
'use strict';
async function run() {
  const work = document.getElementById('work');
  work.innerHTML = '<svg id="svg" width="200" height="200" viewBox="0 0 200 200"><rect id="r" x="10" y="10" width="20" height="20" fill="red" opacity=".5"></rect><circle id="c" r="5" cx="5" cy="5"></circle><path id="p" d="M0 0L100 0"></path><g id="g" transform="translate(5 5)"></g></svg>';
  const $ = id => document.getElementById(id), svg = $('svg'), r = $('r'), c = $('c'), g = $('g'), p = $('p');
  const later = ms => new Promise(f => setTimeout(f, ms));
  const make = (name, parent, of) => { const a = document.createElementNS('http://www.w3.org/2000/svg', name); for (const k in of) a.setAttribute(k, of[k]); parent.append(a); return a; };
  const round = v => Math.round(v * 100) / 100;
  const at = async time => { svg.setCurrentTime(time); await later(40); };
  t('animation members', () => ['targetElement', 'onbegin', 'onend', 'onrepeat', 'beginElement', 'beginElementAt', 'endElement', 'endElementAt', 'getStartTime', 'getSimpleDuration', 'getCurrentTime'].map(k => { const d = Object.getOwnPropertyDescriptor(SVGAnimationElement.prototype, k); return k + ' ' + (d.value ? d.value.length : typeof d.get + ' ' + typeof d.set); }));
  t('time', () => svg.getCurrentTime() >= 0 && svg.getCurrentTime() < 100);
  t('not paused', () => svg.animationsPaused());
  svg.pauseAnimations();
  t('paused', () => svg.animationsPaused());
  t('without a time', () => svg.setCurrentTime());
  t('no number', () => svg.setCurrentTime('x'));
  const X = () => round(r.x.animVal.value), css = k => () => getComputedStyle(r)[k];
  const matrix = e => () => { const m = e.getCTM(); return ['a', 'b', 'c', 'd', 'e', 'f'].map(k => round(m[k])).join(' '); };
  const animate = async (label, name, on, of, times, value = X) => {
    const a = make(name, on, of), out = [];
    for (const time of times) { await at(time); out.push(`${time}: ${value()}`); }
    t(label, () => out);
    t(label + ', its times', () => [a.getStartTime(), a.getSimpleDuration(), a.targetElement.id, round(a.getCurrentTime())]);
    a.remove();
    await later(20);
  };
  const x = (label, of, times) => animate(label, 'animate', r, { attributeName: 'x', ...of }, times);
  await x('from to', { from: 0, to: 100, dur: '2s' }, [0, .5, 1, 2, 3]);
  t('gone', X);
  await x('freeze', { from: 0, to: 100, dur: '2s', fill: 'freeze' }, [1, 2, 3, 1]);
  await x('to', { to: 100, dur: '2s' }, [1]);
  await x('by', { by: 100, dur: '2s' }, [1]);
  await x('from by', { from: 20, by: 100, dur: '2s' }, [1]);
  await x('sum', { from: 20, to: 100, additive: 'sum', dur: '2s' }, [1]);
  await x('accumulate', { from: 0, to: 100, accumulate: 'sum', repeatCount: 3, dur: '1s', fill: 'freeze' }, [.5, 1, 1.5, 2.5, 3, 4]);
  await x('values', { values: '0;10;100', dur: '2s' }, [.5, 1, 1.5]);
  await x('key times', { values: '0;10;100', keyTimes: '0;.8;1', dur: '2s' }, [.8, 1.8]);
  await x('wrong key times', { values: '0;10;100', keyTimes: '0;.8', dur: '2s' }, [.8]);
  await x('splines', { values: '0;100', keyTimes: '0;1', calcMode: 'spline', keySplines: '.5 0 .5 1', dur: '2s' }, [1]);
  await x('discrete', { values: '0;10;100', calcMode: 'discrete', dur: '3s' }, [.5, 1, 2]);
  await x('paced', { values: '0;10;100', calcMode: 'paced', dur: '2s' }, [1]);
  await x('units', { from: '0px', to: '50%', dur: '2s' }, [1]);
  await animate('set', 'set', r, { attributeName: 'x', to: 77, begin: '1s', dur: '1s' }, [.5, 1, 1.5, 2]);
  await animate('set for good', 'set', r, { attributeName: 'x', to: 77, begin: '1s' }, [.5, 1, 50]);
  await animate('fill', 'animate', r, { attributeName: 'fill', from: 'red', to: 'blue', dur: '2s' }, [1], css('fill'));
  await animate('fill between greys', 'animate', r, { attributeName: 'fill', values: '#fff;#000', dur: '2s' }, [.5], css('fill'));
  await animate('opacity', 'animate', r, { attributeName: 'opacity', from: 0, to: 1, dur: '2s' }, [.5], css('opacity'));
  await animate('visibility', 'animate', r, { attributeName: 'visibility', from: 'hidden', to: 'visible', dur: '2s' }, [.5, 1.5], css('visibility'));
  t('fill after', css('fill'));
  await x('repeatDur', { from: 0, to: 100, dur: '1s', repeatDur: '2.5s' }, [.5, 2.4, 2.5]);
  await x('repeat', { from: 0, to: 100, dur: '1s', repeatCount: 'indefinite' }, [.5, 10.25]);
  await x('end', { from: 0, to: 100, dur: '4s', end: '1s', fill: 'freeze' }, [.5, 1, 2]);
  await x('max', { from: 0, to: 100, dur: '4s', max: '1s', fill: 'freeze' }, [.5, 1, 2]);
  await x('begins', { from: 0, to: 100, dur: '2s', begin: '0s;1s' }, [.5, 1.5, 2.5, 3.5]);
  await x('restart never', { from: 0, to: 100, dur: '2s', begin: '0s;1s;5s', restart: 'never' }, [.5, 1.5, 2.5, 5.5]);
  await x('restart when not active', { from: 0, to: 100, dur: '2s', begin: '0s;1s;5s', restart: 'whenNotActive' }, [.5, 1.5, 2.5, 5.5]);
  await x('before the start', { from: 0, to: 100, dur: '2s', begin: '-1s' }, [0, .5, 1]);
  await x('clock values', { from: 0, to: 100, dur: '00:02', begin: '500ms' }, [1.5]);
  await x('no duration', { from: 0, to: 100 }, [1, 3]);
  const transform = (label, of, times = [1]) => animate(label, 'animateTransform', g, { attributeName: 'transform', dur: '2s', ...of }, times, matrix(g));
  await transform('rotate', { type: 'rotate', from: 0, to: 90 });
  await transform('rotate around, added', { type: 'rotate', from: '0 10 10', to: '90 10 10', additive: 'sum' });
  await transform('scale', { type: 'scale', from: 1, to: '2 3' });
  await transform('translate', { type: 'translate', values: '0 0;10 20' });
  await transform('translate by', { type: 'translate', by: '10 20' });
  await transform('skewX', { type: 'skewX', from: 0, to: 90 }, [1]);
  const motion = (label, of, times) => animate(label, 'animateMotion', g, { dur: '2s', ...of }, times, matrix(g));
  await motion('motion', { path: 'M0 0H100V100' }, [.5, 1, 1.5]);
  await motion('motion, turned', { path: 'M0 0H100V100', rotate: 'auto' }, [.5, 1.5]);
  await motion('motion from to', { from: '0,0', to: '100,50' }, [.5]);
  await motion('motion with key points', { path: 'M0 0H100', keyPoints: '0;1;0', keyTimes: '0;.5;1', calcMode: 'linear' }, [.5, 1, 1.5]);
  await motion('motion values', { values: '0 0;10 0;100 0' }, [1]);
  const along = make('animateMotion', g, { dur: '2s' });
  make('mpath', along, { href: '#p' });
  await at(1);
  t('motion along a path', matrix(g));
  along.remove();
  await animate('path data', 'animate', p, { attributeName: 'd', from: 'M0 0L100 0', to: 'M0 0L200 50', dur: '2s' }, [1], () => round(p.getTotalLength()));
  await animate('viewBox', 'animate', svg, { attributeName: 'viewBox', from: '0 0 200 200', to: '0 0 100 100', dur: '2s' }, [1], () => [svg.viewBox.animVal.width, svg.viewBox.baseVal.width, matrix(r)()].join());
  await animate('by href', 'animate', svg, { href: '#c', attributeName: 'r', from: 5, to: 15, dur: '2s' }, [1], () => [c.r.animVal.value, c.r.baseVal.value, c.getBBox().width, c.getAttribute('r')].join());
  const of = (more, on = r) => make('animate', on, { attributeName: 'x', from: 0, to: 100, dur: '1s', fill: 'freeze', ...more });
  const drop = (...all) => { for (const a of all) a.remove(); };
  {
    const a = of({ id: 'first', begin: '1s', fill: 'remove' }), b = of({ attributeName: 'y', begin: 'first.end+0.5s' }), out = [];
    for (const time of [0, 1.5, 2.2, 3]) { await at(time); out.push([X(), round(r.y.animVal.value)].join()); }
    t('one after the other', () => out);
    t('when it began', () => b.getStartTime());
    drop(a, b);
  }
  {
    const a = of({ begin: 'indefinite' });
    await at(0);
    t('indefinite', X);
    t('no start time', () => a.getStartTime());
    a.beginElement();
    t('not yet drawn', X);
    t('start time', () => a.getStartTime());
    await at(.5);
    t('begun', X);
    a.endElement();
    await later(40);
    t('ended', X);
    a.beginElementAt(1);
    await at(2);
    t('begun later', X);
    await at(1.7);
    t('and back', X);
    t('no number for a begin', () => a.beginElementAt('x'));
    t('nothing for a begin', () => a.beginElementAt());
    drop(a);
  }
  {
    const a = of({ begin: 'click' }), b = of({ attributeName: 'y', begin: 'c.click+1s' });
    await at(0);
    r.dispatchEvent(new MouseEvent('click'));
    c.dispatchEvent(new MouseEvent('click'));
    await at(.4);
    t('after a click', X);
    await at(1.4);
    t('after a click elsewhere', () => round(r.y.animVal.value));
    drop(a, b);
  }
  {
    const a = of({ dur: '2s', fill: 'remove' });
    await at(1);
    r.setAttribute('x', 50);
    t('the base', () => [X(), r.x.baseVal.value]);
    a.setAttribute('to', '200');
    await later(50);
    const b = make('animate', r, { attributeName: 'x', by: 10, dur: '2s', additive: 'sum' });
    await at(1);
    t('two of them', X);
    r.setAttribute('x', 10);
    drop(a, b);
  }
  {
    const log = [], a = of({ dur: '.1s', repeatCount: 3, begin: 'indefinite', onbegin: 'window.began = event.type' });
    for (const type of ['beginEvent', 'repeatEvent', 'endEvent']) a.addEventListener(type, e => log.push([type, e.target === a, e.isTrusted, e.bubbles, e.constructor.name].join()));
    a.onend = e => log.push('onend ' + e.type);
    svg.unpauseAnimations();
    t('runs again', () => svg.animationsPaused());
    a.beginElement();
    await later(600);
    t('events', () => log);
    t('onbegin', () => window.began);
    t('at the end', X);
    drop(a);
    await later(40);
    t('without them', X);
  }
  work.innerHTML = '';
}
