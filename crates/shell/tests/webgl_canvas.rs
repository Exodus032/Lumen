//! WebGL canvases as image sources, on `OffscreenCanvas` and in workers,
//! multisampling and compressed textures through the real pipeline.
//! `fixtures/webgl_canvas.txt` is what the same page read in Chromium. The
//! same for 2D canvases, `fixtures/canvas_draw.*`.

mod support;

use lumen_common::display::DisplayItem;
use lumen_common::msg::EngineEvent;
use support::Page;

const SCRIPT: &str = include_str!("fixtures/webgl_canvas.js");
const CHROMIUM: &str = include_str!("fixtures/webgl_canvas.txt");
const DRAW: &str = include_str!("fixtures/canvas_draw.js");
const DRAW_CHROMIUM: &str = include_str!("fixtures/canvas_draw.txt");

/// Equal, but for one level in the colours (lists of four or more values):
/// GPUs round halves the other way.
fn alike(got: &str, expected: &str) -> bool {
    let words = |s: &str| s.split(' ').map(str::to_owned).collect::<Vec<_>>();
    let (got, expected) = (words(got), words(expected));
    got.len() == expected.len()
        && got.iter().zip(&expected).all(|(got, expected)| {
            let levels = |s: &str| {
                let values: Option<Vec<i32>> = s.split(',').map(|v| v.parse().ok()).collect();
                values.filter(|v| v.len() >= 4 && v.iter().all(|v| *v < 256))
            };
            match (levels(got), levels(expected)) {
                (Some(a), Some(b)) => {
                    a.len() == b.len() && a.iter().zip(&b).all(|(a, b)| (a - b).abs() <= 1)
                }
                _ => got == expected,
            }
        })
}

/// What `cases[case]` of a page with `script` returns, one entry per line.
fn run(script: &str, case: &str) -> String {
    let page = Page::open(&format!("<!doctype html><body><script>{script}</script>"));
    page.eval(&format!(
        "Promise.resolve().then(cases.{case}).then(r => {{ window.result = r.map(l => l.join(' ')).join('\\n'); }}, \
         e => {{ window.result = 'failed: ' + e + e.stack; }}); 0"
    ));
    let got = (0..20_000)
        .find_map(|_| {
            std::thread::sleep(std::time::Duration::from_millis(5));
            let got = page.eval("window.result === undefined ? '' : result");
            (!got.is_empty()).then_some(got)
        })
        .expect("the case ends")
        .replace("\\n", "\n");
    page.close();
    got
}

fn check(case: &str) {
    compare(SCRIPT, CHROMIUM, case);
}

fn compare(script: &str, recorded: &str, case: &str) {
    let got = run(script, case);
    let expected = recorded
        .split("## ")
        .find_map(|part| part.strip_prefix(case)?.strip_prefix('\n'))
        .expect("recorded case");
    let wrong: Vec<String> = got
        .lines()
        .zip(expected.lines())
        .filter(|(got, expected)| !alike(got, expected))
        .map(|(got, expected)| format!("Lumen    {got}\nChromium {expected}"))
        .collect();
    assert!(wrong.is_empty(), "{case}:\n{}", wrong.join("\n"));
    assert_eq!(got.lines().count(), expected.lines().count(), "{got}");
}

/// Drawn images outlive their source: closed, transferred, resized,
/// painted over or replaced right after the draw.
#[test]
fn canvas_draws_keep_their_source() {
    compare(DRAW, DRAW_CHROMIUM, "lifetimes");
}

#[test]
fn canvas_draws_every_kind_of_source() {
    compare(DRAW, DRAW_CHROMIUM, "sources");
}

#[test]
fn canvas_draws_in_every_state() {
    compare(DRAW, DRAW_CHROMIUM, "states");
}

#[test]
fn canvas_composite_modes() {
    compare(DRAW, DRAW_CHROMIUM, "composites");
}

#[test]
fn drawing_buffer_is_gone_once_shown() {
    check("presented");
}

#[test]
fn webgl_canvas_as_image_source() {
    check("sources");
}

#[test]
fn image_bitmaps_of_canvases() {
    check("bitmaps");
}

#[test]
fn webgl_on_offscreen_canvases() {
    check("offscreen");
}

#[test]
fn webgl_in_a_worker() {
    check("worker");
}

/// Script that asks for a box before the first frame has the canvas laid out
/// without a picture.
#[test]
fn canvases_laid_out_before_their_first_frame_show() {
    let page = Page::open("<!doctype html><body>");
    page.eval(
        "const c = document.body.appendChild(document.createElement('canvas')); \
         c.getContext('2d').fillRect(0, 0, 9, 9); c.getBoundingClientRect().width",
    );
    page.until(|event| {
        let EngineEvent::FrameReady(frame) = event else {
            return false;
        };
        let list = &frame.display_list;
        match &list.remote {
            // (Painted in its own process, which says only that much.)
            Some(page) => !page.is_empty(),
            None => (list.items.iter()).any(|i| matches!(i, DisplayItem::Image { .. })),
        }
    });
    page.close();
}

/// A page and its workers share the tab's memory (1 GiB) and its 16 live
/// contexts, whose oldest is lost.
#[test]
fn page_and_workers_share_a_budget() {
    let script = r#"
      const storage = "const big = g => { g.bindTexture(g.TEXTURE_2D, g.createTexture()); g.texStorage2D(g.TEXTURE_2D, 1, g.RGBA32F, 4096, 4096); return g.getError(); };";
      const worker = () => {
        const g = new OffscreenCanvas(4, 4).getContext('webgl2');
        g.canvas.addEventListener('webglcontextlost', () => postMessage('lost ' + g.isContextLost()));
        onmessage = () => postMessage([big(g), big(g)].join());
      };
      const cases = { async budget() {
        eval(storage.replace('const big', 'window.big'));
        const w = new Worker(URL.createObjectURL(new Blob([storage + '(' + worker + ')()'])));
        const answer = () => new Promise(r => { w.onmessage = e => r(e.data); });
        const g = document.createElement('canvas').getContext('webgl2'), out = [];
        out.push(['page', big(g), big(g), big(g)]);
        w.postMessage(0);
        out.push(['worker', await answer()]);
        w.terminate();
        let error;
        do { await new Promise(r => setTimeout(r, 5)); error = big(g); } while (error);
        out.push(['ended worker']);
        const v = new Worker(URL.createObjectURL(new Blob([storage + '(' + worker + ')(); postMessage(0)'])));
        await new Promise(r => { v.onmessage = r; });
        const lost = new Promise(r => { v.onmessage = e => r(e.data); });
        const more = Array.from({ length: 15 }, () => document.createElement('canvas').getContext('webgl'));
        await new Promise(r => setTimeout(r));
        out.push(['page lost', g.isContextLost()]);
        more.push(document.createElement('canvas').getContext('webgl'));
        out.push(['worker', await lost], ['left', more.filter(c => !c.isContextLost()).length]);
        return out;
      } };"#;
    assert_eq!(
        run(script, "budget"),
        "page 0 0 0\nworker 0,1285\nended worker\npage lost true\nworker lost true\nleft 16"
    );
}

/// Loops that draw WebGL out of view tick once a second, in the page and in
/// a worker, and run again in view; other callbacks run all the time.
#[test]
fn loops_out_of_view_tick_slowly() {
    let script = r#"
      const draw = g => { g.clearColor(1, 0, 0, 1); g.clear(g.COLOR_BUFFER_BIT); };
      const cases = { async views() {
        document.body.innerHTML = '<div style="height:200px;overflow:auto" id=box><div style="height:3000px"></div></div><div style="height:3000px"></div>';
        const box = document.getElementById('box');
        const counts = { plain: 0, below: 0, inner: 0, worker: 0, copied: 0, shown: 0 };
        const every = (name, f) => { const loop = () => { counts[name]++; f?.(); requestAnimationFrame(loop); }; loop(); };
        const canvas = parent => { const c = document.createElement('canvas'); c.width = c.height = 8; parent?.append(c); return c; };
        const context = c => c.getContext('webgl');
        const below = context(canvas(document.body)), inner = context(canvas(box)), copied = context(canvas(document.body));
        const shown = canvas();
        document.body.prepend(shown);
        const visible = context(shown), target = canvas().getContext('2d');
        const placeholder = canvas(document.body), offscreen = placeholder.transferControlToOffscreen();
        const w = new Worker(URL.createObjectURL(new Blob([
          'const draw = ' + draw + '; onmessage = ({ data }) => { const g = data.getContext("webgl"); const loop = () => { draw(g); postMessage(0); requestAnimationFrame(loop); }; loop(); };'])));
        let error = 'no error';
        w.onerror = e => { error = e.message; };
        w.onmessage = () => counts.worker++;
        w.postMessage(offscreen, [offscreen]);
        every('plain');
        every('below', () => draw(below));
        every('inner', () => draw(inner));
        every('shown', () => draw(visible));
        every('copied', () => { draw(copied); target.drawImage(copied.canvas, 0, 0); });
        const frames = async n => { for (const end = counts.plain + n; counts.plain < end;) await new Promise(r => setTimeout(r, 5)); };
        while (!counts.worker) await frames(1);
        await frames(20);
        const count = async () => {
          const before = { ...counts }, start = performance.now();
          await frames(150);
          const ticks = 2 + (performance.now() - start) / 1000;
          return Object.keys(counts).map(k => k + ' ' + (counts[k] - before[k] <= ticks ? 'ticks' : counts[k] - before[k] > 60 ? 'runs' : counts[k] - before[k])).join();
        };
        const out = [['above', await count()]];
        box.scrollTop = 3000;
        scrollTo(0, 100000);
        await frames(20);
        out.push(['below', await count()], [error]);
        w.terminate();
        return out;
      } };"#;
    assert_eq!(
        run(script, "views"),
        "above plain runs,below ticks,inner ticks,worker ticks,copied runs,shown runs\n\
         below plain runs,below runs,inner ticks,worker runs,copied runs,shown ticks\nno error"
    );
}

#[test]
fn multisampling() {
    check("multisampling");
}

#[test]
fn compressed_textures() {
    check("compressed");
}

/// `self.fonts` of a worker: a font it adds is what its canvases write with.
#[test]
fn workers_have_fonts_of_their_own() {
    let Ok(font) = std::fs::read(r"C:\Windows\Fonts\impact.ttf") else {
        return; // No Impact on this system.
    };
    let bytes = font.iter().map(u8::to_string).collect::<Vec<_>>().join(",");
    let page = Page::open(&format!(
        "<!doctype html><script>const font = new Uint8Array([{bytes}]);</script>"
    ));
    let got = page.run(
        r#"const work = async e => {
             const wide = () => { const c = new OffscreenCanvas(9, 9).getContext('2d');
               c.font = '40px Probe, monospace'; return c.measureText('MMMMMMMM').width; };
             const before = wide(), f = new FontFace('Probe', e.data);
             await f.loaded;
             const same = wide() === before;
             fonts.add(f);
             postMessage([same, wide() !== before, fonts.size, fonts.status, fonts.check('9px Probe'),
               (await fonts.load('bold 9px Probe'))[0] === f, fonts === self.fonts].join());
           };
           const w = new Worker(URL.createObjectURL(new Blob(['onmessage=' + work])));
           return new Promise(r => { w.onmessage = e => r(e.data); w.onerror = e => r(e.message); w.postMessage(font); });"#,
    );
    assert_eq!(got, "true,true,1,loaded,true,true,true");
    page.close();
}
