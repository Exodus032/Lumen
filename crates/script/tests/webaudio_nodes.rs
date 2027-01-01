//! How long Web Audio nodes live: a page that makes nodes per sound effect
//! must not grow, and dropping references must never be heard. One test, as
//! it counts the nodes of the whole process.

mod support;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use lumen_common::EngineServices;
use lumen_common::fakes::MapFetcher;
use lumen_common::script::ScriptService;
use lumen_media::webaudio::graph::live_nodes;
use lumen_script::ScriptEngine;
use support::*;

fn audio_fixture() -> Fixture {
    let host = Rc::new(RefCell::new(TestHost::new(doc())));
    let style = Arc::new(TestStyle::default());
    let fetcher = Arc::new(Recorder::new(MapFetcher::new()));
    let canvas = Arc::new(TestCanvas::default());
    let services = EngineServices {
        media: Arc::new(lumen_media::MediaEngine::new()),
        canvas: canvas.clone(),
        ..services(style.clone(), fetcher.clone())
    };
    let ctx = ScriptEngine::new().create_context(host.clone(), &services);
    Fixture {
        host,
        ctx,
        style,
        fetcher,
        canvas,
        services,
    }
}

/// Run `script` until it logs a line starting with `prefix`; `watch` sees
/// the fixture on every turn of the event loop.
fn log_of(f: &mut Fixture, script: &str, prefix: &str, watch: impl FnMut(&Fixture)) -> String {
    let watch = RefCell::new(watch);
    f.run(script);
    f.pump_until(Duration::from_secs(120), |f| {
        watch.borrow_mut()(f);
        f.host.borrow().logs().iter().any(|l| l.starts_with(prefix))
    });
    let logs = f.host.borrow().logs();
    let line = logs.iter().find(|l| l.starts_with(prefix));
    line.unwrap_or_else(|| panic!("no '{prefix}': {logs:?} {:?}", f.errors()))
        .clone()
}

#[test]
fn nodes_live_as_long_as_they_matter() {
    let mut f = audio_fixture();

    // 20,000 effects (buffer source, gain) through one master gain, 100 every
    // 10 quanta; the page keeps only the master.
    let base = live_nodes();
    let mut most = 0;
    let mut heaps = Vec::new();
    let line = log_of(
        &mut f,
        r#"(async () => {
             const ROUNDS = 200, STEP = 1280;
             const ctx = new OfflineAudioContext(1, (ROUNDS + 1) * STEP, 48000);
             const master = ctx.createGain(); master.gain.value = 0.5; master.connect(ctx.destination);
             const sound = ctx.createBuffer(1, 300, 48000); sound.getChannelData(0).fill(0.01);
             let ended = 0;
             const fire = () => {
               for (let i = 0; i < 100; i++) {
                 const s = ctx.createBufferSource(), g = ctx.createGain();
                 s.buffer = sound; g.gain.setTargetAtTime(0.5, ctx.currentTime, 10);
                 s.connect(g).connect(master); s.onended = () => ended++; s.start();
               }
             };
             globalThis.round = 0;
             for (let r = 0; r < ROUNDS; r++) ctx.suspend(r * STEP / 48000).then(() => { fire(); round = r; ctx.resume(); });
             const d = (await ctx.startRendering()).getChannelData(0);
             // Every round sounds the same.
             let same = true;
             for (let r = 1; r < ROUNDS; r++) for (const at of [0, 150, 299, 300, 700]) if (Math.abs(d[r * STEP + at] - d[at]) > 1e-4) same = false;
             console.log(`effects ${ended} ${same} ${d[100] > 0.4} ${d[400]}`);
           })().catch(e => console.log('effects failed ' + e));"#,
        "effects ",
        |f| {
            most = most.max(live_nodes() - base);
            heaps.push(f.ctx.heap_bytes());
        },
    );
    assert_eq!(line, "effects 20000 true true 0", "{:?}", f.errors());
    // Of 40,000 nodes: some rounds until the next sweep and reports.
    assert!(most < 2500, "{most} nodes at once");
    let quarter = heaps.len() / 4;
    let peak = |h: &[usize]| h.iter().copied().max().unwrap_or(0);
    let (early, late) = (peak(&heaps[..quarter]), peak(&heaps[3 * quarter..]));
    // (Keeping what the page dropped would make it several times as large;
    // when the collector runs varies with the load.)
    assert!(late < early * 2, "JS heap from {early} to {late}");

    // What must stay although the page dropped it.
    let line = log_of(
        &mut f,
        r#"(async () => {
             const ctx = new OfflineAudioContext(1, 48000, 48000), at = f => ctx.suspend(f / 48000);
             const seen = [];
             // An unreferenced source ends, and its handler still reaches a node.
             { const s = ctx.createConstantSource(), g = ctx.createGain(); g.gain.value = 0.25;
               s.onended = () => { seen.push('ended'); const t = ctx.createConstantSource(); t.connect(g).connect(ctx.destination); t.start(0.2); t.stop(0.22); };
               s.start(); s.stop(0.01); }
             // A held but idle chain: only its first node is referenced.
             const idle = ctx.createGain();
             { const g = ctx.createGain(); g.gain.value = 0.5; idle.connect(g).connect(ctx.destination); }
             // Only a parameter is referenced.
             let param;
             { const g = ctx.createGain(); g.gain.value = 0; const c = ctx.createConstantSource(); c.connect(g).connect(ctx.destination); c.start(); param = g.gain; }
             // An unreferenced echo rings out.
             { const c = ctx.createConstantSource(), d = ctx.createDelay(0.5); d.delayTime.value = 0.4; c.connect(d).connect(ctx.destination); c.start(0.3); c.stop(0.301); }
             // `ended` arrives before or during this pause, at 0.2 s.
             at(9600).then(async () => {
               while (!seen.length) await new Promise(r => setTimeout(r, 5));
               ctx.resume();
             });
             at(24000).then(() => {
               const c = ctx.createConstantSource(); c.connect(idle); c.start(); c.stop(ctx.currentTime + 0.01);
               const m = ctx.createConstantSource(); m.offset.value = 0.125; m.connect(param); m.start(ctx.currentTime + 0.05); m.stop(ctx.currentTime + 0.06);
               ctx.resume();
             });
             const d = (await ctx.startRendering()).getChannelData(0);
             const level = f => Math.round(d[f] * 1000) / 1000;
             console.log(['kept', ...seen, level(9800), level(12000), level(24200), level(26000), level(26500), level(27000), level(33610), level(33700)].join(' '));
           })().catch(e => console.log('kept failed ' + e));"#,
        "kept ",
        |_| {},
    );
    assert_eq!(
        line,
        "kept ended 0.25 0 0.5 0 0.125 0 1 0",
        "{:?}",
        f.errors()
    );

    // Processors live by their return value, whoever holds the node.
    let line = log_of(
        &mut f,
        r#"(async () => {
             const src = `registerProcessor('live', class extends AudioWorkletProcessor {
               constructor(o) { super(); this.left = o.processorOptions; }
               process(i, o) { o[0][0].fill(0.125); return --this.left > 0; }
             });`;
             const ctx = new OfflineAudioContext(1, 48000, 48000);
             await ctx.audioWorklet.addModule(URL.createObjectURL(new Blob([src], { type: 'text/javascript' })));
             for (const left of [100, 200]) new AudioWorkletNode(ctx, 'live', { processorOptions: left }).connect(ctx.destination);
             const d = (await ctx.startRendering()).getChannelData(0);
             console.log(['worklets', d[0], d[99 * 128], d[101 * 128], d[199 * 128], d[201 * 128]].join(' '));
           })().catch(e => console.log('worklets failed ' + e));"#,
        "worklets ",
        |_| {},
    );
    assert_eq!(line, "worklets 0.25 0.25 0.125 0.125 0", "{:?}", f.errors());

    // Loops, script processors without a listener and never started sources
    // go in a context that does not run, too.
    let base = live_nodes();
    let line = log_of(
        &mut f,
        r#"(async () => {
             const ctx = globalThis.stopped = new AudioContext();
             for (let i = 0; i < 3000; i++) {
               const d = ctx.createDelay(0.1), g = ctx.createGain(), o = ctx.createOscillator();
               o.connect(d); d.connect(g); g.connect(d); g.connect(ctx.destination);
               if (i % 100 === 99) await new Promise(r => setTimeout(r, 0));
             }
             console.log('stopped ' + ctx.state);
           })().catch(e => console.log('stopped failed ' + e));"#,
        "stopped ",
        |_| {},
    );
    assert_eq!(line, "stopped suspended");
    f.ctx.collect_garbage();
    f.pump_until(Duration::from_secs(10), |_| live_nodes() - base < 100);
    let left = live_nodes() - base;
    assert!(left < 100, "{left} of 9,000 nodes are left");
}
