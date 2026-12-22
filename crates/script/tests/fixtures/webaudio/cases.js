// OfflineAudioContext cases rendered by Chrome (the reference in
// `chrome.txt`) and by Lumen (`tests/webaudio_chrome.rs`). Every case
// resolves to a list of Float32Arrays; input signals come from an integer
// generator, so both engines start from the same samples.
globalThis.AUDIO_CASES = (() => {
  const cases = [];
  const add = (name, run) => cases.push([name, run]);
  const RATE = 48000;
  const noise = (seed, n) => {
    const out = new Float32Array(n);
    let s = (seed * 2654435761) >>> 0 || 1, low = 0;
    for (let i = 0; i < n; i++) {
      s = (Math.imul(s, 1664525) + 1013904223) >>> 0;
      low += ((s >>> 8) / 8388608 - 1 - low) / 4;
      out[i] = low;
    }
    return out;
  };
  const buffer = (ctx, channels, length = 4096, rate = RATE, seed = 1) => {
    const b = ctx.createBuffer(channels, length, rate);
    for (let c = 0; c < channels; c++) b.getChannelData(c).set(noise(seed * 31 + c + 1, length));
    return b;
  };
  const source = (ctx, channels, opts = {}) => {
    const s = ctx.createBufferSource();
    s.buffer = buffer(ctx, channels, opts.length, opts.rate, opts.seed);
    s.start(opts.when || 0);
    return s;
  };
  const render = async (channels, length, build, rate = RATE) => {
    const ctx = new OfflineAudioContext(channels, length, rate);
    const extra = await build(ctx);
    const b = await ctx.startRendering();
    const out = [];
    for (let c = 0; c < b.numberOfChannels; c++) out.push(b.getChannelData(c));
    return typeof extra === 'function' ? out.concat(extra()) : out;
  };
  const through = (name, channels, length, input, make) => add(name, () => render(channels, length, ctx => {
    const n = make(ctx);
    source(ctx, input).connect(n);
    n.connect(ctx.destination);
  }));

  // -- channel mixing ------------------------------------------------------
  for (const interp of ['speakers', 'discrete'])
    for (const src of [1, 2, 3, 4, 5, 6, 8])
      for (const dst of [1, 2, 3, 4, 5, 6, 8])
        add(`mix ${src}>${dst} ${interp}`, () => render(dst, 256, ctx => {
          ctx.destination.channelInterpretation = interp;
          source(ctx, src).connect(ctx.destination);
        }));
  for (const mode of ['max', 'clamped-max', 'explicit'])
    for (const interp of ['speakers', 'discrete'])
      for (const count of [1, 2, 4, 6])
        for (const src of [1, 2, 4, 6])
          add(`gain ${mode} ${interp} count${count} src${src}`, () => render(6, 256, ctx => {
            const g = ctx.createGain();
            g.channelCount = count; g.channelCountMode = mode; g.channelInterpretation = interp;
            ctx.destination.channelInterpretation = 'discrete';
            source(ctx, src).connect(g);
            source(ctx, 1, { seed: 7 }).connect(g);
            g.connect(ctx.destination);
          }));
  for (const src of [1, 2, 6])
    for (const outs of [2, 6])
      add(`split${outs} src${src} reversed merge`, () => render(6, 256, ctx => {
        const s = ctx.createChannelSplitter(outs), m = ctx.createChannelMerger(outs);
        ctx.destination.channelInterpretation = 'discrete';
        source(ctx, src).connect(s);
        for (let c = 0; c < outs; c++) s.connect(m, c, outs - 1 - c);
        m.connect(ctx.destination);
      }));
  add('merger 8 inputs', () => render(8, 256, ctx => {
    const m = ctx.createChannelMerger(8);
    for (let c = 0; c < 8; c += 3) source(ctx, 1, { seed: c + 2 }).connect(m, 0, c);
    source(ctx, 2, { seed: 9 }).connect(m, 0, 1);
    m.connect(ctx.destination);
  }));
  add('two sources into one merger input', () => render(2, 256, ctx => {
    const m = ctx.createChannelMerger(2);
    source(ctx, 1).connect(m, 0, 0);
    source(ctx, 2, { seed: 5 }).connect(m, 0, 0);
    m.connect(ctx.destination);
  }));
  add('splitter fan out', () => render(2, 256, ctx => {
    const s = ctx.createChannelSplitter(4), g = ctx.createGain();
    source(ctx, 4).connect(s);
    s.connect(g, 2); s.connect(g, 3); s.connect(ctx.destination, 0);
    g.connect(ctx.destination);
  }));
  add('disconnect one output', () => render(2, 256, ctx => {
    const s = ctx.createChannelSplitter(2), m = ctx.createChannelMerger(2);
    source(ctx, 2).connect(s);
    s.connect(m, 0, 0); s.connect(m, 1, 1); s.connect(m, 0, 1);
    s.disconnect(m, 0, 1); s.disconnect(m, 0, 0);
    m.connect(ctx.destination);
  }));
  add('connect twice counts once', () => render(1, 256, ctx => {
    const s = source(ctx, 1);
    s.connect(ctx.destination); s.connect(ctx.destination);
  }));
  add('mono source joins a finished stereo source', () => render(2, 1024, ctx => {
    const g = ctx.createGain();
    source(ctx, 2, { length: 200 }).connect(g);
    source(ctx, 1, { seed: 4 }).connect(g);
    g.connect(ctx.destination);
  }));

  // -- sources ---------------------------------------------------------------
  for (const type of ['sine', 'square', 'sawtooth', 'triangle'])
    for (const freq of [55, 440, 3000, 15000])
      add(`osc ${type} ${freq}`, () => render(1, 1024, ctx => {
        const o = ctx.createOscillator();
        o.type = type; o.frequency.value = freq;
        o.connect(ctx.destination); o.start();
      }));
  add('osc detune', () => render(1, 1024, ctx => {
    const o = ctx.createOscillator();
    o.detune.value = 350; o.type = 'square'; o.connect(ctx.destination); o.start(); o.stop(0.015);
  }));
  add('osc sub-sample start', () => render(1, 512, ctx => {
    const o = ctx.createOscillator();
    o.frequency.value = 1000; o.connect(ctx.destination); o.start(100.4 / RATE); o.stop(400.6 / RATE);
  }));
  add('osc frequency ramp', () => render(1, 2048, ctx => {
    const o = ctx.createOscillator();
    o.type = 'sawtooth'; o.frequency.setValueAtTime(100, 0); o.frequency.exponentialRampToValueAtTime(8000, 0.04);
    o.connect(ctx.destination); o.start();
  }));
  add('osc fm', () => render(1, 2048, ctx => {
    const o = ctx.createOscillator(), m = ctx.createOscillator(), g = ctx.createGain();
    m.frequency.value = 220; g.gain.value = 300; m.connect(g).connect(o.frequency);
    o.connect(ctx.destination); o.start(); m.start();
  }));
  for (const plain of [false, true])
    add(`periodic wave${plain ? ' unnormalized' : ''}`, () => render(1, 1024, ctx => {
      const o = ctx.createOscillator();
      o.setPeriodicWave(ctx.createPeriodicWave(new Float32Array([0, 0.5, 0, 0.25]), new Float32Array([0, 1, 0.3, 0]), { disableNormalization: plain }));
      o.frequency.value = 700; o.connect(ctx.destination); o.start();
    }));
  add('osc 24000 Hz context', () => render(1, 512, ctx => {
    const o = ctx.createOscillator(); o.type = 'square'; o.connect(ctx.destination); o.start();
  }, 24000));
  add('osc 96000 Hz context', () => render(1, 512, ctx => {
    const o = ctx.createOscillator(); o.type = 'triangle'; o.connect(ctx.destination); o.start();
  }, 96000));
  const play = (name, set, start = [0], length = 1024) => add(`buffer ${name}`, () => render(2, length, ctx => {
    const s = ctx.createBufferSource();
    s.buffer = buffer(ctx, 2, 600);
    set(s); s.connect(ctx.destination); s.start(...start);
  }));
  play('plain', () => {});
  play('rate 1.5', s => { s.playbackRate.value = 1.5; });
  play('rate 0.3', s => { s.playbackRate.value = 0.3; });
  play('detune -700', s => { s.detune.value = -700; });
  play('offset duration', () => {}, [0.002, 0.003, 0.004]);
  play('sub-sample start', () => {}, [10.3 / RATE]);
  play('sub-sample offset', () => {}, [0, 10.7 / RATE]);
  play('loop', s => { s.loop = true; });
  play('loop points', s => { s.loop = true; s.loopStart = 100 / RATE; s.loopEnd = 250.5 / RATE; });
  play('loop rate 0.7', s => { s.loop = true; s.loopStart = 50 / RATE; s.loopEnd = 210 / RATE; s.playbackRate.value = 0.7; });
  play('loop duration', s => { s.loop = true; }, [0, 0, 0.015]);
  play('backwards', s => { s.playbackRate.value = -1; }, [0, 0.01]);
  play('rate ramp', s => { s.playbackRate.setValueAtTime(0.5, 0); s.playbackRate.linearRampToValueAtTime(2, 0.02); });
  play('rate modulated', s => { const o = s.context.createOscillator(); o.frequency.value = 90; o.connect(s.playbackRate); o.start(); });
  add('buffer 44100', () => render(1, 1024, ctx => { source(ctx, 1, { rate: 44100, length: 700 }).connect(ctx.destination); }));
  add('buffer stop', () => render(1, 512, ctx => { const s = source(ctx, 1); s.stop(300.2 / RATE); s.connect(ctx.destination); }));

  // -- automation --------------------------------------------------------------
  const auto = (name, set, length = 2048, init) => add(`param ${name}`, () => render(1, length, ctx => {
    const c = ctx.createConstantSource();
    if (init !== undefined) c.offset.value = init;
    set(c.offset, ctx); c.connect(ctx.destination); c.start();
  }));
  auto('set value', p => { p.setValueAtTime(0.5, 200.5 / RATE); p.setValueAtTime(-0.25, 900 / RATE); });
  auto('linear', p => { p.setValueAtTime(0, 0.001); p.linearRampToValueAtTime(1, 0.02); });
  auto('linear without start', p => { p.linearRampToValueAtTime(0.1, 0.02); });
  auto('linear after value', p => { p.linearRampToValueAtTime(2, 0.03); }, 2048, 0.5);
  auto('exponential', p => { p.setValueAtTime(0.01, 0); p.exponentialRampToValueAtTime(1, 0.025); });
  auto('exponential sign change', p => { p.setValueAtTime(-1, 0); p.exponentialRampToValueAtTime(1, 0.025); });
  auto('target', p => { p.setTargetAtTime(0.2, 0.005, 0.004); });
  auto('target converges', p => { p.setTargetAtTime(0, 0.001, 0.001); });
  auto('target then ramp', p => { p.setTargetAtTime(0, 0.002, 0.01); p.linearRampToValueAtTime(1, 0.03); });
  auto('zero time constant', p => { p.setTargetAtTime(0.3, 0.01, 0); });
  auto('curve', p => { p.setValueCurveAtTime(new Float32Array([0, 1, 0.25, -0.5, 0.75]), 0.004, 0.02); });
  auto('curve then ramp', p => { p.setValueCurveAtTime(new Float32Array([0, 1, 0.5]), 0, 0.01); p.linearRampToValueAtTime(-1, 0.03); });
  auto('cancel', p => { p.setValueAtTime(0, 0); p.linearRampToValueAtTime(1, 0.02); p.cancelScheduledValues(0.01); });
  auto('cancel and hold ramp', p => { p.setValueAtTime(0, 0); p.linearRampToValueAtTime(1, 0.02); p.cancelAndHoldAtTime(0.0101); });
  auto('cancel and hold target', p => { p.setTargetAtTime(0, 0, 0.01); p.cancelAndHoldAtTime(0.0101); });
  auto('cancel and hold curve', p => { p.setValueCurveAtTime(new Float32Array([0, 1, 0]), 0, 0.02); p.cancelAndHoldAtTime(0.0077); });
  auto('k-rate ramp', p => { p.automationRate = 'k-rate'; p.setValueAtTime(0, 0); p.linearRampToValueAtTime(1, 0.02); });
  auto('modulated by stereo', (p, ctx) => { source(ctx, 2).connect(p); });
  auto('modulated by six channels', (p, ctx) => { source(ctx, 6).connect(p); });
  auto('modulated k-rate', (p, ctx) => { p.automationRate = 'k-rate'; source(ctx, 1).connect(p); });
  add('gain ramp stereo', () => render(2, 2048, ctx => {
    const g = ctx.createGain(); g.gain.setValueAtTime(0, 0); g.gain.linearRampToValueAtTime(1, 0.03);
    source(ctx, 2).connect(g).connect(ctx.destination);
  }));

  // -- processing nodes --------------------------------------------------------
  for (const type of ['lowpass', 'highpass', 'bandpass', 'lowshelf', 'highshelf', 'peaking', 'notch', 'allpass'])
    for (const src of [1, 2, 6])
      through(`biquad ${type} src${src}`, 6, 1024, src, ctx => {
        const f = ctx.createBiquadFilter();
        ctx.destination.channelInterpretation = 'discrete';
        f.type = type; f.frequency.value = 1200; f.Q.value = 3; f.gain.value = 6;
        return f;
      });
  through('biquad detune', 1, 1024, 1, ctx => { const f = ctx.createBiquadFilter(); f.detune.value = 900; return f; });
  through('biquad frequency 0', 1, 256, 1, ctx => { const f = ctx.createBiquadFilter(); f.frequency.value = 0; return f; });
  through('biquad frequency nyquist', 1, 256, 1, ctx => { const f = ctx.createBiquadFilter(); f.frequency.value = RATE / 2; return f; });
  through('biquad sweep', 2, 2048, 2, ctx => {
    const f = ctx.createBiquadFilter(); f.Q.value = 5;
    f.frequency.setValueAtTime(200, 0); f.frequency.exponentialRampToValueAtTime(9000, 0.04); return f;
  });
  through('biquad modulated', 1, 2048, 1, ctx => {
    const f = ctx.createBiquadFilter(), o = ctx.createOscillator(), g = ctx.createGain();
    g.gain.value = 250; o.connect(g).connect(f.frequency); o.start(); return f;
  });
  for (const src of [1, 2, 4])
    through(`iir src${src}`, 4, 1024, src, ctx => ctx.createIIRFilter([0.1, 0.25, 0.1], [2, -1.6, 0.7, 0.05]));
  for (const src of [1, 2, 6])
    through(`delay src${src}`, 6, 1024, src, ctx => {
      ctx.destination.channelInterpretation = 'discrete';
      const d = ctx.createDelay(0.1); d.delayTime.value = 0.0051; return d;
    });
  through('delay k-rate', 1, 1024, 1, ctx => { const d = ctx.createDelay(); d.delayTime.automationRate = 'k-rate'; d.delayTime.value = 0.00333; return d; });
  through('delay automated', 1, 2048, 1, ctx => { const d = ctx.createDelay(0.05); d.delayTime.setValueAtTime(0.001, 0); d.delayTime.linearRampToValueAtTime(0.02, 0.04); return d; });
  add('delay feedback', () => render(1, 4096, ctx => {
    const d = ctx.createDelay(0.1), g = ctx.createGain(), s = source(ctx, 1, { length: 500 });
    d.delayTime.value = 0.01; g.gain.value = 0.6;
    s.connect(d); d.connect(g).connect(d); d.connect(ctx.destination);
  }));
  const curve = new Float32Array([-0.8, -0.7, -0.2, 0, 0.35, 0.9, 1]);
  for (const over of ['none', '2x', '4x'])
    for (const src of [1, 2, 4])
      through(`shaper ${over} src${src}`, 4, 1024, src, ctx => {
        const w = ctx.createWaveShaper(); w.curve = curve; w.oversample = over; return w;
      });
  through('shaper one point', 1, 256, 1, ctx => { const w = ctx.createWaveShaper(); w.curve = new Float32Array([0.4, 0.4]); return w; });
  through('shaper no curve', 2, 256, 2, ctx => ctx.createWaveShaper());
  add('shaper overdriven', () => render(1, 512, ctx => {
    const w = ctx.createWaveShaper(), g = ctx.createGain(); w.curve = curve; g.gain.value = 5;
    source(ctx, 1).connect(g).connect(w).connect(ctx.destination);
  }));
  for (const src of [1, 2])
    for (const ir of [1, 2, 4])
      for (const normalize of [true, false])
        through(`convolver src${src} ir${ir}${normalize ? '' : ' raw'}`, 2, 2048, src, ctx => {
          const c = ctx.createConvolver(); c.normalize = normalize; c.buffer = buffer(ctx, ir, 700, RATE, 11); return c;
        });
  through('convolver long', 1, 8192, 1, ctx => { const c = ctx.createConvolver(); c.buffer = buffer(ctx, 1, 5000, RATE, 12); return c; });
  through('convolver no buffer', 1, 256, 1, ctx => ctx.createConvolver());
  for (const src of [1, 2, 6])
    through(`compressor src${src}`, 2, 4096, src, ctx => {
      const c = ctx.createDynamicsCompressor(); return c;
    });
  through('compressor hard', 2, 4096, 2, ctx => {
    const c = ctx.createDynamicsCompressor();
    c.threshold.value = -50; c.knee.value = 0; c.ratio.value = 20; c.attack.value = 0; c.release.value = 0.05; return c;
  });
  add('compressor reduction', () => render(1, 4096, ctx => {
    const c = ctx.createDynamicsCompressor(); c.threshold.value = -60;
    source(ctx, 1).connect(c).connect(ctx.destination);
    return () => [new Float32Array([c.reduction])];
  }));
  for (const src of [1, 2])
    for (const pan of [-1, -0.3, 0, 0.6, 1])
      through(`stereo pan ${pan} src${src}`, 2, 256, src, ctx => { const p = ctx.createStereoPanner(); p.pan.value = pan; return p; });
  for (const src of [1, 2])
    through(`stereo pan ramp src${src}`, 2, 1024, src, ctx => { const p = ctx.createStereoPanner(); p.pan.setValueAtTime(-1, 0); p.pan.linearRampToValueAtTime(1, 0.02); return p; });
  const panner = (name, set, src = 1) => through(`panner ${name} src${src}`, 2, 1024, src, ctx => { const p = ctx.createPanner(); set(p, ctx); return p; });
  for (const src of [1, 2]) {
    panner('origin', () => {}, src);
    panner('right', p => { p.positionX.value = 3; p.positionZ.value = -1; }, src);
    panner('behind left', p => { p.positionX.value = -2; p.positionY.value = 1; p.positionZ.value = 4; }, src);
    panner('moving', p => { p.positionX.setValueAtTime(-4, 0); p.positionX.linearRampToValueAtTime(4, 0.02); p.positionZ.value = -1; }, src);
  }
  for (const model of ['linear', 'inverse', 'exponential'])
    panner(`distance ${model}`, p => { p.distanceModel = model; p.refDistance = 2; p.maxDistance = 20; p.rolloffFactor = 0.8; p.positionX.value = 5; p.positionZ.value = 3; });
  panner('cone', p => { p.coneInnerAngle = 40; p.coneOuterAngle = 160; p.coneOuterGain = 0.2; p.positionX.value = 1; p.positionZ.value = -2; p.orientationX.value = 0; p.orientationZ.value = 1; });
  panner('listener moved', (p, ctx) => {
    const l = ctx.listener; l.positionX.value = 2; l.forwardX.value = 1; l.forwardZ.value = 0;
    p.positionX.value = 3; p.positionZ.value = -2;
  });
  panner('listener ramp', (p, ctx) => {
    const l = ctx.listener; l.positionX.setValueAtTime(-3, 0); l.positionX.linearRampToValueAtTime(3, 0.02);
    p.positionZ.value = -1;
  });
  panner('HRTF', p => { p.panningModel = 'HRTF'; p.positionX.value = 2; p.positionZ.value = -1; });
  for (const src of [1, 2, 6])
    add(`analyser src${src}`, () => render(1, 4096, ctx => {
      const a = ctx.createAnalyser(); a.fftSize = 512; a.smoothingTimeConstant = 0.3;
      source(ctx, src).connect(a).connect(ctx.destination);
      return () => {
        const f = new Float32Array(256), t = new Float32Array(512), fb = new Uint8Array(256), tb = new Uint8Array(512);
        a.getFloatTimeDomainData(t); a.getByteTimeDomainData(tb); a.getFloatFrequencyData(f); a.getByteFrequencyData(fb);
        // Decibels as linear magnitudes: the tolerance is absolute.
        return [t, Float32Array.from(tb), f.map(v => 10 ** (v / 20)), Float32Array.from(fb)];
      };
    }));
  add('analyser keeps channels', () => render(4, 256, ctx => { source(ctx, 4).connect(ctx.createAnalyser()).connect(ctx.destination); return undefined; }));
  add('filter chain stereo', () => render(2, 4096, ctx => {
    const f = ctx.createBiquadFilter(), d = ctx.createDelay(), g = ctx.createGain(), p = ctx.createStereoPanner();
    f.frequency.value = 3000; d.delayTime.value = 0.003; g.gain.value = 0.4; p.pan.value = 0.25;
    const s = source(ctx, 2); s.connect(f).connect(p).connect(ctx.destination); s.connect(d).connect(g).connect(ctx.destination);
  }));

  // -- script processors and worklets --------------------------------------------
  for (const [src, ins, outs] of [[1, 1, 1], [2, 1, 2], [1, 2, 2], [6, 2, 1], [2, 4, 4]])
    add(`script processor src${src} in${ins} out${outs}`, () => render(4, 1024, ctx => {
      const n = ctx.createScriptProcessor(256, ins, outs);
      ctx.destination.channelInterpretation = 'discrete';
      n.onaudioprocess = e => {
        for (let c = 0; c < outs; c++) {
          const i = e.inputBuffer.getChannelData(c % ins), o = e.outputBuffer.getChannelData(c);
          for (let k = 0; k < i.length; k++) o[k] = i[k] * (c + 1);
        }
      };
      source(ctx, src).connect(n); n.connect(ctx.destination);
    }));
  // `pass` copies its first input and reports the channel counts of all
  // inputs and outputs of selected quanta through its port.
  const MODULE = `registerProcessor('pass', class extends AudioWorkletProcessor {
    static get parameterDescriptors() { return [{ name: 'amp', defaultValue: 1 }]; }
    constructor() { super(); this.q = 0; this.seen = []; }
    process(inputs, outputs, { amp }) {
      const o = outputs[0], i = inputs[0] || [];
      for (let c = 0; c < o.length; c++) for (let k = 0; k < 128; k++) o[c][k] = (i[c] ? i[c][k] : 0.125) * (amp.length > 1 ? amp[k] : amp[0]);
      for (const b of inputs) this.seen.push(b.length);
      for (const b of outputs) this.seen.push(b.length);
      this.seen.push(amp.length);
      if (++this.q === 8) this.port.postMessage(this.seen);
      return true;
    }
  });`;
  const worklet = (name, build, channels = 6) => add(`worklet ${name}`, async () => {
    const ctx = new OfflineAudioContext(channels, 1024, RATE);
    ctx.destination.channelInterpretation = 'discrete';
    await ctx.audioWorklet.addModule(URL.createObjectURL(new Blob([MODULE], { type: 'text/javascript' })));
    const node = build(ctx, o => new AudioWorkletNode(ctx, 'pass', o));
    const seen = new Promise(r => { node.port.onmessage = e => r(Float32Array.from(e.data)); });
    const b = await ctx.startRendering();
    const out = [];
    for (let c = 0; c < channels; c++) out.push(b.getChannelData(c));
    return [...out, await seen];
  });
  const wire = (ctx, node, src) => { if (src) source(ctx, src).connect(node); if (node.numberOfOutputs) node.connect(ctx.destination); return node; };
  for (const src of [0, 1, 2, 4, 6]) worklet(`src${src}`, (ctx, make) => wire(ctx, make(), src));
  worklet('mono through gain', (ctx, make) => { const n = make(), g = ctx.createGain(); source(ctx, 1).connect(g).connect(n).connect(ctx.destination); return n; });
  worklet('mono and stereo sources', (ctx, make) => { const n = make(); source(ctx, 1).connect(n); source(ctx, 2, { seed: 3 }).connect(n); n.connect(ctx.destination); return n; });
  worklet('explicit 1', (ctx, make) => wire(ctx, make({ channelCount: 1, channelCountMode: 'explicit' }), 2));
  worklet('clamped 2', (ctx, make) => wire(ctx, make({ channelCount: 2, channelCountMode: 'clamped-max' }), 6));
  worklet('explicit unconnected', (ctx, make) => wire(ctx, make({ channelCount: 3, channelCountMode: 'explicit' }), 0));
  worklet('output count 3', (ctx, make) => wire(ctx, make({ outputChannelCount: [3] }), 2));
  worklet('two inputs two outputs', (ctx, make) => {
    const n = make({ numberOfInputs: 2, numberOfOutputs: 2, outputChannelCount: [2, 1] });
    source(ctx, 1).connect(n, 0, 0); source(ctx, 4).connect(n, 0, 1); n.connect(ctx.destination, 0); return n;
  });
  worklet('input ends', (ctx, make) => { const n = make(); source(ctx, 2, { length: 300 }).connect(n); n.connect(ctx.destination); return n; });
  worklet('param ramp', (ctx, make) => { const n = make(), p = n.parameters.get('amp'); p.setValueAtTime(0, 0); p.linearRampToValueAtTime(1, 0.01); return wire(ctx, n, 1); });

  // -- found with random graphs --------------------------------------------
  for (const rate of ['a-rate', 'k-rate']) {
    add(`late source automation ${rate}`, () => render(1, 1024, ctx => {
      const c = ctx.createConstantSource();
      c.offset.setValueAtTime(1, 0); c.offset.linearRampToValueAtTime(-1, 0.02); c.offset.automationRate = rate;
      c.start(0.0071); c.connect(ctx.destination);
    }));
    for (const channels of [1, 2, 4]) add(`delay target ${rate} ${channels}`, () => render(4, 1536, ctx => {
      const d = ctx.createDelay(0.1);
      d.delayTime.setTargetAtTime(0.01, 0.004, 0.006); d.delayTime.automationRate = rate;
      source(ctx, channels).connect(d).connect(ctx.destination);
      ctx.destination.channelInterpretation = 'discrete';
    }));
    for (const param of ['frequency', 'detune']) add(`osc ${param} target ${rate}`, () => render(1, 1536, ctx => {
      const o = ctx.createOscillator();
      o.type = 'triangle';
      o[param].setTargetAtTime(3000, 0.004, 0.01); o[param].automationRate = rate;
      o.start(); o.connect(ctx.destination);
    }));
  }
  for (const rate of [32000, 48000]) add(`buffer ${rate} in 22050 at half speed`, () => render(2, 3072, ctx => {
    const s = source(ctx, 2, { rate, length: 1800 });
    s.playbackRate.value = 0.5; s.connect(ctx.destination);
  }, 22050));
  for (const response of [1, 2, 4]) add(`convolver ${response} stereo then mono`, () => render(2, 2048, ctx => {
    const v = ctx.createConvolver();
    v.buffer = buffer(ctx, response, 900, RATE, 5);
    source(ctx, 2, { length: 500 }).connect(v); source(ctx, 1, { seed: 4 }).connect(v);
    v.connect(ctx.destination);
  }));
  for (const several of [false, true]) add(`shaper offset after ${several ? 'two sources' : 'one source'} ended`, () => render(1, 1024, ctx => {
    const w = ctx.createWaveShaper();
    w.curve = new Float32Array([-0.9, -0.5]);
    source(ctx, 1, { length: 300 }).connect(w); if (several) source(ctx, 1, { length: 200, seed: 2 }).connect(w);
    w.connect(ctx.destination);
  }));
  return cases;
})();
