//! Process-wide Web Audio engine: one audio thread, one WASAPI stream,
//! a mixer for every running context, plus offline contexts and
//! `decodeAudioData`.
//!
//! The tab thread never blocks on this: online contexts own a shared state
//! and an mpsc sender; the audio thread drains commands, renders 128-frame
//! quanta and writes interleaved f32 to the device. With no running context
//! (suspended/closed) the thread blocks on the channel and the device stream
//! is closed, so idle CPU is ~0.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use lumen_common::media::{
    AnalyserMode, AnalyserRing, AudioBufferData, AudioCommand, AudioContextDesc,
    AudioContextHandle, AudioContextState, AudioEngine, AudioNodeKind, AudioSink,
    ChannelInterpretation,
};

use super::bus::{Bus, MAX_CHANNELS, QUANTUM};
use super::convolver::Reverb;
use super::graph::{
    Graph, LISTENER, Node, ParamCells, Prepared, Report, option, param_cells, worklet_params,
};
use super::wave::{PeriodicWave, Shape};
use super::{decode, fft, filter};

/// Most channels the output stream is opened with (WASAPI speaker layouts).
const MAX_DEVICE_CHANNELS: usize = 8;

fn state_code(state: AudioContextState) -> u8 {
    match state {
        AudioContextState::Suspended => 0,
        AudioContextState::Running => 1,
        AudioContextState::Closed => 2,
    }
}

fn state_from(code: u8) -> AudioContextState {
    match code {
        0 => AudioContextState::Suspended,
        1 => AudioContextState::Running,
        _ => AudioContextState::Closed,
    }
}

/// One step for the render thread.
enum Op {
    Command(AudioCommand),
    Install(u32, Prepared),
    Reap,
}

/// The last `getFloatFrequencyData`/`getByteFrequencyData` analysis of an
/// analyser; reads at the same context time share it.
#[derive(Default)]
struct Analysis {
    time: Option<f64>,
    magnitudes: Vec<f32>,
}

/// A node's parameter values, with the number of `value` sets sent for each.
struct Values {
    cells: ParamCells,
    sent: Vec<u32>,
}

impl Values {
    fn new(cells: ParamCells) -> Values {
        Values {
            sent: vec![0; cells.len()],
            cells,
        }
    }
}

/// What the tab thread keeps of a context's nodes.
struct Registry {
    /// What the audio thread hands back (offline renders pass it on
    /// themselves).
    reports: Option<Receiver<Report>>,
    ended: Vec<u32>,
    /// Nodes were released since the graph was last asked to reap.
    released: bool,
    /// Ids of freed nodes, and the lowest never used one.
    free: Vec<u32>,
    next: u32,
    values: HashMap<u32, Values>,
    rings: HashMap<u32, Arc<AnalyserRing>>,
    analyses: HashMap<u32, Analysis>,
    meters: HashMap<u32, Arc<AtomicU32>>,
    oscillators: HashSet<u32>,
    /// `ConvolverNode.normalize`.
    convolvers: HashMap<u32, bool>,
    /// Keeps the context's basic waveforms alive between oscillators.
    waves: Vec<Arc<PeriodicWave>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Registry {
    fn new(graph: &Graph, reports: Option<Receiver<Report>>) -> Registry {
        Registry {
            reports,
            ended: Vec::new(),
            released: false,
            free: Vec::new(),
            next: 1,
            values: HashMap::from([(LISTENER, Values::new(graph.listener_cells()))]),
            rings: HashMap::new(),
            analyses: HashMap::new(),
            meters: HashMap::new(),
            oscillators: HashSet::new(),
            convolvers: HashMap::new(),
            waves: Vec::new(),
        }
    }

    /// Take in a report; dropping it frees the node.
    fn absorb(&mut self, report: Report) {
        if report.free {
            self.free.push(report.node);
        } else if report.ended {
            self.ended.push(report.node);
        }
    }

    /// False when there was nothing to take in.
    fn collect(&mut self) -> bool {
        let mut any = false;
        while let Some(report) = self.reports.as_ref().and_then(|r| r.try_recv().ok()) {
            self.absorb(report);
            any = true;
        }
        any
    }

    fn node_id(&mut self) -> u32 {
        self.collect();
        self.free.pop().unwrap_or_else(|| {
            self.next += 1;
            self.next - 1
        })
    }

    fn take_ended(&mut self) -> Vec<u32> {
        self.collect();
        std::mem::take(&mut self.ended)
    }

    fn param_value(&self, node: u32, param: u8) -> Option<f32> {
        let values = self.values.get(&node)?;
        let cell = values.cells.get(param as usize)?.load(Ordering::Acquire);
        let seen = (cell >> 32) as u32;
        (seen == values.sent[param as usize]).then(|| f32::from_bits(cell as u32))
    }

    fn basic_wave(&mut self, rate: f64, shape: Shape) -> Arc<PeriodicWave> {
        let wave = PeriodicWave::basic(rate, shape);
        if !self.waves.iter().any(|w| Arc::ptr_eq(w, &wave)) {
            self.waves.push(wave.clone());
        }
        wave
    }

    /// Turn a command into render-thread steps, doing the expensive part
    /// (wavetables, impulse response spectra) here.
    fn prepare(&mut self, command: AudioCommand, rate: f64, mut send: impl FnMut(Op)) {
        match command {
            AudioCommand::CreateNode {
                node,
                kind,
                count,
                mut ring,
            } => {
                let mut meter = None;
                match kind {
                    AudioNodeKind::Analyser => {
                        let ring = ring.get_or_insert_default();
                        self.rings.insert(node, ring.clone());
                    }
                    AudioNodeKind::Oscillator => {
                        self.oscillators.insert(node);
                        self.basic_wave(rate, Shape::Sine);
                    }
                    AudioNodeKind::Convolver => {
                        self.convolvers.insert(node, true);
                    }
                    AudioNodeKind::Compressor => {
                        let shared = Arc::new(AtomicU32::new(0));
                        self.meters.insert(node, shared.clone());
                        meter = Some(shared);
                    }
                    _ => {}
                }
                let new = Node::create(rate, kind, count, ring);
                if let Some(cells) = new.cells() {
                    self.values.insert(node, Values::new(cells));
                }
                send(Op::Install(node, Prepared::Node(new)));
                if let Some(meter) = meter {
                    send(Op::Install(node, Prepared::Meter(meter)));
                }
            }
            AudioCommand::SetWorklet { node, bridge } => {
                let params = worklet_params(&bridge);
                if let Some(cells) = param_cells(&params) {
                    self.values.insert(node, Values::new(cells));
                }
                send(Op::Install(node, Prepared::Worklet(bridge, params)));
            }
            AudioCommand::SetParam { node, param, .. }
            | AudioCommand::InitParam { node, param, .. } => {
                let values = self.values.get_mut(&node);
                if let Some(sent) = values.and_then(|v| v.sent.get_mut(param as usize)) {
                    *sent = sent.wrapping_add(1);
                }
                send(Op::Command(command));
            }
            AudioCommand::ReleaseNode { node } => {
                self.released = true;
                self.values.remove(&node);
                self.rings.remove(&node);
                self.analyses.remove(&node);
                self.meters.remove(&node);
                self.oscillators.remove(&node);
                self.convolvers.remove(&node);
                send(Op::Command(command));
            }
            AudioCommand::SetOption {
                node,
                option: option::OSC_TYPE,
                value,
            } if self.oscillators.contains(&node) => {
                if let Some(shape) = Shape::from_option(value) {
                    let wave = self.basic_wave(rate, shape);
                    send(Op::Install(node, Prepared::Wave(wave)));
                }
            }
            AudioCommand::SetOption {
                node,
                option: option::CONVOLVER_NORMALIZE,
                value,
            } if self.convolvers.contains_key(&node) => {
                self.convolvers.insert(node, value != 0.0);
            }
            AudioCommand::SetWave {
                node,
                real,
                imag,
                normalize,
            } => {
                let wave = PeriodicWave::new(rate, &real, &imag, normalize);
                send(Op::Install(node, Prepared::Wave(Arc::new(wave))));
            }
            AudioCommand::SetBuffer { node, buffer } if self.convolvers.contains_key(&node) => {
                let normalize = self.convolvers[&node];
                let reverb = buffer
                    .and_then(|b| Reverb::new(&b.channels, rate, normalize))
                    .map(Box::new);
                send(Op::Install(node, Prepared::Reverb(reverb)));
            }
            command => send(Op::Command(command)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn analyser_data(
        &mut self,
        node: u32,
        mode: AnalyserMode,
        fft_size: u32,
        min_db: f64,
        max_db: f64,
        smoothing: f64,
        time: f64,
    ) -> Option<Vec<f32>> {
        let ring = self.rings.get(&node)?;
        let size = (fft_size as usize).clamp(32, 32768).next_power_of_two();
        match mode {
            AnalyserMode::ByteTimeDomain => return Some(fft::time_to_bytes(&ring.latest(size))),
            AnalyserMode::FloatTimeDomain => return Some(ring.latest(size)),
            AnalyserMode::ByteFrequency | AnalyserMode::FloatFrequency => {}
        }
        let analysis = self.analyses.entry(node).or_default();
        if analysis.time.is_none_or(|t| time > t) || analysis.magnitudes.len() != size / 2 {
            analysis.time = Some(time);
            fft::magnitude_spectrum(&ring.latest(size), smoothing, &mut analysis.magnitudes);
        }
        Some(if mode == AnalyserMode::ByteFrequency {
            fft::magnitudes_to_bytes(&analysis.magnitudes, min_db, max_db)
        } else {
            fft::magnitudes_to_db(&analysis.magnitudes)
        })
    }

    fn reduction(&self, node: u32) -> f32 {
        self.meters
            .get(&node)
            .map_or(0.0, |m| f32::from_bits(m.load(Ordering::Relaxed)))
    }
}

/// State shared by an online context's JS handle and the audio thread.
struct OnlineShared {
    rate: f64,
    state: AtomicU8,
    frames: AtomicU64,
    /// Seconds (`f64` bits) of sound in front of the device.
    latency: AtomicU64,
    /// The audio thread has not handled the last [`Op::Reap`] yet.
    reaping: AtomicBool,
    /// See `AudioContextHandle::audible`, and who wants to know.
    audible: AtomicBool,
    watcher: OnceLock<Arc<dyn Fn() + Send + Sync>>,
}

impl OnlineShared {
    fn new(rate: f64, state: AudioContextState) -> OnlineShared {
        OnlineShared {
            rate,
            state: AtomicU8::new(state_code(state)),
            frames: AtomicU64::new(0),
            latency: AtomicU64::new(0),
            reaping: AtomicBool::new(false),
            audible: AtomicBool::new(false),
            watcher: OnceLock::new(),
        }
    }

    fn set_audible(&self, audible: bool) {
        if self.audible.swap(audible, Ordering::AcqRel) != audible
            && let Some(watcher) = self.watcher.get()
        {
            watcher();
        }
    }

    fn state(&self) -> AudioContextState {
        state_from(self.state.load(Ordering::Acquire))
    }

    fn running(&self) -> bool {
        self.state.load(Ordering::Acquire) == 1
    }
}

enum EngineMsg {
    Create {
        id: u32,
        shared: Arc<OnlineShared>,
        graph: Box<Graph>,
    },
    Op {
        id: u32,
        op: Op,
    },
    Close {
        id: u32,
    },
}

/// JS-side handle for an `AudioContext` (online).
struct OnlineHandle {
    id: u32,
    shared: Arc<OnlineShared>,
    registry: Mutex<Registry>,
    tx: Sender<EngineMsg>,
}

impl AudioContextHandle for OnlineHandle {
    fn send(&self, command: AudioCommand) {
        if let AudioCommand::SetState { state } = &command {
            self.shared
                .state
                .store(state_code(*state), Ordering::Release);
            if *state == AudioContextState::Closed {
                let _ = self.tx.send(EngineMsg::Close { id: self.id });
                return;
            }
        }
        lock(&self.registry).prepare(command, self.shared.rate, |op| {
            let _ = self.tx.send(EngineMsg::Op { id: self.id, op });
        });
    }

    fn state(&self) -> AudioContextState {
        self.shared.state()
    }

    fn audible(&self) -> bool {
        self.shared.running() && self.shared.audible.load(Ordering::Acquire)
    }

    fn watch_sound(&self, changed: Arc<dyn Fn() + Send + Sync>) {
        let _ = self.shared.watcher.set(changed);
    }

    fn output_latency(&self) -> f64 {
        if self.shared.running() {
            f64::from_bits(self.shared.latency.load(Ordering::Acquire))
        } else {
            0.0
        }
    }

    fn current_time(&self) -> f64 {
        self.shared.frames.load(Ordering::Acquire) as f64 / self.shared.rate
    }

    fn sample_rate(&self) -> f64 {
        self.shared.rate
    }

    fn render_offline(&self) -> Option<AudioBufferData> {
        None
    }

    fn analyser_data(
        &self,
        node: u32,
        mode: AnalyserMode,
        fft_size: u32,
        min_db: f64,
        max_db: f64,
        smoothing: f64,
    ) -> Option<Vec<f32>> {
        let time = self.current_time();
        lock(&self.registry).analyser_data(node, mode, fft_size, min_db, max_db, smoothing, time)
    }

    fn take_ended(&self) -> Vec<u32> {
        lock(&self.registry).take_ended()
    }

    fn node_id(&self) -> u32 {
        lock(&self.registry).node_id()
    }

    fn reap(&self) -> bool {
        // Read first: what a handled reap handed over is then collected here.
        let waiting = self.shared.reaping.load(Ordering::Acquire)
            && self.shared.state() != AudioContextState::Closed;
        let mut registry = lock(&self.registry);
        let any = registry.collect();
        if waiting {
            return true;
        }
        if !any && !registry.released {
            return false;
        }
        registry.released = false;
        self.shared.reaping.store(true, Ordering::Release);
        let op = Op::Reap;
        self.tx.send(EngineMsg::Op { id: self.id, op }).is_ok()
    }

    fn param_value(&self, node: u32, param: u8) -> Option<f32> {
        lock(&self.registry).param_value(node, param)
    }

    fn suspend_at(&self, _frame: u64) -> bool {
        false
    }

    fn take_suspended(&self) -> Option<u64> {
        None
    }

    fn resume_offline(&self) {}

    fn reduction(&self, node: u32) -> f32 {
        lock(&self.registry).reduction(node)
    }
}

/// Offline context: commands queue up and apply to the graph at quantum
/// boundaries; rendering runs once (on a helper thread) and returns the
/// buffer. The tab thread never waits for the render: script processors and
/// worklets answer the render thread while it runs, and their handlers may
/// change the graph and read `currentTime` meanwhile.
struct OfflineHandle {
    /// Taken by the render.
    graph: Mutex<Option<Graph>>,
    /// Steps not yet applied to the graph.
    queued: Mutex<Vec<Op>>,
    registry: Mutex<Registry>,
    /// Frames rendered so far (`currentTime`).
    frames: AtomicU64,
    state: AtomicU8,
    rate: f64,
    length: usize,
    channels: usize,
    pause: Mutex<Pause>,
    resumed: Condvar,
}

/// `OfflineAudioContext.suspend()`.
#[derive(Default)]
struct Pause {
    /// Frames to stop ahead of.
    frames: BTreeSet<u64>,
    /// The render waits here, and whether the page was told.
    at: Option<(u64, bool)>,
}

impl OfflineHandle {
    fn new(rate: f64, length: usize, channels: usize) -> OfflineHandle {
        let graph = Graph::new(rate);
        OfflineHandle {
            registry: Mutex::new(Registry::new(&graph, None)),
            graph: Mutex::new(Some(graph)),
            queued: Mutex::new(Vec::new()),
            frames: AtomicU64::new(0),
            state: AtomicU8::new(state_code(AudioContextState::Suspended)),
            rate,
            length,
            channels,
            pause: Mutex::new(Pause::default()),
            resumed: Condvar::new(),
        }
    }

    /// Between two quanta: exchange commands and reports with the page, and
    /// wait while suspended. False once the context is closed.
    fn step(&self, graph: &mut Graph) -> bool {
        loop {
            let ops = std::mem::take(&mut *lock(&self.queued));
            for op in ops {
                apply(graph, op);
            }
            {
                let mut registry = lock(&self.registry);
                graph.take_reports().for_each(|r| registry.absorb(r));
            }
            let mut pause = lock(&self.pause);
            let frame = graph.frame();
            self.frames.store(frame, Ordering::Release);
            let closed = || self.state() == AudioContextState::Closed;
            if closed() || !pause.frames.remove(&frame) {
                return !closed();
            }
            pause.at = Some((frame, false));
            while pause.at.is_some() && !closed() {
                pause = self.resumed.wait(pause).unwrap_or_else(|e| e.into_inner());
            }
        }
    }
}

impl AudioContextHandle for OfflineHandle {
    fn send(&self, command: AudioCommand) {
        if let AudioCommand::SetState { state } = &command {
            let _pause = lock(&self.pause);
            self.state.store(state_code(*state), Ordering::Release);
            if *state == AudioContextState::Closed {
                self.resumed.notify_all();
                return;
            }
        }
        let mut queued = lock(&self.queued);
        lock(&self.registry).prepare(command, self.rate, |op| queued.push(op));
    }

    fn state(&self) -> AudioContextState {
        state_from(self.state.load(Ordering::Acquire))
    }

    fn current_time(&self) -> f64 {
        self.frames.load(Ordering::Acquire).min(self.length as u64) as f64 / self.rate
    }

    fn sample_rate(&self) -> f64 {
        self.rate
    }

    fn render_offline(&self) -> Option<AudioBufferData> {
        let mut graph = lock(&self.graph).take()?;
        let channels =
            graph.render_offline_with(self.channels, self.length, |graph| self.step(graph));
        {
            let mut registry = lock(&self.registry);
            graph.take_reports().for_each(|r| registry.absorb(r));
        }
        self.frames.store(self.length as u64, Ordering::Release);
        self.state
            .store(state_code(AudioContextState::Closed), Ordering::Release);
        Some(AudioBufferData {
            sample_rate: self.rate,
            channels,
        })
    }

    fn suspend_at(&self, frame: u64) -> bool {
        let mut pause = lock(&self.pause);
        let now = self.frames.load(Ordering::Acquire);
        // A running render is already past the check for its current frame.
        let started = lock(&self.graph).is_none();
        if frame < now || (frame == now && started && pause.at.is_none()) {
            return false;
        }
        pause.frames.insert(frame)
    }

    fn take_suspended(&self) -> Option<u64> {
        let mut pause = lock(&self.pause);
        let (frame, told) = pause.at.as_mut()?;
        (!std::mem::replace(told, true)).then_some(*frame)
    }

    fn resume_offline(&self) {
        lock(&self.pause).at = None;
        self.resumed.notify_all();
    }

    fn analyser_data(
        &self,
        node: u32,
        mode: AnalyserMode,
        fft_size: u32,
        min_db: f64,
        max_db: f64,
        smoothing: f64,
    ) -> Option<Vec<f32>> {
        let time = self.current_time();
        lock(&self.registry).analyser_data(node, mode, fft_size, min_db, max_db, smoothing, time)
    }

    fn take_ended(&self) -> Vec<u32> {
        lock(&self.registry).take_ended()
    }

    fn node_id(&self) -> u32 {
        lock(&self.registry).node_id()
    }

    fn reap(&self) -> bool {
        // The render does it at every quantum.
        false
    }

    fn param_value(&self, node: u32, param: u8) -> Option<f32> {
        lock(&self.registry).param_value(node, param)
    }

    fn reduction(&self, node: u32) -> f32 {
        lock(&self.registry).reduction(node)
    }
}

fn apply(graph: &mut Graph, op: Op) {
    match op {
        Op::Command(command) => graph.apply(command),
        Op::Install(node, prepared) => graph.install(node, prepared),
        Op::Reap => graph.reap(),
    }
}

struct Slot {
    graph: Box<Graph>,
    shared: Arc<OnlineShared>,
    resampler: Resampler,
    /// `destination.channelCount`.
    channels: usize,
    sink: AudioSink,
    muted: bool,
    /// Frame of its graph after which it was silent.
    heard: u64,
}

impl Slot {
    /// Run `work` for this context; `false`: it panicked, and the context is
    /// closed. (All pages share the thread: the others play on.)
    fn guarded(&mut self, work: impl FnOnce(&mut Slot)) -> bool {
        let work = std::panic::AssertUnwindSafe(|| work(self));
        let whole = std::panic::catch_unwind(work).is_ok();
        if !whole {
            let closed = state_code(AudioContextState::Closed);
            self.shared.state.store(closed, Ordering::Release);
        }
        whole
    }
}

/// One context's output in the device's channel count and rate.
struct Resampler {
    /// Interleaved frames at the context's rate not yet played out.
    buf: Vec<f32>,
    pos: f64,
    /// The context's output mixed to the device's channels.
    mixed: Bus,
}

impl Resampler {
    fn new() -> Resampler {
        Resampler {
            buf: Vec::new(),
            pos: 0.0,
            mixed: Bus::new(2),
        }
    }

    /// Render one quantum and hand its blocks to `take`.
    fn quantum(&mut self, graph: &mut Graph, channels: usize) -> &Bus {
        graph.render_quantum();
        self.mixed.set_channels(channels);
        self.mixed.clear();
        self.mixed
            .mix_from(graph.mix(), ChannelInterpretation::Speakers);
        &self.mixed
    }

    /// Add whole quanta of `graph` to the interleaved `mix`. Whether there is
    /// anything to hear in them.
    fn pull(
        &mut self,
        graph: &mut Graph,
        device_rate: f64,
        channels: usize,
        mix: &mut [f32],
    ) -> bool {
        let mut loud = false;
        if self.mixed.channels() != channels {
            self.buf.clear();
            self.pos = 0.0;
        }
        let rate = graph.sample_rate();
        if rate == device_rate {
            for chunk in mix.chunks_exact_mut(QUANTUM * channels) {
                let bus = self.quantum(graph, channels);
                if bus.is_silent() {
                    continue;
                }
                loud = loud || is_loud(bus);
                for (c, block) in bus.blocks().iter().enumerate() {
                    for (y, x) in chunk[c..].iter_mut().step_by(channels).zip(block) {
                        *y += x;
                    }
                }
            }
            return loud;
        }
        let step = rate / device_rate.max(1.0);
        for frame in mix.chunks_exact_mut(channels) {
            let at = self.pos as usize;
            while (at + 2) * channels > self.buf.len() {
                let start = self.buf.len();
                self.buf.resize(start + QUANTUM * channels, 0.0);
                self.quantum(graph, channels);
                loud = loud || is_loud(&self.mixed);
                for (c, block) in self.mixed.blocks().iter().enumerate() {
                    let out = self.buf[start + c..].iter_mut().step_by(channels);
                    for (y, x) in out.zip(block) {
                        *y = *x;
                    }
                }
            }
            let t = (self.pos - at as f64) as f32;
            let (a, b) = self.buf[at * channels..].split_at(channels);
            for ((y, a), b) in frame.iter_mut().zip(a).zip(b) {
                *y += a + (b - a) * t;
            }
            self.pos += step;
        }
        let consumed = self.pos as usize;
        if consumed > 2048 {
            self.buf.drain(..consumed * channels);
            self.pos -= consumed as f64;
        }
        loud
    }
}

/// Above the noise of silence (−80 dB).
fn is_loud(bus: &Bus) -> bool {
    !bus.is_silent() && bus.blocks().iter().flatten().any(|x| x.abs() > 1e-4)
}

/// The mixer owns every online context; the audio thread and the unit tests
/// drive it identically.
struct Mixer {
    device_rate: f64,
    contexts: HashMap<u32, Slot>,
    mix_buffer: Vec<f32>,
    /// Where muted contexts go.
    unheard: Vec<f32>,
}

impl Mixer {
    fn new(device_rate: f64) -> Mixer {
        Mixer {
            device_rate,
            contexts: HashMap::new(),
            mix_buffer: Vec::new(),
            unheard: Vec::new(),
        }
    }

    fn any_running(&self) -> bool {
        self.contexts.values().any(|s| s.shared.running())
    }

    /// Whether a running context plays to `sink`.
    fn plays_to(&self, sink: &AudioSink) -> bool {
        let mut slots = self.contexts.values();
        slots.any(|s| s.shared.running() && s.sink == *sink)
    }

    /// The sinks of running contexts, but for those of `open`.
    fn new_sinks(&self, open: &[Output]) -> Vec<AudioSink> {
        let mut new: Vec<AudioSink> = Vec::new();
        for slot in self.contexts.values().filter(|s| s.shared.running()) {
            if !new.contains(&slot.sink) && open.iter().all(|o| o.to != slot.sink) {
                new.push(slot.sink.clone());
            }
        }
        new
    }

    /// `seconds` of sound wait in front of `sink`.
    fn set_latency(&self, sink: &AudioSink, seconds: f64) {
        for slot in self.contexts.values().filter(|s| s.sink == *sink) {
            let heard = slot.shared.running() && *sink != AudioSink::None;
            let seconds = if heard { seconds } else { 0.0 };
            slot.shared
                .latency
                .store(seconds.to_bits(), Ordering::Release);
        }
    }

    /// The widest destination of a running context (at least stereo).
    fn channels(&self, sink: &AudioSink) -> usize {
        self.contexts
            .values()
            .filter(|s| s.shared.running() && s.sink == *sink)
            .map(|s| s.channels)
            .fold(2, usize::max)
            .min(MAX_DEVICE_CHANNELS)
    }

    fn apply(&mut self, msg: EngineMsg) {
        match msg {
            EngineMsg::Create { id, shared, graph } => {
                let slot = Slot {
                    graph,
                    shared,
                    resampler: Resampler::new(),
                    channels: 2,
                    sink: AudioSink::Default,
                    muted: false,
                    heard: 0,
                };
                self.contexts.insert(id, slot);
            }
            EngineMsg::Op { id, op } => {
                let Some(slot) = self.contexts.get_mut(&id) else {
                    return;
                };
                match &op {
                    Op::Command(AudioCommand::SetState { state }) => {
                        slot.shared
                            .state
                            .store(state_code(*state), Ordering::Release);
                    }
                    Op::Command(AudioCommand::SetChannels { node: 0, count, .. }) => {
                        slot.channels = (*count as usize).clamp(1, MAX_CHANNELS);
                    }
                    Op::Command(AudioCommand::SetSink { sink }) => slot.sink.clone_from(sink),
                    Op::Command(AudioCommand::SetMuted { muted }) => slot.muted = *muted,
                    _ => {}
                }
                let reap = matches!(op, Op::Reap);
                let whole = slot.guarded(|slot| apply(&mut slot.graph, op));
                if reap {
                    slot.shared.reaping.store(false, Ordering::Release);
                }
                if !whole {
                    self.contexts.remove(&id);
                }
            }
            EngineMsg::Close { id } => {
                self.contexts.remove(&id);
            }
        }
    }

    fn apply_all(&mut self, rx: &Receiver<EngineMsg>) {
        while let Ok(msg) = rx.try_recv() {
            self.apply(msg);
        }
    }

    /// Render `quanta` device-rate quanta of every context running to `sink`
    /// into interleaved frames and publish each context's clock.
    /// AudioWorklet outputs are waited for until `deadline`.
    fn mix_into(
        &mut self,
        sink: &AudioSink,
        quanta: usize,
        channels: usize,
        deadline: Instant,
    ) -> &[f32] {
        self.mix_buffer.clear();
        self.mix_buffer.resize(quanta * QUANTUM * channels, 0.0);
        let (rate, mix) = (self.device_rate, &mut self.mix_buffer);
        let unheard = &mut self.unheard;
        self.contexts.retain(|_, slot| {
            if !slot.shared.running() || slot.sink != *sink {
                return true;
            }
            slot.guarded(|slot| {
                slot.graph.set_deadline(deadline);
                let to = if slot.muted {
                    unheard.resize(mix.len(), 0.0);
                    &mut *unheard
                } else {
                    &mut *mix
                };
                let loud = slot.resampler.pull(&mut slot.graph, rate, channels, to);
                let frame = slot.graph.frame();
                slot.shared.frames.store(frame, Ordering::Release);
                if loud {
                    slot.heard = frame;
                }
                // (A second goes by before it counts as silent.)
                let audible = loud
                    || (slot.shared.audible.load(Ordering::Relaxed)
                        && (frame - slot.heard) as f64 <= slot.shared.rate);
                slot.shared.set_audible(audible);
            })
        });
        &self.mix_buffer
    }
}

// ---------------------------------------------------------------------------
// Device sinks
// ---------------------------------------------------------------------------

trait Sink {
    /// Frames the device can take now; `None`: it is gone.
    fn available(&mut self) -> Option<usize>;
    /// Frames queued and not played yet when it can take `available`.
    fn queued(&self, available: usize) -> usize;
    /// Writes whole frames; returns the frames consumed.
    fn write(&mut self, samples: &[f32]) -> usize;
}

#[cfg(windows)]
struct DeviceSink {
    out: crate::sys::AudioOut,
    /// Capacity of the device's queue.
    capacity: usize,
}

#[cfg(windows)]
impl Sink for DeviceSink {
    fn available(&mut self) -> Option<usize> {
        self.out.available().ok().map(|frames| frames as usize)
    }

    fn queued(&self, available: usize) -> usize {
        self.capacity.saturating_sub(available)
    }

    fn write(&mut self, samples: &[f32]) -> usize {
        self.out.write(samples).unwrap_or(0) as usize
    }
}

/// Real-time paced sink used when there is no output device (and by the
/// `LUMEN_AUDIO_NULL` test hook) so contexts still advance and
/// `LUMEN_AUDIO_DUMP` captures the mix.
struct NullSink {
    rate: f64,
    channels: usize,
    start: Instant,
    written: u64,
}

impl NullSink {
    fn new(rate: f64, channels: usize) -> NullSink {
        NullSink {
            rate,
            channels,
            start: Instant::now(),
            written: 0,
        }
    }
}

impl Sink for NullSink {
    fn available(&mut self) -> Option<usize> {
        let elapsed = self.start.elapsed().as_secs_f64();
        let target = (elapsed * self.rate) as u64;
        Some(target.saturating_sub(self.written).min(4096) as usize)
    }

    fn queued(&self, _available: usize) -> usize {
        0
    }

    fn write(&mut self, samples: &[f32]) -> usize {
        let frames = samples.len() / self.channels;
        self.written += frames as u64;
        frames
    }
}

/// `LUMEN_AUDIO_DUMP=<path>`: write the rendered device mix as 32-bit float
/// WAV, for headless verification of audible output.
struct WavDump {
    file: std::fs::File,
    frames: u32,
    rate: u32,
    channels: u16,
}

impl WavDump {
    fn from_env(rate: f64, channels: usize) -> Option<WavDump> {
        let path = std::env::var_os("LUMEN_AUDIO_DUMP")?;
        let mut file = std::fs::File::create(path).ok()?;
        let (rate, channels) = (rate as u32, channels as u16);
        write_wav_header(&mut file, rate, channels, 0).ok()?;
        Some(WavDump {
            file,
            frames: 0,
            rate,
            channels,
        })
    }

    fn write(&mut self, samples: &[f32]) {
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        if self.file.write_all(&bytes).is_ok() {
            self.frames += samples.len() as u32 / self.channels as u32;
        }
    }
}

impl Drop for WavDump {
    fn drop(&mut self) {
        let _ = self.file.seek(SeekFrom::Start(0));
        let _ = write_wav_header(&mut self.file, self.rate, self.channels, self.frames);
    }
}

fn write_wav_header(
    file: &mut std::fs::File,
    rate: u32,
    channels: u16,
    frames: u32,
) -> std::io::Result<()> {
    let bits: u16 = 32;
    let block = channels as u32 * (bits as u32 / 8);
    let data = frames.saturating_mul(block);
    file.write_all(b"RIFF")?;
    file.write_all(&(36 + data).to_le_bytes())?;
    file.write_all(b"WAVEfmt ")?;
    file.write_all(&16u32.to_le_bytes())?;
    file.write_all(&3u16.to_le_bytes())?; // IEEE float
    file.write_all(&channels.to_le_bytes())?;
    file.write_all(&rate.to_le_bytes())?;
    file.write_all(&(rate * block).to_le_bytes())?;
    file.write_all(&(block as u16).to_le_bytes())?;
    file.write_all(&bits.to_le_bytes())?;
    file.write_all(b"data")?;
    file.write_all(&data.to_le_bytes())?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Audio thread
// ---------------------------------------------------------------------------

/// Quanta rendered before they are handed to the device.
const BATCH: usize = 8;
/// Shortest time a batch may wait for AudioWorklet processors.
const MIN_WORKLET_WAIT: Duration = Duration::from_millis(10);

/// An open device stream.
struct Output {
    to: AudioSink,
    sink: Box<dyn Sink>,
    channels: usize,
    dump: Option<WavDump>,
}

fn run_engine(rx: Receiver<EngineMsg>, device_rate: f64, device_channels: usize) {
    #[cfg(windows)]
    let _com = crate::sys::com::ComGuard::new();
    let mut mixer = Mixer::new(device_rate);
    let mut outputs: Vec<Output> = Vec::new();
    let null = std::env::var_os("LUMEN_AUDIO_NULL").is_some();

    loop {
        if !mixer.any_running() {
            // No device stream and no rendering while every context is
            // suspended/closed: block until a command arrives.
            outputs.clear();
            match rx.recv() {
                Ok(msg) => mixer.apply(msg),
                Err(_) => break,
            }
            continue;
        }
        mixer.apply_all(&rx);
        // (One WASAPI stream per device; each has its own pace.)
        let most = device_channels.max(2);
        outputs.retain(|o| mixer.plays_to(&o.to) && o.channels == mixer.channels(&o.to).min(most));
        for to in mixer.new_sinks(&outputs) {
            let channels = mixer.channels(&to).min(most);
            outputs.push(Output {
                sink: open_sink(device_rate, channels, &to, null),
                channels,
                dump: outputs
                    .iter()
                    .all(|o| o.dump.is_none())
                    .then(|| WavDump::from_env(device_rate, channels))
                    .flatten(),
                to,
            });
        }
        let mut idle = true;
        outputs.retain_mut(|out| {
            let Some(available) = out.sink.available() else {
                // The endpoint is gone: open it, or what replaced it, again.
                return false;
            };
            let quanta = (available / QUANTUM).min(BATCH);
            if quanta == 0 {
                return true;
            }
            // Processors may use half of the time until the device runs dry.
            let queued = out.sink.queued(available) as f64 / device_rate;
            let wait = Duration::from_secs_f64(queued / 2.0).max(MIN_WORKLET_WAIT);
            let samples = mixer.mix_into(&out.to, quanta, out.channels, Instant::now() + wait);
            if let Some(dump) = out.dump.as_mut() {
                dump.write(samples);
            }
            let written = out.sink.write(samples);
            idle &= written == 0;
            mixer.set_latency(&out.to, queued + written as f64 / device_rate);
            true
        });
        if idle {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

fn open_sink(device_rate: f64, channels: usize, to: &AudioSink, null: bool) -> Box<dyn Sink> {
    #[cfg(windows)]
    {
        let id = match to {
            AudioSink::Device(id) => Some(id.as_str()),
            _ => None,
        };
        if !null
            && *to != AudioSink::None
            && let Ok(out) = crate::sys::AudioOut::new(device_rate as u32, channels as u16, id)
        {
            // A new stream is empty.
            let capacity = out.available().unwrap_or(0) as usize;
            return Box::new(DeviceSink { out, capacity });
        }
    }
    let _ = (to, null);
    Box::new(NullSink::new(device_rate, channels))
}

// ---------------------------------------------------------------------------
// Public engine
// ---------------------------------------------------------------------------

/// Process-wide engine handle. Cheap; the audio thread starts on the first
/// context and stays blocked whenever nothing is running.
pub struct WebAudioEngine {
    tx: Sender<EngineMsg>,
    device_rate: f64,
    device_channels: usize,
    next_id: AtomicU64,
}

impl std::fmt::Debug for WebAudioEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebAudioEngine")
            .field("device_rate", &self.device_rate)
            .finish_non_exhaustive()
    }
}

impl Default for WebAudioEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl WebAudioEngine {
    pub fn new() -> WebAudioEngine {
        #[cfg(windows)]
        let format = crate::sys::wasapi::device_format();
        #[cfg(not(windows))]
        let format: Option<(u32, u16)> = None;
        let (device_rate, device_channels) = format.map_or((48_000.0, 2), |(rate, channels)| {
            (rate as f64, (channels as usize).clamp(1, MAX_CHANNELS))
        });
        let (tx, rx) = channel();
        std::thread::Builder::new()
            .name("lumen-webaudio".to_owned())
            .spawn(move || run_engine(rx, device_rate, device_channels))
            .expect("spawn web audio thread");
        WebAudioEngine {
            tx,
            device_rate,
            device_channels,
            next_id: AtomicU64::new(1),
        }
    }

    fn next_id(&self) -> u32 {
        (self.next_id.fetch_add(1, Ordering::Relaxed) & 0x7fff_ffff) as u32
    }
}

impl AudioEngine for WebAudioEngine {
    fn device_sample_rate(&self) -> f64 {
        self.device_rate
    }

    fn device_channels(&self) -> u32 {
        self.device_channels as u32
    }

    fn base_latency(&self) -> f64 {
        (BATCH * QUANTUM) as f64 / self.device_rate
    }

    fn create_context(&self, desc: AudioContextDesc) -> Option<Arc<dyn AudioContextHandle>> {
        let rate = if desc.sample_rate > 0.0 {
            desc.sample_rate.clamp(3000.0, 768_000.0)
        } else {
            self.device_rate
        };
        if desc.offline {
            return Some(Arc::new(OfflineHandle::new(
                rate,
                desc.length as usize,
                desc.channels.max(1) as usize,
            )));
        }
        let state = if desc.running {
            AudioContextState::Running
        } else {
            AudioContextState::Suspended
        };
        let shared = Arc::new(OnlineShared::new(rate, state));
        let id = self.next_id();
        let (graph, reports) = Graph::reporting(rate);
        let handle = Arc::new(OnlineHandle {
            id,
            shared: shared.clone(),
            registry: Mutex::new(Registry::new(&graph, Some(reports))),
            tx: self.tx.clone(),
        });
        let graph = Box::new(graph);
        let _ = self.tx.send(EngineMsg::Create { id, shared, graph });
        Some(handle)
    }

    fn decode(&self, bytes: &[u8], sample_rate: f64) -> Result<AudioBufferData, String> {
        decode::decode(bytes, sample_rate)
    }

    fn biquad_response(
        &self,
        kind: u8,
        params: [f32; 4],
        sample_rate: f64,
        frequencies: &[f32],
    ) -> (Vec<f32>, Vec<f32>) {
        let [frequency, detune, q, gain] = params;
        let nyquist = sample_rate / 2.0;
        filter::coefficients(kind, frequency, nyquist, detune, q, gain)
            .response(nyquist, frequencies)
    }

    fn iir_response(
        &self,
        feedforward: &[f64],
        feedback: &[f64],
        sample_rate: f64,
        frequencies: &[f32],
    ) -> (Vec<f32>, Vec<f32>) {
        filter::frequency_response(feedforward, feedback, sample_rate / 2.0, frequencies)
    }
}

impl Drop for OnlineHandle {
    fn drop(&mut self) {
        if self.shared.state() != AudioContextState::Closed {
            let _ = self.tx.send(EngineMsg::Close { id: self.id });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_common::media::{ChannelCountMode, WorkletBridge};

    const RATE: f64 = 48_000.0;

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    fn connect(src: u32, dst: u32) -> AudioCommand {
        AudioCommand::Connect {
            src,
            dst,
            output: 0,
            input: 0,
            param: u8::MAX,
        }
    }

    fn create(node: u32, kind: AudioNodeKind) -> AudioCommand {
        AudioCommand::CreateNode {
            node,
            kind,
            count: 1,
            ring: None,
        }
    }

    fn start(node: u32) -> AudioCommand {
        AudioCommand::Start {
            node,
            when: 0.0,
            offset: 0.0,
            duration: None,
        }
    }

    /// A mixer with one running context at `rate` built from `commands`.
    fn mixer(rate: f64, commands: Vec<AudioCommand>) -> (Mixer, Arc<OnlineShared>) {
        let shared = Arc::new(OnlineShared::new(rate, AudioContextState::Running));
        let mut mixer = Mixer::new(RATE);
        add_context(&mut mixer, 1, shared.clone(), commands);
        (mixer, shared)
    }

    fn add_context(
        mixer: &mut Mixer,
        id: u32,
        shared: Arc<OnlineShared>,
        commands: Vec<AudioCommand>,
    ) {
        let graph = Box::new(Graph::new(shared.rate));
        mixer.apply(EngineMsg::Create { id, shared, graph });
        for command in commands {
            mixer.apply(EngineMsg::Op {
                id,
                op: Op::Command(command),
            });
        }
    }

    /// The page asks again until the audio thread, however late, has handed
    /// over everything.
    #[test]
    fn reaping_waits_for_a_late_audio_thread() {
        let shared = Arc::new(OnlineShared::new(RATE, AudioContextState::Suspended));
        let (tx, rx) = std::sync::mpsc::channel();
        let (graph, reports) = Graph::reporting(RATE);
        let handle = OnlineHandle {
            id: 1,
            shared: shared.clone(),
            registry: Mutex::new(Registry::new(&graph, Some(reports))),
            tx,
        };
        let mut mixer = Mixer::new(RATE);
        mixer.apply(EngineMsg::Create {
            id: 1,
            shared,
            graph: Box::new(graph),
        });
        let release = || {
            let node = handle.node_id();
            handle.send(create(node, AudioNodeKind::Gain));
            handle.send(AudioCommand::ReleaseNode { node });
            node
        };
        let node = release();
        assert!(handle.reap());
        assert!(handle.reap(), "not handled yet");
        // Released after the request the audio thread is about to handle.
        let late = release();
        mixer.apply_all(&rx);
        assert!(handle.reap(), "handed over");
        mixer.apply_all(&rx);
        while handle.reap() {
            mixer.apply_all(&rx);
        }
        let free = lock(&handle.registry).free.clone();
        assert!(free.contains(&node) && free.contains(&late), "{free:?}");
        assert!(!handle.reap(), "nothing left to ask for");
    }

    #[test]
    fn muted_contexts_go_on_unheard() {
        let source = create(1, AudioNodeKind::ConstantSource);
        let commands = vec![source, connect(1, 0), start(1)];
        let (mut mixer, shared) = mixer(RATE, commands);
        let mut mute = |muted| {
            mixer.apply(EngineMsg::Op {
                id: 1,
                op: Op::Command(AudioCommand::SetMuted { muted }),
            });
            let mix = mixer.mix_into(&AudioSink::Default, 8, 2, soon());
            mix.iter().any(|&s| s != 0.0)
        };
        shared.watcher.set(Arc::new(|| ())).ok();
        assert!(!shared.audible.load(Ordering::Acquire));
        assert!(mute(false) && !mute(true) && mute(false));
        assert_eq!(shared.frames.load(Ordering::Acquire), 3 * 1024);
        assert!(shared.audible.load(Ordering::Acquire));
        // The source stops: silent a second later.
        mixer.apply(EngineMsg::Op {
            id: 1,
            op: Op::Command(AudioCommand::Disconnect {
                src: 1,
                dst: 0,
                output: 0,
                input: 0,
                param: u8::MAX,
            }),
        });
        for (batches, audible) in [(20, true), (30, false)] {
            for _ in 0..batches {
                mixer.mix_into(&AudioSink::Default, 8, 2, soon());
            }
            assert_eq!(shared.audible.load(Ordering::Acquire), audible);
        }
    }

    #[test]
    fn current_time_advances_only_while_running() {
        let (mut mixer, shared) = mixer(RATE, Vec::new());
        let set = |state| shared.state.store(state_code(state), Ordering::Release);
        mixer.mix_into(&AudioSink::Default, 8, 2, soon());
        assert_eq!(shared.frames.load(Ordering::Acquire), 1024);
        set(AudioContextState::Suspended);
        mixer.mix_into(&AudioSink::Default, 8, 2, soon());
        assert_eq!(shared.frames.load(Ordering::Acquire), 1024);
        set(AudioContextState::Running);
        mixer.mix_into(&AudioSink::Default, 4, 2, soon());
        assert_eq!(shared.frames.load(Ordering::Acquire), 1536);
    }

    #[test]
    fn offline_context_renders_once() {
        let handle = OfflineHandle::new(RATE, 480, 2);
        for command in [
            create(1, AudioNodeKind::ConstantSource),
            create(2, AudioNodeKind::Gain),
            AudioCommand::SetParam {
                node: 2,
                param: 0,
                value: 0.5,
            },
            connect(1, 2),
            connect(2, 0),
            start(1),
        ] {
            handle.send(command);
        }
        let a = handle.render_offline().expect("rendered");
        assert_eq!(a.channels, vec![vec![0.5; 480]; 2]);
        assert_eq!(handle.render_offline(), None);
        assert_eq!(handle.state(), AudioContextState::Closed);
    }

    #[test]
    fn mix_sums_contexts() {
        let constant = || {
            vec![
                create(1, AudioNodeKind::ConstantSource),
                connect(1, 0),
                start(1),
            ]
        };
        let (mut mixer, shared) = mixer(RATE, constant());
        // Another rate goes through the resampler.
        let other = Arc::new(OnlineShared::new(44_100.0, AudioContextState::Running));
        add_context(&mut mixer, 2, other, constant());
        let out = mixer.mix_into(&AudioSink::Default, 4, 2, soon());
        assert!(out.iter().all(|v| (v - 2.0).abs() < 1e-6));
        assert_eq!(shared.frames.load(Ordering::Acquire), 512);
    }

    /// All pages share the audio thread: a context that panics is closed, and
    /// the others go on.
    #[test]
    fn a_context_that_panics_leaves_the_others_alone() {
        let constant = vec![
            create(1, AudioNodeKind::ConstantSource),
            connect(1, 0),
            start(1),
        ];
        let (mut mixer, good) = mixer(RATE, constant);
        let wake = Arc::new(|| panic!("on purpose"));
        let bridge = Arc::new(WorkletBridge::new(
            1,
            1,
            Vec::new(),
            Vec::new(),
            false,
            wake,
        ));
        bridge.set_ready(true);
        let bad = Arc::new(OnlineShared::new(RATE, AudioContextState::Running));
        let worklet = vec![
            create(1, AudioNodeKind::ConstantSource),
            create(2, AudioNodeKind::Worklet),
            AudioCommand::SetWorklet { node: 2, bridge },
            connect(1, 2),
            connect(2, 0),
            start(1),
        ];
        add_context(&mut mixer, 2, bad.clone(), worklet);
        for _ in 0..2 {
            let out = mixer.mix_into(&AudioSink::Default, 1, 2, soon());
            assert!(out.iter().all(|v| (v - 1.0).abs() < 1e-6));
        }
        assert_eq!(good.frames.load(Ordering::Acquire), 2 * QUANTUM as u64);
        let state = state_from(bad.state.load(Ordering::Acquire));
        assert_eq!(state, AudioContextState::Closed);
    }

    /// A context whose destination has six channels opens a six-channel
    /// stream; a stereo context plays on its front speakers.
    #[test]
    fn wide_destinations_widen_the_device_mix() {
        let stereo = vec![
            create(1, AudioNodeKind::ConstantSource),
            connect(1, 0),
            start(1),
        ];
        let (mut mixer, _) = mixer(RATE, stereo);
        assert_eq!(mixer.channels(&AudioSink::Default), 2);
        let shared = Arc::new(OnlineShared::new(RATE, AudioContextState::Running));
        let surround = vec![
            create(1, AudioNodeKind::ConstantSource),
            AudioCommand::CreateNode {
                node: 2,
                kind: AudioNodeKind::Merger,
                count: 6,
                ring: None,
            },
            AudioCommand::Connect {
                src: 1,
                dst: 2,
                output: 0,
                input: 4,
                param: u8::MAX,
            },
            AudioCommand::SetChannels {
                node: 0,
                count: 6,
                mode: ChannelCountMode::Explicit,
                interpretation: ChannelInterpretation::Speakers,
            },
            connect(2, 0),
            start(1),
        ];
        add_context(&mut mixer, 2, shared, surround);
        assert_eq!(mixer.channels(&AudioSink::Default), 6);
        let out = mixer.mix_into(&AudioSink::Default, 1, 6, soon());
        assert_eq!(out[..6], [1.0, 1.0, 0.0, 0.0, 1.0, 0.0]);
    }

    /// A processor thread that copies its input: online, its output is mixed
    /// in the same quantum as the dry signal.
    #[test]
    fn online_worklets_add_no_latency() {
        let (wake, woken) = channel::<()>();
        let bridge = Arc::new(WorkletBridge::new(
            1,
            1,
            Vec::new(),
            Vec::new(),
            false,
            Arc::new(move || {
                let _ = wake.send(());
            }),
        ));
        let processor = bridge.clone();
        let thread = std::thread::spawn(move || {
            processor.set_ready(true);
            let mut requests = Vec::new();
            while !processor.is_closed() {
                let _ = woken.recv_timeout(Duration::from_millis(5));
                processor.take_requests(&mut requests);
                for quantum in requests.drain(..) {
                    // A mono input: its count, the output count, 128 samples.
                    assert_eq!(quantum.data[..2], [1.0, 1.0]);
                    assert_eq!(quantum.data.len(), 2 + QUANTUM);
                    let out = quantum.data[2..].iter().map(|v| -v).collect();
                    processor.reply(quantum.seq, out, quantum.data);
                }
            }
        });
        while bridge.is_pending() {
            std::thread::yield_now();
        }
        let closer = bridge.clone();
        // Dry signal plus its inverted worklet copy: silence.
        let (mut mixer, _) = mixer(
            RATE,
            vec![
                create(1, AudioNodeKind::Oscillator),
                create(2, AudioNodeKind::Worklet),
                AudioCommand::SetWorklet { node: 2, bridge },
                connect(1, 2),
                connect(1, 0),
                connect(2, 0),
                start(1),
            ],
        );
        for _ in 0..50 {
            let out = mixer.mix_into(&AudioSink::Default, 2, 2, soon());
            assert!(out.iter().all(|&v| v == 0.0), "worklet output lags");
        }
        closer.close();
        thread.join().expect("processor thread");
    }

    /// A processor that misses the deadline costs silence, not a late signal.
    #[test]
    fn late_worklet_output_is_dropped() {
        let bridge = WorkletBridge::new(1, 1, Vec::new(), Vec::new(), false, Arc::new(|| {}));
        bridge.set_ready(true);
        let expired = Instant::now();
        assert!(bridge.process(0, vec![1.0], expired).is_none());
        assert!(bridge.process(128, vec![2.0], expired).is_none());
        let mut requests = Vec::new();
        bridge.take_requests(&mut requests);
        assert_eq!(requests.len(), 2, "the processor sees every quantum");
        for quantum in requests {
            let out = quantum.data.clone();
            bridge.reply(quantum.seq, out, quantum.data);
        }
        assert!(bridge.process(256, vec![3.0], expired).is_none());
        let mut requests = Vec::new();
        bridge.take_requests(&mut requests);
        let quantum = requests.pop().expect("third quantum");
        bridge.reply(quantum.seq, vec![3.0], Vec::new());
        assert!(bridge.process(384, vec![4.0], expired).is_none());
    }

    #[test]
    fn each_device_gets_the_sound_of_its_contexts() {
        let (mut mixer, _) = mixer(RATE, Vec::new());
        let lamp = AudioSink::Device("lamp".to_owned());
        let tone = |level: f32, sink: &AudioSink| {
            vec![
                AudioCommand::SetSink { sink: sink.clone() },
                create(1, AudioNodeKind::ConstantSource),
                AudioCommand::SetParam {
                    node: 1,
                    param: 0,
                    value: f64::from(level),
                },
                connect(1, 0),
                start(1),
            ]
        };
        for (id, level, sink) in [
            (2, 0.25, &lamp),
            (3, 0.5, &AudioSink::None),
            (4, 0.125, &lamp),
        ] {
            let shared = Arc::new(OnlineShared::new(RATE, AudioContextState::Running));
            add_context(&mut mixer, id, shared, tone(level, sink));
        }
        let new = mixer.new_sinks(&[]);
        assert_eq!(new.len(), 3, "{new:?}");
        for (sink, level) in [
            (&lamp, 0.375),
            (&AudioSink::None, 0.5),
            (&AudioSink::Default, 0.0),
        ] {
            assert!(mixer.plays_to(sink));
            let out = mixer.mix_into(sink, 1, 2, soon());
            assert_eq!(out[..2], [level; 2], "{sink:?}");
        }
        assert!(!mixer.plays_to(&AudioSink::Device("gone".to_owned())));
    }

    /// Opens every output device there is, silently.
    #[cfg(windows)]
    #[test]
    fn listed_devices_open() {
        for device in crate::sys::devices::list() {
            if device.kind == lumen_common::permissions::MediaKind::AudioOutput {
                let out = crate::sys::AudioOut::new(48_000, 2, Some(&device.id));
                let out = out.unwrap_or_else(|e| panic!("{}: {e}", device.label));
                assert!(out.available().is_ok_and(|frames| frames > 0));
            }
        }
        assert!(crate::sys::AudioOut::new(48_000, 2, Some("{0.0.0.00000000}.{gone}")).is_err());
    }

    #[test]
    fn analyser_reads_share_one_analysis_per_time() {
        let mut registry = Registry::new(&Graph::new(RATE), None);
        let ring = Arc::new(AnalyserRing::new());
        registry.rings.insert(2, ring.clone());
        ring.push(&std::array::from_fn(|i| (i as f32 * 0.7).sin()));
        let mut read = |time, mode| {
            registry
                .analyser_data(2, mode, 256, -100.0, -30.0, 0.8, time)
                .expect("ring")
        };
        let first = read(1.0, AnalyserMode::FloatFrequency);
        assert_eq!(first, read(1.0, AnalyserMode::FloatFrequency));
        let later = read(1.1, AnalyserMode::FloatFrequency);
        assert!(
            later[20] > first[20],
            "smoothing continues: {} {}",
            first[20],
            later[20]
        );
        assert!(
            read(1.1, AnalyserMode::FloatTimeDomain)
                .iter()
                .any(|v| v.abs() > 0.1)
        );
    }
}
