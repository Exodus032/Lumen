// Channel settings, parameters and errors of every node type, one line each;
// Chrome's lines are in `surface.txt`.
(() => {
  const out = [];
  const t = f => { try { const v = f(); return v === undefined ? 'ok' : String(v); } catch (e) { return e.name; } };
  const ctx = new OfflineAudioContext(2, 128, 48000);
  const other = new OfflineAudioContext(1, 128, 48000);
  const nodes = {
    gain: ctx.createGain(), osc: ctx.createOscillator(), buffer: ctx.createBufferSource(), constant: ctx.createConstantSource(), analyser: ctx.createAnalyser(),
    biquad: ctx.createBiquadFilter(), iir: ctx.createIIRFilter([1], [1, 0.5]), delay: ctx.createDelay(), compressor: ctx.createDynamicsCompressor(), stereo: ctx.createStereoPanner(),
    panner: ctx.createPanner(), convolver: ctx.createConvolver(), shaper: ctx.createWaveShaper(), splitter: ctx.createChannelSplitter(4), merger: ctx.createChannelMerger(3),
    script: ctx.createScriptProcessor(256, 3, 2), destination: ctx.destination,
  };
  const settings = [['channelCount', [0, 1, 2, 3, 33]], ['channelCountMode', ['max', 'clamped-max', 'explicit', 'bogus']], ['channelInterpretation', ['speakers', 'discrete', 'bogus']]];
  for (const [n, x] of Object.entries(nodes)) {
    const r = [x.numberOfInputs, x.numberOfOutputs, x.channelCount, x.channelCountMode, x.channelInterpretation];
    for (const [p, vals] of settings) for (const v of vals) {
      const was = x[p];
      r.push(p + '=' + v + ':' + t(() => { x[p] = v; }) + '>' + x[p]);
      try { x[p] = was; } catch (e) {}
    }
    out.push(n + ' ' + r.join(' '));
  }
  const params = { gain: ['gain'], osc: ['frequency', 'detune'], buffer: ['playbackRate', 'detune'], constant: ['offset'], biquad: ['frequency', 'detune', 'Q', 'gain'], delay: ['delayTime'], compressor: ['threshold', 'knee', 'ratio', 'attack', 'release'], stereo: ['pan'], panner: ['positionX', 'orientationX'] };
  for (const [n, ps] of Object.entries(params)) for (const p of ps) {
    const a = nodes[n][p];
    out.push(n + '.' + p + ' ' + [a.value, a.defaultValue, a.minValue, a.maxValue, a.automationRate, t(() => { a.automationRate = a.automationRate === 'a-rate' ? 'k-rate' : 'a-rate'; })].join(' '));
  }
  const l = ctx.listener.positionX;
  out.push('listener.positionX ' + [l.value, l.minValue, l.maxValue, l.automationRate].join(' '));
  out.push('maxChannelCount ' + ctx.destination.maxChannelCount);
  const g = ctx.createGain(), s = ctx.createChannelSplitter(2);
  const checks = (name, ...fs) => out.push(name + ' ' + fs.map(t).join(' '));
  checks('connect', () => s.connect(g, 2), () => g.connect(s, 0, 1), () => g.connect(other.destination), () => g.connect({}), () => { g.connect(s); });
  checks('disconnect', () => g.disconnect(s, 1), () => g.disconnect(s, 0, 5), () => g.disconnect(s, 0, 0), () => g.disconnect(s), () => g.disconnect(3), () => g.disconnect(), () => g.disconnect(g.gain));
  checks('factories', () => ctx.createChannelSplitter(0), () => ctx.createChannelSplitter(33), () => ctx.createChannelMerger(0), () => ctx.createDelay(0), () => ctx.createDelay(180), () => ctx.createDelay(179).delayTime.maxValue,
    () => ctx.createPeriodicWave([0, 1], [0]), () => ctx.createPeriodicWave([0], [0]), () => ctx.createIIRFilter([0], [1]), () => ctx.createIIRFilter([1], [0]), () => ctx.createIIRFilter([], [1]), () => ctx.createIIRFilter(new Array(21).fill(1), [1]));
  checks('options', () => new GainNode(ctx, { channelCount: 0 }), () => new GainNode(ctx, { channelCount: 1, channelCountMode: 'explicit' }).channelCount, () => new StereoPannerNode(ctx, { channelCount: 3 }), () => new ConvolverNode(ctx, { channelCountMode: 'max' }), () => new ChannelMergerNode(ctx, { channelCount: 2 }),
    () => new BiquadFilterNode(ctx, { frequency: 5 }).frequency.defaultValue, () => new WaveShaperNode(ctx, { curve: [0, 1, 2] }).curve.length, () => new PannerNode(ctx, { refDistance: 3, distanceModel: 'linear' }).refDistance);
  const panner = (p, v) => () => { const n = ctx.createPanner(); n[p] = v; return n[p]; };
  checks('panner', panner('refDistance', -1), panner('maxDistance', 0), panner('rolloffFactor', -1), panner('coneOuterGain', 2), panner('panningModel', 'x'), panner('distanceModel', 'x'), panner('coneInnerAngle', 90));
  checks('buffers', () => { const w = ctx.createWaveShaper(); w.curve = [1]; }, () => { const w = ctx.createWaveShaper(); w.curve = new Float32Array(1); }, () => { const c = ctx.createConvolver(); c.buffer = ctx.createBuffer(3, 1, 48000); }, () => { const c = ctx.createConvolver(); c.buffer = ctx.createBuffer(1, 1, 44100); });
  const auto = f => () => { f(ctx.createGain().gain); };
  checks('automation', auto(p => p.setValueAtTime(1, -1)), auto(p => p.setTargetAtTime(1, 0, -1)), auto(p => p.setValueCurveAtTime([1], 0, 1)), auto(p => p.setValueCurveAtTime([1, 2], 0, 0)), auto(p => p.exponentialRampToValueAtTime(0, 1)),
    auto(p => { p.setValueCurveAtTime([1, 2], 0, 1); p.setValueAtTime(1, 0.5); }), auto(p => { p.setValueAtTime(1, 0.5); p.setValueCurveAtTime([1, 2], 0, 1); }), auto(p => { p.setValueCurveAtTime([1, 2], 0, 1); p.setValueAtTime(1, 1); }),
    auto(p => { p.setValueCurveAtTime([1, 2], 0, 1); p.cancelScheduledValues(0.5); p.setValueAtTime(1, 0.5); }), () => { const p = ctx.createGain().gain; p.value = 0.1; return p.value; });
  const f = new Float32Array([0, 100, 350, 1000, 24000, 30000]), m = new Float32Array(6), ph = new Float32Array(6);
  // Rounded; -0 and 0 are the same.
  const list = a => Array.from(a, v => (Math.round(v * 1e4) / 1e4 + 0).toString()).join();
  const response = (name, node) => { node.getFrequencyResponse(f, m, ph); out.push('response ' + name + ' ' + list(m) + ' ' + list(ph)); };
  for (const type of ['lowpass', 'highpass', 'bandpass', 'lowshelf', 'highshelf', 'peaking', 'notch', 'allpass']) {
    const b = ctx.createBiquadFilter();
    b.type = type; b.gain.value = 6; b.Q.value = 2; b.detune.value = 100;
    response(type, b);
  }
  response('iir', ctx.createIIRFilter([0.5, 0.2], [1, -0.3]));
  checks('response errors', () => nodes.biquad.getFrequencyResponse(f, new Float32Array(2), ph));
  return out.join('\n');
})()
