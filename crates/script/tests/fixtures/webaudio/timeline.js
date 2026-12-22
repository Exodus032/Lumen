// `OfflineAudioContext.suspend()/resume()` and `param.value` while automation
// runs, one line each; Chrome's lines are in `timeline.txt`.
(async () => {
  const out = [];
  const log = (...a) => out.push(a.join(' '));
  const n = v => Number(v.toFixed(5));
  const name = p => p.then(() => 'ok', e => e.name);
  // Values at suspension points, for every kind of event.
  {
    const ctx = new OfflineAudioContext(1, 48000, 48000);
    const params = {
      steady: g => { g.gain.value = 0.25; },
      set: g => { g.gain.setValueAtTime(3, 0.1).setValueAtTime(-1, 0.3); },
      linear: g => { g.gain.setValueAtTime(0, 0).linearRampToValueAtTime(1, 0.5); },
      exponential: g => { g.gain.setValueAtTime(0.01, 0.05).exponentialRampToValueAtTime(1, 0.4); },
      target: g => { g.gain.setTargetAtTime(5, 0.1, 0.1); },
      curve: g => { g.gain.setValueCurveAtTime([0, 1, 0.5, 2], 0.1, 0.3); },
      hold: g => { g.gain.setValueAtTime(0, 0).linearRampToValueAtTime(1, 1).cancelAndHoldAtTime(0.25); },
      krate: g => { g.gain.automationRate = 'k-rate'; g.gain.setValueAtTime(0, 0).linearRampToValueAtTime(1, 0.5); },
      modulated: g => { g.gain.setValueAtTime(0, 0).linearRampToValueAtTime(1, 0.5); const c = ctx.createConstantSource(); c.offset.value = 7; c.connect(g.gain); c.start(); },
      clamped: g => { const p = ctx.createStereoPanner(); g.connect(p).connect(ctx.destination); p.pan.setValueAtTime(0, 0).linearRampToValueAtTime(4, 0.4); g.other = p.pan; },
    };
    const source = ctx.createConstantSource();
    source.start();
    const nodes = Object.entries(params).map(([k, set]) => { const g = ctx.createGain(); source.connect(g).connect(ctx.destination); set(g); return [k, g]; });
    const idle = ctx.createGain();
    idle.gain.setValueAtTime(0, 0).linearRampToValueAtTime(1, 0.5);
    const values = when => { for (const [k, g] of nodes) log('value', when, k, n((g.other || g.gain).value)); log('value', when, 'unconnected', n(idle.gain.value)); };
    values('before');
    for (const t of [0, 0.05, 0.2, 0.35, 0.6]) ctx.suspend(t).then(() => {
      log('suspended', t, n(ctx.currentTime), ctx.state);
      values(t);
      if (t === 0.2) { nodes[0][1].gain.value = 0.75; log('set while suspended', nodes[0][1].gain.value); }
      ctx.resume();
    });
    await ctx.startRendering();
    values('after');
  }
  // The graph changes at the suspension point.
  {
    const ctx = new OfflineAudioContext(1, 1000, 48000), c = ctx.createConstantSource(), order = [];
    c.start();
    ctx.onstatechange = () => order.push('state:' + ctx.state);
    ctx.oncomplete = () => order.push('complete');
    ctx.suspend(200 / 48000).then(() => { order.push('suspend:' + ctx.state + '@' + Math.round(ctx.currentTime * 48000)); c.connect(ctx.destination); return ctx.resume(); }).then(() => order.push('resumed:' + ctx.state));
    ctx.suspend(700 / 48000).then(() => { order.push('suspend:' + ctx.state + '@' + Math.round(ctx.currentTime * 48000)); c.disconnect(); ctx.resume(); });
    const p = ctx.startRendering();
    order.push('started:' + ctx.state);
    const d = (await p).getChannelData(0);
    order.push('rendered:' + ctx.state);
    await new Promise(r => setTimeout(r, 50));
    // `statechange` comes from another thread: its place among the others
    // varies with the load.
    const state = o => o.startsWith('state:');
    log('order', ...order.filter(o => !state(o)));
    log('statechange', order.filter(state).length, order.findLast(state));
    log('edges', d.findIndex(v => v !== 0), d.findLastIndex(v => v !== 0));
  }
  // Errors.
  {
    const ctx = new OfflineAudioContext(1, 4096, 48000);
    const time = f => f / 48000;
    log('errors before', await name(ctx.resume()), await name(ctx.suspend(-1)), await name(ctx.suspend(NaN)), await name(ctx.suspend()), await name(ctx.suspend(time(4096))), await name(ctx.suspend(1e12)));
    const first = ctx.suspend(time(130));
    log('same quantum', await name(ctx.suspend(time(200))), await name(Promise.race([ctx.suspend(time(300)), Promise.resolve()])));
    const done = ctx.startRendering();
    await first;
    log('errors suspended', await name(ctx.suspend(time(100))), await name(ctx.startRendering()), Math.round(ctx.currentTime * 48000));
    // Once more at the same place.
    const again = ctx.suspend(ctx.currentTime);
    ctx.resume();
    await again;
    log('again', ctx.state, Math.round(ctx.currentTime * 48000), await name(ctx.resume()));
    await new Promise(r => setTimeout(r, 50));
    log('third', ctx.state, Math.round(ctx.currentTime * 48000));
    await ctx.resume();
    await done;
    log('errors after', await name(ctx.resume()), await name(ctx.suspend(0)), await name(ctx.startRendering()), ctx.state, Math.round(ctx.currentTime * 48000));
  }
  return out.join('\n');
})()
