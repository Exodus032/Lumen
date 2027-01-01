//! Web Audio over the real render engine (`lumen-media`): ScriptProcessor
//! `audioprocess` events and AudioWorklet processors in offline renders, and
//! `decodeAudioData` of Ogg Vorbis.

mod support;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use lumen_common::EngineServices;
use lumen_common::fakes::MapFetcher;
use lumen_common::script::ScriptService;
use lumen_script::ScriptEngine;
use support::*;

/// [`fixture`] whose media service is the real engine (Web Audio included).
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
        pocket: pocket(),
    }
}

fn wait_for(f: &mut Fixture, prefix: &str) -> String {
    let found = f.pump_until(Duration::from_secs(20), |f| {
        f.host.borrow().logs().iter().any(|l| l.starts_with(prefix))
    });
    let logs = f.host.borrow().logs();
    assert!(found, "no '{prefix}' log: {logs:?} {:?}", f.errors());
    logs.into_iter().find(|l| l.starts_with(prefix)).unwrap()
}

/// A ScriptProcessor inverting its input: the offline render is the
/// oscillator, inverted and delayed by one buffer (the block the handler
/// filled plays during the next one, as in Chrome).
#[test]
fn script_processor_inverts_input_offline() {
    let mut f = audio_fixture();
    f.run(
        r#"const render = withScript => {
             const ctx = new OfflineAudioContext(1, 4096, 48000);
             const osc = ctx.createOscillator();
             osc.frequency.value = 440;
             let events = 0, first = -1, ok = true;
             if (withScript) {
               const sp = ctx.createScriptProcessor(256, 1, 1);
               sp.addEventListener('audioprocess', e => {
                 if (!(e instanceof AudioProcessingEvent) || e.inputBuffer.length !== 256) ok = false;
                 if (first < 0) first = e.playbackTime;
                 events++;
               });
               sp.onaudioprocess = e => {
                 const i = e.inputBuffer.getChannelData(0), o = e.outputBuffer.getChannelData(0);
                 for (let n = 0; n < i.length; n++) o[n] = -i[n];
               };
               osc.connect(sp); sp.connect(ctx.destination);
             } else osc.connect(ctx.destination);
             osc.start();
             return ctx.startRendering().then(b => ({ data: b.getChannelData(0), events, first, ok }));
           };
           Promise.all([render(false), render(true)]).then(([ref, sp]) => {
             let silent = true, inverted = true;
             for (let n = 0; n < 512; n++) if (sp.data[n] !== 0) silent = false;
             for (let n = 512; n < 4096; n++) if (Math.abs(sp.data[n] + ref.data[n - 512]) > 1e-6) inverted = false;
             const loud = ref.data.some(v => Math.abs(v) > 0.5);
             console.log(`script ${silent} ${inverted} ${loud} ${sp.events} ${sp.ok} ${sp.first.toFixed(6)}`);
           }, e => console.log('script failed ' + e));
        "#,
    );
    let line = wait_for(&mut f, "script ");
    // 16 blocks of 256 frames; Chrome plays a block's output two blocks later.
    assert_eq!(
        line,
        "script true true true 16 true 0.008000",
        "{:?}",
        f.errors()
    );
}

/// AudioWorklet: a module registers a sine source and a gain processor
/// with an AudioParam; the offline render is the gained sine (no added
/// latency offline), parameters and ports work.
#[test]
fn audio_worklet_processors_render_offline() {
    let mut f = audio_fixture();
    f.run(
        r#"const src = `
             registerProcessor('sine-proc', class extends AudioWorkletProcessor {
               process(inputs, outputs) {
                 for (let i = 0; i < 128; i++) {
                   const v = Math.sin(2 * Math.PI * 440 * (currentFrame + i) / sampleRate);
                   for (const ch of outputs[0]) ch[i] = v;
                 }
                 return true;
               }
             });
             registerProcessor('gain-proc', class extends AudioWorkletProcessor {
               static get parameterDescriptors() { return [{ name: 'gain', defaultValue: 0.5, minValue: 0, maxValue: 1 }]; }
               constructor(options) {
                 super();
                 this.tag = options.processorOptions.tag;
                 this.port.onmessage = e => this.port.postMessage('pong ' + e.data + ' ' + this.tag + ' ' + sampleRate + ' ' + typeof setTimeout + ' ' + typeof postMessage);
               }
               process(inputs, outputs, parameters) {
                 const g = parameters.gain, input = inputs[0], output = outputs[0];
                 for (let c = 0; c < output.length; c++)
                   for (let i = 0; i < 128; i++) output[c][i] = (input[c] ? input[c][i] : 0) * (g.length > 1 ? g[i] : g[0]);
                 return true;
               }
             });`;
           const ctx = new OfflineAudioContext(1, 1024, 48000);
           const url = URL.createObjectURL(new Blob([src], { type: 'text/javascript' }));
           let gain;
           ctx.audioWorklet.addModule(url).then(() => {
             let unknown = '';
             try { new AudioWorkletNode(ctx, 'nope'); } catch (e) { unknown = e.name; }
             const sine = new AudioWorkletNode(ctx, 'sine-proc');
             gain = new AudioWorkletNode(ctx, 'gain-proc', { processorOptions: { tag: 'x' } });
             const p = gain.parameters.get('gain');
             console.log(`params ${gain.parameters.size} ${p.defaultValue} ${p.value} ${unknown} ${typeof registerProcessor} ${gain.port instanceof MessagePort}`);
             p.value = 0.25;
             sine.connect(gain).connect(ctx.destination);
             gain.port.onmessage = e => console.log(e.data);
             gain.port.postMessage('ping');
             return ctx.startRendering();
           }).then(b => {
             const d = b.getChannelData(0);
             let err = 0;
             for (let i = 0; i < d.length; i++) err = Math.max(err, Math.abs(d[i] - 0.25 * Math.sin(2 * Math.PI * 440 * i / 48000)));
             console.log(`worklet ${err < 1e-5} ${b.length}`);
           }, e => console.log('worklet failed ' + e));
        "#,
    );
    assert_eq!(
        wait_for(&mut f, "params "),
        "params 1 0.5 0.5 InvalidStateError undefined true"
    );
    assert_eq!(
        wait_for(&mut f, "worklet "),
        "worklet true 1024",
        "{:?}",
        f.errors()
    );
    assert_eq!(
        wait_for(&mut f, "pong "),
        "pong ping x 48000 undefined undefined"
    );
}

/// A processor whose `process` throws fires `processorerror` and renders
/// silence instead of hanging the offline render.
#[test]
fn throwing_processor_reports_processorerror() {
    let mut f = audio_fixture();
    f.run(
        r#"const src = `registerProcessor('bad', class extends AudioWorkletProcessor {
             process() { throw new RangeError('boom'); }
           });`;
           const ctx = new OfflineAudioContext(1, 512, 48000);
           ctx.audioWorklet.addModule('data:text/javascript,' + encodeURIComponent(src)).then(() => {
             const node = new AudioWorkletNode(ctx, 'bad');
             node.onprocessorerror = e => console.log('processorerror ' + e.type);
             node.connect(ctx.destination);
             return ctx.startRendering();
           }).then(b => console.log('rendered ' + b.getChannelData(0).every(v => v === 0)));
        "#,
    );
    assert_eq!(wait_for(&mut f, "rendered "), "rendered true");
    assert_eq!(
        wait_for(&mut f, "processorerror "),
        "processorerror processorerror"
    );
}

/// `decodeAudioData` of an Ogg Vorbis file (stereo, 22.05 kHz, 0.5 s).
#[test]
fn decode_audio_data_reads_ogg_vorbis() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../media/tests/fixtures/sine-stereo-22050.ogg");
    let bytes = std::fs::read(&path).expect("fixture");
    let list = bytes
        .iter()
        .map(|b| b.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let mut f = audio_fixture();
    f.run(&format!(
        r#"const bytes = new Uint8Array([{list}]);
           const ctx = new OfflineAudioContext(2, 100, 22050);
           ctx.decodeAudioData(bytes.buffer).then(
             b => console.log(`decoded ${{b.numberOfChannels}} ${{b.sampleRate}} ${{b.length}}`),
             e => console.log('decoded failed ' + e));
        "#
    ));
    assert_eq!(wait_for(&mut f, "decoded "), "decoded 2 22050 11025");
}

/// `inputs[n]` holds the channels that arrive: none without a connection,
/// one for a mono source (also through other nodes), a mix down for an
/// explicit count.
#[test]
fn worklet_inputs_have_the_real_channel_count() {
    let mut f = audio_fixture();
    f.run(
        r#"const src = `registerProcessor('count', class extends AudioWorkletProcessor {
             process(inputs, outputs) { this.port.postMessage(inputs[0].length + '>' + outputs[0].length); return false; }
           });`;
           const url = URL.createObjectURL(new Blob([src], { type: 'text/javascript' }));
           const count = async (channels, options, through) => {
             const ctx = new OfflineAudioContext(2, 256, 48000);
             await ctx.audioWorklet.addModule(url);
             const node = new AudioWorkletNode(ctx, 'count', options);
             const seen = new Promise(r => { node.port.onmessage = e => r(e.data); });
             if (channels) {
               const s = ctx.createBufferSource();
               s.buffer = ctx.createBuffer(channels, 256, 48000);
               for (let c = 0; c < channels; c++) s.buffer.getChannelData(c).fill(0.5);
               s.start();
               if (through) s.connect(ctx.createGain()).connect(ctx.createBiquadFilter()).connect(node);
               s.connect(node);
             }
             node.connect(ctx.destination);
             await ctx.startRendering();
             return seen;
           };
           (async () => {
             const r = [];
             for (const c of [0, 1, 2, 6]) r.push(await count(c));
             r.push(await count(1, {}, true));
             r.push(await count(2, { channelCount: 1, channelCountMode: 'explicit' }));
             r.push(await count(6, { channelCount: 2, channelCountMode: 'clamped-max', outputChannelCount: [3] }));
             console.log('counts ' + r.join(' '));
           })().catch(e => console.log('counts failed ' + e));
        "#,
    );
    assert_eq!(
        wait_for(&mut f, "counts "),
        "counts 0>1 1>1 2>2 6>6 1>1 1>1 2>3",
        "{:?}",
        f.errors()
    );
}

/// Chromium's answers for options, ranges and missing arguments.
#[test]
fn web_audio_checks_its_arguments() {
    let mut f = audio_fixture();
    f.run(
        "globalThis.a = new OfflineAudioContext(1, 128, 44100); \
         globalThis.why = f => { try { return String(f()); } catch (e) { return e.name + ': ' + e.message; } };",
    );
    for (js, want) in [
        ("a.renderQuantumSize", "128"),
        ("new GainNode(a, { gain: .25 }).gain.value", "0.25"),
        (
            "Object.getOwnPropertyNames(a.listener).length + String(a.listener.forwardZ.value)",
            "0-1",
        ),
        (
            "(a.listener.setPosition(1, 2, 3), a.listener.positionY === a.listener.positionY && a.listener.positionY.defaultValue)",
            "0",
        ),
        (
            "new OfflineAudioContext(0, 1, 44100)",
            "NotSupportedError: Failed to construct 'OfflineAudioContext': The number of channels provided (0) is outside the range [1, 32].",
        ),
        (
            "new OfflineAudioContext(1, 0, 44100)",
            "NotSupportedError: Failed to construct 'OfflineAudioContext': The number of frames provided (0) is less than the minimum bound (1).",
        ),
        (
            "new OfflineAudioContext(1, 2)",
            "TypeError: Failed to construct 'OfflineAudioContext': Overload resolution failed.",
        ),
        (
            "new OfflineAudioContext({ length: 5 })",
            "TypeError: Failed to construct 'OfflineAudioContext': Failed to read the 'sampleRate' property from 'OfflineAudioContextOptions': Required member is undefined.",
        ),
        (
            "new AudioContext({ latencyHint: 'foo' })",
            "TypeError: Failed to construct 'AudioContext': Failed to read the 'latencyHint' property from 'AudioContextOptions': The provided value 'foo' is not a valid enum value of type AudioContextLatencyCategory.",
        ),
        (
            "a.createBuffer(1, 1)",
            "TypeError: Failed to execute 'createBuffer' on 'BaseAudioContext': 3 arguments required, but only 2 present.",
        ),
        (
            "a.createDelay(200)",
            "NotSupportedError: Failed to execute 'createDelay' on 'BaseAudioContext': The max delay time provided (200) is outside the range (0, 180).",
        ),
        (
            "new GainNode({})",
            "TypeError: Failed to construct 'GainNode': parameter 1 is not of type 'BaseAudioContext'.",
        ),
        (
            "new OscillatorNode(a, { type: 'x' })",
            "TypeError: Failed to construct 'OscillatorNode': Failed to read the 'type' property from 'OscillatorOptions': The provided value 'x' is not a valid enum value of type OscillatorType.",
        ),
        (
            "a.createAnalyser().minDecibels = -30",
            "IndexSizeError: Failed to set the 'minDecibels' property on 'AnalyserNode': The minDecibels provided (-30) is greater than or equal to the maximum bound (-30).",
        ),
        (
            "a.createAnalyser().smoothingTimeConstant = 2",
            "IndexSizeError: Failed to set the 'smoothingTimeConstant' property on 'AnalyserNode': The smoothing value provided (2) is outside the range [0, 1].",
        ),
        (
            "new PannerNode(a, { refDistance: -1 })",
            "RangeError: Failed to construct 'PannerNode': The refDistance provided (-1) is less than the minimum bound (0).",
        ),
        (
            "a.createOscillator().start(NaN)",
            "TypeError: Failed to execute 'start' on 'AudioScheduledSourceNode': The provided double value is non-finite.",
        ),
        (
            "a.createBuffer(1, 1, 44100).copyFromChannel(new Float32Array(1), 2)",
            "IndexSizeError: Failed to execute 'copyFromChannel' on 'AudioBuffer': The channelNumber provided (2) is outside the range [0, 0].",
        ),
        (
            "typeof webkitAudioContext",
            "ReferenceError: webkitAudioContext is not defined",
        ),
    ] {
        let js = if js.starts_with("typeof") {
            "webkitAudioContext"
        } else {
            js
        };
        assert_eq!(f.eval(&format!("why(() => {js})")), want, "{js}");
    }
}

/// `decodeAudioData()` takes the buffer; a context may play to no device.
#[test]
fn audio_contexts_take_buffers_and_sinks() {
    let mut f = audio_fixture();
    f.run(
        "const a = new AudioContext(), out = [], b = new ArrayBuffer(9); \
         a.onsinkchange = e => out.push(e.type + (a.sinkId.type ?? '-')); \
         (async () => { \
           a.decodeAudioData(b).catch(() => {}); out.push(b.byteLength); \
           await a.decodeAudioData(b).catch(e => out.push(e.name)); \
           out.push(a.outputLatency, a.sinkId === ''); \
           await a.setSinkId('foo').catch(e => out.push(e.name)); \
           const p = a.setSinkId({ type: 'none' }); out.push(a.sinkId === ''); await p; \
           out.push(a.sinkId.type); setTimeout(() => out.push('timer'), 0); \
           await new Promise(r => setTimeout(r, 5)); await a.setSinkId({ type: 'none' }); \
           out.push(String(a.sinkId), a.sinkId === a.sinkId); await a.setSinkId(''); \
           await a.close(); await a.setSinkId({ type: 'none' }).catch(e => out.push(e.message)); \
           setTimeout(() => console.log('out ' + out.join()), 5); })();",
    );
    assert_eq!(
        wait_for(&mut f, "out "),
        "out 0,DataCloneError,0,true,NotFoundError,true,none,sinkchangenone,timer,[object AudioSinkInfo],true,Cannot proceed setSinkId on a closed AudioContext.,sinkchange-"
    );
}

/// `resume()` waits for a gesture; `statechange` comes after the promises
/// (Tone.js waits for the event).
#[test]
fn contexts_wait_for_a_gesture_and_tell_their_state() {
    let mut f = audio_fixture();
    f.run(
        "window.out = []; window.a = new AudioContext(); a.onstatechange = () => out.push('changed ' + a.state);
         a.resume().then(() => out.push('resumed'), e => out.push(e.name)); 0",
    );
    f.pump_until(Duration::from_millis(50), |_| false);
    assert_eq!(f.eval("out.join() + a.state"), "suspended");
    f.run("a.close().then(() => out.push('closed')); 0");
    f.pump_until(Duration::from_millis(100), |_| false);
    assert_eq!(
        f.eval("out.join()"),
        "InvalidStateError,closed,changed closed"
    );
}
