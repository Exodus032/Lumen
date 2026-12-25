//! Every member of every interface, read and called the way no page should:
//! on the wrong object, with too few arguments, with arguments of any kind.
//! Nothing may panic, hang or (in a stress build, see "Stress builds" in
//! `third_party/rquickjs-sys/README-patch.md`) touch freed memory or leak.
mod support;

use std::time::{Duration, Instant};

use support::{Fixture, fixture};

const SETUP: &str = r"
window.calls = 0;
const SKIP = new Set(['alert', 'confirm', 'prompt', 'close', 'print', 'stop', 'open', 'reload', 'assign', 'replace', 'back', 'forward', 'go', 'debugger', 'write', 'writeln', 'console', 'eval']);
const { ownKeys, getOwnPropertyDescriptor: gopd, apply, construct } = Reflect;
const quiet = f => { try { const r = f(); if (r && typeof r === 'object' && typeof r.then === 'function') Promise.prototype.then.call(r, () => {}, () => {}); return r; } catch (e) { return undefined; } };
const div = document.createElement('div'); div.id = 'q'; document.body.append(div);
const odd = () => [undefined, null, 0, -1, NaN, 'x', '', {}, [], () => 1, div, document, window, Symbol('s'), 5n, new Proxy({}, {}), new Uint8Array(4), new Event('x'), new Error('e')];
let turn = 0;
const pick = () => { const o = odd(); return o[turn++ % o.length]; };
function misuse(owner, receivers, name) {
  for (const k of ownKeys(owner)) {
    if (typeof k === 'string' && (SKIP.has(k) || k.startsWith('on') && k.length > 8)) continue;
    const d = quiet(() => gopd(owner, k));
    if (!d) continue;
    for (const r of receivers) {
      calls++;
      if (d.get) quiet(() => apply(d.get, r, []));
      if (d.set && k !== 'href' && k !== 'location') quiet(() => apply(d.set, r, [pick()]));
      if (typeof d.value === 'function' && k !== 'constructor') {
        quiet(() => apply(d.value, r, []));
        quiet(() => apply(d.value, r, [pick()]));
        quiet(() => apply(d.value, r, [pick(), pick(), pick()]));
      }
    }
  }
}
window.names = Object.getOwnPropertyNames(window).filter(k => /^[A-Z]/.test(k) && typeof window[k] === 'function' && !/^(Object|Function|Worker|SharedWorker|Array|Proxy|Promise|Reflect)$/.test(k));
window.visit = name => {
  const C = window[name], made = [];
  for (const args of [[], [pick()], [pick(), pick()], ['x', {}]]) { const o = quiet(() => construct(C, args)); if (o) made.push(o); }
  misuse(C, [C, undefined], name);
  if (C.prototype) misuse(C.prototype, [...made.slice(0, 2), C.prototype, div, {}, undefined], name);
  for (const o of made) { quiet(() => Object.setPrototypeOf(o, null)); quiet(() => String(o)); }
  quiet(() => { class D extends C { constructor(...a) { super(...a); this.own = 1; } } return new D('x'); });
};
";

fn settle(f: &mut Fixture) {
    for i in 0..5 {
        f.ctx
            .run_pending(Instant::now() + Duration::from_millis(200 * i));
    }
}

#[test]
fn members_survive_misuse() {
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(|| {
            let mut f = fixture();
            f.run(SETUP);
            let count: usize = f.eval("names.length").parse().unwrap();
            assert!(count > 500, "{count}");
            for i in 0..count {
                f.run(&format!("visit(names[{i}])"));
                if i % 40 == 0 {
                    settle(&mut f);
                    f.ctx.collect_garbage();
                }
            }
            settle(&mut f);
            f.ctx.collect_garbage();
            let calls: usize = f.eval("calls").parse().unwrap();
            println!(
                "{calls} calls, errors {:?}",
                f.errors().iter().take(5).collect::<Vec<_>>()
            );
            assert!(f.errors().is_empty(), "{:?}", f.errors());
            assert!(calls > 20_000, "{calls}");
        })
        .unwrap()
        .join()
        .unwrap();
}
