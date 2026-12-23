//! `AudioWorklet`: a `BaseAudioContext` that calls `audioWorklet.addModule`
//! gets one `AudioWorkletGlobalScope`, a worker runtime ([`crate::worker`])
//! on its own thread whose prelude loads the `audioworklet` chunk
//! (`lazy.js`) instead of the worker surface: `registerProcessor`,
//! `AudioWorkletProcessor` (with its `port`), `sampleRate`, `currentFrame`,
//! `currentTime`.
//!
//! Each `AudioWorkletNode` owns a [`WorkletBridge`] shared by the render
//! graph (audio thread) and this thread. The audio thread queues one
//! [`WorkletQuantum`] per 128-frame render quantum and wakes the worklet loop;
//! [`collect`] drains the queues and [`render`] calls the processor's
//! `process(inputs, outputs, parameters)` once per quantum, replying with the
//! output. The audio thread waits for the reply, so worklets add no latency;
//! online it gives up (silence) when its device queue would run dry, offline
//! it always waits.
//!
//! Module loads and processor errors travel back to the page as
//! [`FromWorker::Worklet`] events, delivered by `audio::deliver` on the
//! page's event loop; `node.port` / `processor.port` are an ordinary
//! entangled hub port pair.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};

use lumen_common::Url;
use lumen_common::media::{AudioNotify, RENDER_QUANTUM, WorkletBridge, WorkletQuantum};
use rquickjs::{Array, ArrayBuffer, Ctx, FromJs, Function, Module, Object, Result, Value};

use crate::hub::Parcel;
use crate::shared::Shared;
use crate::worker::{FromWorker, ToWorker, WorkerOptions, WorkerShared};

/// How a worklet realm is set up (`worker_main_with`).
pub(crate) struct WorkletInit {
    pub sample_rate: f64,
}

/// Page → worklet thread.
pub(crate) enum WorkletCommand {
    /// `audioWorklet.addModule(url)`; answered by [`WorkletEvent::Module`].
    AddModule { job: u32, url: Url },
    /// `new AudioWorkletNode(…)`: construct processor `name` for `node`.
    /// `options` is the serialized `AudioWorkletNodeOptions`, `port` the
    /// transferred hub port of `processor.port`.
    Create {
        node: u32,
        name: String,
        options: String,
        port: Parcel,
        bridge: Arc<WorkletBridge>,
    },
}

/// Worklet thread → page.
pub(crate) enum WorkletEvent {
    /// A module finished: the JSON list of every registered processor and
    /// its parameter descriptors, or the error text.
    Module {
        job: u32,
        result: std::result::Result<String, String>,
    },
    /// A processor's constructor or `process` threw (`processorerror`).
    ProcessorError { node: u32, message: String },
    /// `process` returned false and nothing feeds the node: it is over.
    Ended { node: u32 },
}

/// Worklet-thread state (in [`WorkerShared`]).
pub(crate) struct WorkletState {
    sample_rate: f64,
    bridges: RefCell<Vec<(u32, Arc<WorkletBridge>)>>,
    /// Quanta drained by [`collect`]: (index into `bridges`, quantum).
    queued: RefCell<Vec<(usize, WorkletQuantum)>>,
    scratch: RefCell<Vec<WorkletQuantum>>,
}

impl WorkletState {
    pub(crate) fn new(init: WorkletInit) -> WorkletState {
        WorkletState {
            sample_rate: init.sample_rate,
            bridges: RefCell::new(Vec::new()),
            queued: RefCell::new(Vec::new()),
            scratch: RefCell::new(Vec::new()),
        }
    }
}

impl Drop for WorkletState {
    fn drop(&mut self) {
        // Offline renders waiting on these processors continue in silence.
        for (_, bridge) in self.bridges.borrow().iter() {
            bridge.close();
        }
    }
}

/// The worklet natives on the worker's `W` object.
pub(crate) fn install<'js>(ctx: &Ctx<'js>, n: &Object<'js>, s: &Rc<WorkerShared>) -> Result<()> {
    let rate = s.worklet.as_ref().map_or(48_000.0, |w| w.sample_rate);
    n.set("workletInfo", rate)?;
    {
        let sh = s.clone();
        n.set(
            "workletDone",
            Function::new(ctx.clone(), move |job: u32, ok: bool, text: String| {
                let result = if ok { Ok(text) } else { Err(text) };
                sh.send(FromWorker::Worklet(WorkletEvent::Module { job, result }));
            })?,
        )?;
    }
    {
        let sh = s.clone();
        n.set(
            "workletError",
            Function::new(ctx.clone(), move |node: u32, message: String| {
                if let Some(state) = &sh.worklet
                    && let Some((_, bridge)) =
                        state.bridges.borrow().iter().rfind(|(id, _)| *id == node)
                {
                    bridge.set_ready(false);
                }
                sh.send(FromWorker::Worklet(WorkletEvent::ProcessorError {
                    node,
                    message,
                }));
            })?,
        )?;
    }
    {
        // `process` returned false without connected inputs: the graph stops
        // calling this processor.
        let sh = s.clone();
        n.set(
            "workletEnded",
            Function::new(ctx.clone(), move |node: u32| {
                if let Some(state) = &sh.worklet
                    && let Some((_, bridge)) =
                        state.bridges.borrow().iter().rfind(|(id, _)| *id == node)
                {
                    bridge.set_ready(false);
                }
                sh.send(FromWorker::Worklet(WorkletEvent::Ended { node }));
            })?,
        )?;
    }
    Ok(())
}

/// Run one page command inside a worklet entry.
pub(crate) fn command<'js>(
    ctx: &Ctx<'js>,
    i: &Object<'js>,
    shared: &Rc<WorkerShared>,
    command: WorkletCommand,
) -> Result<()> {
    let Some(state) = &shared.worklet else {
        return Ok(());
    };
    match command {
        WorkletCommand::AddModule { job, url } => {
            let source = match crate::worker::fetch_module(shared, &url, false) {
                Ok(source) => source,
                Err(e) => {
                    shared.send(FromWorker::Worklet(WorkletEvent::Module {
                        job,
                        result: Err(format!("Unable to load a worklet's module ({e}).")),
                    }));
                    return Ok(());
                }
            };
            let evaluated = (|| {
                let module = Module::declare(ctx.clone(), url.as_str().to_owned(), source)?;
                module.meta()?.set("url", url.as_str())?;
                let (_, promise) = module.eval()?;
                Ok::<_, rquickjs::Error>(promise)
            })();
            match evaluated {
                Ok(promise) => {
                    i.get::<_, Function>("workletModule")?
                        .call::<_, ()>((job, promise))?;
                }
                Err(e) => {
                    let message = match e {
                        rquickjs::Error::Exception => {
                            let thrown = ctx.catch();
                            let text = describe(ctx, &thrown);
                            i.get::<_, Function>("reportValue")?
                                .call::<_, ()>((thrown,))?;
                            text
                        }
                        other => other.to_string(),
                    };
                    shared.send(FromWorker::Worklet(WorkletEvent::Module {
                        job,
                        result: Err(message),
                    }));
                }
            }
        }
        WorkletCommand::Create {
            node,
            name,
            options,
            port,
            bridge,
        } => {
            {
                let mut bridges = state.bridges.borrow_mut();
                // Quanta on their way refer to bridges by index.
                if state.queued.borrow().is_empty() {
                    bridges.retain(|(_, b)| !b.is_closed());
                }
                bridges.push((node, bridge.clone()));
            }
            let counts = Array::new(ctx.clone())?;
            for (k, c) in bridge.output_channel_count.iter().enumerate() {
                counts.set(k, *c as u32)?;
            }
            let created = i.get::<_, Function>("workletCreate").and_then(|f| {
                f.call::<_, bool>((
                    node,
                    name,
                    options,
                    port.text(),
                    bridge.inputs as u32,
                    bridge.outputs as u32,
                    counts,
                ))
            });
            match created {
                Ok(ok) => bridge.set_ready(ok),
                Err(e) => {
                    bridge.set_ready(false);
                    return Err(e);
                }
            }
        }
    }
    Ok(())
}

fn describe<'js>(ctx: &Ctx<'js>, v: &Value<'js>) -> String {
    if let Some(e) = v.as_exception() {
        return format!(
            "{}: {}",
            e.get::<_, String>("name")
                .unwrap_or_else(|_| "Error".to_owned()),
            e.message().unwrap_or_default()
        );
    }
    rquickjs::Coerced::<String>::from_js(ctx, v.clone())
        .map_or_else(|_| "exception".to_owned(), |c| c.0)
}

/// Drain every bridge's queued quanta; `true` when there is work for
/// [`render`].
pub(crate) fn collect(shared: &WorkerShared) -> bool {
    let Some(state) = &shared.worklet else {
        return false;
    };
    let bridges = state.bridges.borrow();
    let mut scratch = state.scratch.borrow_mut();
    let mut queued = state.queued.borrow_mut();
    for (idx, (_, bridge)) in bridges.iter().enumerate() {
        bridge.take_requests(&mut scratch);
        queued.extend(scratch.drain(..).map(|q| (idx, q)));
    }
    !queued.is_empty()
}

/// Run `process` for every collected quantum and reply to the graph. Every
/// quantum gets a reply (silence when the processor is missing or threw), so
/// an offline render never waits forever.
pub(crate) fn render<'js>(ctx: &Ctx<'js>, i: &Object<'js>, shared: &WorkerShared) {
    let Some(state) = &shared.worklet else {
        return;
    };
    let queued = std::mem::take(&mut *state.queued.borrow_mut());
    let process = i.get::<_, Function>("workletProcess").ok();
    let bridges = state.bridges.borrow().clone();
    for (idx, quantum) in queued {
        let (node, bridge) = &bridges[idx];
        let dynamic = quantum.data.get(bridge.inputs).copied().unwrap_or(1.0);
        let channels: usize = bridge.output_channels(dynamic as usize).sum();
        let mut out = bridge.take_buffer();
        if let Some(process) = &process {
            let result = ArrayBuffer::new_copy(ctx.clone(), &quantum.data[..])
                .and_then(|ab| process.call::<_, Value<'js>>((*node, quantum.frame as f64, ab)));
            match result {
                Ok(value) => {
                    if let Some(bytes) = crate::natives::js_bytes(value) {
                        out.extend(
                            bytes
                                .chunks_exact(4)
                                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                        );
                    }
                }
                // The entry deadline interrupted the processor.
                Err(_) => {
                    let _ = ctx.catch();
                }
            }
        }
        out.resize(channels * RENDER_QUANTUM, 0.0);
        bridge.reply(quantum.seq, out, quantum.data);
    }
}

// ---------------------------------------------------------------------------
// Page side: one worklet thread per context.
// ---------------------------------------------------------------------------

/// A context's `AudioWorkletGlobalScope` thread, owned by the page.
pub(crate) struct PageWorklet {
    tx: Sender<ToWorker>,
    rx: Receiver<FromWorker>,
    terminate: Arc<AtomicBool>,
    /// By node.
    bridges: RefCell<Vec<(u32, Arc<WorkletBridge>)>>,
    closed: Cell<bool>,
}

impl PageWorklet {
    pub(crate) fn spawn(s: &Shared, sample_rate: f64) -> std::result::Result<PageWorklet, String> {
        let url = s.doc_url();
        let options = WorkerOptions {
            source: None,
            url: url.clone(),
            module: true,
            name: String::new(),
            client: s.client(),
            origin: s.origin_key(),
            secure: crate::worker::is_secure(&s.client().url),
            user_agent: lumen_common::net::user_agent_for(&s.doc_url()).to_owned(),
            caches: None,
            limits: s.limits,
            waker: s.waker.borrow().clone(),
            tab: None,
            hub: s.hub.clone(),
            storage: s.storage().clone(),
            shared: false,
            sw: None,
        };
        let services = s.services.clone();
        let (tx, rx) = channel();
        let (worker_tx, worker_rx) = channel();
        let terminate = Arc::new(AtomicBool::new(false));
        let flag = terminate.clone();
        let queue = tx.clone();
        let waker = s.waker.borrow().clone();
        let sink = Arc::new(move |event| {
            let _ = worker_tx.send(event);
            if let Some(wake) = &waker {
                wake();
            }
        });
        std::thread::Builder::new()
            .name("lumen-audio-worklet".to_owned())
            .stack_size(crate::worker::WORKER_STACK_SIZE)
            .spawn(move || {
                crate::worker::worker_main_with(
                    options,
                    services,
                    sink,
                    rx,
                    flag,
                    queue,
                    Arc::new(AtomicUsize::new(0)),
                    Some(WorkletInit { sample_rate }),
                )
            })
            .map_err(|e| format!("cannot start the audio worklet: {e}"))?;
        Ok(PageWorklet {
            tx,
            rx: worker_rx,
            terminate,
            bridges: RefCell::new(Vec::new()),
            closed: Cell::new(false),
        })
    }

    pub(crate) fn add_module(&self, job: u32, url: Url) {
        let _ = self
            .tx
            .send(ToWorker::Worklet(WorkletCommand::AddModule { job, url }));
    }

    /// Wakes the worklet loop (the bridge calls it from the audio thread).
    pub(crate) fn waker(&self) -> AudioNotify {
        let tx = self.tx.clone();
        Arc::new(move || {
            let _ = tx.send(ToWorker::Wake);
        })
    }

    pub(crate) fn create(
        &self,
        node: u32,
        name: String,
        options: String,
        port: Parcel,
        bridge: Arc<WorkletBridge>,
    ) {
        if self.closed.get() {
            bridge.close();
        }
        self.bridges.borrow_mut().push((node, bridge.clone()));
        let _ = self.tx.send(ToWorker::Worklet(WorkletCommand::Create {
            node,
            name,
            options,
            port,
            bridge,
        }));
    }

    /// The next event from the worklet thread; `Closed` once it is gone.
    pub(crate) fn next_event(&self) -> Option<FromWorker> {
        if self.closed.get() {
            return None;
        }
        match self.rx.try_recv() {
            Ok(FromWorker::Closed) | Err(TryRecvError::Disconnected) => {
                self.close();
                Some(FromWorker::Closed)
            }
            Ok(event) => Some(event),
            Err(TryRecvError::Empty) => None,
        }
    }

    fn close(&self) {
        self.closed.set(true);
        for (_, bridge) in self.bridges.borrow().iter() {
            bridge.close();
        }
    }

    /// The page dropped the node, whose processor is over.
    pub(crate) fn release(&self, node: u32) {
        self.bridges.borrow_mut().retain(|(id, bridge)| {
            if *id == node {
                bridge.close();
            }
            *id != node
        });
    }
}

impl Drop for PageWorklet {
    fn drop(&mut self) {
        self.terminate.store(true, Ordering::Relaxed);
        let _ = self.tx.send(ToWorker::Terminate);
        self.close();
    }
}
