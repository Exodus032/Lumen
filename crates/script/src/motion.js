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
