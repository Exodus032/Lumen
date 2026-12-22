// Smaller interfaces: constructors, the objects that carry them, errors.
async function run() {
  const cls = o => Object.prototype.toString.call(o);
  const later = (ms = 0) => new Promise(r => setTimeout(r, ms));
  const body = document.body, work = document.getElementById('work');

  // Event interfaces must exist before any such event was seen.
  t('ErrorEvent', () => { const e = new ErrorEvent('error', { message: 'm', lineno: 3 }); return [cls(e), e.message, e.lineno, e.colno, e.error]; });
  t('PopStateEvent', () => { const e = new PopStateEvent('popstate', { state: 1 }); return [cls(e), e.state]; });
  t('HashChangeEvent', () => { const e = new HashChangeEvent('hashchange', { oldURL: 'a' }); return [cls(e), e.oldURL, e.newURL]; });
  t('FocusEvent', () => { const e = new FocusEvent('focus', { relatedTarget: body }); return [cls(e), e.relatedTarget === body, e instanceof UIEvent]; });
  t('InputEvent', () => { const e = new InputEvent('input', { data: 'x', inputType: 'insertText' }); return [cls(e), e.data, e.inputType, e.isComposing]; });
  t('PromiseRejectionEvent', () => { const p = Promise.resolve(); const e = new PromiseRejectionEvent('x', { promise: p, reason: 5 }); return [cls(e), e.promise === p, e.reason]; });
  t('WebGLContextEvent', () => { const e = new WebGLContextEvent('webglcontextlost', { statusMessage: 's' }); return [cls(e), e.statusMessage]; });
  t('TrackEvent', () => { const e = new TrackEvent('addtrack'); return [cls(e), e.track]; });
  t('AnimationPlaybackEvent', () => { const e = new AnimationPlaybackEvent('finish', { currentTime: 5 }); return [cls(e), e.currentTime, e.timelineTime]; });
  t('FontFaceSetLoadEvent', () => { const e = new FontFaceSetLoadEvent('loading'); return [cls(e), e.fontfaces.length]; });
  t('SpeechSynthesisErrorEvent', () => { const u = new SpeechSynthesisUtterance('x'); const e = new SpeechSynthesisErrorEvent('error', { utterance: u, error: 'canceled' }); return [cls(e), e.error, e.charIndex, e.utterance === u, e instanceof SpeechSynthesisEvent]; });
  t('SpeechSynthesisErrorEvent bad', () => new SpeechSynthesisErrorEvent('error', {}));

  // Touch.
  t('Touch', () => { const a = new Touch({ identifier: 1, target: body, clientX: 5.5, pageX: 7, radiusX: 2, force: 0.5 }); return [cls(a), a.identifier, a.target === body, a.clientX, a.clientY, a.pageX, a.screenX, a.radiusX, a.radiusY, a.rotationAngle, a.force]; });
  t('Touch no id', () => new Touch({ target: body }));
  t('Touch no target', () => new Touch({ identifier: 1 }));
  t('Touch bad target', () => new Touch({ identifier: 1, target: {} }));
  t('Touch none', () => new Touch());
  t('TouchEvent', () => {
    const a = new Touch({ identifier: 1, target: body }), b = new Touch({ identifier: 2, target: body });
    const e = new TouchEvent('touchstart', { touches: [a, b], targetTouches: [a], changedTouches: [b], bubbles: true, ctrlKey: true });
    return [cls(e), cls(e.touches), e.touches.length, e.touches[1] === b, e.touches.item(0) === a, e.touches.item(5), e.targetTouches.length, e.changedTouches[0].identifier, e.ctrlKey, e.altKey, e.bubbles, Array.isArray(e.touches), [...e.touches].length];
  });
  t('TouchEvent default', () => { const e = new TouchEvent('x'); return [e.touches.length, e.touches === e.touches, cls(e.changedTouches)]; });
  t('TouchEvent bad', () => new TouchEvent('x', { touches: [{}] }));
  t('TouchEvent bad2', () => new TouchEvent('x', { touches: 5 }));
  t('TouchList ctor', () => new TouchList());
  t('ontouchstart', () => ['ontouchstart' in window, navigator.maxTouchPoints]);

  // Motion and orientation.
  t('DeviceOrientationEvent', () => { const e = new DeviceOrientationEvent('deviceorientation', { alpha: 1, absolute: true }); return [cls(e), e.alpha, e.beta, e.gamma, e.absolute]; });
  t('DeviceMotionEvent', () => { const e = new DeviceMotionEvent('devicemotion', { acceleration: { x: 1 }, interval: 16 }); return [cls(e), cls(e.acceleration), e.acceleration.x, e.acceleration.y, e.accelerationIncludingGravity, e.rotationRate, e.interval]; });
  t('DeviceMotionEvent rate', () => { const e = new DeviceMotionEvent('devicemotion', { rotationRate: { alpha: 2 } }); return [cls(e.rotationRate), e.rotationRate.alpha, e.rotationRate.beta, e.interval]; });

  // Collections and lists.
  work.innerHTML = '<form id="fo"><input name="a"><select id="se" name="b"><option>1<option>2</select></form><p id="tx">some words here</p>';
  const form = document.getElementById('fo'), select = document.getElementById('se');
  t('collections', () => [cls(form.elements), form.elements instanceof HTMLCollection, cls(select.options), select.options instanceof HTMLOptionsCollection, form.elements instanceof HTMLFormControlsCollection, cls(select.selectedOptions), cls(document.all), document.all instanceof HTMLAllCollection]);
  t('collection ctor', () => new HTMLOptionsCollection());
  t('options add', () => { const o = new Option('3'); select.options.add(o); select.options.length = 2; return [select.length, o.parentNode]; });
  t('client rects', () => { const r = document.getElementById('tx').getClientRects(); return [cls(r), r.length, cls(r[0]), r.item(0) === r[0], r.item(9), Array.isArray(r), [...r].length]; });
  t('range rects', () => { const g = document.createRange(); g.selectNodeContents(document.getElementById('tx')); const r = g.getClientRects(); return [cls(r), r.length > 0]; });
  t('DOMRectList ctor', () => new DOMRectList());
  t('FileList', () => { const i = document.createElement('input'); i.type = 'file'; return [cls(i.files), i.files.length, i.files instanceof FileList]; });
  t('ancestorOrigins', () => [cls(location.ancestorOrigins), location.ancestorOrigins.length, location.ancestorOrigins.contains('x'), location.ancestorOrigins.item(0)]);

  // Data transfer items.
  t('DataTransfer', () => {
    const d = new DataTransfer(), it = d.items;
    const a = it.add('hello', 'text/plain'), b = it.add(new File(['x'], 'f.txt', { type: 'text/plain' }));
    return [cls(it), it.length, cls(a), a.kind, a.type, b.kind, b.type, b.getAsFile().name, a.getAsFile(), it[0].kind, d.types.join(), d.files.length, d.getData('text')];
  });
  t('DataTransfer remove', () => { const d = new DataTransfer(); d.items.add('1', 'text/a'); d.items.add('2', 'text/b'); d.items.remove(0); const n = d.items.length; d.items.clear(); return [n, d.items.length, d.types.length]; });
  t('DataTransfer twice', () => { const d = new DataTransfer(); d.items.add('1', 'text/a'); d.items.add('2', 'text/a'); });
  t('DataTransfer add none', () => new DataTransfer().items.add('x'));
  t('DataTransferItem ctor', () => new DataTransferItem());
  const text = await new Promise(r => { const d = new DataTransfer(); d.setData('text/html', '<b>'); d.items[0].getAsString(r); });
  results.push(['getAsString', text]);

  // Aliases.
  t('aliases', () => [WebKitCSSMatrix === DOMMatrix, webkitURL === URL, WebKitMutationObserver === MutationObserver, typeof webkitRequestAnimationFrame, typeof webkitCancelAnimationFrame]);
  t('TextTrack', () => { const v = document.createElement('video'), k = v.addTextTrack('captions', 'l', 'en'); k.addCue(new VTTCue(0, 1, 'x')); return [cls(k), cls(v.textTracks), cls(k.cues), cls(k.cues[0]), k.cues[0] instanceof TextTrackCue, k.cues[0].text]; });
  t('performance', () => [cls(performance.timing), cls(performance.eventCounts), performance.eventCounts.get('click'), cls(performance.getEntriesByType('navigation')[0]), performance.eventCounts.has('nope')]);
  t('crypto', () => [cls(crypto.subtle), crypto.subtle instanceof SubtleCrypto, typeof CryptoKey]);

  // Quota errors.
  t('QuotaExceededError', () => { const e = new QuotaExceededError('m', { quota: 5, requested: 9 }); return [cls(e), e.name, e.message, e.code, e.quota, e.requested, e instanceof DOMException]; });
  t('QuotaExceededError none', () => { const e = new QuotaExceededError(); return [e.name, e.message, e.quota, e.requested]; });
  t('QuotaExceededError bad', () => new QuotaExceededError('m', { quota: -1 }));
  t('quota storage', () => { try { localStorage.setItem('k', 'x'.repeat(6e6)); return 'stored'; } catch (e) { return [e.name, e.code, e.constructor.name, e instanceof DOMException]; } finally { localStorage.clear(); } });
  t('quota random', () => { try { crypto.getRandomValues(new Uint8Array(70000)); return 'filled'; } catch (e) { return [e.name, e.constructor.name]; } });

  // Idle callbacks.
  const idle = await new Promise(r => requestIdleCallback(d => r([cls(d), typeof d.didTimeout, d.timeRemaining() <= 50, d instanceof IdleDeadline])));
  results.push(['IdleDeadline', show(idle)]);

  // Resize observer sizes.
  const size = await new Promise(r => new ResizeObserver((e, o) => { o.disconnect(); r([cls(e[0].contentBoxSize[0]), e[0].borderBoxSize[0] instanceof ResizeObserverSize, cls(e[0])]); }).observe(work));
  results.push(['ResizeObserverSize', show(size)]);

  // CSS rules.
  const sheet = new CSSStyleSheet();
  const rule = (text, f) => t(`rule ${text}`, () => { sheet.replaceSync(text); const r = sheet.cssRules[0]; return r ? [cls(r), r.type, r.cssText, ...(f ? f(r) : [])] : 'none'; });
  rule('@property --a{syntax:"<length>";inherits:false;initial-value:1px}', r => [r.name, r.syntax, r.inherits, r.initialValue]);
  rule('@scope (.a) to (.b){p{color:red}}', r => [r.start, r.end, r.cssRules.length, r instanceof CSSGroupingRule]);
  rule('@layer a, b;', r => [r.nameList.join()]);
  rule('@media print{p{color:red}}', r => [r instanceof CSSConditionRule, r.conditionText]);
  rule('@supports (color:red){p{color:red}}', r => [r instanceof CSSConditionRule, r.conditionText]);
  t('CSSPropertyRule ctor', () => new CSSPropertyRule());

  // Caret position.
  t('caretPositionFromPoint', () => { const p = document.getElementById('tx'); p.scrollIntoView(); const r = p.getBoundingClientRect(); const c = document.caretPositionFromPoint(r.left + 1, r.top + r.height / 2); return [cls(c), c.offsetNode === p.firstChild, c.offset]; });
  t('caretPositionFromPoint outside', () => document.caretPositionFromPoint(-5, -5));

  // Invoker commands.
  work.innerHTML = '<button id="b1" commandfor="pop" command="toggle-popover">x</button><button id="b2" commandfor="dlg" command="show-modal">y</button><button id="b3" commandfor="dlg" command="close" value="v">z</button><button id="b4" commandfor="pop" command="--mine">c</button><button id="b5" commandfor="pop" command="bogus">c</button><div id="pop" popover>p</div><dialog id="dlg">d</dialog>';
  const by = id => document.getElementById(id), seen = [];
  for (const id of ['pop', 'dlg']) by(id).addEventListener('command', e => seen.push([id, e.command, e.source.id, cls(e), e.cancelable, e.bubbles].join()));
  t('command props', () => [by('b1').command, by('b1').commandForElement === by('pop'), by('b4').command, by('b5').command]);
  t('toggle-popover', () => { by('b1').click(); const a = by('pop').matches(':popover-open'); by('b1').click(); return [a, by('pop').matches(':popover-open')]; });
  t('show-modal', () => { by('b2').click(); const a = by('dlg').open; by('b3').click(); return [a, by('dlg').open, by('dlg').returnValue]; });
  t('custom command', () => { by('b4').click(); by('b5').click(); return seen; });
  t('prevented command', () => { by('pop').addEventListener('command', e => e.preventDefault(), { once: true }); by('b1').click(); return by('pop').matches(':popover-open'); });
  t('commandForElement set', () => { const b = document.createElement('button'); b.commandForElement = by('pop'); b.command = 'show-popover'; return [b.getAttribute('commandfor'), b.commandForElement === by('pop'), b.getAttribute('command')]; });
  t('CommandEvent', () => { const e = new CommandEvent('command', { command: 'x', source: body }); return [e.command, e.source === body, new CommandEvent('c').command, new CommandEvent('c').source]; });

  // View transitions.
  const steps = [];
  const v = document.startViewTransition(() => { steps.push('update'); });
  results.push(['ViewTransition', show([cls(v), v instanceof ViewTransition, ['ready', 'finished', 'updateCallbackDone'].map(k => cls(v[k])), typeof v.skipTransition, steps.length])]);
  await v.updateCallbackDone;
  steps.push('done');
  v.skipTransition();
  await v.ready.catch(e => steps.push(e.name));
  await v.finished;
  results.push(['ViewTransition steps', show(steps)]);
  const failed = document.startViewTransition(() => { throw new RangeError('no'); });
  failed.ready.catch(() => {});
  results.push(['ViewTransition failure', await failed.updateCallbackDone.then(() => 'ok', e => e.name), await failed.finished.then(() => 'ok', e => e.name)].slice(0, 2));
  t('ViewTransition types', () => { const x = document.startViewTransition({ update() {}, types: ['a', 'b'] }); x.ready.catch(() => {}); x.skipTransition(); return [cls(x.types), x.types.size, x.types.has('a'), [...x.types]]; });

  // Close watchers.
  await later();
  t('CloseWatcher', () => {
    const w = new CloseWatcher(), log = [];
    w.onclose = () => log.push('close');
    w.addEventListener('cancel', () => log.push('cancel'));
    w.requestClose();
    w.close();
    return [cls(w), log];
  });
  t('CloseWatcher prevent', () => { const w = new CloseWatcher(), log = []; w.oncancel = e => { log.push(e.cancelable); e.preventDefault(); }; w.onclose = () => log.push('close'); w.requestClose(); return log; });
  t('CloseWatcher destroy', () => { const w = new CloseWatcher(), log = []; w.onclose = () => log.push('close'); w.destroy(); w.requestClose(); w.close(); return log; });
  t('CloseWatcher aborted', () => { const w = new CloseWatcher({ signal: AbortSignal.abort() }), log = []; w.onclose = () => log.push('close'); w.close(); return log; });

  // Task priorities.
  t('TaskController', () => { const c = new TaskController({ priority: 'background' }), log = []; c.signal.onprioritychange = e => log.push(cls(e), e.previousPriority, c.signal.priority); c.setPriority('user-blocking'); return log; });
  t('TaskPriorityChangeEvent', () => new TaskPriorityChangeEvent('prioritychange', { previousPriority: 'background' }).previousPriority);

  // SVG lists and animated values.
  work.innerHTML = '<svg><polygon id="pg" points="0,0 10,0 5,8"/><linearGradient id="lg" x1="1" gradientUnits="userSpaceOnUse" spreadMethod="reflect"/><filter id="fi"><feGaussianBlur id="gb" stdDeviation="2 3"/><feOffset id="of" dx="4"/><feBlend id="bl" mode="multiply" in="SourceGraphic"/></filter></svg>';
  t('points', () => { const l = by('pg').points; const n = [cls(l), l.numberOfItems, l.length, l[1].x, l.getItem(2).y]; l[0].x = 3; l.appendItem(by('pg').ownerSVGElement.createSVGPoint()); return [...n, by('pg').getAttribute('points')]; });
  t('points range', () => by('pg').points.getItem(9));
  t('gradient', () => [cls(by('lg').gradientUnits), by('lg').gradientUnits.baseVal, by('lg').spreadMethod.baseVal, SVGUnitTypes.SVG_UNIT_TYPE_OBJECTBOUNDINGBOX, SVGGradientElement.SVG_SPREADMETHOD_REPEAT]);
  t('gradient set', () => { by('lg').gradientUnits.baseVal = 2; return by('lg').getAttribute('gradientUnits'); });
  t('filter primitives', () => [cls(by('gb')), by('gb').stdDeviationX.baseVal, by('gb').stdDeviationY.baseVal, by('of').dx.baseVal, by('of').dy.baseVal, by('bl').mode.baseVal, by('bl').in1.baseVal, SVGFEBlendElement.SVG_FEBLEND_MODE_MULTIPLY]);
  t('filter set', () => { by('of').dy.baseVal = 7; by('bl').mode.baseVal = 3; by('gb').setStdDeviation(5, 6); return [by('of').getAttribute('dy'), by('bl').getAttribute('mode'), by('gb').stdDeviationX.baseVal, by('gb').stdDeviationY.baseVal]; });
  t('svg number', () => { const s = by('pg').ownerSVGElement, n = s.createSVGNumber(), a = s.createSVGAngle(); n.value = 4; a.valueAsString = '90deg'; return [cls(n), n.value, cls(a), a.value, a.unitType, a.valueInSpecifiedUnits]; });
  t('svg ctor', () => new SVGFEBlendElement());
  work.textContent = '';
}
