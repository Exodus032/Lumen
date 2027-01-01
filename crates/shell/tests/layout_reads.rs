//! Random DOM and style writes with layout reads in between: every box and
//! computed value read, and every frame painted, equals what a layout and a
//! display list made from scratch give.
use std::sync::Arc;
use std::time::{Duration, Instant};

use lumen_common::display::DisplayList;
use lumen_common::msg::{EngineCommand, EngineEvent, LoadKind, TabId};
use lumen_common::{EngineServices, Size, Url};

struct Never;

impl lumen_common::dom::VisitedLinks for Never {
    fn is_visited(&self, _: &Url) -> bool {
        false
    }
}

/// `fresh()` drops every box and lays the page out again; `check()` compares
/// what the reads say before and after.
const PAGE: &str = r#"<!doctype html><style>
body{margin:4px;font:14px sans-serif;width:760px}
.a{padding:3px 5px}.b{border:2px solid red}.c{display:flex;gap:4px}.d{display:grid;grid-template-columns:1fr 2fr}
.e{float:left;width:90px}.f{position:absolute;left:20px;top:12px;width:120px}.g{position:relative;top:3px}
.h{display:none}.i{display:inline-block}.j{overflow:auto;height:60px}.k{margin:7px 0}.l{width:50%}
.m{color:blue}.n{opacity:.5}.o{background:yellow}.p{transform:translate(9px,4px)}.q{transform:translate(-5px) scale(1.5)}
.r{visibility:hidden}.s{filter:blur(1px)}.t{font-size:19px}.u{transform:rotate(20deg)}.v{outline:3px solid green}
.w{position:sticky;top:0}.x::before{content:"pre "}.x.m::before{color:green}.x.k::before{content:"longer "}
.y{border-color:lime}.z{mix-blend-mode:multiply}.m .o{color:red}.n>.k{padding:9px}
</style><body><main id=root></main><script>
let seed = SEED;
const rnd = n => (seed = Math.imul(seed ^ seed >>> 15, 0x2c1b3c6d) + 0x9e3779b9 | 0, (seed >>> 8) % n);
const L = 'abcdefghijklmnopqrstuvwxyz', words = ['alpha', 'be', 'gamma delta', 'x', 'longer words here'];
const main = document.getElementById('root');
const controls = ['<input type=checkbox>', '<input type=radio name=r>', '<input type=range>', '<select><option>one<option>number two</select>', '<input value=text>', '<fieldset><legend>l</legend><input type=checkbox><textarea>a b</textarea></fieldset>'];
function make(depth) {
  if (!rnd(12)) { const t = document.createElement('template'); t.innerHTML = controls[rnd(6)]; return t.content.firstChild; }
  const e = document.createElement(['div', 'div', 'span', 'p', 'button', 'q'][rnd(6)]);
  if (rnd(2)) e.className = L[rnd(26)];
  e.append(words[rnd(5)]);
  if (depth) for (let i = rnd(4); i--;) e.append(make(depth - 1), words[rnd(5)]);
  return e;
}
for (let i = 0; i < 12; i++) main.append(make(3));
const all = () => [...main.querySelectorAll('*')];
function write() {
  const els = all(), e = els[rnd(els.length)];
  if (!e) { main.append(make(2)); return; }
  const inputs = main.querySelectorAll('input,select,fieldset'), c = inputs.length && inputs[rnd(inputs.length)];
  switch (rnd(12)) {
    case 9: if (c) c.disabled = !c.disabled; break;
    case 10: if (c && c.tagName === 'SELECT') c.selectedIndex = rnd(2); else if (c && c.type === 'range') c.value = rnd(100); else if (c) c.checked = !c.checked; break;
    case 11: if (c && c.tagName === 'INPUT') { if (rnd(2)) c.indeterminate = !c.indeterminate; else if (c.type === 'text') c.value = words[rnd(5)]; } break;
    case 0: case 1: case 2: e.classList.toggle(L[rnd(26)]); break;
    case 3: e.classList.toggle('mnopqrsuvy'[rnd(10)]); break;
    case 4: e.firstChild ? e.firstChild.data = words[rnd(5)] : e.append('t'); break;
    case 5: e.append(make(1)); break;
    case 6: if (els.length > 40) e.remove(); break;
    case 7: e.style.transform = ['none', 'translate(3px, 2px)', 'scale(.5)', 'rotate(9deg)'][rnd(4)]; break;
    case 8: e.style.cssText = ['width:70px', 'opacity:.3', 'color:teal', 'height:33px', ''][rnd(5)]; break;
  }
}
function snapshot() {
  const r = e => { const b = e.getBoundingClientRect(), s = getComputedStyle(e); return [b.x, b.y, b.width, b.height, e.scrollWidth, e.scrollHeight, e.offsetTop, s.width, s.color, s.opacity, s.transform].join(); };
  return all().map((e, i) => i + e.tagName + '.' + e.className + ' ' + r(e)).concat(document.documentElement.scrollHeight);
}
function fresh() { main.style.display = 'none'; document.documentElement.offsetHeight; document.documentElement.style.display = 'none'; document.body.offsetHeight; document.documentElement.style.display = ''; main.style.display = ''; document.body.offsetHeight; }
function check(step) {
  const a = snapshot(); fresh(); const b = snapshot();
  const i = a.findIndex((x, i) => x !== b[i]);
  if (i >= 0) throw new Error('step ' + step + ': ' + a[i] + ' | ' + b[i]);
}
// Runs `f` after a frame that shows everything done so far.
const painted = f => requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(f, 0)));
let step = 0;
function round() {
  try {
    if (step === STEPS) { document.title = 'done'; return; }
    for (let i = rnd(4) + 1; i--;) { write(); if (rnd(2)) { const els = all(); els.length && els[rnd(els.length)].getBoundingClientRect(); } }
    step++;
    // The frame of these writes, then the same page painted from scratch.
    painted(() => {
      document.title = 'patched ' + step;
      setTimeout(() => {
        try { check(step); } catch (e) { document.title = 'wrong ' + e.message; return; }
        const kept = snapshot();
        painted(() => {
          const now = snapshot(), i = now.findIndex((x, i) => x !== kept[i]);
          if (i >= 0) { document.title = 'wrong later, step ' + step + ': ' + kept[i] + ' | ' + now[i]; return; }
          document.title = 'built ' + step; setTimeout(round, 0);
        });
      }, 0);
    });
  } catch (e) { document.title = 'wrong ' + e + e.stack; }
}
setTimeout(round, 50);
</script>"#;

fn run(seed: u32, steps: u32) {
    let services = EngineServices {
        fetcher: Arc::new(lumen_net::NetFetcher::new()),
        html: Arc::new(lumen_html::Html5everParser::new()),
        style: Arc::new(lumen_css::CssEngine::new()),
        text: Arc::new(lumen_text::LumenTextSystem::new()),
        layout: Arc::new(lumen_layout::TaffyLayout::new()),
        display: Arc::new(lumen_paint::Painter::new()),
        images: lumen_shell::isolate::images(env!("CARGO_BIN_EXE_lumen")),
        script: Some(Arc::new(lumen_script::ScriptEngine::new())),
        media: Arc::new(lumen_common::fakes::NoMedia),
        canvas: Arc::new(lumen_common::fakes::NoCanvas),
        visited: Arc::new(Never),
        prefs: Arc::default(),
    };
    let (tx_sink, rx) = std::sync::mpsc::channel();
    let tx = lumen_shell::site_processes::engines(services, env!("CARGO_BIN_EXE_lumen")).spawn(
        TabId(1),
        Arc::new(lumen_common::fakes::ChannelSink(tx_sink)),
    );
    // (All of the page is in view: what nobody sees is painted later.)
    tx.send(EngineCommand::Resize {
        viewport: Size::new(800.0, 6000.0),
        scale: 1.0,
    })
    .unwrap();
    let page = PAGE
        .replace("SEED", &seed.to_string())
        .replace("STEPS", &steps.to_string());
    let encoded: String = page
        .bytes()
        .map(|b| match b {
            b'#' | b'%' | b'\n' | b' ' => format!("%{b:02X}"),
            b => char::from(b).to_string(),
        })
        .collect();
    tx.send(EngineCommand::Navigate {
        url: Url::parse(&format!("data:text/html,{encoded}")).unwrap(),
        kind: LoadKind::Normal,
        post: None,
        initiator: lumen_common::net::Initiator::Browser,
    })
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut last: Option<Arc<DisplayList>> = None;
    let mut patched: Option<Arc<DisplayList>> = None;
    loop {
        assert!(Instant::now() < deadline, "seed {seed}: timed out");
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok((_, EngineEvent::FrameReady(frame))) => last = Some(frame.display_list),
            Ok((_, EngineEvent::TitleChanged(t))) => {
                if t.starts_with("patched") {
                    patched = last.clone();
                } else if t.starts_with("built") {
                    let (a, b) = (patched.take().unwrap(), last.clone().unwrap());
                    if a != b {
                        let at = a.items.iter().zip(&b.items).position(|(x, y)| x != y);
                        let at = at.unwrap_or(a.items.len().min(b.items.len()));
                        panic!(
                            "seed {seed} {t}: item {at} of {} / {}: {:?} | {:?}",
                            a.items.len(),
                            b.items.len(),
                            a.items.get(at),
                            b.items.get(at)
                        );
                    }
                } else if t.starts_with("wrong") {
                    panic!("seed {seed}: {t}");
                } else if t == "done" {
                    break;
                }
            }
            _ => {}
        }
    }
    let _ = tx.send(EngineCommand::Shutdown);
}

#[test]
fn incremental_results_equal_fresh_ones() {
    // (It looks at what its own process has made: a page in another shows
    // only pixels here.)
    if lumen_shell::site_processes::wanted() {
        return;
    }
    let env = |name: &str, default: u32| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    };
    let seeds = env("LUMEN_LAYOUT_SEEDS", 8);
    std::thread::scope(|s| {
        for k in 0..4 {
            s.spawn(move || {
                (1..=seeds)
                    .filter(|seed| seed % 4 == k)
                    .for_each(|seed| run(seed, 25))
            });
        }
    });
}
