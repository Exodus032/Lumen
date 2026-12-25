//# chunk marquee
'use strict';
{
const { I, N } = this;
I.loadChunk('extra');
I.loadChunk('wc');
const { wrap, ID } = I, document = I.document;
// `<marquee>`: a box in a shadow tree of its own holds the content and moves
// across the element, as in Blink. Out of sight it rests.
const marquees = new Map(); // node id → { ref, box, key, run, from, seen, stopped }
const attr = (id, name) => (N.getAttr(id, name) ?? '').trim().toLowerCase();
const count = (id, name, initial) => { const v = /^[ \t\n\f\r]*\+?(\d+)/.exec(N.getAttr(id, name) ?? ''); return v && +v[1] <= 0x7fffffff ? +v[1] : initial; };
const watcher = new I.IntersectionObserver(entries => {
  for (const e of entries) { const m = marquees.get(e.target[ID]); if (m) { m.seen = e.isIntersecting; steer(m); } }
});
// Runs or rests; it is where it would be if it had never rested out of sight.
function steer(m) {
  const { run } = m;
  if (!run) return;
  if (m.seen && !m.stopped) {
    if (run.playState === 'running' || run.playState === 'finished') return;
    if (m.from !== null) run.currentTime = Math.min(N.now() - m.from, run.effect.getComputedTiming().endTime);
    run.play();
  } else if (run.playState === 'running') {
    m.from = m.stopped ? null : N.now() - run.currentTime;
    run.pause();
  }
}
function start(m, el) {
  const id = el[ID], box = m.box, vertical = /^(up|down)$/.test(attr(id, 'direction')), forth = /^(right|down)$/.test(attr(id, 'direction'));
  const outer = N.offsets(id), style = p => parseFloat(N.cs(id, null, p)) || 0;
  if (!outer.length) return;
  box.style.width = vertical ? '' : 'max-content';
  const inner = N.offsets(box[ID]);
  const room = vertical ? outer[4] - style('border-top-width') - style('border-bottom-width') - style('padding-top') - style('padding-bottom') : outer[3] - style('border-left-width') - style('border-right-width') - style('padding-left') - style('padding-right');
  const size = inner[vertical ? 4 : 3], kind = attr(id, 'behavior');
  const amount = count(id, 'scrollamount', 6);
  let delay = count(id, 'scrolldelay', 85);
  if (delay < 60 && N.getAttr(id, 'truespeed') === null) delay = 85;
  let loop = count(id, 'loop', 0);
  if (kind === 'slide' && !loop) loop = 1;
  const key = [vertical, forth, room, size, kind, amount, delay, loop].join();
  if (key === m.key) return;
  m.key = key;
  if (m.run) m.run.cancel();
  m.run = null;
  // From where to where, in px.
  let from, to;
  if (kind === 'alternate') { const rest = room - size; [from, to] = rest > 0 ? [rest, 0] : [0, rest]; if (forth) [from, to] = rest > 0 ? [0, rest] : [rest, 0]; }
  else { [from, to] = forth ? [-size, room] : [room, -size]; if (kind === 'slide') to = forth ? room - size : 0; }
  const way = Math.abs(to - from), at = v => ({ transform: vertical ? `translateY(${v}px)` : `translateX(${v}px)` });
  if (!amount || !way) { box.style.transform = at(from).transform; return; }
  m.run = I.WC.animate(box, [at(from), at(to)], { duration: way * delay / amount, iterations: loop || Infinity, direction: kind === 'alternate' ? 'alternate' : 'normal', fill: 'forwards' });
  m.from = N.now();
  if (m.stopped || !m.seen) { m.run.pause(); if (m.stopped) m.from = null; }
}
function recordOf(el) {
  let m = marquees.get(el[ID]);
  if (m && m.ref.deref() === el) return m;
  const root = wrap(I.WC.W.attach(el[ID], true, 16)), box = document.createElement('div');
  box.style.willChange = 'transform';
  box.append(document.createElement('slot'));
  root.append(box);
  m = { ref: new WeakRef(el), root, box, key: '', run: null, from: null, seen: true, stopped: false };
  marquees.set(el[ID], m);
  watcher.observe(el);
  return m;
}
// After a layout: new ones and those whose sizes or attributes are others.
I.moveMarquees = () => {
  for (const [id, m] of marquees) if (!m.ref.deref()?.isConnected) { marquees.delete(id); if (m.run) m.run.cancel(); }
  for (const id of N.byTag(0, 'marquee')) { const el = wrap(id), m = recordOf(el); start(m, el); }
};
I.marquee = (el, run) => {
  if (!el.isConnected) return;
  const m = recordOf(el);
  m.stopped = !run;
  steer(m);
};
({});
}
//# chunk smil
'use strict';
{
const { I, N } = this;
const G = globalThis;
I.loadChunk('extra');
I.loadChunk('svg');
const { wrap, ID, EV, dispatch, Event, domErr, getHandler, addTimer, clearTimer } = I;
const { flatten, pointAlong, outlineOf, lengthOf } = I.svgKit;
// The animation elements of SVG (SMIL). Each outermost `<svg>` has a clock;
// an element's times give intervals, its values what it adds to an attribute.
// What comes out goes to the style engine (properties) or to the document's
// table of animated attributes (`N.setAnimated`), which only drawing and
// `animVal` see. Out of sight only the times go on.
const clocks = new Map(); // outermost svg → clock
const effects = new Map(); // id of an animation element → its state
const applied = new Map(); // `id attribute` → { id, name, text, seq }
const attr = (id, name) => N.getAttr(id, name);
const TIMES = ['begin', 'end', 'dur', 'repeatCount', 'repeatDur', 'min', 'max', 'restart', 'id'];
const VALUES = ['attributeName', 'from', 'to', 'by', 'values', 'keyTimes', 'keySplines', 'keyPoints', 'calcMode', 'additive', 'accumulate', 'fill', 'type', 'path', 'rotate', 'href', 'xlink:href'];
const NOTHING = -Infinity;
const byTime = (a, b) => a.t - b.t;

// --- reading ----------------------------------------------------------------
// A clock value in seconds; NaN when it is none.
function clockOf(text) {
  const s = text.trim();
  if (s === 'indefinite') return Infinity;
  let m = /^(?:(\d+):)?([0-5]\d):([0-5]\d(?:\.\d+)?)$/.exec(s);
  if (m) return (+(m[1] || 0) * 60 + +m[2]) * 60 + +m[3];
  m = /^(\d+(?:\.\d*)?|\.\d+)(h|min|s|ms)?$/.exec(s);
  return m ? m[1] * ({ h: 3600, min: 60, ms: 0.001 }[m[2]] || 1) : NaN;
}
function offsetOf(text) {
  const m = /^([-+]?)\s*(.+)$/.exec(text.trim());
  return m ? (m[1] === '-' ? -1 : 1) * clockOf(m[2]) : NaN;
}
// `begin` or `end`: times, and conditions on other animations and events.
function readTimes(text) {
  const out = [];
  for (const part of text.split(';')) {
    const s = part.trim(), t = offsetOf(s);
    if (!s || t === Infinity || t === -Infinity) continue;
    if (!isNaN(t)) { out.push({ t }); continue; }
    const m = /^(?:((?:[^.\\]|\\.)+)\.)?([A-Za-z]\w*)\s*(?:\(\s*(\d+)\s*\))?\s*([-+].*)?$/.exec(s);
    const by = m && m[4] ? offsetOf(m[4]) : 0;
    if (!m || !Number.isFinite(by)) continue;
    const of = m[1] === undefined ? null : m[1].replace(/\\(.)/g, '$1');
    out.push({ of, on: m[2], count: m[3] === undefined ? null : +m[3], by, sync: of !== null && (m[2] === 'begin' || m[2] === 'end') });
  }
  return out;
}
const read = (id, name) => { const v = attr(id, name); return v === null ? undefined : clockOf(v); };
function readEffect(a) {
  const { id } = a;
  const list = v => v.split(';').map(s => s.trim()).filter((s, i, all) => s || i < all.length - 1);
  const tag = N.name(id), kind = tag === 'animateTransform' ? 'transform' : tag === 'animateMotion' ? 'motion' : 'plain';
  const name = kind === 'motion' ? 'motion' : (attr(id, 'attributeName') || '').trim();
  const mode = tag === 'set' ? 'discrete' : attr(id, 'calcMode') || (kind === 'motion' ? 'paced' : 'linear');
  const e = { kind, name, mode, type: attr(id, 'type') || 'translate', sum: attr(id, 'additive') === 'sum', grows: attr(id, 'accumulate') === 'sum', holds: attr(id, 'fill') === 'freeze', spin: attr(id, 'rotate') || '0', values: null, path: null, to: false };
  const [from, to, by, values, path] = ['from', 'to', 'by', 'values', 'path'].map(k => attr(id, k));
  if (tag === 'set') e.values = to === null ? null : [to.trim()];
  else if (values !== null) e.values = list(values);
  else if (to !== null) { e.values = [from === null ? null : from.trim(), to.trim()]; e.to = from === null; }
  else if (by !== null) { e.values = [from === null ? null : from.trim(), { by: by.trim() }]; e.sum = e.sum || from === null; }
  if (e.to) e.sum = e.grows = false;
  if (kind === 'motion') {
    const link = N.childIds(id).find(n => N.kind(n) === 1 && N.name(n) === 'mpath');
    if (link !== undefined) e.mpath = (attr(link, 'href') ?? attr(link, 'xlink:href') ?? '').trim();
    else if (path !== null) e.path = path;
    if (e.path !== null || e.mpath) e.values = ['0', '1'];
  }
  const numbers = v => v === null ? null : list(v).map(Number);
  e.times = numbers(attr(id, 'keyTimes'));
  e.points = kind === 'motion' && (e.path !== null || e.mpath) ? numbers(attr(id, 'keyPoints')) : null;
  if (e.points) e.values = e.points.map(String);
  else if (kind === 'motion' && (e.path !== null || e.mpath) && mode === 'linear') e.times = null;
  const n = e.values ? e.values.length : 0;
  if (e.times && mode !== 'paced' && (e.times.length !== n || e.times[0] !== 0 || (mode !== 'discrete' && e.times[n - 1] !== 1) || e.times.some((t, i) => !(t >= 0 && t <= 1) || t < e.times[i - 1]))) e.values = null;
  if (mode === 'spline') {
    const curves = list(attr(id, 'keySplines') ?? '').map(s => s.split(/[\s,]+/).filter(Boolean));
    if (curves.length !== n - 1 || curves.some(c => c.length !== 4 || c.some(v => !(v >= 0 && v <= 1)))) e.values = null;
    e.curves = curves.map(c => `cubic-bezier(${c.join()})`);
  }
  // (An attribute that is a CSS property, and not one of geometry, animates
  // as that.)
  e.css = kind === 'plain' && !/^(?:[cr]?[xyr]|width|height|d|transform|class|style|href|.*:.*)$/.test(name) && /^[a-z-]+$/.test(name) && N.cssSupports(`(${name}: inherit)`);
  a.effect = e.values && name ? e : null;
}
function readTiming(a) {
  const { id } = a, begin = attr(id, 'begin');
  a.begin = begin === null ? [{ t: 0 }] : readTimes(begin);
  a.end = attr(id, 'end') === null ? [] : readTimes(attr(id, 'end'));
  const dur = read(id, 'dur'), count = attr(id, 'repeatCount'), whole = read(id, 'repeatDur'), min = read(id, 'min'), max = read(id, 'max');
  a.dur = dur > 0 ? dur : Infinity;
  a.count = count === null ? undefined : count.trim() === 'indefinite' ? Infinity : +count > 0 ? +count : undefined;
  a.whole = whole > 0 ? whole : undefined;
  a.min = min > 0 && min < Infinity ? min : 0;
  a.max = max > 0 ? max : Infinity;
  a.restart = attr(id, 'restart') || 'always';
  a.name = attr(id, 'id');
  const times = (list, old) => [...list.filter(c => c.t !== undefined).map(c => ({ t: c.t })), ...(old || []).filter(x => x.asked)].sort(byTime);
  a.begins = times(a.begin, a.begins);
  a.ends = times(a.end, a.ends);
  hear(a);
}
// Events that begin or end it.
function hear(a) {
  for (const [el, type, f] of a.heard) I.unlisten.call(el, type, f);
  a.heard = [];
  for (const [conditions, times] of [[a.begin, 'begins'], [a.end, 'ends']]) for (const c of conditions) {
    if (c.t !== undefined || c.sync || c.on === 'repeat' || c.on === 'accessKey') continue;
    const from = c.of === null ? targetOf(a.id) : N.byIdIn(0, c.of), el = from != null && wrap(from);
    if (!el) continue;
    const f = () => { ask(a, times, now(a.clock) + c.by); };
    I.listen.call(el, c.on, f);
    a.heard.push([el, c.on, f]);
  }
}
function targetOf(id) {
  const link = attr(id, 'href') ?? attr(id, 'xlink:href');
  if (link === null) { const p = N.parent(id); return p != null && N.kind(p) === 1 && N.ns(p) === 1 ? p : null; }
  return link.trim().startsWith('#') ? N.byIdIn(0, link.trim().slice(1)) : null;
}

// --- times ------------------------------------------------------------------
const now = c => (c.held !== null ? c.held : c.from === null ? 0 : (N.now() - c.from) / 1000);
function endFrom(a, begin, end) {
  let long = a.count === undefined && a.whole === undefined ? a.dur : Math.min(a.count === undefined ? Infinity : a.dur * a.count, a.whole ?? Infinity);
  long = Math.min(long, end - begin);
  if (a.min <= a.max) long = Math.min(a.max, Math.max(a.min, long));
  return begin + long;
}
const endAfter = (a, begin) => { const e = a.ends.find(x => x.t > begin || (x.t === begin && !(a.span && a.span.begin === begin))); return e ? e.t : a.end.length && !a.end.some(c => c.t === undefined) ? null : Infinity; };
// The next interval, from `a.after` on.
function nextSpan(a) {
  if (a.never) return null;
  for (const { t } of a.begins) {
    if (t < a.after || t <= a.last) continue;
    const e = endAfter(a, t);
    if (e === null) return null;
    const end = endFrom(a, t, e);
    if (a.after === NOTHING && !(end > 0)) continue;
    return { begin: t, end, on: false };
  }
  return null;
}
// Tell those that begin or end with `a`.
function announce(a, span) {
  if (a.name === null) return;
  for (const b of effects.values()) {
    if (b.clock !== a.clock) continue;
    let news = false;
    for (const [conditions, times] of [[b.begin, b.begins], [b.end, b.ends]]) for (const c of conditions) {
      if (!c.sync || c.of !== a.name) continue;
      const t = (c.on === 'begin' ? span.begin : span.end) + c.by, known = times.find(x => x.span === span && x.c === c);
      if (known ? known.t === t : t === Infinity) continue;
      if (known) known.t = t; else times.push({ t, span, c });
      times.sort(byTime);
      news = true;
    }
    if (news) revise(b);
  }
}
// The times of `a` changed: a coming interval is found anew, a running one
// may end earlier.
function revise(a) {
  a.clock.stale = true;
  if (a.span && !a.span.on) a.span = null;
  if (a.span) {
    const e = endAfter(a, a.span.begin), end = endFrom(a, a.span.begin, e === null ? Infinity : e);
    if (end !== a.span.end) { a.span.end = end; announce(a, a.span); }
    return;
  }
  find(a);
}
function find(a) { a.span = nextSpan(a); if (a.span) announce(a, a.span); return !!a.span; }
function tell(a, type) {
  if (a.clock.seeking && type === 'repeat') return;
  addTimer(() => {
    const el = wrap(a.id), ev = new Event(type + 'Event');
    if (!el) return;
    ev[EV].trusted = true;
    dispatch(el, ev);
    const f = getHandler(el, type);
    if (typeof f === 'function') try { f.call(el, ev); } catch (e) { I.report(e); }
  }, 0, [], false);
}
function repeated(a, n) {
  if (a.name !== null) for (const b of effects.values()) for (const [conditions, times] of [[b.begin, 'begins'], [b.end, 'ends']]) for (const c of conditions) {
    if (c.of === a.name && c.on === 'repeat' && c.count === n) ask(b, times, a.span.begin + n * a.dur + c.by);
  }
}
function ask(a, times, t) {
  a[times].push({ t, asked: true });
  a[times].sort(byTime);
  revise(a);
  wake(a.clock);
}
function advance(a, t) {
  for (let n = 0; n < 1000; n++) {
    if (!a.span && !find(a)) return;
    const s = a.span;
    if (t < s.begin) return;
    if (!s.on) { s.on = true; s.round = 0; a.frozen = null; a.never = a.restart === 'never'; tell(a, 'begin'); }
    if (a.restart === 'always') {
      const again = a.begins.find(x => x.t > s.begin && x.t < s.end && x.t <= t);
      if (again) { s.end = again.t; announce(a, s); }
    }
    if (t < s.end) {
      const round = Math.floor((t - s.begin) / a.dur);
      while (s.round < round) { s.round = a.clock.seeking ? round : s.round + 1; tell(a, 'repeat'); repeated(a, s.round); }
      return;
    }
    a.after = s.end;
    a.last = s.begin;
    a.frozen = s;
    a.span = null;
    tell(a, 'end');
  }
}
function restart(a) {
  a.span = a.frozen = null;
  a.after = a.last = NOTHING;
  a.never = false;
  for (const k of ['begins', 'ends']) a[k] = a[k].filter(x => !x.span);
}

// --- values -----------------------------------------------------------------
const NUMBER = /[-+]?(?:\d+\.?\d*|\.\d+)(?:e[-+]?\d+)?/gi;
const COLORS = /^(?:fill|stroke|color|stop-color|flood-color|lighting-color)$/;
// Numbers and what is between them.
function partsOf(text) {
  const numbers = (text.match(NUMBER) || []).map(Number);
  return { numbers, rest: text.split(NUMBER).map(s => s.replace(/[\s,]+/g, ' ').trim()) };
}
const join = ({ numbers, rest }) => rest.map((s, i) => s + (i < numbers.length ? (i ? ' ' : '') + numbers[i] : '')).join('').trim();
const unitOf = p => (p.numbers.length === 1 && !p.rest[0] && /^(?:[a-z]+|%)?$/i.test(p.rest[1]) ? p.rest[1] : null);
// `[a, b]` with the same structure, or null: they do not go together.
function matched(a, b, target, name) {
  a = partsOf(a);
  b = partsOf(b);
  if (!a.numbers.length || a.numbers.length !== b.numbers.length) return null;
  const u = unitOf(a), v = unitOf(b);
  if (u !== null && v !== null && u !== v) {
    if (!a.numbers[0]) a.rest = b.rest;
    else if (!b.numbers[0]) b.rest = a.rest;
    else { const el = wrap(target); return [a, b].map(p => ({ numbers: [lengthOf(el, name, '0', join(p))], rest: ['', ''] })); }
  }
  return a.rest.every((s, i) => s === b.rest[i]) ? [a, b] : null;
}
const mix = (a, b, f) => ({ numbers: a.numbers.map((x, i) => x + (b.numbers[i] - x) * f), rest: b.rest });
const plus = (a, b, times = 1) => ({ numbers: a.numbers.map((x, i) => x + b.numbers[i] * times), rest: b.rest });
// The numbers of a transform; a missing one is what it is for `type`.
function transformParts(type, text) {
  const n = partsOf(text).numbers;
  const full = type === 'scale' ? [n[0] ?? 1, n[1] ?? n[0] ?? 1] : type === 'rotate' ? [n[0] ?? 0, n[1] ?? 0, n[2] ?? 0] : type === 'translate' ? [n[0] ?? 0, n[1] ?? 0] : [n[0] ?? 0];
  return { numbers: full, rest: full.map(() => '').concat('') };
}
// Where `f` of the simple duration is: value `i` and how far to the next.
function place(e, f, n, distance) {
  if (n < 2) return [0, 0];
  if (e.mode === 'discrete') {
    if (!e.times) return [Math.min(Math.floor(f * n), n - 1), 0];
    let i = 0;
    while (i + 1 < n && e.times[i + 1] <= f) i++;
    return [i, 0];
  }
  if (e.mode === 'paced') {
    const long = [];
    for (let i = 0; i + 1 < n; i++) long.push(distance(i));
    let left = long.reduce((x, y) => x + y, 0) * f;
    if (left > 0) for (let i = 0; i < n - 1; i++) { if (left <= long[i]) return [i, long[i] ? left / long[i] : 0]; left -= long[i]; }
    return f < 1 && !long.some(Boolean) ? [Math.min(Math.floor(f * (n - 1)), n - 2), 0] : f > 0 ? [n - 2, 1] : [0, 0];
  }
  let i = 0;
  const at = k => (e.times ? e.times[k] : k / (n - 1));
  while (i + 2 < n && at(i + 1) <= f) i++;
  const part = at(i + 1) > at(i) ? Math.min(1, (f - at(i)) / (at(i + 1) - at(i))) : 1;
  return [i, e.mode === 'spline' ? N.easing(e.curves[i], part) ?? part : part];
}
const far = (a, b) => Math.hypot(...a.numbers.map((x, i) => b.numbers[i] - x));
// What `a` makes of the value `base` at `f` in round `round`: a text, or two
// colours and how far one is to the other.
function valueOf(a, target, base, f, round) {
  const e = a.effect, { kind, name } = e;
  if (kind === 'motion') return moved(a, e, base, f, round);
  if (kind === 'transform') {
    const zero = e.type === 'scale' && !e.sum ? '1' : '0';
    const list = e.values.map(v => transformParts(e.type, v === null ? zero : typeof v === 'object' ? v.by : v));
    if (typeof e.values[1] === 'object' && e.values[0] !== null) list[1] = plus(list[0], list[1]);
    const [i, part] = place(e, f, list.length, k => far(list[k], list[k + 1]));
    let v = list.length > 1 && part ? mix(list[i], list[i + 1], part) : list[i];
    if (e.grows && round) v = plus(v, list[list.length - 1], round);
    const text = `${e.type}(${v.numbers.join(' ')})`;
    return e.sum && base ? `${base} ${text}` : text;
  }
  const values = e.values.map((v, i) => (v !== null ? v : e.to ? base : null));
  if (typeof values[1] === 'object') {
    const { by } = values[1];
    if (values[0] === null) { const p = partsOf(by); values[0] = join({ numbers: p.numbers.map(() => 0), rest: p.rest }); values[1] = by; }
    else { const m = matched(values[0], by, target, name); if (!m) return base; values[1] = join(plus(m[0], m[1])); }
  }
  const color = COLORS.test(name);
  const pairs = i => (color ? null : matched(values[i], values[i + 1], target, name));
  const [i, part] = place(e, f, values.length, k => { const m = pairs(k); return m ? far(...m) : 1; });
  if (color) return part && i + 1 < values.length ? { from: values[i], to: values[i + 1], part } : values[i];
  const m = part && i + 1 < values.length ? pairs(i) : null;
  if (part && i + 1 < values.length && !m) return values[part < 0.5 ? i : i + 1];
  let v = m ? mix(m[0], m[1], part) : null;
  const add = (more, times) => { const pair = matched(v ? join(v) : values[i], more, target, name); if (pair) v = plus(pair[0], pair[1], times); };
  if (e.grows && round) add(values[values.length - 1], round);
  if (e.sum && base) add(base, 1);
  return v ? join(v) : values[i];
}
// `translate() rotate()` of an `<animateMotion>`.
function moved(a, e, base, f, round) {
  let d = e.path, x, y, ahead = null;
  if (e.mpath !== undefined) { const t = e.mpath.startsWith('#') ? N.byIdIn(0, e.mpath.slice(1)) : null, el = t == null ? null : wrap(t); d = el && N.name(t) === 'path' ? outlineOf(el) : null; }
  const whole = d == null ? null : flatten(d).length;
  if (e.path !== null || e.mpath !== undefined) {
    if (whole === null) return base;
    const values = e.values.map(Number), [i, part] = place(e, f, values.length, k => Math.abs(values[k + 1] - values[k]));
    const at = (values[i] + (part ? (values[i + 1] - values[i]) * part : 0)) * whole;
    [x, y] = pointAlong(d, at);
    if (/^auto/.test(e.spin)) { const step = Math.min(whole / 100, 0.01), p = pointAlong(d, Math.max(0, at - step)), q = at > step ? [x, y] : pointAlong(d, at + step); ahead = [q[0] - p[0], q[1] - p[1]]; }
    if (e.grows && round) { const [ex, ey] = pointAlong(d, whole); x += ex * round; y += ey * round; }
  } else {
    const point = v => { const n = v === null ? [] : partsOf(typeof v === 'object' ? v.by : v).numbers; return { numbers: [n[0] ?? 0, n[1] ?? 0], rest: ['', '', ''] }; };
    const list = e.values.map(point);
    if (typeof e.values[1] === 'object') list[1] = plus(list[0], list[1]);
    const [i, part] = place(e, f, list.length, k => far(list[k], list[k + 1]));
    [x, y] = (part ? mix(list[i], list[i + 1], part) : list[i]).numbers;
    const j = Math.min(i, list.length - 2);
    if (j >= 0) ahead = [0, 1].map(k => list[j + 1].numbers[k] - list[j].numbers[k]);
    if (e.grows && round) { x += list[list.length - 1].numbers[0] * round; y += list[list.length - 1].numbers[1] * round; }
  }
  const turn = /^auto/.test(e.spin) ? (ahead ? Math.atan2(ahead[1], ahead[0]) * 180 / Math.PI : 0) + (e.spin === 'auto-reverse' ? 180 : 0) : parseFloat(e.spin) || 0;
  const text = `translate(${x} ${y})` + (turn ? ` rotate(${turn})` : '');
  return e.sum && base ? `${base} ${text}` : text;
}
let seq = 0x40000000;
function show(key, id, name, value, css) {
  const old = applied.get(key), text = typeof value === 'object' ? `${value.from} ${value.to} ${value.part}` : value;
  if (old && old.text === text) return;
  const entry = old || { id, name, css, text, seq: css ? seq++ : 0 };
  entry.text = text;
  applied.set(key, entry);
  if (!css) { N.setAnimated(id, name, text); return; }
  // (A number is a length in user units.)
  const rule = v => `${name}:${/^(?:font-size|letter-spacing|word-spacing|baseline-shift)$/.test(name) && /^[-+.\de]+$/i.test(v) ? v + 'px' : v}`;
  const [from, to, part] = typeof value === 'object' ? [value.from, value.to, value.part] : [value, value, 0];
  N.animate(id, entry.seq, [[0, rule(from), 'linear', false], [1, rule(to), 'linear', false]], [1, 0, 1, 0, part, 0], ['normal', 'both', 'linear', 'paused']);
}
function hide(key) {
  const { id, name, css, seq: n } = applied.get(key);
  applied.delete(key);
  if (css) N.animateStop(id, n); else N.setAnimated(id, name, null);
}
// Show the values at `t`; whether they go on changing.
function sample(clock, t) {
  const by = new Map();
  let going = false;
  for (const a of clock.effects) {
    const e = a.effect, s = a.span && a.span.on ? a.span : e && e.holds ? a.frozen : null, target = s && e ? targetOf(a.id) : null;
    if (target == null) continue;
    const key = `${target} ${e.name}`;
    if (!by.has(key)) by.set(key, []);
    by.get(key).push({ a, s, target });
  }
  for (const [key, list] of by) {
    const { target, a: { effect: { name, css, kind } } } = list[0];
    list.sort((x, y) => x.s.begin - y.s.begin);
    let value = kind === 'motion' ? '' : attr(target, name);
    if (value === null) value = css ? (applied.has(key) ? applied.get(key).base : N.cs(target, null, name)) : kind === 'transform' ? '' : '0';
    const base = value;
    for (const { a, s } of list) {
      const long = s === a.span ? t - s.begin : s.end - s.begin, endless = a.dur === Infinity;
      let round = endless ? 0 : Math.floor(long / a.dur), f = endless ? 0 : long / a.dur - round;
      if (s !== a.span && !endless && round && f < 1e-9) { round--; f = 1; }
      value = valueOf(a, target, typeof value === 'object' ? value.to : value, f, round);
      if (s === a.span && !endless && a.effect.values.length > 1) going = true;
    }
    show(key, target, name, value, css);
    applied.get(key).base = base;
    applied.get(key).clock = clock;
  }
  for (const [key, entry] of applied) if (entry.clock === clock && !by.has(key)) hide(key);
  return going;
}

// --- clocks -----------------------------------------------------------------
const watcher = new I.IntersectionObserver(entries => {
  for (const e of entries) { const c = clocks.get(e.target[ID]); if (c) { c.seen = e.isIntersecting; wake(c); } }
});
function run(clock, drawn) {
  const t = now(clock);
  clock.at = t;
  // (What one begins or ends may concern one before it.)
  for (let n = 0; n < 20; n++) { clock.stale = false; for (const a of clock.effects) advance(a, t); if (!clock.stale) break; }
  clock.seeking = false;
  const going = drawn && sample(clock, t);
  clock.sampled = drawn ? t : NaN;
  return going;
}
function wake(clock) {
  if (clock.waits) return;
  clearTimer(clock.timer);
  clock.waits = true;
  I.requestFrame(() => { clock.waits = false; if (clocks.has(clock.id)) step(clock); });
}
// One step, and when the next one is due.
function step(clock) {
  const going = run(clock, clock.seen);
  if (clock.held !== null || clock.from === null) return;
  if (going) { wake(clock); return; }
  const t = now(clock);
  let next = Infinity;
  for (const { span: s, dur } of clock.effects) if (s) next = Math.min(next, s.on ? Math.min(s.end, s.begin + (s.round + 1) * dur) : s.begin);
  if (next < Infinity) clock.timer = addTimer(() => wake(clock), Math.max(clock.seen ? 0 : 50, (next - t) * 1000), [], false);
}
function clockFor(id) {
  let svg = null;
  for (let p = id; p != null && N.kind(p) === 1 && N.ns(p) === 1; p = N.parent(p)) if (N.name(p) === 'svg') svg = p;
  if (svg === null) return null;
  let c = clocks.get(svg);
  if (!c) {
    clocks.set(svg, c = { id: svg, from: null, held: null, stops: false, effects: [], seen: true, seeking: false, waits: false, timer: 0, at: 0, sampled: NaN, stale: false });
    if (loaded()) c.from = N.now();
    watcher.observe(wrap(svg));
  }
  return c;
}
// They start with the document's `load`.
const loaded = () => I.document.readyState === 'complete';
const start = () => { for (const c of clocks.values()) if (c.from === null) { c.from = N.now(); if (c.held !== null && !c.stops) { c.from -= c.held * 1000; c.held = null; } wake(c); } };
if (!loaded()) I.listen.call(G, 'load', start);
// The animation elements are these now (after a change of the document).
I.syncSmil = () => {
  const ids = N.smilElements(), found = new Set(ids), woken = new Set();
  const drop = a => { effects.delete(a.id); for (const [el, type, f] of a.heard) I.unlisten.call(el, type, f); a.clock.effects = a.clock.effects.filter(x => x !== a); woken.add(a.clock); };
  for (const a of [...effects.values()]) if (!found.has(a.id)) drop(a);
  for (const id of ids) {
    const clock = clockFor(id);
    let a = effects.get(id);
    if (a && a.clock !== clock) { drop(a); a = null; }
    if (!clock) continue;
    if (!a) effects.set(id, a = { id, clock, times: null, looks: null, heard: [], span: null, frozen: null, after: NOTHING, last: NOTHING, never: false });
    const key = names => names.map(k => attr(id, k)).join('\0');
    const times = key(TIMES), looks = key(VALUES);
    if (a.looks !== looks || N.name(id) === 'animateMotion') { a.looks = looks; readEffect(a); woken.add(clock); }
    if (a.times !== times) { a.times = times; readTiming(a); woken.add(clock); }
  }
  const order = new Map(ids.map((id, i) => [id, i]));
  for (const c of woken) { c.effects = [...effects.values()].filter(a => a.clock === c).sort((x, y) => order.get(x.id) - order.get(y.id)); }
  for (const c of woken) { for (const a of c.effects) revise(a); wake(c); }
  for (const c of [...clocks.values()]) if (!c.effects.length && !c.asked) {
    clearTimer(c.timer);
    sample(c, 0);
    const el = wrap(c.id);
    if (el) watcher.unobserve(el);
    clocks.delete(c.id);
  }
};
// The animated value of an attribute, if it has one now.
I.smilValue = (id, name) => {
  const entry = applied.get(`${id} ${name}`);
  if (!entry || entry.css) return null;
  if (!entry.clock.seen && !entry.clock.waits) run(entry.clock, true);
  return applied.get(`${id} ${name}`)?.text ?? null;
};

// --- members ----------------------------------------------------------------
const state = el => { I.syncSmil(); return effects.get(I.nid(el)); };
const finite = (v, member) => { v = +v; if (!Number.isFinite(v)) throw new TypeError(`Failed to execute '${member}' on 'SVGAnimationElement': The provided float value is non-finite.`); return v; };
const later = (el, times, by) => { const a = state(el); if (a) ask(a, times, now(a.clock) + by); };
I.smil = {
  begin: (el, by) => later(el, 'begins', by), end: (el, by) => later(el, 'ends', by), finite,
  target(el) { const id = targetOf(I.nid(el)); return id == null ? null : wrap(id); },
  time(el) { const a = state(el); return a ? now(a.clock) : 0; },
  startTime(el) {
    const a = state(el);
    const s = a && (a.span || (a.never ? a.frozen : null));
    if (!s) throw domErr('InvalidStateError', "Failed to execute 'getStartTime' on 'SVGAnimationElement': No current interval.");
    return s.begin;
  },
  duration(el) {
    const a = state(el);
    if (!a || a.dur === Infinity) throw domErr('NotSupportedError', "Failed to execute 'getSimpleDuration' on 'SVGAnimationElement': No simple duration defined.");
    return a.dur;
  },
};
// The clock of an outermost `<svg>`, also when nothing in it moves yet.
const clockOfSvg = svg => { I.syncSmil(); const c = clockFor(I.nid(svg)); if (c) c.asked = true; return c; };
I.svgClock = {
  time: svg => { const c = clockOfSvg(svg); return c ? now(c) : 0; },
  paused: svg => { const c = clockOfSvg(svg); return !!c && c.stops; },
  pause(svg) { const c = clockOfSvg(svg); if (!c || c.stops) return; c.held = now(c); c.stops = true; },
  resume(svg) { const c = clockOfSvg(svg); if (!c || !c.stops) return; c.stops = false; if (c.from !== null) { c.from = N.now() - c.held * 1000; c.held = null; } wake(c); },
  seek(svg, t) {
    const c = clockOfSvg(svg);
    if (!c) return;
    t = Math.max(0, t);
    if (t < c.at) for (const a of c.effects) restart(a);
    c.seeking = true;
    if (c.stops || c.from === null) c.held = t; else c.from = N.now() - t * 1000;
    wake(c);
  },
};
}
