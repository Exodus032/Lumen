//! Web Audio natives: the `A` object the `audio` chunk builds on first use
//! (`N.audio()`). Every call is a thin forwarding function into the
//! process-wide engine ([`AudioEngine`]); the JS graph classes stay in
//! `lazy.js`. No JavaScript runs on the audio thread: commands travel through
//! mpsc senders owned by the contexts, and the only synchronous reads are
//! atomics (time/state) and analyser snapshots.
//!
//! `ScriptProcessorNode` blocks ([`ScriptBridge`]) and `AudioWorklet` events
//! ([`crate::worklet`]) reach the page's event loop as one task per
//! `run_pending` while [`pending`] (the chunk's `I.audioDeliver` reads them
//! through `A.events()`); the audio and worklet threads wake the tab thread
//! through `Shared::waker`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::Receiver;

use lumen_common::media::{
    AnalyserMode, AudioBufferData, AudioCommand, AudioContextDesc, AudioContextHandle,
    AudioContextState, AudioEngine, AudioNodeKind, AudioParamEvent, AudioTap, ChannelCountMode,
    ChannelInterpretation, ScriptBridge, WorkletBridge, WorkletParam,
};
use lumen_common::msg::ConsoleLevel;
use lumen_common::tracks::{Track, TrackKind, TrackSource};
use rquickjs::{Array, ArrayBuffer, Ctx, Exception, Function, Object, Result, Value};

use crate::hub::Parcel;
use crate::natives::js_bytes;
use crate::shared::Shared;
use crate::worker::FromWorker;
use crate::worklet::{PageWorklet, WorkletEvent};

struct DecodeJob {
    rx: Receiver<std::result::Result<AudioBufferData, String>>,
}

struct OfflineJob {
    rx: Receiver<Option<AudioBufferData>>,
}

struct ScriptEntry {
    ctx: u32,
    node: u32,
    bridge: Arc<ScriptBridge>,
}

/// One document's Web Audio state (`Shared::audio` once the chunk loaded).
pub(crate) struct AudioNatives {
    engine: Option<Arc<dyn AudioEngine>>,
    contexts: RefCell<HashMap<u32, Arc<dyn AudioContextHandle>>>,
    /// Contexts that are `OfflineAudioContext`s.
    offline_contexts: RefCell<HashSet<u32>>,
    decode: RefCell<HashMap<u32, DecodeJob>>,
    offline: RefCell<HashMap<u32, OfflineJob>>,
    scripts: RefCell<Vec<ScriptEntry>>,
    /// Each context's `AudioWorkletGlobalScope` thread (started by the
    /// first `addModule`).
    worklets: RefCell<HashMap<u32, PageWorklet>>,
    /// Worklet events read ahead by [`AudioNatives::pending`].
    inbox: RefCell<VecDeque<(u32, FromWorker)>>,
    next_ctx: Cell<u32>,
    next_job: Cell<u32>,
}

impl Drop for AudioNatives {
    fn drop(&mut self) {
        // A suspended offline render would wait forever.
        let contexts = self.contexts.borrow();
        for id in self.offline_contexts.borrow().iter() {
            if let Some(context) = contexts.get(id) {
                let state = AudioContextState::Closed;
                context.send(AudioCommand::SetState { state });
            }
        }
        // Offline renders waiting for `audioprocess` replies finish silently.
        for entry in self.scripts.borrow().iter() {
            entry.bridge.close();
        }
    }
}

impl AudioNatives {
    /// Whether one of the contexts makes a sound.
    pub(crate) fn audible(&self) -> bool {
        self.contexts.borrow().values().any(|c| c.audible())
    }

    /// What the user hears of the contexts.
    pub(crate) fn set_muted(&self, muted: bool) {
        let offline = self.offline_contexts.borrow();
        for (id, context) in self.contexts.borrow().iter() {
            if !offline.contains(id) {
                context.send(AudioCommand::SetMuted { muted });
            }
        }
    }

    /// Script blocks or worklet events wait for delivery.
    fn pending(&self) -> bool {
        if self.scripts.borrow().iter().any(|e| e.bridge.has_pending()) {
            return true;
        }
        let mut inbox = self.inbox.borrow_mut();
        for (&ctx, worklet) in self.worklets.borrow().iter() {
            while let Some(event) = worklet.next_event() {
                inbox.push_back((ctx, event));
            }
        }
        !inbox.is_empty()
    }

    /// Something may produce events later (hosts without a waker poll).
    fn live(&self) -> bool {
        !self.scripts.borrow().is_empty() || !self.worklets.borrow().is_empty()
    }

    fn forget(&self, ctx: u32) {
        self.scripts.borrow_mut().retain(|e| {
            if e.ctx == ctx {
                e.bridge.close();
            }
            e.ctx != ctx
        });
        self.worklets.borrow_mut().remove(&ctx);
        self.offline_contexts.borrow_mut().remove(&ctx);
    }

    fn next_ctx(&self) -> u32 {
        let id = self.next_ctx.get();
        self.next_ctx.set(id.wrapping_add(1).max(1));
        id
    }

    fn next_job(&self) -> u32 {
        let id = self.next_job.get();
        self.next_job.set(id.wrapping_add(1).max(1));
        id
    }

    fn context(&self, id: u32) -> Option<Arc<dyn AudioContextHandle>> {
        self.contexts.borrow().get(&id).cloned()
    }

    fn send(&self, id: u32, command: AudioCommand) {
        if let Some(context) = self.context(id) {
            context.send(command);
        }
    }
}

fn f32_values(value: &Value<'_>) -> Option<Vec<f32>> {
    let bytes = js_bytes(value.clone())?;
    Some(
        bytes
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect(),
    )
}

/// A JS `Float64Array`.
fn f64_values(value: &Value<'_>) -> Option<Vec<f64>> {
    let bytes = js_bytes(value.clone())?;
    let (values, _) = bytes.as_chunks::<8>();
    Some(values.iter().map(|b| f64::from_le_bytes(*b)).collect())
}

/// Magnitudes and phases as two `ArrayBuffer`s of floats.
fn response_array<'js>(
    ctx: &Ctx<'js>,
    (magnitudes, phases): (Vec<f32>, Vec<f32>),
) -> Result<Array<'js>> {
    let out = Array::new(ctx.clone())?;
    out.set(0, ArrayBuffer::new(ctx.clone(), magnitudes)?)?;
    out.set(1, ArrayBuffer::new(ctx.clone(), phases)?)?;
    Ok(out)
}

/// A JS `Float32Array[]` (one per channel).
fn channel_values(value: &Value<'_>) -> Option<Vec<Vec<f32>>> {
    let array = value.as_array()?;
    let mut out = Vec::with_capacity(array.len());
    for item in array.iter::<Value<'_>>() {
        out.push(f32_values(&item.ok()?)?);
    }
    Some(out)
}

fn kind(code: u32) -> Option<AudioNodeKind> {
    Some(match code {
        0 => AudioNodeKind::Gain,
        1 => AudioNodeKind::Oscillator,
        2 => AudioNodeKind::BufferSource,
        3 => AudioNodeKind::ConstantSource,
        4 => AudioNodeKind::Biquad,
        5 => AudioNodeKind::IIRFilter,
        6 => AudioNodeKind::Delay,
        7 => AudioNodeKind::StereoPanner,
        8 => AudioNodeKind::Panner,
        9 => AudioNodeKind::Splitter,
        10 => AudioNodeKind::Merger,
        11 => AudioNodeKind::Analyser,
        12 => AudioNodeKind::Convolver,
        13 => AudioNodeKind::Compressor,
        14 => AudioNodeKind::WaveShaper,
        15 => AudioNodeKind::ScriptProcessor,
        16 => AudioNodeKind::MediaElementSource,
        17 => AudioNodeKind::MediaStreamSource,
        18 => AudioNodeKind::MediaStreamDestination,
        19 => AudioNodeKind::Worklet,
        _ => return None,
    })
}

fn analyser_mode(code: u32) -> AnalyserMode {
    match code {
        0 => AnalyserMode::ByteTimeDomain,
        1 => AnalyserMode::FloatTimeDomain,
        2 => AnalyserMode::ByteFrequency,
        _ => AnalyserMode::FloatFrequency,
    }
}

fn error_array<'js>(ctx: &Ctx<'js>, message: &str) -> Result<Array<'js>> {
    let out = Array::new(ctx.clone())?;
    out.set(0, 2u32)?;
    out.set(1, message.to_owned())?;
    Ok(out)
}

/// Build the `A` object.
pub(crate) fn install<'js>(ctx: Ctx<'js>, s: &Rc<Shared>) -> Result<Object<'js>> {
    let a = crate::natives::private_object(&ctx)?;
    let host = Rc::new(AudioNatives {
        engine: s.services.media.audio_engine(),
        contexts: RefCell::new(HashMap::new()),
        offline_contexts: RefCell::new(HashSet::new()),
        decode: RefCell::new(HashMap::new()),
        offline: RefCell::new(HashMap::new()),
        scripts: RefCell::new(Vec::new()),
        worklets: RefCell::new(HashMap::new()),
        inbox: RefCell::new(VecDeque::new()),
        next_ctx: Cell::new(1),
        next_job: Cell::new(1),
    });
    *s.audio.borrow_mut() = Some(host.clone());

    macro_rules! def {
        ($name:literal, $c:ident, |$h:ident, $sh:ident $(, $arg:ident : $ty:ty)*| -> $ret:ty $body:block) => {{
            let $h = host.clone();
            let $sh = s.clone();
            a.set(
                $name,
                Function::new(ctx.clone(), move |$c: Ctx<'js>, $($arg: $ty),*| -> $ret {
                    let _ = (&$h, &$sh, &$c);
                    $body
                })?,
            )?;
        }};
        ($name:literal, $c:ident, |$h:ident, $sh:ident $(, $arg:ident : $ty:ty)*| $body:block) => {{
            let $h = host.clone();
            let $sh = s.clone();
            a.set(
                $name,
                Function::new(ctx.clone(), move |$c: Ctx<'js>, $($arg: $ty),*| -> () {
                    let _ = (&$h, &$sh, &$c);
                    $body
                })?,
            )?;
        }};
    }

    def!("available", ctx, |h, sh| -> bool {
        let _ = sh;
        h.engine.is_some()
    });
    def!("activated", ctx, |h, sh| -> bool {
        let _ = h;
        sh.may_play_sound()
    });
    def!("deviceRate", ctx, |h, sh| -> f64 {
        let _ = sh;
        h.engine
            .as_ref()
            .map(|e| e.device_sample_rate())
            .unwrap_or(48_000.0)
    });
    def!("deviceChannels", ctx, |h, sh| -> u32 {
        let _ = sh;
        h.engine.as_ref().map_or(2, |e| e.device_channels())
    });
    def!("baseLatency", ctx, |h, sh| -> f64 {
        let _ = sh;
        h.engine.as_ref().map_or(0.0, |e| e.base_latency())
    });
    def!("outputLatency", ctx, |h, sh, id: u32| -> f64 {
        let _ = sh;
        h.context(id).map_or(0.0, |c| c.output_latency())
    });
    // `setSinkId()`: null plays nowhere; false: no such device (any more).
    def!("setSink", ctx, |h,
                          sh,
                          id: u32,
                          device: Option<String>|
     -> bool {
        let Some(sink) = crate::mstream::audio_sink(&sh, device) else {
            return false;
        };
        h.send(id, AudioCommand::SetSink { sink });
        true
    });
    def!("wavShape", ctx, |h,
                           sh,
                           data: Value<'js>,
                           rate: f64|
     -> Result<Option<Array<'js>>> {
        let _ = (&h, &sh);
        let Some(bytes) = js_bytes(data) else {
            return Ok(None);
        };
        let Some((frames, channels)) = wav_shape(&bytes, rate) else {
            return Ok(None);
        };
        let out = Array::new(ctx.clone())?;
        out.set(0, frames)?;
        out.set(1, channels)?;
        Ok(Some(out))
    });
    def!("create", ctx, |h,
                         sh,
                         offline: bool,
                         sample_rate: f64,
                         length: u32,
                         channels: u32,
                         running: bool|
     -> u32 {
        let _ = &sh;
        let Some(engine) = h.engine.as_ref() else {
            return 0;
        };
        let desc = AudioContextDesc {
            offline,
            sample_rate,
            length,
            channels: channels.clamp(1, 32) as u16,
            running,
        };
        let Some(context) = engine.create_context(desc) else {
            return 0;
        };
        let id = h.next_ctx();
        h.contexts.borrow_mut().insert(id, context);
        if offline {
            h.offline_contexts.borrow_mut().insert(id);
        } else {
            if sh.media.borrow().muted {
                h.send(id, AudioCommand::SetMuted { muted: true });
            }
            if let (Some(context), Some(waker)) = (h.context(id), &*sh.waker.borrow()) {
                context.watch_sound(waker.clone());
            }
        }
        id
    });
    def!("time", ctx, |h, sh, id: u32| -> f64 {
        let _ = &sh;
        h.context(id).map_or(0.0, |c| c.current_time())
    });
    def!("rate", ctx, |h, sh, id: u32| -> f64 {
        let _ = &sh;
        h.context(id).map_or(48_000.0, |c| c.sample_rate())
    });
    def!("state", ctx, |h, sh, id: u32| -> u8 {
        let _ = &sh;
        match h.context(id).map(|c| c.state()) {
            Some(AudioContextState::Running) => 1,
            Some(AudioContextState::Closed) => 2,
            _ => 0,
        }
    });
    def!("setState", ctx, |h, sh, id: u32, state: u8| {
        let _ = &sh;
        let state = match state {
            1 => AudioContextState::Running,
            2 => AudioContextState::Closed,
            _ => AudioContextState::Suspended,
        };
        h.send(id, AudioCommand::SetState { state });
    });
    def!("drop", ctx, |h, sh, id: u32| {
        let _ = &sh;
        h.forget(id);
        h.contexts.borrow_mut().remove(&id);
    });
    // `ScriptProcessorNode`: blocks arrive through `events()`.
    def!("createScript", ctx, |h,
                               sh,
                               id: u32,
                               node: u32,
                               buffer_size: u32,
                               inputs: u32,
                               outputs: u32|
     -> bool {
        let Some(context) = h.context(id) else {
            return false;
        };
        let offline = h.offline_contexts.borrow().contains(&id);
        let bridge = Arc::new(ScriptBridge::new(
            buffer_size.clamp(256, 16384) as usize,
            inputs.min(32) as usize,
            outputs.clamp(1, 32) as usize,
            offline,
            sh.waker.borrow().clone(),
        ));
        h.scripts.borrow_mut().push(ScriptEntry {
            ctx: id,
            node,
            bridge: bridge.clone(),
        });
        context.send(AudioCommand::SetScriptProcessor { node, bridge });
        true
    });
    def!(
        "scriptReply",
        ctx,
        |h, sh, id: u32, node: u32, seq: f64, channels: Value<'js>| {
            let _ = &sh;
            let scripts = h.scripts.borrow();
            let Some(entry) = scripts.iter().find(|e| e.ctx == id && e.node == node) else {
                return;
            };
            let mut output = channel_values(&channels).unwrap_or_default();
            output.resize(entry.bridge.output_channels, Vec::new());
            for chan in &mut output {
                chan.resize(entry.bridge.buffer_size, 0.0);
            }
            entry.bridge.reply(seq as u64, output);
        }
    );
    // `audioWorklet.addModule(url)`: starts the context's worklet thread on
    // first use; the result arrives as an `m` event. 0 = invalid URL.
    def!("workletAddModule", ctx, |h,
                                   sh,
                                   id: u32,
                                   input: String|
     -> Result<u32> {
        let Some(url) = sh.with_doc(|d| d.resolve_url(&input)) else {
            return Ok(0);
        };
        let rate = h.context(id).map_or(48_000.0, |c| c.sample_rate());
        let mut worklets = h.worklets.borrow_mut();
        let worklet = match worklets.entry(id) {
            std::collections::hash_map::Entry::Occupied(slot) => slot.into_mut(),
            std::collections::hash_map::Entry::Vacant(slot) => slot.insert(
                PageWorklet::spawn(&sh, rate)
                    .map_err(|e| Exception::throw_dom(&ctx, "AbortError", &e))?,
            ),
        };
        let job = h.next_job();
        worklet.add_module(job, url);
        Ok(job)
    });
    // `new AudioWorkletNode`: `shape` is [node, inputs, outputs,
    // outputChannelCount…], `params` holds default/min/max/k-rate per
    // descriptor; `port` is the processor-side end of `node.port`.
    def!("workletNode", ctx, |h,
                              sh,
                              id: u32,
                              name: String,
                              shape: Vec<u32>,
                              params: Vec<f64>,
                              options: String,
                              port: f64|
     -> bool {
        let Some(context) = h.context(id) else {
            return false;
        };
        let worklets = h.worklets.borrow();
        let Some(worklet) = worklets.get(&id) else {
            return false;
        };
        let Some(&node) = shape.first() else {
            return false;
        };
        let inputs = shape.get(1).copied().unwrap_or(1) as usize;
        let outputs = shape.get(2).copied().unwrap_or(1) as usize;
        let counts = shape.iter().skip(3).map(|&c| c as usize).collect();
        let params = params
            .chunks_exact(4)
            .map(|p| WorkletParam {
                default: p[0],
                min: p[1],
                max: p[2],
                k_rate: p[3] != 0.0,
            })
            .collect();
        let offline = h.offline_contexts.borrow().contains(&id);
        let bridge = Arc::new(WorkletBridge::new(
            inputs,
            outputs,
            counts,
            params,
            offline,
            worklet.waker(),
        ));
        let port = Parcel::port(&sh.hub, sh.hub_realm(), port as u64);
        context.send(AudioCommand::SetWorklet {
            node,
            bridge: bridge.clone(),
        });
        worklet.create(node, name, options, port, bridge);
        true
    });
    // Pending script blocks and worklet events, in delivery order:
    // `['p', ctx, node, seq, playbackTime, ch…]` audioprocess block,
    // `['m', ctx, job, ok, text]` module result,
    // `['e', ctx, node, message]` processorerror, `['x', ctx, node]` the
    // processor is over.
    def!("events", ctx, |h, sh| -> Result<Array<'js>> {
        let out = Array::new(ctx.clone())?;
        let mut n = 0usize;
        for entry in h.scripts.borrow().iter() {
            for block in entry.bridge.take_pending() {
                let row = Array::new(ctx.clone())?;
                row.set(0, "p")?;
                row.set(1, entry.ctx)?;
                row.set(2, entry.node)?;
                row.set(3, block.seq as f64)?;
                row.set(4, block.playback_time)?;
                for (c, chan) in block.input.iter().enumerate() {
                    row.set(5 + c, ArrayBuffer::new_copy(ctx.clone(), &chan[..])?)?;
                }
                entry.bridge.recycle(block.input);
                out.set(n, row)?;
                n += 1;
            }
        }
        h.pending();
        let events: Vec<(u32, FromWorker)> = h.inbox.borrow_mut().drain(..).collect();
        for (id, event) in events {
            let row = Array::new(ctx.clone())?;
            row.set(1, id)?;
            match event {
                FromWorker::Worklet(WorkletEvent::Module { job, result }) => {
                    row.set(0, "m")?;
                    row.set(2, job)?;
                    row.set(3, result.is_ok())?;
                    row.set(4, result.unwrap_or_else(|e| e))?;
                }
                FromWorker::Worklet(WorkletEvent::ProcessorError { node, message }) => {
                    row.set(0, "e")?;
                    row.set(2, node)?;
                    row.set(3, message)?;
                }
                FromWorker::Worklet(WorkletEvent::Ended { node }) => {
                    row.set(0, "x")?;
                    row.set(2, node)?;
                }
                FromWorker::Console(level, text) => {
                    sh.console(crate::natives::console_level(level), &text, None);
                    continue;
                }
                FromWorker::Error { message, .. } => {
                    sh.console(ConsoleLevel::Error, &message, None);
                    continue;
                }
                FromWorker::Closed => {
                    h.worklets.borrow_mut().remove(&id);
                    continue;
                }
                _ => continue,
            }
            out.set(n, row)?;
            n += 1;
        }
        Ok(out)
    });
    def!("createNode", ctx, |h,
                             sh,
                             id: u32,
                             node: u32,
                             kind_code: u32,
                             count: u32|
     -> bool {
        let _ = &sh;
        let Some(kind) = kind(kind_code) else {
            return false;
        };
        h.send(
            id,
            AudioCommand::CreateNode {
                node,
                kind,
                count,
                ring: None,
            },
        );
        true
    });
    // The id for a new node.
    def!("nodeId", ctx, |h, sh, id: u32| -> u32 {
        let _ = &sh;
        h.context(id).map_or(1, |c| c.node_id())
    });
    // The page cannot reach the node any more.
    def!("release", ctx, |h, sh, id: u32, node: u32| {
        let _ = &sh;
        h.scripts.borrow_mut().retain(|e| {
            let gone = e.ctx == id && e.node == node;
            if gone {
                e.bridge.close();
            }
            !gone
        });
        if let Some(worklet) = h.worklets.borrow().get(&id) {
            worklet.release(node);
        }
        h.send(id, AudioCommand::ReleaseNode { node });
    });
    def!("reap", ctx, |h, sh, id: u32| -> bool {
        let _ = &sh;
        h.context(id).is_some_and(|c| c.reap())
    });
    // NaN: the last `value` set has not arrived yet.
    def!("paramValue", ctx, |h,
                             sh,
                             id: u32,
                             node: u32,
                             param: u32|
     -> f64 {
        let _ = &sh;
        h.context(id)
            .and_then(|c| c.param_value(node, param as u8))
            .map_or(f64::NAN, f64::from)
    });
    def!("connect", ctx, |h,
                          sh,
                          id: u32,
                          src: u32,
                          dst: u32,
                          output: u32,
                          input: u32,
                          param: u32|
     -> bool {
        let _ = &sh;
        h.send(
            id,
            AudioCommand::Connect {
                src,
                dst,
                output: output.min(255) as u8,
                input: input.min(255) as u8,
                param: if param > 254 { u8::MAX } else { param as u8 },
            },
        );
        true
    });
    def!("disconnect", ctx, |h,
                             sh,
                             id: u32,
                             src: u32,
                             dst: u32,
                             output: u32,
                             input: u32,
                             param: u32| {
        let _ = &sh;
        h.send(
            id,
            AudioCommand::Disconnect {
                src,
                dst,
                output: output as u8,
                input: input as u8,
                param: param as u8,
            },
        );
    });
    // Mode: 0 max, 1 clamped-max, 2 explicit; interpretation: 0 speakers,
    // 1 discrete.
    def!(
        "channels",
        ctx,
        |h, sh, id: u32, node: u32, count: u32, mode: u32, interpretation: u32| {
            let _ = &sh;
            let mode = match mode {
                0 => ChannelCountMode::Max,
                1 => ChannelCountMode::ClampedMax,
                _ => ChannelCountMode::Explicit,
            };
            let interpretation = if interpretation == 0 {
                ChannelInterpretation::Speakers
            } else {
                ChannelInterpretation::Discrete
            };
            h.send(
                id,
                AudioCommand::SetChannels {
                    node,
                    count,
                    mode,
                    interpretation,
                },
            );
        }
    );
    def!("paramInit", ctx, |h,
                            sh,
                            id: u32,
                            node: u32,
                            param: u32,
                            value: f64| {
        let _ = &sh;
        let param = param as u8;
        h.send(id, AudioCommand::InitParam { node, param, value });
    });
    def!("paramRate", ctx, |h,
                            sh,
                            id: u32,
                            node: u32,
                            param: u32,
                            k_rate: bool| {
        let _ = &sh;
        let param = param as u8;
        h.send(
            id,
            AudioCommand::SetParamRate {
                node,
                param,
                k_rate,
            },
        );
    });
    def!("paramSet", ctx, |h,
                           sh,
                           id: u32,
                           node: u32,
                           param: u32,
                           value: f64| {
        let _ = &sh;
        h.send(
            id,
            AudioCommand::SetParam {
                node,
                param: param as u8,
                value,
            },
        );
    });
    def!("paramEvent", ctx, |h,
                             sh,
                             id: u32,
                             node_param: u32,
                             code: u32,
                             time: f64,
                             value: f64,
                             extra: f64|
     -> bool {
        let _ = &sh;
        let node = node_param >> 8;
        let param = node_param & 0xff;
        let event = match code {
            0 => AudioParamEvent::SetValue { time, value },
            1 => AudioParamEvent::LinearRamp { time, value },
            2 => AudioParamEvent::ExponentialRamp { time, value },
            3 => AudioParamEvent::SetTarget {
                time,
                target: value,
                time_constant: extra,
            },
            4 => AudioParamEvent::Cancel { time },
            _ => AudioParamEvent::CancelAndHold { time },
        };
        h.send(
            id,
            AudioCommand::Schedule {
                node,
                param: param as u8,
                event,
            },
        );
        true
    });
    def!("paramCurve", ctx, |h,
                             sh,
                             id: u32,
                             node: u32,
                             param: u32,
                             time: f64,
                             duration: f64,
                             curve: Value<'js>|
     -> bool {
        let _ = &sh;
        let Some(curve) = f32_values(&curve) else {
            return false;
        };
        h.send(
            id,
            AudioCommand::Schedule {
                node,
                param: param as u8,
                event: AudioParamEvent::ValueCurve {
                    time,
                    duration,
                    curve,
                },
            },
        );
        true
    });
    def!("setBuffer", ctx, |h,
                            sh,
                            id: u32,
                            node: u32,
                            channels: Value<'js>,
                            rate: f64|
     -> bool {
        let _ = &sh;
        // `null` clears the buffer.
        let buffer = if channels.is_null() {
            None
        } else {
            let Some(channels) = channel_values(&channels) else {
                return false;
            };
            Some(AudioBufferData {
                sample_rate: rate,
                channels,
            })
        };
        h.send(id, AudioCommand::SetBuffer { node, buffer });
        true
    });
    def!("setOption", ctx, |h,
                            sh,
                            id: u32,
                            node: u32,
                            option: u32,
                            value: f64| {
        let _ = &sh;
        h.send(
            id,
            AudioCommand::SetOption {
                node,
                option: option as u8,
                value,
            },
        );
    });
    def!("setWave", ctx, |h,
                          sh,
                          id: u32,
                          node: u32,
                          real: Value<'js>,
                          imag: Value<'js>,
                          normalize: bool|
     -> bool {
        let _ = &sh;
        let (Some(real), Some(imag)) = (f32_values(&real), f32_values(&imag)) else {
            return false;
        };
        h.send(
            id,
            AudioCommand::SetWave {
                node,
                real,
                imag,
                normalize,
            },
        );
        true
    });
    // `null`: no curve.
    def!(
        "setCurve",
        ctx,
        |h, sh, id: u32, node: u32, curve: Value<'js>| {
            let _ = &sh;
            let curve = f32_values(&curve).unwrap_or_default();
            h.send(id, AudioCommand::SetCurve { node, curve });
        }
    );
    def!("reduction", ctx, |h, sh, id: u32, node: u32| -> f32 {
        let _ = &sh;
        h.context(id).map_or(0.0, |c| c.reduction(node))
    });
    // `params`: frequency, detune, Q, gain.
    def!("biquadResponse", ctx, |h,
                                 sh,
                                 kind: u32,
                                 params: Vec<f32>,
                                 rate: f64,
                                 frequencies: Value<'js>|
     -> Result<Option<Array<'js>>> {
        let _ = &sh;
        let (Some(engine), Ok(params), Some(frequencies)) = (
            h.engine.as_ref(),
            <[f32; 4]>::try_from(params),
            f32_values(&frequencies),
        ) else {
            return Ok(None);
        };
        let response = engine.biquad_response(kind as u8, params, rate, &frequencies);
        response_array(&ctx, response).map(Some)
    });
    def!("iirResponse", ctx, |h,
                              sh,
                              feed: Value<'js>,
                              feedback: Value<'js>,
                              rate: f64,
                              frequencies: Value<'js>|
     -> Result<Option<Array<'js>>> {
        let _ = &sh;
        let (Some(engine), Some(feed), Some(feedback), Some(frequencies)) = (
            h.engine.as_ref(),
            f64_values(&feed),
            f64_values(&feedback),
            f32_values(&frequencies),
        ) else {
            return Ok(None);
        };
        let response = engine.iir_response(&feed, &feedback, rate, &frequencies);
        response_array(&ctx, response).map(Some)
    });
    def!("setIIR", ctx, |h,
                         sh,
                         id: u32,
                         node: u32,
                         feed: Value<'js>,
                         feedback: Value<'js>|
     -> bool {
        let _ = &sh;
        let (Some(feedforward), Some(feedback)) = (f64_values(&feed), f64_values(&feedback)) else {
            return false;
        };
        h.send(
            id,
            AudioCommand::SetIIR {
                node,
                feedforward,
                feedback,
            },
        );
        true
    });
    def!(
        "start",
        ctx,
        |h, sh, id: u32, node: u32, when: f64, offset: f64, duration: Option<f64>| {
            let _ = &sh;
            h.send(
                id,
                AudioCommand::Start {
                    node,
                    when,
                    offset,
                    duration,
                },
            );
        }
    );
    def!("stop", ctx, |h, sh, id: u32, node: u32, when: f64| {
        let _ = &sh;
        h.send(id, AudioCommand::Stop { node, when });
    });
    def!("takeEnded", ctx, |h, sh, id: u32| -> Vec<u32> {
        let _ = &sh;
        h.context(id).map(|c| c.take_ended()).unwrap_or_default()
    });
    def!("analyser", ctx, |h,
                           sh,
                           id: u32,
                           node_mode: u32,
                           fft_size: u32,
                           min_db: f64,
                           max_db: f64,
                           smoothing: f64|
     -> Result<ArrayBuffer<'js>> {
        let _ = &sh;
        let node = node_mode >> 8;
        let mode = node_mode & 0xff;
        let Some(context) = h.context(id) else {
            return ArrayBuffer::new(ctx.clone(), Vec::<u8>::new());
        };
        let Some(values) = context.analyser_data(
            node,
            analyser_mode(mode),
            fft_size,
            min_db,
            max_db,
            smoothing,
        ) else {
            return ArrayBuffer::new(ctx.clone(), Vec::<u8>::new());
        };
        let bytes = if mode == 0 || mode == 2 {
            values
                .iter()
                .map(|v| v.clamp(0.0, 255.0) as u8)
                .collect::<Vec<u8>>()
        } else {
            let mut bytes = Vec::with_capacity(values.len() * 4);
            for v in &values {
                bytes.extend_from_slice(&v.to_le_bytes());
            }
            bytes
        };
        ArrayBuffer::new(ctx.clone(), bytes)
    });
    def!("offlineStart", ctx, |h, sh, id: u32| -> u32 {
        let _ = &sh;
        let Some(context) = h.context(id) else {
            return 0;
        };
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("lumen-webaudio-offline".to_owned())
            .spawn(move || {
                let _ = tx.send(context.render_offline());
            })
            .ok();
        let job = h.next_job();
        h.offline.borrow_mut().insert(job, OfflineJob { rx });
        job
    });
    // Suspend an offline render ahead of `frame`; false: too late.
    def!("offlineSuspend", ctx, |h,
                                 sh,
                                 id: u32,
                                 frame: f64|
     -> bool {
        let _ = &sh;
        h.context(id).is_some_and(|c| c.suspend_at(frame as u64))
    });
    // The frame the render stopped at, once; −1 otherwise.
    def!("offlineSuspended", ctx, |h, sh, id: u32| -> f64 {
        let _ = &sh;
        h.context(id)
            .and_then(|c| c.take_suspended())
            .map_or(-1.0, |frame| frame as f64)
    });
    def!("offlineResume", ctx, |h, sh, id: u32| {
        let _ = &sh;
        if let Some(context) = h.context(id) {
            context.resume_offline();
        }
    });
    def!("offlinePoll", ctx, |h,
                              sh,
                              job: u32|
     -> Result<Array<'js>> {
        let _ = &sh;
        let mut jobs = h.offline.borrow_mut();
        let Some(entry) = jobs.get(&job) else {
            return error_array(&ctx, "offline render failed");
        };
        match entry.rx.try_recv() {
            Ok(Some(buffer)) => {
                jobs.remove(&job);
                let out = Array::new(ctx.clone())?;
                out.set(0, 1u32)?;
                out.set(1, buffer.sample_rate)?;
                for (i, channel) in buffer.channels.iter().enumerate() {
                    let mut bytes = Vec::with_capacity(channel.len() * 4);
                    for sample in channel {
                        bytes.extend_from_slice(&sample.to_le_bytes());
                    }
                    out.set(i + 2, ArrayBuffer::new(ctx.clone(), bytes)?)?;
                }
                Ok(out)
            }
            Ok(None) => {
                jobs.remove(&job);
                error_array(&ctx, "offline render failed")
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                let out = Array::new(ctx.clone())?;
                out.set(0, 0u32)?;
                Ok(out)
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                jobs.remove(&job);
                error_array(&ctx, "offline render failed")
            }
        }
    });
    def!("decodeStart", ctx, |h,
                              sh,
                              data: Value<'js>,
                              rate: f64|
     -> u32 {
        let _ = &sh;
        let Some(engine) = h.engine.clone() else {
            return 0;
        };
        let Some(bytes) = js_bytes(data) else {
            return 0;
        };
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("lumen-webaudio-decode".to_owned())
            .spawn(move || {
                let _ = tx.send(engine.decode(&bytes, rate));
            })
            .ok();
        let job = h.next_job();
        h.decode.borrow_mut().insert(job, DecodeJob { rx });
        job
    });
    def!("decodePoll", ctx, |h, sh, job: u32| -> Result<Array<'js>> {
        let _ = &sh;
        let mut jobs = h.decode.borrow_mut();
        let Some(entry) = jobs.get(&job) else {
            return error_array(&ctx, "audio decode failed");
        };
        match entry.rx.try_recv() {
            Ok(Ok(buffer)) => {
                jobs.remove(&job);
                let out = Array::new(ctx.clone())?;
                out.set(0, 1u32)?;
                out.set(1, buffer.sample_rate)?;
                for (i, channel) in buffer.channels.iter().enumerate() {
                    let mut bytes = Vec::with_capacity(channel.len() * 4);
                    for sample in channel {
                        bytes.extend_from_slice(&sample.to_le_bytes());
                    }
                    out.set(i + 2, ArrayBuffer::new(ctx.clone(), bytes)?)?;
                }
                Ok(out)
            }
            Ok(Err(message)) => {
                jobs.remove(&job);
                error_array(&ctx, &message)
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                let out = Array::new(ctx.clone())?;
                out.set(0, 0u32)?;
                Ok(out)
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                jobs.remove(&job);
                error_array(&ctx, "audio decode failed")
            }
        }
    });
    def!("setElementSource", ctx, |h,
                                   sh,
                                   id: u32,
                                   node: u32,
                                   player: u32|
     -> bool {
        let Some(context) = h.context(id) else {
            return false;
        };
        let tap = Arc::new(AudioTap::new());
        {
            let mut media = sh.media.borrow_mut();
            let Some(slot) = media.players.get_mut(&player) else {
                return false;
            };
            slot.player.set_audio_tap(Some(tap.clone()));
        }
        context.send(AudioCommand::SetTap {
            node,
            tap: Some(tap),
        });
        true
    });
    // `MediaStreamAudioSourceNode`: play track `track`.
    def!(
        "setStreamSource",
        ctx,
        |h, sh, id: u32, node: u32, track: u32| {
            if let Some(track) = crate::mstream::track(&sh, track) {
                let tap = Some(AudioTap::live(&track));
                h.send(id, AudioCommand::SetTap { node, tap });
            }
        }
    );
    // `MediaStreamAudioDestinationNode`: the id of its track.
    def!("streamDestination", ctx, |h,
                                    sh,
                                    id: u32,
                                    node: u32|
     -> u32 {
        let source = TrackSource::new(TrackKind::Audio, || {});
        let track = Track::new(&source);
        h.send(id, AudioCommand::SetTrackSource { node, source });
        crate::mstream::adopt(&sh, track)
    });
    def!("clearElementSource", ctx, |h, sh, _id: u32, player: u32| {
        let _ = &h;
        let mut media = sh.media.borrow_mut();
        if let Some(slot) = media.players.get_mut(&player) {
            slot.player.set_audio_tap(None);
        }
    });

    Ok(a)
}

/// `audioprocess` blocks or worklet events wait: `run_pending` calls the
/// chunk's `I.audioDeliver`, which reads them through `A.events()`.
pub(crate) fn pending(s: &Shared) -> bool {
    s.audio.borrow().as_ref().is_some_and(|a| a.pending())
}

/// Script processors or worklet threads exist: a host without a waker must
/// poll for their events.
pub(crate) fn live(s: &Shared) -> bool {
    s.audio.borrow().as_ref().is_some_and(|a| a.live())
}

/// `decodeAudioData` WAV fallback length (used when the engine is absent:
/// tests and non-Windows hosts). The JS chunk keeps the samples in its own
/// Float32Arrays; this only reports the frame count/rate.
pub(crate) fn wav_shape(bytes: &[u8], rate: f64) -> Option<(usize, usize)> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let u16le = |p: usize| {
        bytes
            .get(p..p + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
    };
    let u32le = |p: usize| {
        bytes
            .get(p..p + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let mut channels = 1usize;
    let mut src_rate = rate;
    let mut bits = 16usize;
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32le(pos + 4)? as usize;
        let body = pos + 8;
        if id == b"fmt " && body + 16 <= bytes.len() {
            channels = (u16le(body + 2)? as usize).max(1);
            src_rate = u32le(body + 4)? as f64;
            bits = (u16le(body + 14)? as usize).max(8);
        }
        if id == b"data" {
            let frames = size.min(bytes.len().saturating_sub(body)) / (channels * bits / 8).max(1);
            return Some((
                ((frames as f64) * rate / src_rate.max(1.0)).round() as usize,
                channels,
            ));
        }
        pos = body + size + (size & 1);
    }
    None
}
