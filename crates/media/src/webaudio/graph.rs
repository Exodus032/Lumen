//! The Web Audio render graph: nodes, connections, automation and a 128-
//! frame quantum renderer. Runs only on the audio/offline thread; the tab
//! thread talks to it exclusively through [`AudioCommand`]s.
//!
//! Every connection carries the channel count of its output. An input mixes
//! its connections to the count that `channelCount`, `channelCountMode` and
//! `channelInterpretation` give, and most nodes produce as many channels as
//! their input has, so a mono source stays mono up to the destination.
//! Outputs of finished sources (and of nodes only they fed) stop counting as
//! connections, as in Chrome.
//!
//! Parameter indices are per node kind (the JS chunk has the same table):
//! - Gain: 0 gain
//! - Oscillator: 0 frequency, 1 detune
//! - BufferSource: 0 playbackRate, 1 detune
//! - ConstantSource: 0 offset
//! - Biquad: 0 frequency, 1 detune, 2 Q, 3 gain
//! - Delay: 0 delayTime
//! - StereoPanner: 0 pan
//! - Panner: 0..2 position x/y/z, 3..5 orientation x/y/z
//! - Compressor: 0 threshold, 1 knee, 2 ratio, 3 attack, 4 release
//! - the listener ([`LISTENER`]): 0..2 position, 3..5 forward, 6..8 up

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::time::Instant;

use lumen_common::media::{
    AnalyserRing, AudioCommand, AudioNodeKind, AudioTap, ChannelCountMode, ChannelInterpretation,
    ScriptBridge, WorkletBridge,
};

use super::bus::{Block, Bus, MAX_CHANNELS, QUANTUM, mix};
use super::compressor::Compressor;
use super::convolver::Reverb;
use super::delay::{Delay, Time};
use super::filter::{Biquad, Iir};
use super::panner::{self, Listener, Settings, Source};
use super::param::{AudioParam, Clock};
use super::shaper::Shaper;
use super::source::{BufferSource, Schedule};
use super::wave::{Oscillator, PeriodicWave, Pitch, Shape};
use crate::track_out::TrackOut;

/// Node id of the context's `AudioListener`.
pub const LISTENER: u32 = 0x7f_ffff;

/// Option indices (`AudioNode` properties without an AudioParam).
pub mod option {
    pub const OSC_TYPE: u8 = 0;
    pub const LOOP: u8 = 0;
    pub const LOOP_START: u8 = 1;
    pub const LOOP_END: u8 = 2;
    pub const BIQUAD_TYPE: u8 = 0;
    pub const DELAY_MAX: u8 = 0;
    pub const CONVOLVER_NORMALIZE: u8 = 0;
    pub const WAVESHAPER_OVERSAMPLE: u8 = 0;
    pub const PANNER_DISTANCE_MODEL: u8 = 0;
    pub const PANNER_REF_DISTANCE: u8 = 1;
    pub const PANNER_MAX_DISTANCE: u8 = 2;
    pub const PANNER_ROLLOFF: u8 = 3;
    pub const PANNER_INNER_ANGLE: u8 = 4;
    pub const PANNER_OUTER_ANGLE: u8 = 5;
    pub const PANNER_OUTER_GAIN: u8 = 6;
}

/// Node state that is expensive to compute or shared with the tab thread;
/// the engine makes it on the tab thread.
pub enum Prepared {
    /// An oscillator's waveform.
    Wave(Arc<PeriodicWave>),
    /// A convolver's impulse response (`None`: silence).
    Reverb(Option<Box<Reverb>>),
    /// Where a compressor publishes its `reduction` (`f32` bits).
    Meter(Arc<AtomicU32>),
    /// A new node.
    Node(Box<Node>),
    /// A worklet node's processor and parameters.
    Worklet(Arc<WorkletBridge>, Vec<Param>),
}

/// What the graph hands back to the tab thread.
pub struct Report {
    pub node: u32,
    /// The node is a source that is over.
    pub ended: bool,
    /// The id may be used for another node.
    pub free: bool,
    /// Dropped by the receiver: the audio thread does not free memory.
    _memory: Option<Box<Node>>,
}

/// Reports in flight to the tab thread; more wait in the graph.
const REPORTS: usize = 256;
/// Quanta between two looks for released nodes that have rung out.
const SWEEP_QUANTA: u32 = 64;

/// Parameter values as the page reads them: how many `value` sets the graph
/// has seen, then the `f32` bits.
pub type ParamCells = Arc<[AtomicU64]>;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Conn {
    /// Index into [`Graph::nodes`].
    src: u32,
    output: u8,
}

type Nodes = [Option<Box<Node>>];

/// The output a connection reads; `None` while it does not count as
/// connected. `own` are the outputs of the node being rendered, which is not
/// in `nodes`.
fn source_bus<'a>(nodes: &'a Nodes, id: u32, own: &'a [Bus], conn: Conn) -> Option<&'a Bus> {
    let outputs = if conn.src == id {
        own
    } else {
        let node = nodes.get(conn.src as usize)?.as_ref()?;
        if !node.enabled {
            return None;
        }
        &node.outputs
    };
    outputs.get(conn.output as usize)
}

struct Input {
    conns: Vec<Conn>,
    /// Channels of silent connections whose nodes were freed (0: none). They
    /// count as if the nodes still existed.
    ghost: usize,
    /// Connections that count in this quantum.
    live: usize,
    /// The only connection already has the input's channel count: read it in
    /// place instead of `sum`.
    direct: Option<Conn>,
    sum: Bus,
}

impl Input {
    fn new() -> Input {
        Input {
            conns: Vec::new(),
            ghost: 0,
            live: 0,
            direct: None,
            sum: Bus::new(1),
        }
    }

    fn gather(&mut self, id: u32, nodes: &Nodes, own: &[Bus], layout: Layout) {
        let mut widest = self.ghost.max(1);
        let mut only = None;
        let mut real = 0;
        for &conn in &self.conns {
            if let Some(bus) = source_bus(nodes, id, own, conn) {
                real += 1;
                widest = widest.max(bus.channels());
                only = Some((conn, bus.channels()));
            }
        }
        self.live = real + usize::from(self.ghost > 0);
        let channels = match layout.mode {
            ChannelCountMode::Max => widest,
            ChannelCountMode::ClampedMax => widest.min(layout.count),
            ChannelCountMode::Explicit => layout.count,
        };
        // A node connected to itself writes the bus it reads.
        self.direct = only
            .filter(|&(conn, width)| real == 1 && channels == width && conn.src != id)
            .map(|(conn, _)| conn);
        if self.direct.is_some() {
            return;
        }
        self.sum.set_channels(channels);
        self.sum.clear();
        for &conn in &self.conns {
            if let Some(bus) = source_bus(nodes, id, own, conn) {
                self.sum.mix_from(bus, layout.interpretation);
            }
        }
    }

    fn bus<'a>(&'a self, nodes: &'a Nodes) -> &'a Bus {
        self.direct
            .and_then(|c| source_bus(nodes, u32::MAX, &[], c))
            .unwrap_or(&self.sum)
    }
}

/// `channelCount`, `channelCountMode` and `channelInterpretation`.
#[derive(Clone, Copy, Debug)]
struct Layout {
    count: usize,
    mode: ChannelCountMode,
    interpretation: ChannelInterpretation,
}

impl Layout {
    const fn new(count: usize, mode: ChannelCountMode) -> Layout {
        Layout {
            count,
            mode,
            interpretation: ChannelInterpretation::Speakers,
        }
    }
}

pub struct Param {
    auto: AudioParam,
    conns: Vec<Conn>,
    /// A freed node was connected: the parameter still counts as modulated.
    ghost: bool,
    /// Where the page reads the value, and this parameter's place in it.
    cells: ParamCells,
    at: usize,
    /// `value` sets seen.
    sets: u32,
    /// The value of this quantum, or per frame when `varying`.
    value: f32,
    varying: bool,
    values: Block,
}

impl Param {
    /// The parameters of one node.
    fn list(params: Vec<AudioParam>) -> Vec<Param> {
        let cells: ParamCells = params.iter().map(|_| AtomicU64::new(0)).collect();
        let list: Vec<Param> = params
            .into_iter()
            .enumerate()
            .map(|(at, auto)| Param {
                value: auto.value(),
                auto,
                conns: Vec::new(),
                ghost: false,
                cells: cells.clone(),
                at,
                sets: 0,
                varying: false,
                values: [0.0; QUANTUM],
            })
            .collect();
        list.iter().for_each(Param::publish);
        list
    }

    fn publish(&self) {
        let value = u64::from(self.sets) << 32 | u64::from(self.auto.value().to_bits());
        self.cells[self.at].store(value, Ordering::Release);
    }

    /// Compute this quantum's value(s): automation plus the mono mix of the
    /// connected outputs.
    fn run(&mut self, id: u32, nodes: &Nodes, own: &[Bus], clock: Clock) {
        let connected = |&conn: &Conn| source_bus(nodes, id, own, conn).is_some();
        let modulated = self.ghost || self.conns.iter().any(connected);
        self.varying = !self.auto.k_rate && (modulated || self.auto.varies(clock));
        if self.varying {
            self.auto.frame_values(clock, &mut self.values);
        } else {
            self.value = self.auto.quantum_value(clock);
        }
        self.publish();
        if !modulated {
            return;
        }
        if !self.varying {
            self.values = [0.0; QUANTUM];
        }
        for &conn in &self.conns {
            if let Some(bus) = source_bus(nodes, id, own, conn).filter(|b| !b.is_silent()) {
                let sum = std::slice::from_mut(&mut self.values);
                mix(bus.blocks(), sum, ChannelInterpretation::Speakers);
            }
        }
        if self.varying {
            for v in &mut self.values {
                *v = self.auto.sanitize(*v);
            }
        } else {
            self.value = self.auto.sanitize(self.value + self.values[0]);
        }
    }

    fn at(&self, frame: usize) -> f32 {
        if self.varying {
            self.values[frame]
        } else {
            self.value
        }
    }

    /// The value when it is the same for the whole quantum.
    fn steady(&self) -> Option<f32> {
        if !self.varying {
            return Some(self.value);
        }
        let first = self.values[0];
        self.values.iter().all(|&v| v == first).then_some(first)
    }
}

fn vector(params: &[Param], frame: usize) -> [f32; 3] {
    [
        params[0].at(frame),
        params[1].at(frame),
        params[2].at(frame),
    ]
}

enum Kind {
    /// Its input is the context's output.
    Destination,
    /// Holds the listener's parameters.
    Listener,
    Gain,
    Oscillator {
        schedule: Schedule,
        oscillator: Oscillator,
    },
    BufferSource(BufferSource),
    ConstantSource(Schedule),
    Biquad(Biquad),
    Iir(Iir),
    Delay(Delay),
    StereoPanner,
    Panner {
        settings: Settings,
        /// The last fixed position and its pan and gain.
        located: Option<(Source, Listener, (f64, f32))>,
    },
    Splitter,
    Merger,
    Analyser(Arc<AnalyserRing>),
    Convolver(Option<Box<Reverb>>),
    Compressor {
        compressor: Box<Compressor>,
        meter: Option<Arc<AtomicU32>>,
    },
    WaveShaper(Box<Shaper>),
    ScriptProcessor {
        bridge: Option<Arc<ScriptBridge>>,
        /// Input frames collected for the next `audioprocess` block.
        collected: Vec<Vec<f32>>,
        /// The output block being played and the read position in it.
        block: Vec<Vec<f32>>,
        position: usize,
        /// Offline: the output that plays after `block`.
        next: Vec<Vec<f32>>,
    },
    MediaElementSource {
        tap: Option<Arc<AudioTap>>,
        position: f64,
        /// A `MediaStreamAudioSourceNode`: it goes on without the page's node.
        live: bool,
    },
    MediaStreamDestination(Option<Box<TrackOut>>),
    Worklet(Option<Arc<WorkletBridge>>),
}

impl Kind {
    fn schedule(&self) -> Option<&Schedule> {
        match self {
            Kind::Oscillator { schedule, .. } | Kind::ConstantSource(schedule) => Some(schedule),
            Kind::BufferSource(source) => Some(&source.schedule),
            _ => None,
        }
    }

    fn schedule_mut(&mut self) -> Option<&mut Schedule> {
        match self {
            Kind::Oscillator { schedule, .. } | Kind::ConstantSource(schedule) => Some(schedule),
            Kind::BufferSource(source) => Some(&mut source.schedule),
            _ => None,
        }
    }

    /// Rendered although no output leads to the destination.
    fn pulled(&self) -> bool {
        matches!(
            self,
            Kind::Worklet(Some(_)) | Kind::Analyser(_) | Kind::MediaStreamDestination(Some(_))
        )
    }

    /// Seconds the node can sound on after its input fell silent.
    fn tail(&self, rate: f64) -> f64 {
        match self {
            Kind::Biquad(filter) => filter.tail,
            // Unknown decay: long enough for any stable filter in use.
            Kind::Iir(_) => 10.0,
            Kind::Delay(delay) => delay.max_seconds(),
            Kind::Analyser(_) => AnalyserRing::CAPACITY as f64 / rate,
            Kind::Convolver(reverb) => reverb.as_ref().map_or(0.0, |r| r.frames() as f64 / rate),
            Kind::Compressor { .. } => Compressor::tail(),
            Kind::WaveShaper(shaper) => shaper.tail(rate),
            Kind::Worklet(Some(bridge)) if !bridge.is_finished() => f64::INFINITY,
            Kind::ScriptProcessor {
                bridge: Some(bridge),
                ..
            } if !bridge.is_closed() => f64::INFINITY,
            Kind::MediaElementSource { tap: Some(_), .. } => f64::INFINITY,
            // Silence goes to the track, too.
            Kind::MediaStreamDestination(Some(out)) if out.in_use() => f64::INFINITY,
            _ => 0.0,
        }
    }
}

pub struct Node {
    kind: Kind,
    layout: Layout,
    params: Vec<Param>,
    inputs: Vec<Input>,
    outputs: Vec<Bus>,
    /// The outputs count as connections. False once every connected input is
    /// gone and the node has rung out.
    enabled: bool,
    /// An input was connected before (without one, the node stays enabled).
    fed: bool,
    /// Input connections the page made and did not undo, also those whose
    /// source is over. Like Chrome, a node with several stays enabled.
    feeds: usize,
    /// End time of the last quantum with an audible input.
    heard: f64,
}

/// What [`Node::render`] needs besides the node.
struct Pass<'a> {
    id: u32,
    nodes: &'a Nodes,
    clock: Clock,
    deadline: Instant,
}

/// The whole render graph of one context.
pub struct Graph {
    clock: Clock,
    /// Index 0 is the destination, 1 the listener, `id + 1` node `id`.
    nodes: Vec<Option<Box<Node>>>,
    /// The page dropped the node (by index); it goes once nothing can make
    /// it sound again.
    released: Vec<bool>,
    /// Slots with `released` set, and how many of them no sweep has seen.
    leaving: usize,
    fresh: usize,
    /// Quanta since the last sweep.
    waited: u32,
    /// Every node after what it reads: the first `rendered` in render order,
    /// then those nothing renders. A connection that closes a cycle reads
    /// the previous quantum.
    order: Vec<u32>,
    rendered: usize,
    /// Started sources that nothing renders.
    idle: Vec<u32>,
    /// Visit marks of [`Graph::rebuild_order`], and its path: node, list of
    /// connections and place in the list.
    visited: Vec<bool>,
    path: Vec<(u32, u32, u32)>,
    /// [`Graph::sweep`]: the node stays.
    keep: Vec<bool>,
    dirty: bool,
    /// Sources to remove before the next quantum.
    finished: Vec<u32>,
    /// Not taken by the tab thread yet.
    outbox: VecDeque<Report>,
    reports: Option<SyncSender<Report>>,
    /// Until when AudioWorklet outputs may be waited for.
    deadline: Instant,
}

const DESTINATION: usize = 0;
const LISTENER_INDEX: usize = 1;

fn index(id: u32) -> usize {
    match id {
        0 => DESTINATION,
        LISTENER => LISTENER_INDEX,
        id => id as usize + 1,
    }
}

impl Graph {
    pub fn new(sample_rate: f64) -> Graph {
        let rate = if sample_rate.is_finite() && sample_rate >= 3000.0 {
            sample_rate
        } else {
            48_000.0
        };
        let explicit = Layout::new(2, ChannelCountMode::Explicit);
        let any = |value: f64| AudioParam::new(value, f32::MIN as f64, f32::MAX as f64);
        // At the origin, facing −z with +y up.
        let listener = [0.0, 0.0, 0.0, 0.0, 0.0, -1.0, 0.0, 1.0, 0.0].map(any);
        Graph {
            clock: Clock { frame: 0, rate },
            nodes: vec![
                Some(Node::new(Kind::Destination, explicit, 1, 0, Vec::new())),
                Some(Node::new(Kind::Listener, explicit, 0, 0, listener.into())),
            ],
            released: vec![false; 2],
            leaving: 0,
            fresh: 0,
            waited: 0,
            order: Vec::new(),
            rendered: 0,
            idle: Vec::new(),
            visited: Vec::new(),
            path: Vec::new(),
            keep: Vec::new(),
            dirty: true,
            finished: Vec::new(),
            outbox: VecDeque::new(),
            reports: None,
            deadline: Instant::now(),
        }
    }

    /// A graph for the audio thread, which reports to another thread.
    pub fn reporting(sample_rate: f64) -> (Graph, Receiver<Report>) {
        let (tx, rx) = sync_channel(REPORTS);
        let mut graph = Graph::new(sample_rate);
        graph.reports = Some(tx);
        (graph, rx)
    }

    /// The values of the listener's parameters.
    pub fn listener_cells(&self) -> ParamCells {
        let listener = self.nodes[LISTENER_INDEX].as_ref().expect("listener");
        listener.cells().expect("parameters")
    }

    pub fn sample_rate(&self) -> f64 {
        self.clock.rate
    }

    pub fn frame(&self) -> u64 {
        self.clock.frame
    }

    /// Any source started and not finished: the engine may idle otherwise.
    pub fn active(&self) -> bool {
        self.nodes
            .iter()
            .flatten()
            .any(|n| n.kind.schedule().is_some_and(Schedule::active))
    }

    /// Reports of a graph without a receiver ([`Graph::reporting`]).
    pub fn take_reports(&mut self) -> impl Iterator<Item = Report> + '_ {
        self.outbox.drain(..)
    }

    /// The next quanta may wait for worklet threads until `deadline`.
    pub fn set_deadline(&mut self, deadline: Instant) {
        self.deadline = deadline;
    }

    fn node_mut(&mut self, id: u32) -> Option<&mut Node> {
        self.nodes.get_mut(index(id))?.as_deref_mut()
    }

    fn param_mut(&mut self, node: u32, param: u8) -> Option<&mut Param> {
        self.node_mut(node)?.params.get_mut(param as usize)
    }

    pub fn apply(&mut self, command: AudioCommand) {
        let clock = self.clock;
        match command {
            AudioCommand::CreateNode {
                node,
                kind,
                count,
                ring,
            } => self.insert(node, Node::create(clock.rate, kind, count, ring)),
            AudioCommand::ReleaseNode { node } => self.release(node),
            AudioCommand::Connect {
                src,
                dst,
                output,
                input,
                param,
            } => {
                let conn = Conn {
                    src: index(src) as u32,
                    output,
                };
                let Some(target) = self.node_mut(dst) else {
                    return;
                };
                let list = if param == u8::MAX {
                    target.inputs.get_mut(input as usize).map(|i| &mut i.conns)
                } else {
                    target.params.get_mut(param as usize).map(|p| &mut p.conns)
                };
                // Connecting the same output twice changes nothing.
                if let Some(list) = list.filter(|list| !list.contains(&conn)) {
                    list.push(conn);
                    if param == u8::MAX {
                        target.feeds += 1;
                    }
                    self.dirty = true;
                }
            }
            AudioCommand::Disconnect {
                src,
                dst,
                output,
                input,
                param,
            } => {
                let conn = Conn {
                    src: index(src) as u32,
                    output,
                };
                let Some(target) = self.node_mut(dst) else {
                    return;
                };
                let list = if param == u8::MAX {
                    target.inputs.get_mut(input as usize).map(|i| &mut i.conns)
                } else {
                    target.params.get_mut(param as usize).map(|p| &mut p.conns)
                };
                if let Some(list) = list {
                    list.retain(|c| *c != conn);
                    if param == u8::MAX {
                        target.feeds = target.feeds.saturating_sub(1);
                    }
                    self.dirty = true;
                }
            }
            AudioCommand::SetChannels {
                node,
                count,
                mode,
                interpretation,
            } => {
                if let Some(n) = self.node_mut(node) {
                    n.layout = Layout {
                        count: (count as usize).clamp(1, MAX_CHANNELS),
                        mode,
                        interpretation,
                    };
                }
            }
            AudioCommand::SetParam { node, param, value } => {
                if let Some(p) = self.param_mut(node, param) {
                    p.auto.set_value(value, clock);
                    p.sets = p.sets.wrapping_add(1);
                    p.publish();
                }
            }
            AudioCommand::InitParam { node, param, value } => {
                if let Some(p) = self.param_mut(node, param) {
                    p.auto.init_value(value);
                    p.sets = p.sets.wrapping_add(1);
                    p.publish();
                }
            }
            AudioCommand::SetParamRate {
                node,
                param,
                k_rate,
            } => {
                if let Some(p) = self.param_mut(node, param) {
                    p.auto.k_rate = k_rate;
                }
            }
            AudioCommand::Schedule { node, param, event } => {
                if let Some(p) = self.param_mut(node, param) {
                    p.auto.schedule(event, clock);
                }
            }
            AudioCommand::SetBuffer { node, buffer } => {
                if let Some(n) = self.node_mut(node) {
                    let natural = n.plays_naturally();
                    if let Kind::BufferSource(source) = &mut n.kind {
                        source.set_buffer(buffer.map(Arc::new), natural);
                    }
                }
            }
            AudioCommand::SetOption {
                node,
                option,
                value,
            } => self.set_option(node, option, value),
            AudioCommand::SetWave {
                node,
                real,
                imag,
                normalize,
            } => {
                let wave = PeriodicWave::new(clock.rate, &real, &imag, normalize);
                self.install(node, Prepared::Wave(Arc::new(wave)));
            }
            AudioCommand::SetCurve { node, curve } => {
                if let Some(Node {
                    kind: Kind::WaveShaper(shaper),
                    ..
                }) = self.node_mut(node)
                {
                    shaper.set_curve(curve);
                }
            }
            AudioCommand::SetIIR {
                node,
                feedforward,
                feedback,
            } => {
                if let Some(Node {
                    kind: Kind::Iir(filter),
                    ..
                }) = self.node_mut(node)
                {
                    *filter = Iir::new(feedforward, feedback);
                }
            }
            AudioCommand::Start {
                node,
                when,
                offset,
                duration,
            } => {
                if let Some(n) = self.node_mut(node) {
                    let natural = n.plays_naturally();
                    if let Kind::BufferSource(source) = &mut n.kind {
                        source.start(when, offset, duration, natural, clock);
                    } else if let Some(schedule) = n.kind.schedule_mut() {
                        schedule.start(when, clock);
                    }
                }
                self.dirty = true;
            }
            AudioCommand::Stop { node, when } => {
                if let Some(schedule) = self.node_mut(node).and_then(|n| n.kind.schedule_mut()) {
                    schedule.stop(when);
                }
            }
            AudioCommand::SetTap { node, tap: new } => {
                if let Some(Node {
                    kind: Kind::MediaElementSource { tap, position, .. },
                    ..
                }) = self.node_mut(node)
                {
                    *tap = new;
                    *position = 0.0;
                }
            }
            AudioCommand::SetTrackSource { node, source } => {
                if let Some(Node {
                    kind: Kind::MediaStreamDestination(out),
                    ..
                }) = self.node_mut(node)
                {
                    *out = Some(Box::new(TrackOut::new(source)));
                    self.dirty = true;
                }
            }
            AudioCommand::SetState { .. }
            | AudioCommand::SetSink { .. }
            | AudioCommand::SetMuted { .. } => {}
            AudioCommand::SetScriptProcessor { node, bridge: new } => {
                if let Some(n) = self.node_mut(node)
                    && let Kind::ScriptProcessor {
                        bridge, collected, ..
                    } = &mut n.kind
                {
                    n.layout.count = new.input_channels.max(1);
                    n.outputs[0].set_channels(new.output_channels.max(1));
                    *collected = new.take_input();
                    *bridge = Some(new);
                }
            }
            AudioCommand::SetWorklet { node, bridge } => {
                let params = worklet_params(&bridge);
                self.install(node, Prepared::Worklet(bridge, params));
            }
        }
    }

    pub fn install(&mut self, node: u32, prepared: Prepared) {
        let prepared = match prepared {
            Prepared::Node(new) => return self.insert(node, new),
            other => other,
        };
        let Some(n) = self.node_mut(node) else {
            return;
        };
        match (&mut n.kind, prepared) {
            (Kind::Worklet(bridge), Prepared::Worklet(new, params)) => {
                n.inputs.resize_with(new.inputs, Input::new);
                n.outputs = new.output_channels(1).map(Bus::new).collect();
                n.params = params;
                *bridge = Some(new);
                self.dirty = true;
            }
            (Kind::Oscillator { oscillator, .. }, Prepared::Wave(wave)) => oscillator.wave = wave,
            (Kind::Convolver(reverb), Prepared::Reverb(new)) => *reverb = new,
            (Kind::Compressor { meter, .. }, Prepared::Meter(new)) => *meter = Some(new),
            _ => {}
        }
    }

    fn insert(&mut self, id: u32, node: Box<Node>) {
        let at = index(id);
        if at >= self.nodes.len() {
            self.nodes.resize_with(at + 1, || None);
            self.released.resize(at + 1, false);
            // Rendering and freeing never grow these.
            let count = self.nodes.len();
            fn room<T>(list: &mut Vec<T>, count: usize) {
                list.reserve(count - list.len());
            }
            room(&mut self.order, count);
            room(&mut self.idle, count);
            room(&mut self.visited, count);
            room(&mut self.path, count);
            room(&mut self.keep, count);
            room(&mut self.finished, count);
            // A slot reports its source's end and later its id.
            self.outbox
                .reserve(2 * count - self.outbox.len().min(2 * count));
        }
        self.nodes[at] = Some(node);
        self.dirty = true;
    }

    fn set_option(&mut self, id: u32, option: u8, value: f64) {
        let rate = self.clock.rate;
        if option == option::OSC_TYPE
            && let Some(shape) = Shape::from_option(value)
            && matches!(
                self.node_mut(id),
                Some(Node {
                    kind: Kind::Oscillator { .. },
                    ..
                })
            )
        {
            return self.install(id, Prepared::Wave(PeriodicWave::basic(rate, shape)));
        }
        let Some(n) = self.node_mut(id) else {
            return;
        };
        match &mut n.kind {
            Kind::BufferSource(source) => match option {
                option::LOOP => source.looped = value != 0.0,
                option::LOOP_START => source.loop_start = value.max(0.0),
                option::LOOP_END => source.loop_end = value.max(0.0),
                _ => {}
            },
            Kind::Biquad(filter) if option == option::BIQUAD_TYPE => {
                filter.kind = value as u8;
                filter.reset();
            }
            Kind::Delay(delay) if option == option::DELAY_MAX => {
                if value != delay.max_seconds() {
                    *delay = Delay::new(value, rate, 1);
                    let held = n.params[0].auto.value() as f64;
                    n.params[0].auto = AudioParam::new(held, 0.0, value);
                    n.params[0].publish();
                }
            }
            Kind::WaveShaper(shaper) if option == option::WAVESHAPER_OVERSAMPLE => {
                shaper.set_oversample(value as u8);
            }
            Kind::Panner { settings, located } => {
                *located = None;
                match option {
                    option::PANNER_DISTANCE_MODEL => settings.distance_model = value as u8,
                    option::PANNER_REF_DISTANCE => settings.ref_distance = value,
                    option::PANNER_MAX_DISTANCE => settings.max_distance = value,
                    option::PANNER_ROLLOFF => settings.rolloff = value,
                    option::PANNER_INNER_ANGLE => settings.inner_angle = value,
                    option::PANNER_OUTER_ANGLE => settings.outer_angle = value,
                    option::PANNER_OUTER_GAIN => settings.outer_gain = value,
                    _ => {}
                }
            }
            _ => {}
        }
    }

    // -- ordering ----------------------------------------------------------

    fn rebuild_order(&mut self) {
        self.dirty = false;
        for i in 0..self.nodes.len() {
            let Some(mut node) = self.nodes[i].take() else {
                continue;
            };
            let exists = |c: &Conn| {
                c.src as usize == i || self.nodes.get(c.src as usize).is_some_and(Option::is_some)
            };
            for input in &mut node.inputs {
                input.conns.retain(exists);
            }
            for param in &mut node.params {
                param.conns.retain(exists);
            }
            self.nodes[i] = Some(node);
        }
        self.order.clear();
        self.idle.clear();
        self.visited.clear();
        self.visited.resize(self.nodes.len(), false);
        self.visit(DESTINATION, false);
        for i in 0..self.nodes.len() {
            if self.nodes[i].as_ref().is_some_and(|n| n.kind.pulled()) {
                self.visit(i, false);
            }
        }
        self.rendered = self.order.len();
        for (i, node) in self.nodes.iter().enumerate() {
            let started = |n: &Node| n.kind.schedule().is_some_and(Schedule::active);
            if !self.visited[i] && node.as_deref().is_some_and(started) {
                self.idle.push(i as u32);
            }
        }
        if self.leaving > 0 {
            for i in 0..self.nodes.len() {
                self.visit(i, true);
            }
        }
    }

    /// Append `start` to the order after everything it reads. A node met
    /// again on the way closes a cycle and is read before it renders.
    fn visit(&mut self, start: usize, spent: bool) {
        self.enter(start, spent);
        while let Some((i, list, at)) = self.path.last_mut() {
            let i = *i;
            let node = self.nodes[i as usize].as_ref().expect("visited node");
            match node.conns(*list as usize) {
                None => {
                    self.path.pop();
                    self.order.push(i);
                }
                Some(conns) => match conns.get(*at as usize) {
                    None => (*list, *at) = (*list + 1, 0),
                    Some(conn) => {
                        *at += 1;
                        let src = conn.src as usize;
                        self.enter(src, spent);
                    }
                },
            }
        }
    }

    /// Put node `i` on the path of [`Graph::visit`] when it is new there.
    /// Nodes that rang out only take part with `spent`.
    fn enter(&mut self, i: usize, spent: bool) {
        let Some(node) = self.nodes.get(i).and_then(Option::as_ref) else {
            return;
        };
        let silent = !node.enabled && node.inputs.iter().all(|i| i.conns.is_empty());
        if self.visited[i] || (silent && !spent) {
            return;
        }
        self.visited[i] = true;
        self.path.push((i as u32, 0, 0));
        if matches!(node.kind, Kind::Panner { .. }) && !self.visited[LISTENER_INDEX] {
            self.visited[LISTENER_INDEX] = true;
            self.path.push((LISTENER_INDEX as u32, 0, 0));
        }
    }

    // -- lifetime ----------------------------------------------------------

    /// The page cannot reach the node any more.
    fn release(&mut self, id: u32) {
        let at = index(id);
        match self.released.get_mut(at) {
            Some(released) if at > LISTENER_INDEX && !*released => {
                *released = true;
                self.leaving += 1;
                self.fresh += 1;
                // The order leaves out silent nodes while none is leaving.
                self.dirty = true;
            }
            Some(_) => {}
            None => self.report(id, false, true, None),
        }
        // Contexts that do not run free their nodes, too.
        if self.fresh >= (self.nodes.len() / 2).max(SWEEP_QUANTA as usize) {
            self.sweep();
        }
    }

    fn report(&mut self, node: u32, ended: bool, free: bool, memory: Option<Box<Node>>) {
        self.outbox.push_back(Report {
            node,
            ended,
            free,
            _memory: memory,
        });
    }

    /// Pass reports on while the tab thread's queue has room.
    fn flush(&mut self) {
        let Some(reports) = &self.reports else {
            return;
        };
        while let Some(report) = self.outbox.pop_front() {
            if let Err(TrySendError::Full(report)) = reports.try_send(report) {
                self.outbox.push_front(report);
                break;
            }
        }
    }

    /// Hand over what can be freed now, also while the context is stopped.
    pub fn reap(&mut self) {
        if self.fresh > 0 {
            self.sweep();
        }
        self.flush();
    }

    /// Remove finished sources: they cannot start again.
    fn retire(&mut self) {
        while let Some(i) = self.finished.pop() {
            let node = self.nodes[i as usize].take();
            let free = std::mem::take(&mut self.released[i as usize]);
            self.leaving -= usize::from(free);
            self.report(i - 1, true, free, node);
            self.dirty = true;
        }
    }

    /// Free released nodes that nothing can make sound again: no node the
    /// page holds, no playing source and no fading tail leads to them. What
    /// they leave behind is the channel count of their silent connections, so
    /// that rendering goes on exactly as with them.
    fn sweep(&mut self) {
        self.fresh = 0;
        self.waited = 0;
        self.retire();
        if self.dirty {
            self.rebuild_order();
        }
        let clock = self.clock;
        self.keep.clear();
        for (node, released) in self.nodes.iter().zip(&self.released) {
            let stays = |n: &Node| !released || n.lasts(clock);
            self.keep.push(node.as_deref().is_some_and(stays));
        }
        // Two passes unless cycles are nested.
        let mut changed = true;
        while std::mem::take(&mut changed) {
            for at in 0..self.order.len() {
                let i = self.order[at] as usize;
                changed |= !self.keep[i] && self.fed_by_kept(i);
            }
        }
        for at in 0..self.order.len() {
            let i = self.order[at] as usize;
            if self.keep[i] || self.fed_by_kept(i) {
                continue;
            }
            let mut node = self.nodes[i].take().expect("ordered node");
            node.render(&Pass {
                id: i as u32,
                nodes: &self.nodes,
                clock,
                deadline: self.deadline,
            });
            // Its outputs stop counting once the tail time is over.
            let live = node.inputs.iter().any(|i| i.live > 0);
            self.keep[i] = node.enabled && node.fed && node.feeds <= 1 && !live;
            self.nodes[i] = Some(node);
        }
        for i in 0..self.nodes.len() {
            if !self.keep[i] {
                continue;
            }
            let mut node = self.nodes[i].take().expect("kept node");
            let (nodes, keep) = (&self.nodes, &self.keep);
            let freed = |c: &Conn| c.src as usize != i && !keep[c.src as usize];
            for input in &mut node.inputs {
                for &conn in input.conns.iter().filter(|c| freed(c)) {
                    let channels = source_bus(nodes, i as u32, &[], conn).map_or(0, Bus::channels);
                    input.ghost = input.ghost.max(channels);
                }
                input.conns.retain(|c| !freed(c));
            }
            for param in &mut node.params {
                param.ghost |= param
                    .conns
                    .iter()
                    .any(|c| freed(c) && source_bus(nodes, i as u32, &[], *c).is_some());
                param.conns.retain(|c| !freed(c));
            }
            self.nodes[i] = Some(node);
        }
        for i in 0..self.nodes.len() {
            if self.released[i] && !self.keep[i] {
                self.released[i] = false;
                self.leaving -= 1;
                let node = self.nodes[i].take();
                self.report(i as u32 - 1, false, true, node);
                self.dirty = true;
            }
        }
        self.flush();
    }

    /// Keep node `i` when it reads a kept node.
    fn fed_by_kept(&mut self, i: usize) -> bool {
        let Some(node) = &self.nodes[i] else {
            return false;
        };
        let lists = (0..).map_while(|list| node.conns(list));
        let kept = lists.flatten().any(|c| self.keep[c.src as usize]);
        self.keep[i] |= kept;
        kept
    }

    // -- rendering ---------------------------------------------------------

    /// Render one quantum; the output is left in [`Self::mix`].
    pub fn render_quantum(&mut self) {
        self.retire();
        if self.leaving > 0 {
            self.waited += 1;
            if self.waited >= SWEEP_QUANTA {
                self.sweep();
            }
        }
        if self.dirty {
            self.rebuild_order();
        }
        let clock = self.clock;
        for at in 0..self.rendered {
            let id = self.order[at];
            let Some(mut node) = self.nodes[id as usize].take() else {
                continue;
            };
            let enabled = node.enabled;
            node.render(&Pass {
                id,
                nodes: &self.nodes,
                clock,
                deadline: self.deadline,
            });
            self.dirty |= node.enabled != enabled;
            if node.kind.schedule().is_some_and(Schedule::finished) {
                self.finished.push(id);
            }
            self.nodes[id as usize] = Some(node);
        }
        for &id in &self.idle {
            let Some(node) = self.nodes[id as usize].as_mut() else {
                continue;
            };
            if let Kind::BufferSource(source) = &mut node.kind {
                source.expire(clock);
            }
            if let Some(schedule) = node.kind.schedule_mut() {
                if schedule.stop_due(clock.time()) {
                    schedule.finish();
                }
                if schedule.finished() && !self.finished.contains(&id) {
                    self.finished.push(id);
                }
            }
        }
        self.clock.frame += QUANTUM as u64;
        self.flush();
    }

    /// The last rendered quantum, in the destination's channel count.
    pub fn mix(&self) -> &Bus {
        let node = self.nodes[DESTINATION].as_ref().expect("destination");
        node.inputs[0].bus(&self.nodes)
    }

    /// Render `frames` frames (one vector per channel).
    pub fn render_offline(&mut self, channels: usize, frames: usize) -> Vec<Vec<f32>> {
        self.render_offline_with(channels, frames, |_| true)
    }

    /// [`Self::render_offline`], calling `before` ahead of every quantum
    /// (commands queued while rendering apply at quantum boundaries) until it
    /// returns false.
    pub fn render_offline_with(
        &mut self,
        channels: usize,
        frames: usize,
        mut before: impl FnMut(&mut Graph) -> bool,
    ) -> Vec<Vec<f32>> {
        let channels = channels.clamp(1, MAX_CHANNELS);
        if let Some(node) = self.node_mut(0) {
            node.layout.count = channels;
        }
        let mut out = vec![vec![0.0f32; frames]; channels];
        // The page may give the destination another count than the buffer.
        let mut mixed = Bus::new(channels);
        for start in (0..frames).step_by(QUANTUM) {
            if !before(self) {
                break;
            }
            self.render_quantum();
            mixed.clear();
            mixed.mix_from(self.mix(), ChannelInterpretation::Speakers);
            let n = QUANTUM.min(frames - start);
            for (out, block) in out.iter_mut().zip(mixed.blocks()) {
                out[start..start + n].copy_from_slice(&block[..n]);
            }
        }
        self.retire();
        out
    }
}

/// The parameters a processor declares.
pub fn worklet_params(bridge: &WorkletBridge) -> Vec<Param> {
    let params = bridge.params.iter().map(|p| {
        let mut auto = AudioParam::new(p.default, p.min, p.max);
        auto.k_rate = p.k_rate;
        auto
    });
    Param::list(params.collect())
}

/// Where the page reads the values of `params` (`None` without any).
pub fn param_cells(params: &[Param]) -> Option<ParamCells> {
    params.first().map(|p| p.cells.clone())
}

/// Nodes in memory, of every context.
static NODES: AtomicUsize = AtomicUsize::new(0);

pub fn live_nodes() -> usize {
    NODES.load(Ordering::Relaxed)
}

impl Drop for Node {
    fn drop(&mut self) {
        NODES.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Node {
    /// A new node as the page makes it.
    pub fn create(
        rate: f64,
        kind: AudioNodeKind,
        count: u32,
        ring: Option<Arc<AnalyserRing>>,
    ) -> Box<Node> {
        use ChannelCountMode::{ClampedMax, Explicit, Max};
        let nyquist = rate / 2.0;
        let count = (count as usize).clamp(1, MAX_CHANNELS);
        let any = |value| AudioParam::new(value, f32::MIN as f64, f32::MAX as f64);
        let detune = || AudioParam::new(0.0, -153_600.0, 153_600.0);
        let stereo = Layout::new(2, ClampedMax);
        let (new, layout, inputs, outputs, params) = match kind {
            AudioNodeKind::Gain => (Kind::Gain, Layout::new(2, Max), 1, 1, vec![any(1.0)]),
            AudioNodeKind::Oscillator => (
                Kind::Oscillator {
                    schedule: Schedule::NEW,
                    oscillator: Oscillator::new(PeriodicWave::basic(rate, Shape::Sine)),
                },
                Layout::new(2, Max),
                0,
                1,
                vec![AudioParam::new(440.0, -nyquist, nyquist), detune()],
            ),
            AudioNodeKind::BufferSource => (
                Kind::BufferSource(BufferSource::new()),
                Layout::new(2, Max),
                0,
                1,
                vec![any(1.0).k_rate(), any(0.0).k_rate()],
            ),
            AudioNodeKind::ConstantSource => (
                Kind::ConstantSource(Schedule::NEW),
                Layout::new(2, Max),
                0,
                1,
                vec![any(1.0)],
            ),
            AudioNodeKind::Biquad => (
                Kind::Biquad(Biquad::new()),
                Layout::new(2, Max),
                1,
                1,
                vec![
                    AudioParam::new(350.0, 0.0, nyquist),
                    detune(),
                    any(1.0),
                    AudioParam::new(0.0, f32::MIN as f64, 40.0 * (f32::MAX as f64).log10()),
                ],
            ),
            AudioNodeKind::IIRFilter => (
                Kind::Iir(Iir::new(vec![1.0], vec![1.0])),
                Layout::new(2, Max),
                1,
                1,
                Vec::new(),
            ),
            AudioNodeKind::Delay => (
                Kind::Delay(Delay::new(1.0, rate, 1)),
                Layout::new(2, Max),
                1,
                1,
                vec![AudioParam::new(0.0, 0.0, 1.0)],
            ),
            AudioNodeKind::StereoPanner => (
                Kind::StereoPanner,
                stereo,
                1,
                1,
                vec![AudioParam::new(0.0, -1.0, 1.0)],
            ),
            AudioNodeKind::Panner => (
                Kind::Panner {
                    settings: Settings::DEFAULT,
                    located: None,
                },
                stereo,
                1,
                1,
                [0.0, 0.0, 0.0, 1.0, 0.0, 0.0].map(any).into(),
            ),
            AudioNodeKind::Splitter => (
                Kind::Splitter,
                Layout {
                    interpretation: ChannelInterpretation::Discrete,
                    ..Layout::new(count, Explicit)
                },
                1,
                count,
                Vec::new(),
            ),
            AudioNodeKind::Merger => (Kind::Merger, Layout::new(1, Explicit), count, 1, Vec::new()),
            AudioNodeKind::Analyser => (
                Kind::Analyser(ring.unwrap_or_default()),
                Layout::new(2, Max),
                1,
                1,
                Vec::new(),
            ),
            AudioNodeKind::Convolver => (Kind::Convolver(None), stereo, 1, 1, Vec::new()),
            AudioNodeKind::Compressor => (
                Kind::Compressor {
                    compressor: Box::new(Compressor::new()),
                    meter: None,
                },
                stereo,
                1,
                1,
                [
                    (-24.0, -100.0, 0.0),
                    (30.0, 0.0, 40.0),
                    (12.0, 1.0, 20.0),
                    (0.003, 0.0, 1.0),
                    (0.25, 0.0, 1.0),
                ]
                .map(|(value, min, max)| AudioParam::new(value, min, max).k_rate())
                .into(),
            ),
            AudioNodeKind::WaveShaper => (
                Kind::WaveShaper(Box::new(Shaper::new())),
                Layout::new(2, Max),
                1,
                1,
                Vec::new(),
            ),
            AudioNodeKind::ScriptProcessor => (
                Kind::ScriptProcessor {
                    bridge: None,
                    collected: Vec::new(),
                    block: Vec::new(),
                    position: 0,
                    next: Vec::new(),
                },
                Layout::new(2, Explicit),
                1,
                1,
                Vec::new(),
            ),
            AudioNodeKind::MediaElementSource | AudioNodeKind::MediaStreamSource => (
                Kind::MediaElementSource {
                    tap: None,
                    position: 0.0,
                    live: kind == AudioNodeKind::MediaStreamSource,
                },
                Layout::new(2, Max),
                0,
                1,
                Vec::new(),
            ),
            AudioNodeKind::MediaStreamDestination => (
                Kind::MediaStreamDestination(None),
                Layout::new(2, Explicit),
                1,
                0,
                Vec::new(),
            ),
            AudioNodeKind::Worklet => (Kind::Worklet(None), Layout::new(2, Max), 1, 1, Vec::new()),
        };
        let mut node = Node::new(new, layout, inputs, outputs, params);
        match node.kind {
            // Always as many channels as inputs; silent and not connected
            // until something feeds it.
            Kind::Merger => {
                node.outputs[0].set_channels(count);
                node.fed = true;
            }
            Kind::Convolver(_) => node.fed = true,
            Kind::StereoPanner | Kind::Panner { .. } | Kind::Compressor { .. } => {
                node.outputs[0].set_channels(2);
            }
            _ => {}
        }
        node
    }

    pub fn cells(&self) -> Option<ParamCells> {
        param_cells(&self.params)
    }

    /// Connection list `list`: the inputs', then the parameters'.
    fn conns(&self, list: usize) -> Option<&[Conn]> {
        match list.checked_sub(self.inputs.len()) {
            None => Some(&self.inputs[list].conns),
            Some(param) => self.params.get(param).map(|p| &p.conns[..]),
        }
    }

    /// Without the page and without inputs the node can still sound.
    fn lasts(&self, clock: Clock) -> bool {
        match &self.kind {
            Kind::Worklet(Some(bridge)) => !bridge.is_finished(),
            Kind::MediaElementSource {
                tap: Some(tap),
                live: true,
                ..
            } => tap.playing(),
            // Their other ends are gone with the page's node.
            Kind::ScriptProcessor { .. } | Kind::MediaElementSource { .. } => false,
            kind => match kind.schedule() {
                Some(schedule) => schedule.active(),
                None => {
                    // (Also a node that never heard anything counts as fading
                    // for its tail time after the start, as in Chrome; before
                    // the start there is nothing to fade.)
                    let tail = kind.tail(clock.rate);
                    let started = clock.frame > 0 || tail.is_infinite();
                    started && self.heard + tail >= clock.time()
                }
            },
        }
    }

    fn new(
        kind: Kind,
        layout: Layout,
        inputs: usize,
        outputs: usize,
        params: Vec<AudioParam>,
    ) -> Box<Node> {
        NODES.fetch_add(1, Ordering::Relaxed);
        Box::new(Node {
            kind,
            layout,
            params: Param::list(params),
            inputs: (0..inputs).map(|_| Input::new()).collect(),
            outputs: (0..outputs).map(|_| Bus::new(1)).collect(),
            enabled: true,
            fed: false,
            feeds: 0,
            heard: 0.0,
        })
    }

    /// A buffer source whose parameters leave the speed alone.
    fn plays_naturally(&self) -> bool {
        matches!(&self.params[..], [rate, detune]
            if rate.auto.value() == 1.0 && detune.auto.value() == 0.0)
    }

    fn render(&mut self, pass: &Pass<'_>) {
        let (id, nodes, clock) = (pass.id, pass.nodes, pass.clock);
        let mut live = 0;
        let mut silent = true;
        for input in &mut self.inputs {
            input.gather(id, nodes, &self.outputs, self.layout);
            live += input.live;
            silent &= input.bus(nodes).is_silent();
        }
        let quiet = silent
            && match self.kind.schedule() {
                Some(schedule) => !schedule.active(),
                None => self.heard + self.kind.tail(clock.rate) < clock.time(),
            };
        if live > 0 {
            self.fed = true;
            self.enabled = true;
        } else if self.fed && self.feeds <= 1 && (quiet || self.kind.tail(clock.rate) == 0.0) {
            self.enabled = false;
        }
        if !silent {
            self.heard = clock.end_time();
        }
        if !self.enabled {
            for output in &mut self.outputs {
                output.clear();
            }
            return;
        }
        // The automation of a source starts with its first audible quantum
        // (`process` runs it): events before that count from there.
        if self.kind.schedule().is_none() {
            for param in &mut self.params {
                param.run(id, nodes, &self.outputs, clock);
            }
        }
        if quiet {
            self.settle(nodes);
        } else {
            self.process(pass);
        }
    }

    /// Silence, still in the channel count the inputs give.
    fn settle(&mut self, nodes: &Nodes) {
        let input = self.inputs.first().map(|i| i.bus(nodes).channels());
        let channels = match (&self.kind, input) {
            (
                Kind::Gain
                | Kind::Biquad(_)
                | Kind::Iir(_)
                | Kind::Delay(_)
                | Kind::Analyser(_)
                | Kind::WaveShaper(_),
                Some(n),
            ) => Some(n),
            (Kind::Convolver(reverb), Some(n)) => {
                let response = reverb.as_ref().map_or(1, |r| r.response_channels());
                Some(n.max(response).min(2))
            }
            _ => None,
        };
        for output in &mut self.outputs {
            if let Some(channels) = channels {
                output.set_channels(channels);
            }
            output.clear();
        }
    }

    fn process(&mut self, pass: &Pass<'_>) {
        let (id, nodes, clock) = (pass.id, pass.nodes, pass.clock);
        let rate = clock.rate;
        let Node {
            kind,
            layout,
            params,
            inputs,
            outputs,
            ..
        } = self;
        let input = inputs.first().map(|i| i.bus(nodes));
        // Nodes with one input and one output start from these.
        let (blocks, channels) = input.map_or((&[][..], 1), |b| (b.blocks(), b.channels()));
        match kind {
            Kind::Destination | Kind::Listener | Kind::MediaStreamDestination(None) => {}
            Kind::MediaStreamDestination(Some(out)) => {
                if let Some(input) = input {
                    out.push_bus(input, rate);
                }
            }
            Kind::Gain => {
                let out = &mut outputs[0];
                out.set_channels(channels);
                match params[0].steady() {
                    _ if input.is_none_or(Bus::is_silent) => out.clear(),
                    Some(0.0) => out.clear(),
                    Some(gain) => {
                        for (y, x) in out.write().iter_mut().zip(blocks) {
                            for (y, x) in y.iter_mut().zip(x) {
                                *y = x * gain;
                            }
                        }
                    }
                    None => {
                        let gains = &params[0].values;
                        for (y, x) in out.write().iter_mut().zip(blocks) {
                            for ((y, x), gain) in y.iter_mut().zip(x).zip(gains) {
                                *y = x * gain;
                            }
                        }
                    }
                }
            }
            Kind::Oscillator {
                schedule,
                oscillator,
            } => {
                let Some(span) = schedule.span(clock) else {
                    outputs[0].clear();
                    return;
                };
                let [frequency, detune] = &mut params[..] else {
                    return;
                };
                frequency.run(id, nodes, outputs, clock);
                detune.run(id, nodes, outputs, clock);
                let varying = frequency.varying || detune.varying;
                if !varying {
                    // Chrome evaluates a k-rate pitch three times, which
                    // triples the speed of `setTargetAtTime`.
                    for param in [&mut *frequency, &mut *detune] {
                        if param.auto.k_rate {
                            param.run(id, nodes, outputs, clock);
                            param.run(id, nodes, outputs, clock);
                        }
                    }
                }
                outputs[0].clear();
                let pitch = if varying {
                    for p in [&mut *frequency, &mut *detune] {
                        if !p.varying {
                            p.values.fill(p.value);
                        }
                    }
                    Pitch::Varying(&frequency.values, &detune.values)
                } else {
                    Pitch::Constant(frequency.value * (detune.value / 1200.0).exp2())
                };
                oscillator.render(
                    pitch,
                    (rate / 2.0) as f32,
                    span.start,
                    &mut outputs[0].write()[0],
                    span.offset,
                    span.frames,
                );
            }
            Kind::BufferSource(source) => {
                source.expire(clock);
                let span = source.schedule.span(clock);
                if span.is_some() {
                    for param in &mut *params {
                        param.run(id, nodes, outputs, clock);
                    }
                }
                let out = &mut outputs[0];
                out.set_channels(source.channels());
                out.clear();
                if source.buffer.is_none() {
                    source.schedule.finish();
                    return;
                }
                if let Some(span) = span {
                    let speed = params[0].value as f64 * (params[1].value as f64 / 1200.0).exp2();
                    source.render(span, speed, clock, out.write());
                }
            }
            Kind::ConstantSource(schedule) => {
                let span = schedule.span(clock);
                if span.is_some() {
                    params[0].run(id, nodes, outputs, clock);
                }
                let out = &mut outputs[0];
                out.clear();
                let Some(span) = span else {
                    return;
                };
                let frames = span.offset..span.offset + span.frames;
                match params[0].steady() {
                    Some(0.0) => {}
                    Some(value) => out.write()[0][frames].fill(value),
                    None => {
                        let values = &params[0].values[frames.clone()];
                        out.write()[0][frames].copy_from_slice(values);
                    }
                }
            }
            Kind::Biquad(filter) => {
                let out = &mut outputs[0];
                out.set_channels(channels);
                let varying = params.iter().any(|p| p.steady().is_none());
                let values = |k: usize| [0, 1, 2, 3].map(|p: usize| params[p].at(k));
                filter.process(rate, varying, values, blocks, out.write());
            }
            Kind::Iir(filter) => {
                outputs[0].set_channels(channels);
                filter.process(blocks, outputs[0].write());
            }
            Kind::Delay(delay) => {
                outputs[0].set_channels(channels);
                delay.set_channels(channels, layout.interpretation);
                let time = &mut params[0];
                for (channel, input) in blocks.iter().enumerate() {
                    // Chrome evaluates the automation once per channel, so
                    // that later channels are ahead of the first.
                    if channel > 0 && (time.varying || time.auto.k_rate) {
                        time.run(id, nodes, outputs, clock);
                    }
                    let seconds = match time.steady() {
                        Some(seconds) if time.auto.k_rate => Time::Fixed(seconds),
                        Some(seconds) => Time::Steady(seconds),
                        None => Time::Frames(&time.values),
                    };
                    let output = &mut outputs[0].write()[channel];
                    delay.process(channel, rate, seconds, input, output);
                }
                delay.advance();
            }
            Kind::StereoPanner => {
                let pan = &params[0];
                panner::stereo_pan(pan.steady(), &pan.values, blocks, outputs[0].write());
            }
            Kind::Panner { settings, located } => {
                let Some(ears) = nodes[LISTENER_INDEX].as_ref().map(|n| &n.params) else {
                    return;
                };
                let source = |k: usize| Source {
                    position: vector(params, k),
                    orientation: vector(&params[3..], k),
                };
                let listener = |k: usize| Listener {
                    position: vector(ears, k),
                    forward: vector(&ears[3..], k),
                    up: vector(&ears[6..], k),
                };
                let moving = params.iter().chain(ears).any(|p| p.varying);
                let fixed = (!moving).then(|| {
                    let (source, listener) = (source(0), listener(0));
                    match located {
                        Some((s, l, at)) if *s == source && *l == listener => *at,
                        _ => {
                            let at = settings.locate(&source, &listener);
                            *located = Some((source, listener, at));
                            at
                        }
                    }
                });
                let locate = |k: usize| settings.locate(&source(k), &listener(k));
                panner::pan(fixed, locate, blocks, outputs[0].write());
            }
            Kind::Splitter => {
                for (c, out) in outputs.iter_mut().enumerate() {
                    match blocks.get(c) {
                        Some(block) => out.write()[0] = *block,
                        None => out.clear(),
                    }
                }
            }
            Kind::Merger => {
                for (y, input) in outputs[0].write().iter_mut().zip(&*inputs) {
                    *y = input.bus(nodes).blocks()[0];
                }
            }
            Kind::Analyser(ring) => {
                let mut mono = [[0.0; QUANTUM]];
                if let [block] = blocks {
                    mono[0] = *block;
                } else {
                    mix(blocks, &mut mono, ChannelInterpretation::Speakers);
                }
                ring.push(&mono[0]);
                if let Some(input) = input {
                    outputs[0].copy_from(input);
                }
            }
            Kind::Convolver(reverb) => {
                let out = &mut outputs[0];
                match reverb {
                    Some(reverb) => {
                        out.set_channels(channels.max(reverb.response_channels()).min(2));
                        reverb.process(blocks, out.write());
                    }
                    None => {
                        out.set_channels(channels.min(2));
                        out.clear();
                    }
                }
            }
            Kind::Compressor { compressor, meter } => {
                let values = [0, 1, 2, 3, 4].map(|p: usize| params[p].value);
                compressor.process(rate, values, blocks, outputs[0].write());
                if let Some(meter) = meter {
                    meter.store(compressor.reduction.to_bits(), Ordering::Relaxed);
                }
            }
            Kind::WaveShaper(shaper) => {
                outputs[0].set_channels(channels);
                shaper.process(blocks, outputs[0].write());
            }
            Kind::ScriptProcessor {
                bridge,
                collected,
                block,
                position,
                next,
            } => {
                let out = &mut outputs[0];
                let Some(bridge) = bridge.as_ref() else {
                    out.clear();
                    return;
                };
                // Double buffering: the page's output for a block plays two
                // blocks later.
                if block.is_empty() {
                    out.clear();
                } else {
                    for (y, x) in out.write().iter_mut().zip(&*block) {
                        match x.get(*position..*position + QUANTUM) {
                            Some(x) => y.copy_from_slice(x),
                            None => y.fill(0.0),
                        }
                    }
                }
                *position += QUANTUM;
                for (kept, x) in collected.iter_mut().zip(blocks) {
                    kept.extend_from_slice(x);
                }
                if *position >= bridge.buffer_size {
                    let full = std::mem::replace(collected, bridge.take_input());
                    let playback = clock.frame + bridge.buffer_size as u64;
                    let seq = bridge.submit(playback as f64 / rate, full);
                    // Online the oldest reply is the one for the last block.
                    let output = bridge.take_output(seq).unwrap_or_default();
                    *block = if bridge.blocking() {
                        std::mem::replace(next, output)
                    } else {
                        output
                    };
                    *position = 0;
                }
            }
            Kind::MediaElementSource { tap, position, .. } => {
                let out = &mut outputs[0];
                if let Some(tap) = tap {
                    out.set_channels(tap.channels().min(MAX_CHANNELS));
                    if tap.read_quantum(position, rate, out.write()) {
                        return;
                    }
                }
                out.clear();
            }
            Kind::Worklet(bridge) => {
                let Some(bridge) = bridge.as_ref() else {
                    return;
                };
                let mut data = bridge.take_buffer();
                let connected = |input: &Input| input.live > 0;
                for input in &*inputs {
                    let count = if connected(input) {
                        input.bus(nodes).channels()
                    } else {
                        0
                    };
                    data.push(count as f32);
                }
                data.push(channels as f32);
                for input in inputs.iter().filter(|i| connected(i)) {
                    data.extend_from_slice(input.bus(nodes).blocks().as_flattened());
                }
                for param in &*params {
                    match param.steady() {
                        Some(value) => data.extend_from_slice(&[1.0, value]),
                        None => {
                            data.push(QUANTUM as f32);
                            data.extend_from_slice(&param.values);
                        }
                    }
                }
                for (out, count) in outputs.iter_mut().zip(bridge.output_channels(channels)) {
                    out.set_channels(count);
                }
                let Some(rendered) = bridge.process(clock.frame, data, pass.deadline) else {
                    outputs.iter_mut().for_each(Bus::clear);
                    return;
                };
                let mut samples = rendered.chunks_exact(QUANTUM);
                for out in outputs.iter_mut() {
                    for (y, x) in out.write().iter_mut().zip(&mut samples) {
                        y.copy_from_slice(x);
                    }
                }
                bridge.recycle(rendered);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use lumen_common::media::AudioBufferData;

    use super::*;

    /// A graph with nodes 1, 2, … of `kinds`, each connected to the next and
    /// the last to the destination; sources play from 0.
    fn chain(kinds: &[(AudioNodeKind, u32)]) -> Graph {
        let mut g = Graph::new(48_000.0);
        for (i, &(kind, count)) in kinds.iter().enumerate() {
            let node = i as u32 + 1;
            g.apply(AudioCommand::CreateNode {
                node,
                kind,
                count,
                ring: None,
            });
            if i > 0 {
                connect(&mut g, node - 1, node);
            }
        }
        connect(&mut g, kinds.len() as u32, 0);
        g
    }

    fn connect(g: &mut Graph, src: u32, dst: u32) {
        g.apply(AudioCommand::Connect {
            src,
            dst,
            output: 0,
            input: 0,
            param: u8::MAX,
        });
    }

    fn start(g: &mut Graph, node: u32) {
        g.apply(AudioCommand::Start {
            node,
            when: 0.0,
            offset: 0.0,
            duration: None,
        });
    }

    fn width(g: &Graph, node: usize) -> usize {
        g.nodes[index(node as u32)].as_ref().expect("node").outputs[0].channels()
    }

    #[test]
    fn channel_counts_follow_the_source() {
        use AudioNodeKind::*;
        for channels in [1usize, 2, 4, 6] {
            let mut g = chain(&[
                (BufferSource, 1),
                (Gain, 1),
                (Biquad, 1),
                (Delay, 1),
                (Analyser, 1),
                (StereoPanner, 1),
            ]);
            g.apply(AudioCommand::SetBuffer {
                node: 1,
                buffer: Some(AudioBufferData {
                    sample_rate: 48_000.0,
                    channels: vec![vec![0.5; 4800]; channels],
                }),
            });
            start(&mut g, 1);
            g.render_quantum();
            let widths: Vec<usize> = (1..=6).map(|n| width(&g, n)).collect();
            assert_eq!(
                widths,
                [channels, channels, channels, channels, channels, 2]
            );
        }
    }

    /// An ended source leaves the graph and is reported once.
    #[test]
    fn ended_sources_are_removed() {
        let mut g = chain(&[(AudioNodeKind::BufferSource, 1), (AudioNodeKind::Gain, 1)]);
        g.apply(AudioCommand::SetBuffer {
            node: 1,
            buffer: Some(AudioBufferData {
                sample_rate: 48_000.0,
                channels: vec![vec![0.5; 200]; 2],
            }),
        });
        start(&mut g, 1);
        let out = g.render_offline(2, 512);
        assert_eq!(out[1][..200], [0.5; 200]);
        assert_eq!(out[1][200..], [0.0; 312]);
        let reports: Vec<_> = g
            .take_reports()
            .map(|r| (r.node, r.ended, r.free))
            .collect();
        assert_eq!(reports, [(1, true, false)]);
        assert!(g.nodes[index(1)].is_none());
    }

    /// A loop without a delay node hears itself one quantum later.
    #[test]
    fn feedback_loops_render_with_the_previous_quantum() {
        let mut g = chain(&[(AudioNodeKind::BufferSource, 1), (AudioNodeKind::Gain, 1)]);
        g.apply(AudioCommand::CreateNode {
            node: 3,
            kind: AudioNodeKind::Gain,
            count: 1,
            ring: None,
        });
        g.apply(AudioCommand::SetParam {
            node: 3,
            param: 0,
            value: 0.5,
        });
        connect(&mut g, 2, 3);
        connect(&mut g, 3, 2);
        let mut click = vec![0.0; 128];
        click[0] = 1.0;
        g.apply(AudioCommand::SetBuffer {
            node: 1,
            buffer: Some(AudioBufferData {
                sample_rate: 48_000.0,
                channels: vec![click],
            }),
        });
        start(&mut g, 1);
        let out = g.render_offline(1, 512);
        let echoes: Vec<(usize, f32)> = (0..512)
            .map(|i| (i, out[0][i]))
            .filter(|e| e.1 != 0.0)
            .collect();
        assert_eq!(echoes, [(0, 1.0), (128, 0.5), (256, 0.25), (384, 0.125)]);
    }

    /// Small deterministic generator.
    struct Dice(u64);

    impl Dice {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }

        fn unit(&mut self) -> f64 {
            self.below(1 << 20) as f64 / (1 << 20) as f64
        }
    }

    /// A node as the page sees it.
    struct PageNode {
        held: bool,
        playing: bool,
        /// Its id in the graph that frees; `None` once released.
        id: Option<u32>,
        kind: AudioNodeKind,
        /// Destination (`usize::MAX`: the context's), output, input, param.
        wires: Vec<(usize, u8, u8, u8)>,
    }

    /// Two graphs get the same commands. In one of them nodes the page lost
    /// are released; its output stays the same bit for bit and it does not
    /// grow.
    #[test]
    fn freeing_nodes_never_changes_the_sound() {
        use AudioNodeKind::*;
        const KINDS: [AudioNodeKind; 14] = [
            BufferSource,
            Oscillator,
            ConstantSource,
            Gain,
            Delay,
            Biquad,
            StereoPanner,
            Panner,
            WaveShaper,
            Compressor,
            Convolver,
            Splitter,
            Merger,
            IIRFilter,
        ];
        let mut freed = 0;
        let mut loud = 0;
        let mut made = 0;
        for seed in 1..=12u64 {
            let mut dice = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
            let (mut kept, mut lean) = (Graph::new(48_000.0), Graph::new(48_000.0));
            let mut page: Vec<PageNode> = Vec::new();
            let (mut spare, mut next) = (Vec::new(), 1);
            // A new node is connected next.
            let mut new = None;
            for quantum in 0..600 {
                for _ in 0..dice.below(4) {
                    let node = page.len();
                    match new.map_or_else(|| dice.below(10), |_| 3) {
                        // A new node; its later id in `kept` is its number.
                        0..=2 if page.iter().filter(|n| n.held).count() < 12 => {
                            let kind = KINDS[dice.below(KINDS.len())];
                            let id = spare.pop().unwrap_or_else(|| {
                                next += 1;
                                next - 1
                            });
                            let count = 1 + dice.below(4) as u32;
                            let mode = [
                                ChannelCountMode::ClampedMax,
                                ChannelCountMode::Explicit,
                                ChannelCountMode::Max,
                            ][dice.below(3)];
                            let layout = 1 + dice.below(2) as u32;
                            let value = dice.unit();
                            let channels = 1 + dice.below(3);
                            let frames = 100 + dice.below(3000);
                            let duration = (dice.below(3) > 0).then(|| 0.02 + dice.unit() * 0.1);
                            let when = quantum as f64 * 128.0 / 48_000.0 + dice.unit() * 0.02;
                            let starts = dice.below(5) > 0;
                            for (g, node) in [(&mut kept, node as u32 + 1), (&mut lean, id)] {
                                g.apply(AudioCommand::CreateNode {
                                    node,
                                    kind,
                                    count,
                                    ring: None,
                                });
                                match kind {
                                    BufferSource => {
                                        let wave = |c: usize| {
                                            (0..frames)
                                                .map(|i| ((i * (c + 2)) as f32 * 0.05).sin())
                                                .collect()
                                        };
                                        g.apply(AudioCommand::SetBuffer {
                                            node,
                                            buffer: Some(AudioBufferData {
                                                sample_rate: 48_000.0,
                                                channels: (0..channels).map(wave).collect(),
                                            }),
                                        });
                                    }
                                    Delay => g.apply(AudioCommand::SetOption {
                                        node,
                                        option: option::DELAY_MAX,
                                        value: 0.05,
                                    }),
                                    WaveShaper => g.apply(AudioCommand::SetCurve {
                                        node,
                                        curve: vec![-1.0, 0.0, 0.7],
                                    }),
                                    Convolver => {
                                        let response =
                                            vec![(0..500).map(|i| 0.9f32.powi(i)).collect(); 2];
                                        let reverb = Reverb::new(&response, 48_000.0, true);
                                        g.install(node, Prepared::Reverb(reverb.map(Box::new)));
                                    }
                                    Gain | Biquad => g.apply(AudioCommand::SetChannels {
                                        node,
                                        count: layout,
                                        mode,
                                        interpretation: ChannelInterpretation::Speakers,
                                    }),
                                    _ => {}
                                }
                                if matches!(kind, Gain | StereoPanner) {
                                    g.apply(AudioCommand::SetParam {
                                        node,
                                        param: 0,
                                        value,
                                    });
                                }
                                if matches!(kind, Delay) {
                                    g.apply(AudioCommand::SetParam {
                                        node,
                                        param: 0,
                                        value: value * 0.05,
                                    });
                                }
                                if matches!(kind, BufferSource | Oscillator | ConstantSource)
                                    && starts
                                {
                                    g.apply(AudioCommand::Start {
                                        node,
                                        when,
                                        offset: 0.0,
                                        duration: None,
                                    });
                                    let length =
                                        duration.or((kind != BufferSource).then_some(0.08));
                                    if let Some(length) = length {
                                        g.apply(AudioCommand::Stop {
                                            node,
                                            when: when + length,
                                        });
                                    }
                                }
                            }
                            new = Some(node);
                            page.push(PageNode {
                                held: true,
                                playing: starts
                                    && matches!(kind, BufferSource | Oscillator | ConstantSource),
                                id: Some(id),
                                kind,
                                wires: Vec::new(),
                            });
                        }
                        3..=7 => {
                            let held: Vec<usize> =
                                (0..page.len()).filter(|&i| page[i].held).collect();
                            if held.is_empty() {
                                continue;
                            }
                            let pick = held[dice.below(held.len())];
                            let src = new.take().unwrap_or(pick);
                            let is_source = matches!(
                                page[src].kind,
                                BufferSource | Oscillator | ConstantSource
                            );
                            let dst = held[dice.below(held.len())];
                            let output = if page[src].kind == Splitter {
                                dice.below(2) as u8
                            } else {
                                0
                            };
                            // Loops only through a delay: they stay quiet.
                            let param = page[dst].kind == Gain
                                && page[src].kind != Delay
                                && dice.below(4) == 0;
                            let wire = if dice.below(3) == 0 {
                                (usize::MAX, output, 0, u8::MAX)
                            } else if dst > src
                                || is_source
                                || page[dst].kind == Delay && page[src].kind == Gain
                            {
                                (dst, output, 0, if param { 0 } else { u8::MAX })
                            } else {
                                continue;
                            };
                            if matches!(
                                page.get(wire.0).map(|n| n.kind),
                                Some(BufferSource | Oscillator | ConstantSource)
                            ) {
                                continue;
                            }
                            let cut = page[src].wires.contains(&wire);
                            if cut {
                                page[src].wires.retain(|w| *w != wire);
                            } else {
                                page[src].wires.push(wire);
                            }
                            let ids = |i: usize, lean: bool| match page.get(i) {
                                None => 0,
                                Some(n) if lean => n.id.expect("reachable"),
                                Some(_) => i as u32 + 1,
                            };
                            for (g, own) in [(&mut kept, false), (&mut lean, true)] {
                                let (src, dst) = (ids(src, own), ids(wire.0, own));
                                let (_, output, input, param) = wire;
                                g.apply(if cut {
                                    AudioCommand::Disconnect {
                                        src,
                                        dst,
                                        output,
                                        input,
                                        param,
                                    }
                                } else {
                                    AudioCommand::Connect {
                                        src,
                                        dst,
                                        output,
                                        input,
                                        param,
                                    }
                                });
                            }
                        }
                        _ => {
                            if !page.is_empty() {
                                let node = dice.below(page.len());
                                page[node].held = false;
                            }
                        }
                    }
                }
                // What the page can still reach, as its collector sees it.
                let mut reach: Vec<bool> = page.iter().map(|n| n.held || n.playing).collect();
                let mut stack: Vec<usize> = (0..page.len()).filter(|&i| reach[i]).collect();
                while let Some(i) = stack.pop() {
                    for &(dst, ..) in &page[i].wires {
                        if dst != usize::MAX && !std::mem::replace(&mut reach[dst], true) {
                            stack.push(dst);
                        }
                    }
                }
                for (node, reach) in page.iter_mut().zip(&reach) {
                    if !reach && let Some(id) = node.id.take() {
                        lean.apply(AudioCommand::ReleaseNode { node: id });
                    }
                }
                kept.render_quantum();
                lean.render_quantum();
                assert_eq!(kept.mix().channels(), lean.mix().channels());
                let (a, b) = (kept.mix().blocks(), lean.mix().blocks());
                let bits = |b: &[Block]| {
                    b.as_flattened()
                        .iter()
                        .map(|v| v.to_bits())
                        .collect::<Vec<_>>()
                };
                assert!(
                    a.as_flattened().iter().all(|v| v.is_finite()),
                    "seed {seed} runs away"
                );
                assert!(bits(a) == bits(b), "seed {seed}, quantum {quantum}");
                loud += usize::from(a[0].iter().any(|v| v.abs() > 0.01));
                for report in kept.take_reports() {
                    page[report.node as usize - 1].playing = false;
                }
                for report in lean.take_reports().filter(|r| r.free) {
                    freed += 1;
                    spare.push(report.node);
                }
            }
            assert!(lean.nodes.len() < 160, "{} slots", lean.nodes.len());
            made += page.len();
        }
        assert!(freed > made / 2, "only {freed} of {made} freed");
        assert!(loud > 12 * 600 / 5, "mostly silent: {loud} quanta");
    }

    /// Long chains must not exhaust the audio thread's stack.
    #[test]
    fn a_long_chain_renders() {
        let mut g = chain(&vec![(AudioNodeKind::Gain, 1); 100_000]);
        g.render_quantum();
        assert_eq!(g.rendered, 100_001);
    }
}
